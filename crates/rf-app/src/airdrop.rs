//! AirDrop for "Send to phone". AirDrop needs Apple's own radio link, so the Wi-Fi card is driven by nekodrop's service and its engine
//! speaks the protocol (https://github.com/zheznanohana/nekodrop, GPL-2.0). Our installer brings both along. They are programs of their
//! own: this talks to the service over its pipe and to the engine over stdin and stdout, a JSON object a line, and none of their code
//! is in here.
//!
//! Everything is off until [`AirDrop::start`]: the service is started, takes the Wi-Fi card, and gives it back when the [`AirDrop`] is
//! dropped. If rustyfiles dies meanwhile, the engine ends with its stdin and the service gives the card back by itself (90 s idle).

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use futures::channel::mpsc::UnboundedSender;
use serde_json::{Value, json};

const SERVICE: &str = "NekoDropService";
const PIPE: &str = r"\\.\pipe\nekodrop";
/// Taking the card over and loading its firmware takes a while.
const RADIO_START: Duration = Duration::from_secs(60);
/// An error from an earlier try takes a moment to go away.
const OLD_ERROR: Duration = Duration::from_secs(5);
/// The service gives the card back when it hears nothing for 90 s.
const TOUCH: Duration = Duration::from_secs(20);
const MAX_LINE: u64 = 1 << 20;

/// What the window is told.
#[derive(Debug, PartialEq)]
pub(crate) enum Event {
    /// The radio is on: devices are looked for.
    Looking,
    Peer { id: String, name: String, model: String },
    Gone(String),
    Asking,
    Progress { done: u64, total: u64 },
    Sent,
    Declined,
    Cancelled,
    /// Nothing was sent; the reason, in the engine's word.
    Failed(String),
    /// Someone wants to send us `files` or links; nothing is taken before [`AirDrop::answer`].
    Asked { id: String, from: String, files: Vec<String>, urls: Vec<String> },
    /// That question is over: answered, or the sender gave up.
    AskOver(String),
    Receiving { done: u64, total: u64 },
    Stored { folder: PathBuf, names: Vec<String> },
    /// What was being received did not arrive.
    Lost(String),
    /// AirDrop itself ended or never came up.
    Off(String),
}

enum Order {
    Send { peer: String, files: Vec<PathBuf> },
    Cancel,
    Answer { id: String, accept: bool },
}

/// AirDrop is on while this lives.
pub(crate) struct AirDrop(Sender<Order>);

impl AirDrop {
    /// What is taken goes into `inbox`.
    pub fn start(inbox: PathBuf, events: UnboundedSender<Event>) -> AirDrop {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            // one after the other: a window opened anew waits until the last one has given the card back
            static ONE: Mutex<()> = Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = run(&inbox, &rx, &events) {
                log::warn!("airdrop: {e:#}");
                let _ = events.unbounded_send(Event::Off(format!("{e:#}")));
            }
        });
        AirDrop(tx)
    }

    pub fn send(&self, peer: String, files: Vec<PathBuf>) {
        let _ = self.0.send(Order::Send { peer, files });
    }

    pub fn answer(&self, id: String, accept: bool) {
        let _ = self.0.send(Order::Answer { id, accept });
    }

    pub fn cancel(&self) {
        let _ = self.0.send(Order::Cancel);
    }
}

fn run(inbox: &Path, orders: &Receiver<Order>, events: &UnboundedSender<Event>) -> Result<()> {
    if closed(orders) {
        return Ok(());
    }
    let engine = engine().context("the AirDrop part is not installed, or this PC has no Wi-Fi card for it")?;
    std::fs::create_dir_all(inbox).with_context(|| format!("{}", inbox.display()))?;
    start_service()?;
    let result = with_radio(&engine, inbox, orders, events);
    // (our installer sets the service to be started by hand; someone's own nekodrop, started with Windows, stays on)
    if by_hand() {
        let _ = sc("stop");
    }
    result
}

fn with_radio(engine: &Path, inbox: &Path, orders: &Receiver<Order>, events: &UnboundedSender<Event>) -> Result<()> {
    // (the pipe comes a moment after the service)
    let began = Instant::now();
    let before = loop {
        match talk(None) {
            Ok(state) => break state,
            Err(_) if began.elapsed() < Duration::from_secs(20) && !closed(orders) => {
                std::thread::sleep(Duration::from_millis(500));
                // (it may still have been stopping, after the last window)
                let _ = start_service();
            }
            Err(e) => return Err(e).context("the AirDrop service does not answer"),
        }
    };
    if before["hardwareId"].is_null() {
        bail!("no Wi-Fi card that can do AirDrop");
    }
    let woke = before["radio"] != "on";
    let result = (|| {
        if woke {
            if before["mode"] == "off" {
                talk(Some(json!({"do": "mode", "mode": "ondemand"})))?;
            }
            talk(Some(json!({"do": "client-open"})))?;
            talk(Some(json!({"do": "wake", "retry": true})))?;
            let began = Instant::now();
            loop {
                let state = talk(None)?;
                if state["radio"] == "on" {
                    break;
                }
                if closed(orders) {
                    return Ok(());
                }
                if state["radio"] == "error" && began.elapsed() > OLD_ERROR {
                    bail!("the radio failed: {}", state["detail"].as_str().unwrap_or_default());
                }
                if began.elapsed() > RADIO_START {
                    bail!("the radio did not come up in time");
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        let mut command = Command::new(engine);
        command.arg("airdrop").arg("--name").arg(std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into())).arg("--outdir").arg(inbox);
        serve(command, orders, events, || {
            let _ = talk(Some(json!({"do": "touch"})));
        })
    })();
    if woke {
        let _ = talk(Some(json!({"do": "stop"})));
        // (the service must not be stopped with the card still in its hands)
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(45) && talk(None).is_ok_and(|s| s["radio"] != "off") {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    result
}

/// Runs the engine until the window lets go of it.
fn serve(mut command: Command, orders: &Receiver<Order>, events: &UnboundedSender<Event>, mut touch: impl FnMut()) -> Result<()> {
    quiet(&mut command);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("the AirDrop engine does not start")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    let news = events.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(ev) = event(&v) {
                let _ = news.unbounded_send(ev);
            }
        }
    });
    let mut say = |v: Value| writeln!(stdin, "{v}").and_then(|_| stdin.flush());
    let result = (|| -> Result<()> {
        say(json!({"do": "look", "on": true}))?;
        let _ = events.unbounded_send(Event::Looking);
        let (mut n, mut touched) = (0u64, Instant::now());
        loop {
            match orders.recv_timeout(Duration::from_millis(500)) {
                Ok(Order::Send { peer, files }) => {
                    n += 1;
                    let files: Vec<_> = files.iter().map(|f| f.to_string_lossy()).collect();
                    say(json!({"do": "send", "id": format!("rf-{n}"), "peer": peer, "files": files}))?;
                }
                Ok(Order::Cancel) => say(json!({"do": "cancel", "id": format!("rf-{n}")}))?,
                Ok(Order::Answer { id, accept }) => say(json!({"do": "answer", "id": id, "accept": accept}))?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if touched.elapsed() > TOUCH {
                touched = Instant::now();
                touch();
            }
            if let Some(status) = child.try_wait()? {
                bail!("the AirDrop engine ended ({status})");
            }
        }
    })();
    let _ = say(json!({"do": "quit"}));
    end(&mut child);
    result
}

fn end(child: &mut Child) {
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(5) {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().map(text).collect()
}

/// One line of the engine, if the window has to know.
fn event(v: &Value) -> Option<Event> {
    Some(match v["event"].as_str()? {
        "peer" => Event::Peer { id: text(&v["id"]), name: text(&v["name"]), model: text(&v["model"]) },
        "peer_gone" => Event::Gone(text(&v["id"])),
        "send" => match v["state"].as_str()? {
            "asking" => Event::Asking,
            "sending" | "finishing" => Event::Progress { done: v["done"].as_u64().unwrap_or(0), total: v["total"].as_u64().unwrap_or(0) },
            "sent" => Event::Sent,
            "declined" => Event::Declined,
            "cancelled" => Event::Cancelled,
            "failed" | "refused" => Event::Failed(v["reason"].as_str().unwrap_or("failed").to_string()),
            _ => return None,
        },
        "asked" => Event::Asked {
            id: text(&v["id"]),
            from: text(&v["sender"]),
            files: v["files"].as_array().into_iter().flatten().map(|f| text(&f["name"])).collect(),
            urls: texts(&v["urls"]),
        },
        "answered" => Event::AskOver(text(&v["id"])),
        "incoming" => Event::Receiving { done: v["done"].as_u64().unwrap_or(0), total: v["total"].as_u64().unwrap_or(0) },
        "stored" => Event::Stored { folder: text(&v["folder"]).into(), names: texts(&v["names"]) },
        "lost" => Event::Lost(text(&v["reason"])),
        "fatal" => Event::Off(text(&v["reason"])),
        _ => return None,
    })
}

/// The window is gone (an order is not expected before devices are shown).
fn closed(orders: &Receiver<Order>) -> bool {
    matches!(orders.try_recv(), Err(TryRecvError::Disconnected))
}

/// One connection to the service: it says its state first, then takes a command.
fn talk(command: Option<Value>) -> Result<Value> {
    let mut pipe = open_pipe()?;
    let mut line = String::new();
    BufReader::new((&pipe).take(MAX_LINE)).read_line(&mut line)?;
    let state = serde_json::from_str(&line)?;
    if let Some(c) = command {
        writeln!(pipe, "{c}")?;
        // (until the service has read it: closing the pipe would drop it)
        pipe.sync_all()?;
    }
    Ok(state)
}

fn open_pipe() -> Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true);
    // (whoever made the pipe may see who we are, not act as us)
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::security_qos_flags(&mut o, 0x0001_0000);
    const BUSY: i32 = 231;
    for _ in 0..20 {
        match o.open(PIPE) {
            Err(e) if e.raw_os_error() == Some(BUSY) => std::thread::sleep(Duration::from_millis(100)),
            r => return Ok(r?),
        }
    }
    bail!("the AirDrop service is busy")
}

fn quiet(command: &mut Command) {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
    #[cfg(not(windows))]
    let _ = command;
}

fn sc(verb: &str) -> Result<i32> {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut c = Command::new(Path::new(&system).join(r"System32\sc.exe"));
    quiet(c.args([verb, SERVICE]).stdout(Stdio::null()).stderr(Stdio::null()));
    Ok(c.status()?.code().unwrap_or(-1))
}

fn start_service() -> Result<()> {
    const ALREADY_RUNNING: i32 = 1056;
    match sc("start")? {
        0 | ALREADY_RUNNING => Ok(()),
        code => bail!("the AirDrop service does not start (error {code})"),
    }
}

#[cfg(windows)]
fn service_key() -> Option<windows_registry::Key> {
    windows_registry::LOCAL_MACHINE.open(format!(r"SYSTEM\CurrentControlSet\Services\{SERVICE}")).ok()
}

/// The service is started by hand, not with Windows.
fn by_hand() -> bool {
    #[cfg(windows)]
    return service_key().and_then(|k| k.get_u32("Start").ok()) == Some(3);
    #[cfg(not(windows))]
    false
}

/// The engine, which is also the service's program: from the service's entry, where only an administrator can write.
pub(crate) fn engine() -> Option<PathBuf> {
    #[cfg(windows)]
    return engine_in(&service_key()?.get_string("ImagePath").ok()?).filter(|p| p.is_file());
    #[cfg(not(windows))]
    None
}

/// `"C:\Program Files\nekodrop\nekodrop-engine.exe" service`
#[cfg(any(windows, test))]
fn engine_in(image: &str) -> Option<PathBuf> {
    let path = Path::new(image.strip_prefix('"')?.split('"').next()?);
    path.file_name()?.eq_ignore_ascii_case("nekodrop-engine.exe").then(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engines_lines_are_understood() {
        let ev = |s: &str| event(&serde_json::from_str(s).unwrap());
        assert_eq!(ev(r#"{"event":"peer","id":"a","name":"iPhone","model":"iPhone17,1","address":"fe80::1"}"#), Some(Event::Peer { id: "a".into(), name: "iPhone".into(), model: "iPhone17,1".into() }));
        assert_eq!(ev(r#"{"event":"peer_gone","id":"a"}"#), Some(Event::Gone("a".into())));
        assert_eq!(ev(r#"{"event":"send","id":"rf-1","state":"sending","done":5,"total":9}"#), Some(Event::Progress { done: 5, total: 9 }));
        assert_eq!(ev(r#"{"event":"send","state":"failed","reason":"not_a_file"}"#), Some(Event::Failed("not_a_file".into())));
        assert_eq!(
            ev(r#"{"event":"asked","id":"r1","sender":"Ada","files":[{"name":"a.jpg","size":3}],"urls":[],"waits":true}"#),
            Some(Event::Asked { id: "r1".into(), from: "Ada".into(), files: vec!["a.jpg".into()], urls: vec![] })
        );
        assert_eq!(ev(r#"{"event":"stored","id":"r1","folder":"C:\\in","names":["a.jpg"]}"#), Some(Event::Stored { folder: r"C:\in".into(), names: vec!["a.jpg".into()] }));
        assert_eq!(ev(r#"{"event":"ready","protocol":1}"#), None);
        assert_eq!(ev(r#"{"no":"event"}"#), None);
    }

    #[test]
    fn the_engine_is_found_in_the_services_entry() {
        assert_eq!(engine_in(r#""C:\Program Files\nekodrop\nekodrop-engine.exe" service"#), Some(PathBuf::from(r"C:\Program Files\nekodrop\nekodrop-engine.exe")));
        assert_eq!(engine_in(r#""C:\x\other.exe" service"#), None);
        assert_eq!(engine_in(""), None);
    }

    /// A stand-in for the engine (PowerShell): finds a device, sends what it is told to, offers us a file, and ends on "quit".
    #[cfg(windows)]
    #[test]
    fn a_file_goes_out_and_one_comes_in_only_when_accepted() {
        let dir = std::env::temp_dir().join(format!("rf-airdrop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (script, log) = (dir.join("engine.ps1"), dir.join("log.txt"));
        std::fs::write(
            &script,
            r#"param($log)
while ($null -ne ($l = [Console]::In.ReadLine())) {
  Add-Content -LiteralPath $log $l
  $c = $l | ConvertFrom-Json
  if ($c.do -eq 'look') {
    [Console]::Out.WriteLine('{"event":"peer","id":"p1","name":"iPhone","model":"iPhone"}')
    [Console]::Out.WriteLine('{"event":"asked","id":"in-1","sender":"Ada","files":[{"name":"a.jpg"}],"urls":[]}')
  }
  if ($c.do -eq 'answer' -and $c.accept) { [Console]::Out.WriteLine('{"event":"stored","id":"in-1","folder":"C:/in","names":["a.jpg"]}') }
  if ($c.do -eq 'send') { [Console]::Out.WriteLine('{"event":"send","id":"' + $c.id + '","state":"sent"}') }
  if ($c.do -eq 'quit') { exit 0 }
}"#,
        )
        .unwrap();
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script).arg(&log);
        let (tx, orders) = channel();
        let (events, mut news) = futures::channel::mpsc::unbounded();
        let worker = std::thread::spawn(move || serve(c, &orders, &events, || {}));
        let mut next = || futures::executor::block_on(futures::StreamExt::next(&mut news));
        assert_eq!(next(), Some(Event::Looking));
        assert_eq!(next(), Some(Event::Peer { id: "p1".into(), name: "iPhone".into(), model: "iPhone".into() }));
        assert!(matches!(next(), Some(Event::Asked { id, .. }) if id == "in-1"));
        tx.send(Order::Send { peer: "p1".into(), files: vec![PathBuf::from(r"C:\a b\ü.jpg")] }).unwrap();
        assert_eq!(next(), Some(Event::Sent));
        // (nothing was said about the offer until now)
        assert!(!std::fs::read_to_string(&log).unwrap().contains("answer"));
        tx.send(Order::Answer { id: "in-1".into(), accept: true }).unwrap();
        assert_eq!(next(), Some(Event::Stored { folder: "C:/in".into(), names: vec!["a.jpg".into()] }));
        drop(tx);
        worker.join().unwrap().unwrap();
        let said: Vec<Value> = std::fs::read_to_string(&log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert!(said.iter().any(|v| v["do"] == "send" && v["peer"] == "p1" && v["files"].as_array().is_some_and(|f| f.len() == 1)), "{said:?}");
        assert_eq!(said.last().unwrap()["do"], "quit");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
