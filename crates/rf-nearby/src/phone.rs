//! Files for a phone in the same Wi-Fi, without an app on it: a small web page that lists them, opened from a QR code. It works on an
//! iPhone and on Android alike.
//!
//! Only the chosen files are served, by number, never by path; the address holds a random key, and everything else gets a 404. The
//! page is plain HTTP: a phone would warn about a certificate no authority signed. So it is for a network the user trusts.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};

/// shortcut: a selection with more files than this is refused, zip it into one download when people send whole trees.
const MAX_FILES: usize = 1000;
/// A request's head longer than this is refused.
const MAX_HEAD: u64 = 16 * 1024;
/// Connections answered at once.
const MAX_CONNECTIONS: usize = 16;

struct Shared {
    /// What the page calls it ("Holiday/beach.jpg"), and where it is.
    files: Vec<(String, PathBuf)>,
    key: String,
    stopped: AtomicBool,
    connections: AtomicUsize,
}

/// The files are offered while this lives; a download that is running when it is dropped still ends.
pub struct PhoneShare {
    pub url: String,
    addr: SocketAddr,
    shared: Arc<Shared>,
}

impl PhoneShare {
    /// Offers `paths` (a folder: every file in it). Reads the disk: not for the interface thread.
    pub fn start(paths: &[PathBuf]) -> io::Result<PhoneShare> {
        Self::start_on(lan_ip()?, paths)
    }

    fn start_on(ip: IpAddr, paths: &[PathBuf]) -> io::Result<PhoneShare> {
        let mut files = Vec::new();
        for p in paths {
            collect(p, "", &mut files)?;
        }
        if files.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no files to send"));
        }
        let mut raw = [0u8; 16];
        SystemRandom::new().fill(&mut raw).map_err(|_| io::Error::other("no random numbers"))?;
        let key: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let listener = TcpListener::bind((ip, 0))?;
        let addr = listener.local_addr()?;
        let url = format!("http://{addr}/{key}/");
        let shared = Arc::new(Shared { files, key, stopped: AtomicBool::new(false), connections: AtomicUsize::new(0) });
        let s = shared.clone();
        std::thread::Builder::new().name("phone-share".into()).spawn(move || accept(listener, s))?;
        Ok(PhoneShare { url, addr, shared })
    }

    pub fn file_count(&self) -> usize {
        self.shared.files.len()
    }
}

impl Drop for PhoneShare {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        // (wakes the accept; dropped on the interface thread, so the connect is not waited for there)
        let addr = self.addr;
        std::thread::spawn(move || TcpStream::connect_timeout(&addr, Duration::from_secs(1)));
    }
}

/// This PC's address towards the network's gateway. Nothing is sent: connecting a UDP socket only picks the route.
/// shortcut: a VPN that takes all traffic gives its own address, let the user pick the network when that comes up.
fn lan_ip() -> io::Result<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0")?;
    s.connect("192.0.2.1:9")?;
    Ok(s.local_addr()?.ip())
}

/// Links are not followed: a folder could lead out of itself, or around in a circle.
fn collect(path: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
    let name = format!("{prefix}{}", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy());
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        let mut inside = std::fs::read_dir(path)?.map(|e| e.map(|e| e.path())).collect::<io::Result<Vec<_>>>()?;
        inside.sort();
        for p in inside {
            collect(&p, &format!("{name}/"), out)?;
        }
    } else if meta.is_file() {
        if out.len() == MAX_FILES {
            return Err(io::Error::new(io::ErrorKind::QuotaExceeded, "too many files"));
        }
        out.push((name, path.to_path_buf()));
    }
    Ok(())
}

fn accept(listener: TcpListener, shared: Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stopped.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = stream else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        if shared.connections.load(Ordering::Acquire) >= MAX_CONNECTIONS {
            continue;
        }
        shared.connections.fetch_add(1, Ordering::AcqRel);
        let s = shared.clone();
        std::thread::spawn(move || {
            if let Err(e) = answer(stream, &s) {
                log::info!("phone share: {e}");
            }
            s.connections.fetch_sub(1, Ordering::AcqRel);
        });
    }
}

fn answer(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut head = BufReader::new(stream.try_clone()?.take(MAX_HEAD));
    let mut request = String::new();
    head.read_line(&mut request)?;
    let mut line = String::new();
    // (the rest of the head is read: closing with unread bytes makes Windows reset the connection under the answer)
    while head.read_line(&mut line)? > 2 {
        line.clear();
    }
    let mut words = request.split(' ');
    let (method, target) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    let with_body = method == "GET";
    let rest = target.strip_prefix('/').and_then(|t| t.strip_prefix(shared.key.as_str())).and_then(|t| t.strip_prefix('/'));
    let (Some(rest), true) = (rest, with_body || method == "HEAD") else { return not_found(&mut stream) };
    if rest.is_empty() {
        let page = page(&shared.files);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
            page.len()
        )?;
        return if with_body { stream.write_all(page.as_bytes()) } else { Ok(()) };
    }
    let Some((_, path)) = rest.parse::<usize>().ok().and_then(|i| shared.files.get(i)) else { return not_found(&mut stream) };
    let Ok(file) = File::open(path) else { return not_found(&mut stream) };
    let len = file.metadata()?.len();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {len}\r\nContent-Disposition: attachment; filename*=UTF-8''{}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        picture_type(path).unwrap_or("application/octet-stream"),
        percent(&name)
    )?;
    if with_body {
        // (a file that grows meanwhile is sent as long as it was announced)
        io::copy(&mut file.take(len), &mut stream)?;
    }
    Ok(())
}

fn not_found(stream: &mut TcpStream) -> io::Result<()> {
    stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

/// The pictures a phone's browser shows: on the page itself they can be held and saved to Photos.
fn picture_type(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        _ => return None,
    })
}

fn percent(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// No words on it but the files' names: it needs no language.
fn page(files: &[(String, PathBuf)]) -> String {
    let mut s = String::from(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>rustyfiles</title>\
         <style>:root{color-scheme:light dark}body{font:17px system-ui;max-width:40em;margin:auto;padding:16px}\
         a{display:block;padding:14px;margin:10px 0;border:1px solid #8886;border-radius:12px;text-decoration:none;color:inherit;overflow-wrap:anywhere}\
         img{display:block;max-width:100%;border-radius:12px}</style><h1>rustyfiles</h1>",
    );
    for (i, (name, path)) in files.iter().enumerate() {
        let name = html(name);
        if picture_type(path).is_some() {
            s += &format!("<img src=\"{i}\" alt=\"\" loading=lazy>");
        }
        s += &format!("<a href=\"{i}\" download>⬇ {name}</a>");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(addr: SocketAddr, request: &str) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{request} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let at = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        (String::from_utf8(all[..at].to_vec()).unwrap(), all[at..].to_vec())
    }

    #[test]
    fn a_phone_gets_the_chosen_files_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Trip");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a & b.txt"), b"inside").unwrap();
        let single = dir.path().join("Grüße.bin");
        let big: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        std::fs::write(&single, &big).unwrap();
        std::fs::write(dir.path().join("secret.txt"), b"secret").unwrap();

        let share = PhoneShare::start_on([127, 0, 0, 1].into(), &[folder, single]).unwrap();
        assert_eq!(share.file_count(), 2);
        let base = format!("/{}/", share.shared.key);
        let (head, body) = ask(share.addr, &format!("GET {base}"));
        assert!(head.starts_with("HTTP/1.1 200"));
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("Trip/a &amp; b.txt") && body.contains("Grüße.bin") && !body.contains("secret"));

        assert_eq!(ask(share.addr, &format!("GET {base}0")).1, b"inside");
        let (head, body) = ask(share.addr, &format!("GET {base}1"));
        assert!(head.contains("filename*=UTF-8''Gr%C3%BC%C3%9Fe.bin"));
        assert_eq!(body, big);
        let (head, body) = ask(share.addr, &format!("HEAD {base}1"));
        assert!(head.contains("Content-Length: 300000") && body.is_empty());

        for bad in ["GET /".to_string(), "GET /0".into(), format!("GET {base}2"), format!("GET {base}../secret.txt"), format!("POST {base}0")] {
            assert!(ask(share.addr, &bad).0.starts_with("HTTP/1.1 404"), "{bad}");
        }
    }

    #[test]
    fn it_stops_when_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, b"a").unwrap();
        let share = PhoneShare::start_on([127, 0, 0, 1].into(), &[f]).unwrap();
        let addr = share.addr;
        drop(share);
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err()
        });
        assert!(gone);
        assert!(PhoneShare::start_on([127, 0, 0, 1].into(), &[]).is_err());
    }
}
