//! "Send to phone" (the button at the right end of the toolbar), two ways:
//!
//! AirDrop (`crate::airdrop`): the window lists the devices around, a click sends. While it is open this PC can be sent to as well: the
//! window asks first. The radio is on as long as the window is open.
//!
//! A QR code in a small window. The phone's camera opens a page with the files (`rf_nearby::phone`), on an iPhone and on Android,
//! with nothing to install. The files are offered as long as the window is open.

use std::io::ErrorKind;
use std::path::PathBuf;

use futures::StreamExt as _;
use gpui::*;
use qrcodegen::{QrCode, QrCodeEcc};
use rf_nearby::phone::PhoneShare;
use rf_ui::look::Popup;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, tokens::icon, v_flex};

use crate::airdrop::{AirDrop, Event};
use crate::fluent_menu::{Item, MenuIcon};
use crate::t;
use crate::theme::{self, Palette};

const WINDOW_W: f32 = 340.;
const WINDOW_H: f32 = 480.;
/// The code with its white edge, which a camera needs to find it.
const CODE_W: f32 = 260.;
/// The white edge, in squares of the code (the standard asks for four).
const QUIET: i32 = 4;

/// The one window: asking again takes the place of the last.
#[derive(Default)]
struct Open(Option<WindowHandle<PhoneView>>);
impl Global for Open {}

/// The button's menu for `paths`; without any, AirDrop only receives.
pub(crate) fn menu_items(paths: Vec<PathBuf>) -> Vec<Item> {
    let for_code = paths.clone();
    let mut items = vec![Item::action("AirDrop", MenuIcon::Lucide(L::Send), move |window, cx| show(window.bounds().center(), AirDropState::new(paths.clone()), cx))];
    if !for_code.is_empty() {
        items.push(Item::action(t!("QR kodu"), MenuIcon::Lucide(L::Smartphone), move |window, cx| open(for_code.clone(), window, cx)));
    }
    items
}

/// Offers `paths` and shows the code over `window`.
fn open(paths: Vec<PathBuf>, window: &Window, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let middle = window.bounds().center();
    let ready = cx.background_executor().spawn(async move { PhoneShare::start(&paths) });
    cx.spawn(async move |cx| {
        let share = ready.await.map_err(|e| {
            log::warn!("send to phone: {e}");
            match e.kind() {
                ErrorKind::QuotaExceeded => t!("Tek seferde en çok 1000 dosya gönderilebilir.").to_string(),
                _ => format!("{} {e}", t!("Dosyalar telefona sunulamadı.")),
            }
        });
        let share = share.map(|s| {
            let code = QrCode::encode_text(&s.url, QrCodeEcc::Medium).ok();
            (s, code)
        });
        cx.update(|cx| show(middle, Content::Code(share), cx));
    })
    .detach();
}

/// The window with `content`, around `middle`, in place of the last one.
fn show(middle: Point<Pixels>, content: Content, cx: &mut App) {
    let last = cx.default_global::<Open>().0.take();
    if let Some(w) = last {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
    let size = size(px(WINDOW_W), px(WINDOW_H));
    let surface = theme::popup(cx, false, false);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered_at(middle, size))),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: surface.background(false),
        ..Default::default()
    };
    let opened = cx.open_window(opts, move |window, cx| {
        let dark = Palette::for_window(window).dark;
        theme::style_popup(window, cx, dark, false);
        cx.new(|cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let mut view = PhoneView { content, surface, focus };
            view.start(cx);
            view
        })
    });
    cx.spawn(async move |cx| match opened.await {
        Ok(w) => cx.update(|cx| cx.default_global::<Open>().0 = Some(w)),
        Err(e) => log::warn!("send to phone: window: {e:#}"),
    })
    .detach();
}

/// Dropped with the window: that ends the offer, or turns AirDrop off.
enum Content {
    Code(Result<(PhoneShare, Option<QrCode>), String>),
    AirDrop(AirDropState),
}

struct Ask {
    id: String,
    from: String,
    files: Vec<String>,
    urls: Vec<String>,
}

struct AirDropState {
    paths: Vec<PathBuf>,
    /// `None` until the window is there.
    link: Option<AirDrop>,
    /// The devices around: id, name, model.
    peers: Vec<(String, String, String)>,
    /// Who wants to send us something, the oldest first.
    asks: Vec<Ask>,
    /// Where the last files went.
    stored: Option<PathBuf>,
    status: String,
    /// Files are on their way: no second device meanwhile.
    busy: bool,
    ended: bool,
}

impl AirDropState {
    fn new(paths: Vec<PathBuf>) -> Content {
        Content::AirDrop(AirDropState { paths, link: None, peers: Vec::new(), asks: Vec::new(), stored: None, status: t!("AirDrop açılıyor…").to_string(), busy: false, ended: false })
    }

    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Asking | Event::Progress { .. } => self.busy = true,
            Event::Sent | Event::Declined | Event::Cancelled | Event::Failed(_) | Event::Off(_) => self.busy = false,
            _ => {}
        }
        let percent = |done: u64, total: u64| (done as u128 * 100 / total.max(1) as u128).min(100);
        self.status = match ev {
            Event::Looking if self.paths.is_empty() => t!("Bu bilgisayar AirDrop'ta görünüyor. Telefonda Paylaş > AirDrop'a dokunup bu bilgisayarı seçin.").to_string(),
            Event::Looking => t!("Cihaz seçin. Göndermek için iPhone'da AirDrop'u \"Herkes (10 dakika)\" yapın ve ekranı açık tutun.").to_string(),
            Event::Asked { id, from, files, urls } => return self.asks.push(Ask { id, from, files, urls }),
            Event::AskOver(id) => return self.asks.retain(|a| a.id != id),
            Event::Receiving { done, total } => format!("{} {}%", t!("Alınıyor…"), percent(done, total)),
            Event::Stored { folder, names } => {
                self.stored = Some(names.first().map_or(folder.clone(), |n| folder.join(n)));
                format!("{} {}", t!("Alındı:"), names.join(", "))
            }
            Event::Lost(why) => format!("{} ({why})", t!("Alınamadı.")),
            Event::Peer { id, name, model } => {
                self.peers.retain(|p| p.0 != id);
                self.peers.push((id, name, model));
                return;
            }
            Event::Gone(id) => return self.peers.retain(|p| p.0 != id),
            Event::Asking => t!("Telefonda kabul edilmesi bekleniyor…").to_string(),
            Event::Progress { done, total } => format!("{} {}%", t!("Gönderiliyor…"), percent(done, total)),
            Event::Sent => t!("Gönderildi.").to_string(),
            Event::Declined => t!("Karşı taraf reddetti.").to_string(),
            Event::Cancelled => t!("İptal edildi").to_string(),
            Event::Failed(why) if why == "not_a_file" => t!("AirDrop klasör gönderemez. Yalnızca dosya seçin.").to_string(),
            Event::Failed(why) => format!("{} ({why})", t!("Gönderilemedi.")),
            Event::Off(why) => {
                self.ended = true;
                self.peers.clear();
                self.asks.clear();
                format!("{} ({why})", t!("AirDrop kullanılamıyor."))
            }
        };
    }
}

struct PhoneView {
    content: Content,
    surface: Popup,
    focus: FocusHandle,
}

impl PhoneView {
    /// Turns AirDrop on, if this is its window.
    fn start(&mut self, cx: &mut Context<Self>) {
        let inbox = crate::ferry::inbox_of(cx.global::<crate::settings::Settings>());
        let Content::AirDrop(a) = &mut self.content else { return };
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        a.link = Some(AirDrop::start(inbox, tx));
        cx.spawn(async move |view, cx| {
            while let Some(ev) = rx.next().await {
                let told = view.update(cx, |v, cx| {
                    if let Content::AirDrop(a) = &mut v.content {
                        a.on_event(ev);
                        cx.notify();
                    }
                });
                if told.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn send(&mut self, peer: String, cx: &mut Context<Self>) {
        if let Content::AirDrop(a) = &mut self.content
            && let Some(link) = &a.link
            && !a.busy
        {
            link.send(peer, a.paths.clone());
            a.on_event(Event::Asking);
            cx.notify();
        }
    }

    fn answer(&mut self, accept: bool, cx: &mut Context<Self>) {
        if let Content::AirDrop(a) = &mut self.content
            && let Some(link) = &a.link
            && !a.asks.is_empty()
        {
            let ask = a.asks.remove(0);
            link.answer(ask.id, accept);
            // (the link was shown with the question; other kinds could start any program)
            if accept {
                for url in ask.urls.iter().filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
                    cx.open_url(url);
                }
            }
            cx.notify();
        }
    }

    fn question(ask: &Ask, view: &Entity<Self>, p: &Palette) -> Div {
        // (a long list would push the buttons out of the window)
        const SHOWN: usize = 5;
        let names = ask.files.iter().chain(&ask.urls);
        let more = names.clone().count().saturating_sub(SHOWN);
        let (no, yes) = (view.clone(), view.clone());
        v_flex()
            .gap_2()
            .p_3()
            .rounded(theme::RADIUS_SM)
            .border_1()
            .border_color(p.accent)
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).whitespace_normal().child(format!("{} {}", ask.from, t!("dosya göndermek istiyor"))))
            .children(names.take(SHOWN).map(|n| div().text_xs().text_color(p.text_secondary).truncate().child(n.clone())))
            .when(more > 0, |s| s.child(div().text_xs().text_color(p.text_secondary).child(format!("+{more}"))))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(crate::settings_view::button("airdrop-no", p, t!("Reddet"), move |_, cx| no.update(cx, |v, cx| v.answer(false, cx))))
                    .child(crate::settings_view::button("airdrop-yes", p, t!("Kabul et"), move |_, cx| yes.update(cx, |v, cx| v.answer(true, cx)))),
            )
    }

    fn airdrop(&self, a: &AirDropState, p: &Palette, cx: &mut Context<Self>) -> Div {
        let view = cx.entity();
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .when(!a.paths.is_empty(), |s| s.child(div().text_sm().child(crate::i18n::items(a.paths.len()))))
            .children(a.asks.first().map(|ask| Self::question(ask, &view, p)))
            .child(div().text_sm().whitespace_normal().child(a.status.clone()))
            .children(a.stored.clone().map(|path| h_flex().child(crate::settings_view::button("airdrop-show", p, t!("Klasörde göster"), move |_, cx| cx.reveal_path(&path)))))
            .child(v_flex().id("airdrop-devices").flex_1().min_h_0().gap_1().overflow_y_scroll().children(a.peers.iter().filter(|_| !a.paths.is_empty()).enumerate().map(|(i, (id, name, model))| {
                let (id, view) = (id.clone(), view.clone());
                div()
                    .id(i)
                    .role(Role::Button)
                    .aria_label(name.clone())
                    .px_3()
                    .py_2()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.hover)
                    .tab_index(0)
                    .when(a.busy, |s| s.opacity(0.5))
                    .when(!a.busy, |s| s.cursor_pointer().hover(|s| s.bg(p.pressed)))
                    .child(div().text_sm().child(name.clone()))
                    .child(div().text_xs().text_color(p.text_secondary).child(model.clone()))
                    .on_click(move |_, _, cx| view.update(cx, |v, cx| v.send(id.clone(), cx)))
            })))
            .when(a.busy, |s| {
                s.child(h_flex().justify_end().child(crate::settings_view::button("airdrop-cancel", p, t!("İptal"), move |_, cx| {
                    if let Content::AirDrop(AirDropState { link: Some(link), .. }) = &view.read(cx).content {
                        link.cancel();
                    }
                })))
            })
            .when(!a.ended, |s| s.child(div().text_xs().text_color(p.text_secondary).whitespace_normal().child(t!("Bu pencere açıkken Wi-Fi bağlantısı kesilebilir. Kapatınca geri gelir."))))
    }
}

impl Render for PhoneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let small = |text: String| div().text_xs().text_center().text_color(p.text_secondary).whitespace_normal().child(text);
        let content = match &self.content {
            Content::AirDrop(a) => self.airdrop(a, &p, cx),
            Content::Code(Ok((share, code))) => v_flex()
                .items_center()
                .gap_3()
                .children(code.as_ref().map(draw))
                .child(div().text_sm().child(crate::i18n::items(share.file_count())))
                .child(small(t!("Kodu telefonun kamerasıyla tarayın. Telefon bu bilgisayarla aynı Wi-Fi ağında olmalı. Dosyalar bu pencere açık kaldıkça indirilebilir.").to_string()))
                .child(small(share.url.clone())),
            Content::Code(Err(why)) => v_flex().child(div().text_sm().whitespace_normal().child(why.clone())),
        };
        v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .bg(p.popup_fill(self.surface, None))
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(|ev, window, _| {
                if ev.keystroke.key == "escape" {
                    window.remove_window();
                }
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(L::Smartphone).size(icon::MD).text_color(p.accent))
                    .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Telefona gönder")))
                    .child(
                        div()
                            .id("phone-close")
                            .role(Role::Button)
                            .aria_label(t!("Kapat"))
                            .size(px(24.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(theme::RADIUS_SM)
                            .cursor_pointer()
                            .hover(|s| s.bg(p.hover))
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Kapat"), cx))
                            .child(Icon::new(L::X).size(icon::SM).text_color(p.text_secondary))
                            .on_click(|_, window, _| window.remove_window()),
                    ),
            )
            .child(content)
    }
}

/// Black on white in the dark theme too: many cameras do not read it the other way round.
fn draw(code: &QrCode) -> impl IntoElement + use<> {
    let code = code.clone();
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            window.paint_quad(fill(b, white()));
            let square = b.size.width / (code.size() + 2 * QUIET) as f32;
            for y in 0..code.size() {
                for x in 0..code.size() {
                    if code.get_module(x, y) {
                        let at = point(b.origin.x + square * (x + QUIET) as f32, b.origin.y + square * (y + QUIET) as f32);
                        window.paint_quad(fill(Bounds::new(at, size(square, square)), black()));
                    }
                }
            }
        },
    )
    .size(px(CODE_W))
}
