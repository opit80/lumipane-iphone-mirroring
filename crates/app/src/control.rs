//! Local patch: a control channel, so a terminal (an agent) can drive the
//! running Lumipane with agent-device style commands:
//! `Lumipane.exe <command> [args] [--json]` (cli.rs has the list).
//!
//! The command-line copy finds the running window's single-instance mutex,
//! sends one line over a named pipe (pipe.rs), prints the one-line answer
//! and exits: 0 ok, 1 the command failed, 2 Lumipane is not running. It
//! never opens a window and never touches the log.
//!
//! The running copy answers on a thread of its own; each request goes to
//! the event loop (`UserEvent::Control`) and the answer comes back over a
//! channel. Touches go through the same HID sender as the mouse
//! (`DeviceHandle::sender`), keys through `DeviceHandle::send`; text is
//! pasted through the iPhone's clipboard (as `open` does), so the phone's
//! keyboard layout can't garble it. Positions are points (screen.rs).

mod cli;
mod pipe;
mod proto;
mod screen;
mod web;
mod webcli;

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

use device::{
    clipboard::{ClipEvent, PushContent},
    webinspector::{self as wi, WebError},
};
use input::{Button, HidEvent};
use serde_json::{Value, json};

pub use proto::Request;
pub(crate) use proto::done;
use proto::{Key, Reply};
use screen::{Point, Screen};
use web::WebAddress;

use crate::{App, UserEvent, now_us};

/// The answer to a command when nothing is connected.
pub const NO_IPHONE: &str = "no iPhone connected";
/// A scroll's swipe.
pub const SCROLL_MS: u32 = 300;

/// Where the event loop sends its answer.
pub type Answer = mpsc::Sender<Reply>;

/// How long a tap's finger stays down.
const TAP_HOLD: Duration = Duration::from_millis(80);
/// A swipe moves its finger this often.
const SWIPE_STEP: Duration = Duration::from_millis(16);
/// `fill`: after the tap, before the text (the field takes focus).
const FILL_SETTLE: Duration = Duration::from_millis(400);
/// Text waits this long for the clipboard before giving up.
const PASTE_TIME: Duration = Duration::from_secs(15);
/// Command, held for a paste.
const GUI: u16 = 0xE3;

/// What the event loop still owes terminals.
#[derive(Default)]
pub struct Waiting {
    /// `open <url>` addresses sent to the phone, oldest first: each gets
    /// one `ClipEvent::UrlOpened`, in order.
    urls: VecDeque<(String, Answer, ClipOpen)>,
    shot: Option<Shot>,
    launch: Option<(String, Answer, device::apps::Pending<()>)>,
    /// `type` or `clipboard write`: text on its way to the phone.
    paste: Option<Paste>,
    /// Safari Web Inspector commands on their way.
    web: Vec<WebJob>,
    /// The connected phone (for `devices`).
    info: Option<device::DeviceInfo>,
}

impl Waiting {
    /// Something to poll for: keep the event loop ticking.
    pub fn polling(&self) -> bool {
        self.shot.as_ref().is_some_and(|s| s.pending.is_some()) || self.launch.is_some() || !self.web.is_empty()
    }
}

struct Shot {
    path: PathBuf,
    answer: Answer,
    screen: Screen,
    pending: Option<device::apps::Pending<device::screenshot::Screenshot>>,
}

struct Paste {
    chars: usize,
    /// Pasted (type) or only put on the clipboard.
    typed: bool,
    answer: Answer,
    since: Instant,
}

/// An address on its way to Safari through the clipboard (Command-L,
/// paste, Return), and what the answer may claim afterwards.
enum ClipOpen {
    /// The Web Inspector works but found no page: check that Safari shows it.
    Confirm,
    /// No Web Inspector: it can only be said to be sent (iOS may be asking
    /// whether Safari may paste).
    Unconfirmed(String),
}

/// A Safari Web Inspector command and what to do with its outcome.
struct WebJob {
    pending: device::apps::Pending<wi::Outcome>,
    answer: Answer,
    then: Then,
}

enum Then {
    Reply,
    /// `screenshot --page`: write the PNG here.
    Save(PathBuf),
    /// `click --real`: tap where the element is.
    Tap,
    /// `open`: no page means the clipboard route.
    Open(String),
}

/// The command line asks for a control command: run it; the exit code.
/// None: start the window as usual.
pub fn command_line() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    cli::parse(&args, default_screenshot).map(run)
}

/// The hidden `--open-url` / `--screenshot` options, same as `open` and
/// `screenshot`.
pub fn alias(open_url: Option<String>, screenshot: Option<PathBuf>, json: bool) -> Option<i32> {
    let request = match (open_url, screenshot) {
        (Some(url), _) => Request::OpenUrl(url),
        (None, Some(path)) => Request::Screenshot(path),
        (None, None) => return None,
    };
    Some(run(cli::Invocation { json, action: Ok(cli::Action::Send(request)) }))
}

fn default_screenshot() -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    std::env::temp_dir().join(format!("lumipane-screenshot-{stamp}.png"))
}

fn run(invocation: cli::Invocation) -> i32 {
    use cli::Action;
    pipe::attach_console();
    let result = match invocation.action {
        Err(f) => Err(f),
        Ok(Action::Wait(ms)) => {
            std::thread::sleep(Duration::from_millis(ms));
            Ok(done(format!("waited {ms} ms"), json!({ "ms": ms })))
        }
        Ok(Action::Help) => Ok(done(cli::HELP, json!({}))),
        Ok(Action::Send(request)) => send(request),
    };
    let line = cli::render(invocation.json, &result);
    // JSON always on stdout (agents parse it); plain errors on stderr.
    if invocation.json || result.is_ok() {
        println!("{line}");
    } else {
        eprintln!("{line}");
    }
    result.map_or_else(|f| f.exit, |_| 0)
}

fn send(mut request: Request) -> Result<Value, cli::Failure> {
    use cli::Failure;
    // The running copy has its own working folder.
    if let Request::Screenshot(path) = &request {
        let absolute = std::path::absolute(path).map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
        request = Request::Screenshot(absolute);
    }
    request.encode().map_err(Failure::invalid)?;
    match pipe::call(&request) {
        Ok(Ok(data)) => Ok(data),
        Ok(Err(e)) => Err(Failure::from_lumipane(e)),
        Err(pipe::Failure::NotRunning) => Err(Failure::not_running()),
        Err(pipe::Failure::NoPipe) => Err(Failure::new("COMMAND_FAILED", "the running Lumipane does not take commands")),
        Err(pipe::Failure::Channel(e)) => Err(Failure::new("COMMAND_FAILED", e)),
    }
}

/// The running Lumipane: answer terminals.
pub fn serve(proxy: winit::event_loop::EventLoopProxy<UserEvent>) {
    let started = pipe::serve(move |request: Request| {
        let limit = request.timeout() + Duration::from_secs(5);
        let (tx, rx) = mpsc::channel();
        if proxy.send_event(UserEvent::Control(request, tx)).is_err() {
            return Err("Lumipane is closing".into());
        }
        rx.recv_timeout(limit).unwrap_or_else(|_| Err("Lumipane did not answer in time".into()))
    });
    match started {
        Ok(()) => tracing::info!("control channel ready"),
        Err(e) => tracing::warn!("control channel: {e}"),
    }
}

impl App {
    /// A terminal's request, on the event loop.
    pub(crate) fn control_request(&mut self, request: Request, answer: Answer) {
        tracing::info!("control: {}", describe(&request));
        match request {
            Request::OpenUrl(url) => self.control_open_url(&url, false, answer),
            Request::OpenTab(url) => self.control_open_url(&url, true, answer),
            Request::Web(words) => self.control_web(words, answer),
            Request::Launch(id) => self.control_launch(id, answer),
            Request::Screenshot(path) => self.control_screenshot(path, answer),
            Request::Status => {
                let _ = answer.send(self.control_status());
            }
            Request::Setup => self.guide_setup(answer),
            Request::Type(text) => self.control_paste(text, true, answer),
            Request::ClipboardWrite(text) => self.control_paste(text, false, answer),
            Request::Key(key) => {
                let _ = answer.send(self.control_key(key));
            }
            gesture => self.control_gesture(gesture, answer),
        }
    }

    /// The connected phone's device handle, or why there is none.
    fn control_device(&self) -> Result<&device::DeviceHandle, String> {
        self.device.as_ref().filter(|d| self.link.is_some() && d.wants_connection()).ok_or_else(|| NO_IPHONE.to_string())
    }

    /// The screen as shown, in pixels and points.
    fn control_screen(&self) -> Screen {
        let v = self.shared.view.lock().unwrap();
        Screen::new(v.screen, v.rotation, crate::models::device(v.screen).map(|d| d.spec.scale))
    }

    /// The phone connected: remember it for `devices`.
    pub(crate) fn control_connected(&mut self, info: &device::DeviceInfo) {
        self.control.info = Some(info.clone());
    }

    /// The phone went away: nothing it owed will come.
    pub(crate) fn control_disconnected(&mut self) {
        self.control.info = None;
        for (_, answer, _) in self.control.urls.drain(..) {
            let _ = answer.send(Err("the iPhone disconnected".into()));
        }
        if let Some(p) = self.control.paste.take() {
            let _ = p.answer.send(Err("the iPhone disconnected".into()));
        }
    }

    fn control_status(&self) -> Reply {
        self.control_device()?;
        let screen = self.control_screen();
        let transport = if self.link == Some("Wi-Fi") { "wifi" } else { "usb" };
        let (name, udid, model, ios) = match &self.control.info {
            Some(i) => (i.name.as_str(), i.udid.as_str(), i.product_type.as_str(), i.ios_version.as_str()),
            None => (self.phone.as_deref().unwrap_or("iPhone"), "", "", ""),
        };
        let ((pw, ph), (w, h)) = (screen.points(), screen.pixels);
        Ok(done(
            format!("{name} ({udid}), {transport}, {pw}x{ph} pt, {w}x{h} px, scale {}, {}", screen.scale, screen.orientation()),
            json!({
                "name": name, "udid": udid, "model": model, "osVersion": ios, "platform": "ios", "transport": transport,
                "points": { "width": pw, "height": ph }, "pixels": { "width": w, "height": h },
                "scale": screen.scale, "orientation": screen.orientation(),
            }),
        ))
    }

    /// `open <url>`: through the Web Inspector (Safari to the front, the
    /// tab in front navigated, answered once the new page is there); with no
    /// inspectable page, through the clipboard and the address bar.
    fn control_open_url(&mut self, raw: &str, new_tab: bool, answer: Answer) {
        let url = match self.control_url(raw) {
            Ok(url) => url,
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        // The iPad display's own Safari trip owns the answers meanwhile.
        if self.opening.is_some() {
            let _ = answer.send(Err("Lumipane is opening the iPad display. Try again in a moment".into()));
            return;
        }
        let request = wi::Request { op: wi::Op::Open { url: url.clone(), new_tab }, tab: None };
        match self.control_device().map(|d| d.web(request)) {
            Ok(Ok(pending)) => {
                self.control.web.push(WebJob { pending, answer, then: Then::Open(url) });
                self.toast("Opening it in Safari…", 3.0);
            }
            Ok(Err(e)) => self.control_open_by_clipboard(url, answer, ClipOpen::Unconfirmed(format!("{e:#}"))),
            Err(e) => {
                let _ = answer.send(Err(e));
            }
        }
    }

    /// The address goes to Safari's address bar through the clipboard.
    fn control_open_by_clipboard(&mut self, url: String, answer: Answer, mode: ClipOpen) {
        match self.control_device() {
            Ok(d) => d.open_url(url.clone()),
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        }
        self.control.urls.push_back((url, answer, mode));
        self.toast("Opening it in Safari…", 3.0);
    }

    /// The address to open: a local one becomes this PC's network address,
    /// if a server can be reached there.
    fn control_url(&self, raw: &str) -> Result<String, String> {
        let address = WebAddress::parse(raw)?;
        if !address.is_local() {
            return Ok(raw.to_string());
        }
        let port = address.port();
        match device::amds::tcp_listen_addrs(port) {
            Ok(addrs) => {
                if let Some(problem) = web::listening_problem(web::classify(&addrs), port) {
                    return Err(problem);
                }
            }
            // Not knowing is no reason to refuse.
            Err(e) => tracing::warn!("control: listeners on port {port}: {e}"),
        }
        let phone = if self.link == Some("Wi-Fi") { device::session::wifi_peer() } else { None };
        let ip = web::lan_ipv4(phone).ok_or("this PC has no network address the iPhone could reach")?;
        Ok(address.with_host(ip))
    }

    /// Safari's answer for an address: a terminal's, if one is waiting
    /// (they are answered in order); otherwise it's the iPad display's.
    pub(crate) fn control_url_opened(&mut self, result: &Result<(), String>) -> bool {
        let Some((url, answer, mode)) = self.control.urls.pop_front() else { return false };
        let sent = |why: &str| {
            Ok(done(
                format!(
                    "sent {url} to Safari through the clipboard (not confirmed: {why}); if the iPhone asks whether \
                     Safari may paste, tap Allow Paste"
                ),
                json!({ "url": url, "via": "clipboard", "confirmed": false }),
            ))
        };
        match (result, mode) {
            (Err(e), _) => {
                let _ = answer.send(Err(format!("couldn't open it in Safari: {e}")));
            }
            // Pasted: now see that Safari shows it.
            (Ok(()), ClipOpen::Confirm) => {
                let request = wi::Request { op: wi::Op::Confirm { url: url.clone() }, tab: None };
                match self.control_device().and_then(|d| d.web(request).map_err(|e| format!("{e:#}"))) {
                    Ok(pending) => self.control.web.push(WebJob { pending, answer, then: Then::Reply }),
                    Err(why) => {
                        let _ = answer.send(sent(&why));
                    }
                }
            }
            (Ok(()), ClipOpen::Unconfirmed(why)) => {
                let _ = answer.send(sent(&why));
            }
        }
        true
    }

    /// A web command (webcli.rs) for the Web Inspector.
    fn control_web(&mut self, words: Vec<String>, answer: Answer) {
        let command = match webcli::parse(&words) {
            Ok(c) => c,
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        let then = if command.real {
            if self.control_screen().rotation != input::geom::Rotation::R0 {
                let _ = answer.send(Err("--real taps need the iPhone upright (portrait). Leave out --real".into()));
                return;
            }
            Then::Tap
        } else if let Some(path) = command.path {
            if let Err(e) = screen::check_png_path(&path) {
                let _ = answer.send(Err(e));
                return;
            }
            Then::Save(path)
        } else {
            Then::Reply
        };
        match self.control_device().and_then(|d| d.web(command.request).map_err(|e| format!("{e:#}"))) {
            Ok(pending) => self.control.web.push(WebJob { pending, answer, then }),
            Err(e) => {
                let _ = answer.send(Err(e));
            }
        }
    }

    /// A Web Inspector answer came: answer it, and tell the setup guide
    /// what it says about the iPhone (after: the guide's toast wins).
    fn control_web_done(&mut self, job: WebJob, result: anyhow::Result<wi::Outcome>) {
        let news = crate::guide::Web::from_result(&result);
        self.control_web_answer(job, result);
        if let Some(web) = news {
            self.guide_web_result(web);
        }
    }

    fn control_web_answer(&mut self, job: WebJob, result: anyhow::Result<wi::Outcome>) {
        let answer = job.answer;
        let (o, then) = match (result, job.then) {
            (Ok(o), then) => (o, then),
            (Err(e), Then::Open(url)) => {
                match e.downcast_ref::<WebError>() {
                    Some(WebError::NoPage(_)) => self.control_open_by_clipboard(url, answer, ClipOpen::Confirm),
                    Some(WebError::Unavailable(why)) => {
                        tracing::info!("control: no Web Inspector; opening through the clipboard");
                        let why = format!("Web Inspector unavailable: {why}");
                        self.control_open_by_clipboard(url, answer, ClipOpen::Unconfirmed(why));
                    }
                    None => {
                        let _ = answer.send(Err(format!("{e:#}")));
                    }
                }
                return;
            }
            (Err(e), _) => {
                let _ = answer.send(Err(format!("{e:#}")));
                return;
            }
        };
        match then {
            Then::Reply | Then::Open(_) => {
                let _ = answer.send(if o.pass { Ok(done(o.message, o.data)) } else { Err(o.message) });
            }
            Then::Save(path) => {
                let Some(png) = o.png else {
                    let _ = answer.send(Err("Safari sent no picture".into()));
                    return;
                };
                let _ = answer.send(write_file(&path, &png).map(|()| {
                    let shown = path.display().to_string();
                    let mut data = o.data;
                    data["path"] = json!(shown);
                    done(format!("saved {shown}: {}", o.message), data)
                }));
            }
            Then::Tap => {
                let Some((x, y)) = o.tap else {
                    let _ = answer.send(Err("the element's place on the screen is not known".into()));
                    return;
                };
                let scale = self.control_screen().scale;
                let p = Point { x: (x / scale * 10.0).round() / 10.0, y: (y / scale * 10.0).round() / 10.0 };
                let mut data = o.data;
                data["x"] = json!(p.x);
                data["y"] = json!(p.y);
                self.control_tap(p, done(format!("{} at {},{}", o.message, p.x, p.y), data), answer);
            }
        }
    }

    /// A real tap at `p` (points), answered with `reply` once it lifts.
    fn control_tap(&mut self, p: Point, reply: Value, answer: Answer) {
        let sender = match self.control_device() {
            Ok(d) => d.sender(),
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        let at = match self.control_screen().panel_at(p) {
            Ok(at) => at,
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        let _ = std::thread::Builder::new().name("control-gesture".into()).spawn(move || {
            run_gesture(&sender, at, at, TAP_HOLD);
            let _ = answer.send(Ok(reply));
        });
    }

    fn control_launch(&mut self, id: String, answer: Answer) {
        if self.control.launch.is_some() {
            let _ = answer.send(Err("still opening the previous app".into()));
            return;
        }
        match self.control_device().and_then(|d| d.launch_app(id.clone()).map_err(|e| format!("{e:#}"))) {
            Ok(pending) => self.control.launch = Some((id, answer, pending)),
            Err(e) => {
                let _ = answer.send(Err(e));
            }
        }
    }

    fn control_paste(&mut self, text: String, typed: bool, answer: Answer) {
        if self.control.paste.is_some() {
            let _ = answer.send(Err("still busy with the previous text".into()));
            return;
        }
        match self.control_device() {
            Ok(d) => {
                // Command goes down here; the paste adds V, and the Pushed
                // handler lets Command go (as for the user's Ctrl+V).
                if typed {
                    d.send(now_us(), HidEvent::Key { usage: GUI, down: true });
                }
                d.push_clipboard(PushContent::Text(text.clone()), typed);
            }
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        }
        let chars = text.chars().count();
        self.control.paste = Some(Paste { chars, typed, answer, since: Instant::now() });
    }

    /// Clipboard news for text waiting on the phone's clipboard.
    pub(crate) fn control_clipboard(&mut self, ev: &ClipEvent) {
        let Some(paste) = &self.control.paste else { return };
        let result = match ev {
            ClipEvent::Pushed { pasted } if *pasted == paste.typed => Ok(()),
            ClipEvent::Failed(why) => Err(why.clone()),
            _ => return,
        };
        let paste = self.control.paste.take().unwrap();
        if paste.typed && result.is_err() && !self.keys_down.contains(&GUI) {
            self.send(HidEvent::Key { usage: GUI, down: false });
        }
        let n = paste.chars;
        let _ = paste.answer.send(match (result, paste.typed) {
            (Ok(()), true) => Ok(done(format!("typed {n} characters (pasted through the iPhone's clipboard)"), json!({ "characters": n }))),
            (Ok(()), false) => Ok(done(format!("put {n} characters on the iPhone's clipboard"), json!({ "characters": n }))),
            (Err(e), _) => Err(format!("couldn't reach the iPhone's clipboard: {e}")),
        });
    }

    fn control_key(&mut self, key: Key) -> Reply {
        let d = self.control_device()?;
        let t = now_us();
        match key {
            Key::Home => d.send(t, HidEvent::Button { button: Button::Home }),
            Key::AppSwitcher => d.send(t, self.app_switcher()),
            Key::Press(_, usage) => {
                for down in [true, false] {
                    d.send(t, HidEvent::Key { usage, down });
                }
            }
            Key::Cmd(_, usage) => {
                for (usage, down) in [(GUI, true), (usage, true), (usage, false), (GUI, false)] {
                    d.send(t, HidEvent::Key { usage, down });
                }
            }
        }
        Ok(done(format!("pressed {}", key.name()), json!({ "key": key.name() })))
    }

    /// Taps, presses, swipes and scrolls: timed on a thread of their own,
    /// through the same HID sender the mouse uses; answered once the finger
    /// lifts (`fill` then types).
    fn control_gesture(&mut self, gesture: Request, answer: Answer) {
        let sender = match self.control_device() {
            Ok(d) => d.sender(),
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        let screen = self.control_screen();
        let ms = |ms: u32| Duration::from_millis(ms as u64);
        let (plan, then) = match gesture {
            Request::Tap(p) => (tap(&screen, p).map(|(a, t, d)| (a, a, t, d)), None),
            Request::Fill(p, text) => (tap(&screen, p).map(|(a, t, d)| (a, a, t, d)), Some(text)),
            Request::LongPress(p, t) => {
                let message = format!("long-pressed {},{} for {t} ms", p.x, p.y);
                (screen.panel_at(p).map(|a| (a, a, ms(t), done(message, json!({ "x": p.x, "y": p.y, "durationMs": t })))), None)
            }
            Request::Swipe(a, b, t) => {
                let message = format!("swiped {},{} to {},{} in {t} ms", a.x, a.y, b.x, b.y);
                let data = json!({ "x1": a.x, "y1": a.y, "x2": b.x, "y2": b.y, "durationMs": t });
                (screen.panel_at(a).and_then(|pa| Ok((pa, screen.panel_at(b)?, ms(t), done(message, data)))), None)
            }
            Request::Scroll(direction, amount) => {
                let (from, to) = screen.scroll(direction, amount);
                let message = format!("scrolled {} {amount}", direction.name());
                (Ok((from, to, ms(SCROLL_MS), done(message, json!({ "direction": direction.name(), "amount": amount })))), None)
            }
            _ => unreachable!("not a gesture"),
        };
        let (from, to, time, reply) = match plan {
            Ok(plan) => plan,
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("control-gesture".into()).spawn(move || {
            run_gesture(&sender, from, to, time);
            match then {
                // The field takes focus, then the text goes in as `type`.
                Some(text) => {
                    std::thread::sleep(FILL_SETTLE);
                    if proxy.send_event(UserEvent::Control(Request::Type(text), answer.clone())).is_err() {
                        let _ = answer.send(Err("Lumipane is closing".into()));
                    }
                }
                None => {
                    let _ = answer.send(Ok(reply));
                }
            }
        });
    }

    fn control_screenshot(&mut self, path: PathBuf, answer: Answer) {
        if let Err(e) = screen::check_png_path(&path) {
            let _ = answer.send(Err(e));
            return;
        }
        if self.control.shot.is_some() {
            let _ = answer.send(Err("a screenshot is already being taken".into()));
            return;
        }
        let request = match self.control_device() {
            Ok(d) => d.request_screenshot().map_err(|e| format!("{e:#}")),
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        let mut shot = Shot { path, answer, screen: self.control_screen(), pending: None };
        match request {
            Ok(pending) => {
                shot.pending = Some(pending);
                self.control.shot = Some(shot);
            }
            Err(e) => {
                tracing::info!("control: phone screenshot unavailable; using the video: {e}");
                self.control_shot_from_video(shot);
            }
        }
    }

    /// From `about_to_wait`: the phone's picture or app launch, when it
    /// comes; text that never reached the clipboard is given up.
    pub(crate) fn control_poll(&mut self) {
        if let Some(p) = self.control.paste.take_if(|p| p.since.elapsed() > PASTE_TIME) {
            tracing::warn!("control: the text never reached the iPhone's clipboard");
            if p.typed && !self.keys_down.contains(&GUI) {
                self.send(HidEvent::Key { usage: GUI, down: false });
            }
            let _ = p.answer.send(Err("the text did not reach the iPhone's clipboard".into()));
        }
        let mut i = 0;
        while i < self.control.web.len() {
            match self.control.web[i].pending.try_recv() {
                Ok(None) => i += 1,
                result => {
                    let job = self.control.web.swap_remove(i);
                    self.control_web_done(job, result.map(|o| o.expect("not pending")));
                }
            }
        }
        if let Some((_, _, pending)) = self.control.launch.as_mut() {
            let result = pending.try_recv();
            if !matches!(result, Ok(None)) {
                let (id, answer, _) = self.control.launch.take().unwrap();
                let _ = answer.send(match result {
                    Ok(_) => Ok(done(format!("launched {id}"), json!({ "app": id }))),
                    Err(e) => Err(format!("couldn't open {id}: {e:#}")),
                });
            }
        }
        let Some(pending) = self.control.shot.as_mut().and_then(|s| s.pending.as_mut()) else { return };
        let result = pending.try_recv();
        if matches!(result, Ok(None)) {
            return;
        }
        let shot = self.control.shot.take().unwrap();
        match result {
            Ok(Some(picture)) => save_phone_png(shot, picture),
            Ok(None) => unreachable!(),
            Err(e) => {
                tracing::info!("control: phone screenshot failed; using the video: {e:#}");
                self.control_shot_from_video(shot);
            }
        }
    }

    /// The latest video frame, turned as shown, as a PNG (like the UI's
    /// fallback, without its editor).
    fn control_shot_from_video(&mut self, shot: Shot) {
        let Some(frame) = self.slot.latest().filter(|_| self.link.is_some()) else {
            let _ = shot.answer.send(Err("nothing to capture yet".into()));
            return;
        };
        let panel = self.shared.view.lock().unwrap().screen;
        let (w, h) = (panel.0.min(frame.picture.width) & !1, panel.1.min(frame.picture.height) & !1);
        let picture = match self.read_back(&frame.picture, w, h) {
            Ok(p) => p,
            Err(e) => {
                let _ = shot.answer.send(Err(format!("couldn't capture the screen: {e:#}")));
                return;
            }
        };
        let rotation = shot.screen.rotation;
        spawn_save(shot, move || {
            let (rgb, w, h) = crate::record::to_rgb(&picture, rotation);
            Ok((encode_png(&rgb, w, h, png::ColorType::Rgb)?, w, h))
        });
    }
}

/// A tap at `p`: panel position, hold, answer.
fn tap(screen: &Screen, p: Point) -> Result<((u16, u16), Duration, Value), String> {
    let at = screen.panel_at(p)?;
    Ok((at, TAP_HOLD, done(format!("pressed {},{}", p.x, p.y), json!({ "x": p.x, "y": p.y }))))
}

/// Finger down at `from`, moved to `to` over `time` (or held there), up.
fn run_gesture(sender: &device::InputSender, from: (u16, u16), to: (u16, u16), time: Duration) {
    sender.send(now_us(), HidEvent::Touch { x: from.0, y: from.1 });
    let start = Instant::now();
    if from == to {
        std::thread::sleep(time);
    } else {
        let lerp = |a: u16, b: u16, f: f64| (a as f64 + (b as f64 - a as f64) * f).round() as u16;
        loop {
            std::thread::sleep(SWIPE_STEP);
            let f = (start.elapsed().as_secs_f64() / time.as_secs_f64()).min(1.0);
            sender.send(now_us(), HidEvent::Touch { x: lerp(from.0, to.0, f), y: lerp(from.1, to.1, f) });
            if f >= 1.0 {
                break;
            }
        }
    }
    sender.send(now_us(), HidEvent::Release { x: to.0, y: to.1 });
}

/// What a request was, for the log (no addresses or text: they can be
/// private).
fn describe(request: &Request) -> &'static str {
    match request {
        Request::OpenUrl(_) | Request::OpenTab(_) => "open url",
        // Only the kind: no selectors, text or scripts.
        Request::Web(words) => webcli::parse(words).map_or("web", |c| c.request.op.name()),
        Request::Launch(_) => "open app",
        Request::Screenshot(_) => "screenshot",
        Request::Status => "devices",
        Request::Setup => "setup",
        Request::Tap(_) => "press",
        Request::LongPress(..) => "longpress",
        Request::Swipe(..) => "swipe",
        Request::Scroll(..) => "scroll",
        Request::Type(_) => "type",
        Request::Fill(..) => "fill",
        Request::Key(_) => "key",
        Request::ClipboardWrite(_) => "clipboard write",
    }
}

/// The phone's own PNG, as is; turned first if it is portrait while the
/// screen shows turned (so points read off it land right).
fn save_phone_png(shot: Shot, picture: device::screenshot::Screenshot) {
    let screen = shot.screen;
    spawn_save(shot, move || {
        let sideways = matches!(screen.rotation, input::geom::Rotation::R90 | input::geom::Rotation::R270);
        if !sideways || (picture.width, picture.height) == screen.pixels {
            return Ok((picture.png, picture.width, picture.height));
        }
        turn_png(&picture.png, screen.rotation)
    });
}

/// Encode (off the event loop), write, answer.
fn spawn_save(shot: Shot, make: impl FnOnce() -> anyhow::Result<(Vec<u8>, u32, u32)> + Send + 'static) {
    let _ = std::thread::Builder::new().name("control-shot".into()).spawn(move || {
        let scale = shot.screen.scale;
        let result = make().map_err(|e| format!("couldn't make the PNG: {e:#}")).and_then(|(png, w, h)| {
            write_file(&shot.path, &png)?;
            let (pw, ph) = Screen { pixels: (w, h), ..shot.screen }.points();
            let path = shot.path.display().to_string();
            Ok(done(
                format!("saved {path} {w}x{h} px, scale {scale} ({pw}x{ph} pt)"),
                json!({ "path": path, "width": w, "height": h, "scale": scale, "points": { "width": pw, "height": ph } }),
            ))
        });
        let _ = shot.answer.send(result);
    });
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

fn encode_png(data: &[u8], w: u32, h: u32, color: png::ColorType) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header()?.write_image_data(data)?;
    Ok(out)
}

/// Decode a PNG, turn it as the screen shows, encode it again.
fn turn_png(png_bytes: &[u8], rotation: input::geom::Rotation) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let bpp = info.color_type.samples();
    let (pixels, w, h) = screen::rotate_pixels(&buf[..info.buffer_size()], info.width, info.height, bpp, rotation);
    Ok((encode_png(&pixels, w, h, info.color_type)?, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_portrait_png_is_turned_for_a_landscape_screen() {
        // 1x2 RGB: red over blue; turned clockwise it is blue, red.
        let png = encode_png(&[255, 0, 0, 0, 0, 255], 1, 2, png::ColorType::Rgb).unwrap();
        let (out, w, h) = turn_png(&png, input::geom::Rotation::R90).unwrap();
        assert_eq!((w, h), (2, 1));
        let mut reader = png::Decoder::new(std::io::Cursor::new(out)).read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..info.buffer_size()], &[0, 0, 255, 255, 0, 0]);
    }

    #[test]
    fn hidden_aliases_are_not_taken_for_window_starts() {
        use clap::Parser;
        let parse = |args: &[&str]| crate::Args::try_parse_from(std::iter::once("Lumipane").chain(args.iter().copied()));
        assert_eq!(alias(None, None, false), None);
        let a = parse(&["--open-url", "http://localhost:3000/", "--json"]).unwrap();
        assert_eq!((a.open_url.as_deref(), a.json), (Some("http://localhost:3000/"), true));
        assert_eq!(parse(&["--screenshot", "x.png"]).unwrap().screenshot, Some(PathBuf::from("x.png")));
        assert!(parse(&["--open-url", "http://x/", "--screenshot", "x.png"]).is_err());
        let plain = parse(&["--overlay"]).unwrap();
        assert!(plain.open_url.is_none() && plain.screenshot.is_none() && !plain.json);
    }
}
