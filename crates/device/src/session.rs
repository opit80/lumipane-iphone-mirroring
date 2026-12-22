//! Connection lifecycle: a dedicated network thread that connects over USB,
//! streams, executes input, and reconnects when anything drops, unless the
//! user disconnected (then it waits until asked to connect again).

#[cfg(target_os = "linux")]
#[path = "linux/session.rs"]
mod linux;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
#[cfg(not(target_os = "linux"))]
use idevice::{
    IdeviceService, RsdService,
    core_device::{RtpPacket, is_rtcp},
    lockdown::LockdownClient,
    provider::IdeviceProvider,
    tcp::handle::UdpSocketHandle,
};
#[cfg(target_os = "linux")]
use idevice::{RsdService, core_device::{RtpPacket, is_rtcp}, provider::IdeviceProvider, tcp::handle::UdpSocketHandle};
use input::HidEvent;
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    apps::{self, AppInfo, Pending},
    clipboard::{self, ClipCmd, ClipEvent},
    conn::{NoDelayUsbmux, SEVERAL_ON_USB, open_tunnel, usb_device_for, usb_device_for_setup},
    ddi,
    feedback::{self, Feedback, RctlMode},
    hid::{self, HidStats, Indigo, Stamped, Uhs},
    media, orientation, setup, wifi,
    services::{Connector, Services},
    usb_extras::{Extra, UsbExtras},
};

pub mod panel;
mod shutdown;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Request {
    target: Option<String>,
    transport: Option<Transport>,
}

const REQUEST_CHANGED: &str = "connection preference changed";
const DDI_RETRY: &str = "Developer Disk Image installed, reconnecting";
const DISPLAY_SERVICE: &str = "com.apple.coredevice.displayservice";
const VIDEO_PT: u8 = 100;
/// Starting the stream takes well under a second; a phone that doesn't answer
/// must not hold up disconnecting for long.
const START_GRACE: Duration = Duration::from_secs(2);
const WIFI_DISCOVERY: Duration = Duration::from_secs(4);
/// Bounds the tunnel of the automatic Wi-Fi attempt, so USB still gets its turn.
const WIFI_FIRST_TUNNEL: Duration = Duration::from_secs(15);

struct AbortTask(tokio::task::AbortHandle);

impl Drop for AbortTask {
    fn drop(&mut self) { self.0.abort(); }
}

async fn isolated<F>(future: F) -> Result<F::Output, tokio::task::JoinError>
where F: std::future::Future + Send + 'static, F::Output: Send + 'static {
    let task = tokio::spawn(future);
    let _abort = AbortTask(task.abort_handle());
    task.await
}

fn spawn_extra(extras: UsbExtras, extra: Extra, future: impl std::future::Future<Output = ()> + Send + 'static) -> Option<tokio::task::JoinHandle<()>> {
    extras.start(extra).then(|| tokio::spawn(future))
}

async fn stop_extra(task: Option<tokio::task::JoinHandle<()>>) {
    if let Some(task) = task {
        task.abort();
        let _ = task.await;
    }
}

fn select_audio_route(extras: UsbExtras, configured: impl FnOnce() -> media::AudioRoute) -> media::AudioRoute {
    if extras.start(Extra::AudioRoute) { configured() } else { media::AudioRoute::Both }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Usb,
    Wifi,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub udid: String,
    pub name: String,
    pub product_type: String,
    pub ios_version: String,
    /// Panel size in pixels (portrait), from lockdown (cached for Wi-Fi).
    pub screen_w: u32,
    pub screen_h: u32,
    pub transport: Transport,
    /// Lockdown DeviceColor and DeviceEnclosureColor as reported ("1",
    /// "#e1e4e3", ...; empty over Wi-Fi): the drawn body's colour.
    pub device_color: String,
    pub enclosure_color: String,
}

#[derive(Debug, Clone)]
pub enum DeviceEvent {
    /// Human-readable progress ("Connecting…", "Installing Developer Disk Image…").
    Status(String),
    Connected(DeviceInfo),
    Disconnected(String),
    /// File transfer through the iPhone's clipboard.
    Clipboard(ClipEvent),
}

/// Start of the reason given when the device's iOS is older than 27.
pub const NEEDS_27: &str = "Lumipane needs iOS or iPadOS 27";

/// The reason given with `Disconnected` when the user disconnected.
pub const USER_DISCONNECT: &str = "disconnected by the user";

/// Receives the video RTP stream on the network thread. Must be quick:
/// it runs inline in the receive loop.
pub trait MediaSink: Send + 'static {
    fn session_started(&mut self, info: &DeviceInfo, keyframes: KeyframeRequester);
    /// One video RTP packet. Return `true` if the stream is broken and needs
    /// a keyframe (loss, corrupt access unit).
    fn rtp(&mut self, seq: u16, ts: u32, marker: bool, payload: &[u8], rx_us: u64) -> bool;
    fn session_ended(&mut self);
}

/// Asks the current session's encoder for a keyframe; a no-op while
/// disconnected. Cheap to clone; safe from any thread.
#[derive(Clone, Default)]
pub struct KeyframeRequester(Arc<Mutex<Option<Feedback>>>);

impl KeyframeRequester {
    pub fn request(&self) {
        if let Some(fb) = self.0.lock().unwrap().as_ref() {
            fb.request_keyframe();
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Install the Developer Disk Image automatically when it is missing.
    pub auto_install_ddi: bool,
    /// Use Wi-Fi (and create the Wi-Fi pairing during the first USB session).
    /// Automatic selection tries Wi-Fi first once paired, then USB.
    pub wifi: bool,
    pub rctl: RctlMode,
    /// Wait after the media stream starts before input is accepted (iOS's
    /// HID auth gate re-matches asynchronously; Phase 0 used 500 ms).
    pub hid_settle: Duration,
    /// Clock shared with the app, µs.
    pub now_us: fn() -> u64,
}

pub struct DeviceHandle {
    hid_tx: mpsc::UnboundedSender<Stamped>,
    clip_tx: mpsc::UnboundedSender<ClipCmd>,
    device_api: apps::Source,
    web: crate::webinspector::Source,
    want: watch::Sender<bool>,
    request: watch::Sender<Request>,
    panel: panel::Shared,
    panel_tx: mpsc::Sender<panel::Command>,
    wifi_enabled: bool,
    pub keyframes: KeyframeRequester,
    pub hid_stats: Arc<HidStats>,
    /// Orientation of the active phone; no queries until a watcher is started.
    pub orientation: orientation::Source,
    _thread: std::thread::JoinHandle<()>,
}

impl DeviceHandle {
    /// Queue a direct phone PNG capture from any thread (5 s including queue).
    /// Poll `Pending::try_recv` on window events, or await `receive` on a worker.
    /// No caller runtime is needed. Disconnection cancels pending work.
    pub fn request_screenshot(&self) -> Result<Pending<crate::screenshot::Screenshot>> {
        if !self.wants_connection() { bail!("phone is disconnected by the user"); }
        self.device_api.screenshot()
    }

    /// Queue an app list (10 s). Cached per session; `refresh` invalidates it.
    /// `include_system` also lists Apple's apps. Icons are fetched separately.
    /// Call on the window thread; poll the response as with `request_screenshot`.
    pub fn request_apps(&self, include_system: bool, refresh: bool) -> Result<Pending<Arc<Vec<AppInfo>>>> {
        if !self.wants_connection() { bail!("phone is disconnected by the user"); }
        self.device_api.apps(include_system, refresh)
    }

    /// Queue a lazy icon PNG fetch (5 s); unavailable icons return an error.
    /// Call on the window thread and poll the response; icons are not cached.
    pub fn request_app_icon(&self, bundle_id: impl Into<String>) -> Result<Pending<Vec<u8>>> {
        if !self.wants_connection() { bail!("phone is disconnected by the user"); }
        self.device_api.icon(bundle_id.into())
    }

    /// Queue foreground launch (10 s), preserving an already running app.
    /// Call on the window thread; poll for `Some(())` or an error. Keep the
    /// response alive: dropping it cancels work that has not started yet.
    pub fn launch_app(&self, bundle_id: impl Into<String>) -> Result<Pending<()>> {
        if !self.wants_connection() { bail!("phone is disconnected by the user"); }
        self.device_api.launch(bundle_id.into())
    }

    /// Queue a Safari Web Inspector command (webinspector.rs); poll the
    /// answer as with `request_screenshot`. Errors that are a
    /// `webinspector::WebError` mean there was no page to work on.
    pub fn web(&self, request: crate::webinspector::Request) -> Result<Pending<crate::webinspector::Outcome>> {
        if !self.wants_connection() { bail!("phone is disconnected by the user"); }
        self.web.submit(request)
    }

    /// Queue an input event; never blocks.
    pub fn send(&self, t_us: u64, ev: HidEvent) {
        let _ = self.hid_tx.send((t_us, ev));
    }

    /// Connect (and keep reconnecting), or disconnect and leave the iPhone
    /// alone until asked again. Starts connected.
    pub fn set_connected(&self, on: bool) {
        self.want.send_replace(on);
    }

    /// Connect to this iPhone (by UDID), over Wi-Fi if it is paired and found
    /// there, else USB; it stays the target for reconnects. `None`: any known
    /// one on Wi-Fi, else whichever iPhone is plugged in. A cable plugged in
    /// later does not take over a Wi-Fi session (see `switch_transport`).
    pub fn connect_to(&self, udid: Option<String>) {
        self.request.send_replace(Request { target: udid, transport: None });
        self.want.send_replace(true);
    }

    /// Reopen the active phone on a specific transport. On failure, retry the
    /// previous transport. Details are available in `panel_snapshot()`.
    /// While a switch is pending, asking for the other transport redirects it:
    /// asking for the one in use cancels the switch and reconnects over it.
    pub fn switch_transport(&self, transport: Transport) -> Result<()> {
        if !self.wants_connection() { bail!("phone is disconnected by the user"); }
        let mut state = self.panel.lock().unwrap();
        if transport == Transport::Wifi && !self.wifi_enabled {
            bail!("Wi-Fi is disabled by --no-wifi");
        }
        if state.snapshot.switch_pending {
            if state.snapshot.switch_target == Some(transport) { return Ok(()); }
            let target = self.request.borrow().target.clone();
            if target.is_none() { bail!("no active phone session"); }
            let request = match &state.before_switch {
                Some((before, live)) if *live == transport => before.clone(),
                _ => Request { target, transport: Some(transport) },
            };
            state.snapshot.switch_target = Some(transport);
            state.snapshot.switch_error = None;
            self.request.send_replace(request);
            return Ok(());
        }
        let Some(info) = &state.snapshot.info else { bail!("no active phone session") };
        if state.snapshot.brightness == panel::Brightness::Busy {
            bail!("phone operation in progress");
        }
        if info.transport == transport && self.request.borrow().transport == Some(transport) { return Ok(()); }
        let target = Some(info.udid.clone());
        // Automatic mode lands on Wi-Fi when it can, so only a live Wi-Fi
        // session may go back to automatic; USB is pinned so it stays USB.
        let automatic = self.request.borrow().transport.is_none() && info.transport == Transport::Wifi;
        let back = Request { target: target.clone(), transport: (!automatic).then_some(info.transport) };
        state.before_switch = Some((back, info.transport));
        state.snapshot.switch_pending = true;
        state.snapshot.switch_target = Some(transport);
        state.snapshot.switch_error = None;
        self.request.send_replace(Request { target, transport: Some(transport) });
        Ok(())
    }

    /// Cached data only; safe to read from the window thread.
    pub fn panel_snapshot(&self) -> panel::Snapshot {
        self.panel.lock().unwrap().snapshot.clone()
    }

    /// `panel_snapshot` for the open info panel; its reads keep the USB
    /// session's Wi-Fi availability check running.
    pub fn panel_view(&self) -> panel::Snapshot {
        let mut state = self.panel.lock().unwrap();
        state.viewed = Some(std::time::Instant::now());
        state.snapshot.clone()
    }

    /// Restore is approximate; no reliable brightness reader has been verified.
    pub fn set_brightness(&self, command: panel::BrightnessCommand) -> Result<()> {
        if !self.wants_connection() { bail!("phone is disconnected by the user"); }
        panel::queue(&self.panel, &self.panel_tx, command)
    }

    pub fn wants_connection(&self) -> bool {
        *self.want.borrow()
    }

    /// Put PC files on the iPhone's clipboard and paste them into the open
    /// app. Ignored while disconnected.
    pub fn paste_files(&self, files: Vec<std::path::PathBuf>) {
        let _ = self.clip_tx.send(ClipCmd::Paste(files));
    }

    /// Put Windows clipboard content on the iPhone's clipboard, and paste it
    /// (V, with the user's Ctrl held as Command) if `paste`.
    pub fn push_clipboard(&self, content: clipboard::PushContent, paste: bool) {
        let _ = self.clip_tx.send(ClipCmd::Push(content, paste));
    }

    /// Ask which apps on the phone can keep documents (the answer comes as
    /// `ClipEvent::DocApps`). Ignored while disconnected.
    pub fn document_apps(&self) {
        let _ = self.clip_tx.send(ClipCmd::DocApps);
    }

    /// Open a web address in Safari on the device (the answer comes as
    /// `ClipEvent::UrlOpened`). Ignored while disconnected.
    pub fn open_url(&self, url: String) {
        let _ = self.clip_tx.send(ClipCmd::OpenUrl(url));
    }

    /// A cloneable sender for other threads (e.g. a latency probe).
    pub fn sender(&self) -> InputSender {
        InputSender(self.hid_tx.clone())
    }
}

#[derive(Clone)]
pub struct InputSender(mpsc::UnboundedSender<Stamped>);

impl InputSender {
    pub fn send(&self, t_us: u64, ev: HidEvent) {
        let _ = self.0.send((t_us, ev));
    }
}

pub fn start<S: MediaSink>(
    sink: S,
    on_event: impl Fn(DeviceEvent) + Send + Sync + 'static,
    opts: Options,
) -> Result<DeviceHandle> {
    let (hid_tx, hid_rx) = mpsc::unbounded_channel();
    let (clip_tx, clip_rx) = mpsc::unbounded_channel();
    let device_api = apps::Source::default();
    let web = crate::webinspector::Source::default();
    let (want, want_rx) = watch::channel(true);
    let (request, request_rx) = watch::channel(Request::default());
    let panel = Arc::new(Mutex::new(panel::State::default()));
    panel.lock().unwrap().snapshot.wifi_enabled = opts.wifi;
    let (panel_tx, panel_rx) = mpsc::channel(1);
    let wifi_enabled = opts.wifi;
    let (orientation_tx, orientation) = orientation::channel();
    let keyframes = KeyframeRequester::default();
    let hid_stats = Arc::new(HidStats::default());
    let (kf, stats) = (keyframes.clone(), hid_stats.clone());
    let on_event: Events = Arc::new(on_event);
    let chans = Channels {
        hid_rx: Arc::new(tokio::sync::Mutex::new(hid_rx)),
        hid_tx: hid_tx.clone(),
        clip_rx: Arc::new(tokio::sync::Mutex::new(clip_rx)),
        device_api: device_api.clone(),
        web: web.clone(),
        want: want_rx,
        request: request_rx,
        request_tx: request.clone(),
        panel: panel.clone(),
        panel_rx: Arc::new(tokio::sync::Mutex::new(panel_rx)),
        orientation: orientation_tx,
    };
    let thread = std::thread::Builder::new().name("network".into()).spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("network-rt")
            .enable_all()
            .build()
            .expect("tokio runtime");
        #[cfg(not(target_os = "linux"))]
        {
            rt.block_on(session_loop(sink, on_event, opts, chans, kf, stats));
            // The phone has been let go: closing must not wait for a Wi-Fi
            // search still running on a blocking thread.
            rt.shutdown_background();
        }
        #[cfg(target_os = "linux")]
        rt.block_on(linux::run_network(session_loop(sink, on_event, opts, chans, kf, stats)));
    })?;
    Ok(DeviceHandle { hid_tx, clip_tx, device_api, web, want, request, panel, panel_tx, wifi_enabled, keyframes, hid_stats, orientation, _thread: thread })
}

type Events = Arc<dyn Fn(DeviceEvent) + Send + Sync>;

/// Queues from the window into the network thread, kept across sessions.
struct Channels {
    hid_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Stamped>>>,
    /// For work on the network thread that types on the phone (paste).
    hid_tx: mpsc::UnboundedSender<Stamped>,
    clip_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<ClipCmd>>>,
    device_api: apps::Source,
    web: crate::webinspector::Source,
    /// Whether the user wants the iPhone connected.
    want: watch::Receiver<bool>,
    /// The iPhone the user chose, if any.
    request: watch::Receiver<Request>,
    request_tx: watch::Sender<Request>,
    panel: panel::Shared,
    panel_rx: Arc<tokio::sync::Mutex<mpsc::Receiver<panel::Command>>>,
    orientation: watch::Sender<Option<orientation::Connection>>,
}

/// [`turned_off`], but not while the phone is being asked to start streaming:
/// given up on halfway, it would go on sharing its screen with no one there to
/// stop it. Once started, the session ends the usual way and stops it.
async fn turned_off_between(want: watch::Receiver<bool>, starting: &AtomicBool) {
    turned_off(want).await;
    let limit = tokio::time::Instant::now() + START_GRACE;
    while starting.load(Ordering::Relaxed) && tokio::time::Instant::now() < limit {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Resolves when the user turns the connection off.
async fn turned_off(mut want: watch::Receiver<bool>) {
    while *want.borrow_and_update() {
        if want.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

async fn session_loop<S: MediaSink>(
    sink: S,
    events: Events,
    opts: Options,
    chans: Channels,
    keyframes: KeyframeRequester,
    stats: Arc<HidStats>,
) {
    let on_event = |e: DeviceEvent| events(e);
    let hid_rx = chans.hid_rx.clone();
    let mut want = chans.want.clone();
    let mut sink = sink;
    let mut route = panel::Route::default();
    let mut request = chans.request.clone();
    #[cfg(target_os = "linux")]
    let mut usb_events = crate::usb_linux::watch();
    let mut wifi_first = true;
    loop {
        // Disconnected by the user: wait to be asked again.
        if !*want.borrow_and_update() {
            route.fallback = None;
            panel::switch_done(&chans.panel);
            on_event(DeviceEvent::Disconnected(USER_DISCONNECT.into()));
            while !*want.borrow_and_update() {
                if want.changed().await.is_err() {
                    return;
                }
            }
        }
        let selection = request.borrow_and_update().clone();
        on_event(DeviceEvent::Status("Connecting…".into()));
        let (s, reason) = run_once(sink, &events, &opts, &chans, &keyframes, &stats, wifi_first).await;
        sink = s;
        #[cfg(target_os = "linux")]
        crate::usb_linux::drain().await;
        let info = chans.panel.lock().unwrap().snapshot.info.clone();
        // An automatic attempt that never went live (Wi-Fi found, but the
        // stream or the phone refused) puts USB first next time, so a cable
        // can still win. Alternating keeps Wi-Fi in play when USB is the
        // broken link.
        wifi_first = info.is_some() || !wifi_first
            || [REQUEST_CHANGED, DDI_RETRY, USER_DISCONNECT].contains(&reason.as_str());
        if let Some(info) = info { route.connected(&info); }
        panel::disconnected(&chans.panel);
        *keyframes.0.lock().unwrap() = None;
        // Input typed while disconnected must not replay on reconnect.
        while hid_rx.lock().await.try_recv().is_ok() {}
        while chans.clip_rx.lock().await.try_recv().is_ok() {}
        while chans.panel_rx.lock().await.try_recv().is_ok() {}
        if !*want.borrow() {
            tracing::info!("disconnected by the user");
            continue;
        }
        if reason == REQUEST_CHANGED || *request.borrow() != selection {
            route.requested(&request.borrow().clone());
            on_event(DeviceEvent::Disconnected(REQUEST_CHANGED.into()));
            continue;
        }
        if reason == DDI_RETRY {
            on_event(DeviceEvent::Disconnected(reason));
            continue;
        }
        if let Some(fallback) = route.fallback.take() {
            tracing::warn!(requested = ?selection.transport, fallback = ?fallback.transport,
                target = ?selection.target, error = %reason, "transport switch failed; restoring previous transport");
            let fallback = chans.panel.lock().unwrap().before_switch.clone()
                .filter(|(_, live)| Some(*live) == fallback.transport)
                .map_or(fallback, |(back, _)| back);
            panel::switch_failed(&chans.panel, selection.transport, &reason);
            chans.request_tx.send_if_modified(|current| {
                if *current != selection { return false; }
                *current = fallback.clone();
                true
            });
            on_event(DeviceEvent::Disconnected(reason));
            continue;
        }
        if selection.transport.is_some() {
            panel::switch_failed(&chans.panel, selection.transport, &reason);
        } else {
            panel::switch_done(&chans.panel);
        }
        tracing::warn!("session ended: {reason}");
        let pairing_wait = matches!(reason.as_str(), wifi::PAIRING_REJECTED | wifi::PAIRING_DEFERRED);
        on_event(DeviceEvent::Disconnected(reason));
        // Keep USB recovery responsive without flashing the Wi-Fi error every
        // second. Periodically reload records so another/replaced one can work.
        let retry_delay = async {
            if pairing_wait {
                pairing_retry(usb_appears(selection.target.as_deref()), Duration::from_secs(30)).await;
            } else {
                #[cfg(not(target_os = "linux"))]
                tokio::time::sleep(Duration::from_secs(1)).await;
                #[cfg(target_os = "linux")]
                usb_events.retry(selection.target.as_deref()).await;
            }
        };
        tokio::select! {
            _ = retry_delay => {}
            _ = turned_off(want.clone()) => {}
            _ = request.changed() => { route.requested(&request.borrow().clone()); }
        }
    }
}

/// Everything a streaming session needs before video and input start.
struct Prepared {
    tunnel: crate::conn::Tunnel,
    usb: Option<NoDelayUsbmux>,
    media: media::MediaSession,
    fb: Feedback,
    info: DeviceInfo,
    services: Connector,
}

/// One connection, start to finish. The sink always comes back, with the
/// reason the session ended.
async fn run_once<S: MediaSink>(
    mut sink: S,
    events: &Events,
    opts: &Options,
    chans: &Channels,
    keyframes: &KeyframeRequester,
    stats: &Arc<HidStats>,
    wifi_first: bool,
) -> (S, String) {
    let on_event = &|e: DeviceEvent| events(e);
    // Connecting can take seconds (Wi-Fi search): give up at once if the
    // user disconnects meanwhile.
    let mut request = chans.request.clone();
    let selection = request.borrow_and_update().clone();
    let target = selection.target.clone();
    let extras = UsbExtras::from_env();
    let starting = AtomicBool::new(false);
    let prepared = tokio::select! {
        r = async {
            let setup = prepare(on_event, opts, target.as_deref(), selection.transport, extras, wifi_first, &starting);
            #[cfg(not(target_os = "linux"))]
            if selection.transport.is_none() { return setup.await; }
            #[cfg(target_os = "linux")]
            let limit = linux::setup_limit(selection.transport);
            #[cfg(target_os = "linux")]
            return setup::step("connection setup", Duration::from_secs(limit), setup).await;
            #[cfg(not(target_os = "linux"))]
            setup::step("connection setup", Duration::from_secs(45), setup).await
        } => r,
        _ = request.changed() => return (sink, REQUEST_CHANGED.into()),
        _ = turned_off_between(chans.want.clone(), &starting) => return (sink, USER_DISCONNECT.into()),
    };
    let Prepared { mut tunnel, usb, media: m, fb, info, services } = match prepared {
        Ok(Ok(p)) => p,
        Ok(Err(reason)) => return (sink, reason),
        Err(e) => {
            tracing::warn!(requested = ?selection.transport, target = ?selection.target,
                error = %format!("{e:#}"), "connection setup failed");
            return (sink, setup::summary(&e));
        }
    };
    let extras = extras.for_usb(info.transport == Transport::Usb);
    *keyframes.0.lock().unwrap() = Some(fb.clone());

    // The sink moves into the receive task for the session and comes back
    // when that task ends.
    #[cfg(target_os = "linux")]
    crate::usb_linux::media_ready(&info);
    let started_us = (opts.now_us)();
    sink.session_started(&info, keyframes.clone());
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let bytes = chans.panel.lock().unwrap().bytes.clone();
    let mut rx_task = tokio::spawn(rx_loop(sink, m.video.clone(), fb.clone(), opts.now_us, cancel_rx, bytes));

    let hid = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(10), connect_hid(&mut tunnel, opts.hid_settle)) => {
            result.unwrap_or_else(|_| Err(anyhow!("HID setup timed out")))
        },
        _ = turned_off(chans.want.clone()) => Err(anyhow!(USER_DISCONNECT)),
        _ = request.changed() => Err(anyhow!(REQUEST_CHANGED)),
    };
    #[cfg(target_os = "linux")]
    let hid = linux::input_setup(hid);
    let (sink, reason) = match hid {
        Err(e) => {
            let _ = cancel_tx.send(());
            match rx_task.await {
                Ok((s, _)) => (s, format!("{e:#}")),
                Err(_) => panic!("receive task panicked"),
            }
        }
        Ok(hid) => {
            let (rx_q, stats2, now_us) = (chans.hid_rx.clone(), stats.clone(), opts.now_us);
            // Over Wi-Fi, iOS ignores universalhidservice touch reports but
            // accepts Indigo digitizer events (measured 2026-10-18: a tap on
            // Settings did nothing via UHS, opened it via Indigo; drags work).
            // USB keeps the UHS path verified in Phases 0-1.
            let touch_path = match std::env::var("MIRROR_TOUCH").as_deref() {
                Ok("indigo") => hid::TouchPath::Indigo,
                Ok("uhs") => hid::TouchPath::Uhs,
                _ if info.transport == Transport::Wifi => hid::TouchPath::Indigo,
                _ => hid::TouchPath::Uhs,
            };
            tracing::info!("touch path: {touch_path:?}");
            let (hid_ready, ready) = oneshot::channel();
            let mut hid_task = tokio::spawn(async move {
                let mut rx = rx_q.lock().await;
                // Drop anything queued before input was possible.
                while rx.try_recv().is_ok() {}
                let _ = hid_ready.send(());
                #[cfg(not(target_os = "linux"))]
                return hid::run(hid.0, hid.1, &mut rx, now_us, stats2, touch_path).await;
                #[cfg(target_os = "linux")]
                {
                    let result = match hid {
                        Some((uhs, indigo)) => hid::run(uhs, indigo, &mut rx, now_us, stats2, touch_path).await,
                        None => Err(anyhow!("HID setup unavailable")),
                    };
                    linux::input_ended(result, &mut rx).await
                }
            });
            let _ = ready.await;
            let services = Services::new(services);
            // Clipboard file transfer, on its own connection to the phone.
            let clip_task = {
                let ev = events.clone();
                let bridge = clipboard::Bridge::new(
                    services.clone(),
                    chans.hid_tx.clone(),
                    now_us,
                    move |c| ev(DeviceEvent::Clipboard(c)),
                );
                let q = chans.clip_rx.clone();
                spawn_extra(extras, Extra::Clipboard, async move {
                    let mut rx = q.lock().await;
                    while rx.try_recv().is_ok() {}
                    bridge.run(&mut rx).await
                }).unwrap_or_else(|| {
                    let q = chans.clip_rx.clone();
                    // Discard disabled writes instead of retaining clipboard data.
                    tokio::spawn(async move {
                        let mut rx = q.lock().await;
                        while rx.recv().await.is_some() {}
                    })
                })
            };
            if extras.start(Extra::Orientation) {
                chans.orientation.send_replace(Some(orientation::Connection::new(&services, usb.clone())));
            }
            panel::connected(&chans.panel, &info, started_us);
            // A cancel that arrived during setup keeps its pending state: this
            // session ends at once and the switch back is still under way.
            if *request.borrow() == selection {
                panel::switch_done(&chans.panel);
            }
            let panel_task = tokio::spawn(panel::commands(
                chans.panel.clone(), chans.panel_rx.clone(), chans.hid_tx.clone(), info.udid.clone(), now_us, stats.clone(),
            ));
            let poll_task = (extras.enabled(Extra::Panel) || extras.enabled(Extra::Battery)).then(|| tokio::spawn(panel::poll(
                chans.panel.clone(), info.udid.clone(), info.transport, now_us, extras, usb,
            )));
            let mut device_api = extras.start(Extra::Apps).then(|| apps::Session::start(&chans.device_api, services.clone()));
            // Safari Web Inspector: connects on the first web command.
            let mut web = extras.enabled(Extra::Apps).then(|| crate::webinspector::Session::start(&chans.web, services.clone()));
            on_event(DeviceEvent::Connected(info));
            let ended = tokio::select! {
                r = &mut rx_task => {
                    hid_task.abort();
                    let _ = (&mut hid_task).await;
                    r.expect("receive task panicked")
                }
                // The user disconnected: stop streaming, let go of the phone.
                _ = turned_off(chans.want.clone()) => {
                    hid_task.abort();
                    let _ = (&mut hid_task).await;
                    let _ = cancel_tx.send(());
                    let (s, _) = rx_task.await.expect("receive task panicked");
                    (s, USER_DISCONNECT.into())
                }
                _ = request.changed() => {
                    hid_task.abort();
                    let _ = (&mut hid_task).await;
                    let _ = cancel_tx.send(());
                    let (s, _) = rx_task.await.expect("receive task panicked");
                    (s, REQUEST_CHANGED.into())
                }
                // A newly attached cable does not take over a Wi-Fi session:
                // switching to USB is the user's choice (`switch_transport`).
                r = &mut hid_task => {
                    let _ = cancel_tx.send(());
                    let (s, _) = rx_task.await.expect("receive task panicked");
                    let reason = match r {
                        Ok(Err(e)) => format!("input channel failed: {e:#}"),
                        _ => "input task ended".into(),
                    };
                    (s, reason)
                }
            };
            // Cancel orientation before closing its service lane.
            chans.orientation.send_replace(None);
            if let Some(api) = &mut device_api { api.stop().await; }
            if let Some(web) = &mut web { web.stop().await; }
            stop_extra(Some(clip_task)).await;
            stop_extra(Some(panel_task)).await;
            stop_extra(poll_task).await;
            services.close().await;
            ended
        }
    };
    chans.orientation.send_replace(None);
    let mut sink = sink;
    sink.session_ended();

    let mut client = m.client;
    let _ = setup::step("stop media streams", Duration::from_secs(1), client.stop_media_stream()).await;
    let _ = tunnel.adapter.close().await;
    drop(tunnel);
    (sink, reason)
}

/// Resolves once the iPhone (the chosen one, or any) is plugged in.
async fn usb_appears(target: Option<&str>) {
    #[cfg(target_os = "linux")]
    return crate::usb_linux::appears(target, || usb_device_for(target)).await;
    #[cfg(not(target_os = "linux"))]
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if usb_device_for(target).await.is_ok() {
            return;
        }
    }
}

async fn pairing_retry(usb: impl std::future::Future<Output = ()>, delay: Duration) {
    tokio::select! {
        _ = usb => {}
        _ = tokio::time::sleep(delay) => {}
    }
}

fn setup_transport(transport: Option<Transport>, target: Option<&str>, paired: &[wifi::Paired]) -> Option<Transport> {
    if transport == Some(Transport::Wifi) && paired.iter().any(|p| {
        target.is_none_or(|udid| crate::conn::same_udid(&p.info.udid, udid))
            && (wifi::rejected(&p.record) || wifi::deferred(&p.record))
    }) { None } else { transport }
}

async fn connect_hid(t: &mut crate::conn::Tunnel, settle: Duration) -> Result<(Uhs, Indigo)> {
    // iOS needs a moment before the HID surfaces accept injected input.
    tokio::time::sleep(settle).await;
    let uhs = Uhs::connect_rsd(&mut t.adapter, &mut t.handshake).await.context("hid.universalhidservice")?;
    let indigo = Indigo::connect_rsd(&mut t.adapter, &mut t.handshake).await.context("hid.indigo")?;
    Ok((uhs, indigo))
}

/// Connect, check prerequisites and start the media stream. `Ok(Err(..))`
/// is a planned early end (e.g. the DDI was just installed).
async fn prepare(
    on_event: &impl Fn(DeviceEvent),
    opts: &Options,
    target: Option<&str>,
    transport: Option<Transport>,
    extras: UsbExtras,
    wifi_first: bool,
    starting: &AtomicBool,
) -> Result<Result<Prepared, String>> {
    // A remembered explicit Wi-Fi selection must not prevent USB recovery.
    // Keep the user's request intact; only this setup attempt may use USB.
    let transport = if transport == Some(Transport::Wifi) {
        setup_transport(transport, target, &wifi::load_paired().await)
    } else { transport };
    tracing::info!(?transport, target, "connection setup requested");
    #[cfg(target_os = "linux")]
    let restore_budget_spent = linux::before_inventory(on_event, transport, target).await;
    let mut paired = if opts.wifi && transport != Some(Transport::Usb) {
        let mut paired = wifi::load_paired().await;
        if let Some(udid) = target {
            paired.retain(|p| crate::conn::same_udid(&p.info.udid, udid));
        }
        paired
    } else {
        Vec::new()
    };
    // Rejected records wait for USB recovery; deferred ones for their backoff.
    let any_paired = !paired.is_empty();
    let any_unrejected = paired.iter().any(|p| !wifi::rejected(&p.record));
    paired.retain(|p| !wifi::rejected(&p.record) && !wifi::deferred(&p.record));
    let order = wifi_order(transport, opts.wifi, !paired.is_empty() && wifi_first);
    let wifi_first = if order == WifiOrder::First {
        let attempt = connect_wifi(on_event, std::mem::take(&mut paired), Some(WIFI_FIRST_TUNNEL)).await;
        if let Err(e) = &attempt {
            tracing::warn!(target, error = %format!("{e:#}"), "Wi-Fi attempt failed; trying USB");
            on_event(DeviceEvent::Status("Connecting…".into()));
        }
        Some(attempt)
    } else {
        None
    };
    let usb = if transport == Some(Transport::Wifi) {
        Err(anyhow!("Wi-Fi requested"))
    } else if matches!(wifi_first, Some(Ok(_))) {
        Err(anyhow!("connected over Wi-Fi"))
    } else {
        usb_device_for_setup(target, transport == Some(Transport::Usb)).await
    };
    let (mut t, info, mut usb, mut services) = match usb {
        Ok(dev) => {
            extras.log();
            let provider = NoDelayUsbmux::new(&dev);
            #[cfg(target_os = "linux")]
            let info = linux::read_details(&provider, &dev.udid, restore_budget_spent).await?;
            #[cfg(not(target_os = "linux"))]
            let info = match setup::step("USB device details", Duration::from_secs(8), read_info(&provider, &dev.udid)).await {
                // The device forgot this PC (or never trusted it): ask it to
                // trust us again, then carry on.
                Err(e) if needs_pairing(&e) => {
                    // Apple's current record was rejected. A previous repair
                    // may have succeeded when SavePairRecord was refused.
                    let retried = if let Some(record) = crate::pairing::own_record(&dev.udid) {
                        tracing::info!("USB primary pairing rejected; validating Lumipane fallback");
                        provider.use_pairing(Some(record));
                        let result = setup::step("USB device details with fallback pairing", Duration::from_secs(8), read_info(&provider, &dev.udid)).await;
                        if result.is_err() { provider.use_pairing(None); }
                        result.ok()
                    } else {
                        None
                    };
                    match retried {
                        Some(info) => info,
                        None => {
                            tracing::warn!("{e:#}: asking the device to trust this PC again");
                            setup::step("USB Trust repair", Duration::from_secs(30), crate::pairing::repair(&provider, &dev.udid, |class| {
                                on_event(DeviceEvent::Status(format!("Waiting for Trust on the {class}…")))
                            }))
                            .await?;
                            setup::step("USB device details after Trust", Duration::from_secs(8), read_info(&provider, &dev.udid)).await?
                        }
                    }
                }
                r => r?,
            };
            if opts.wifi {
                if let Err(e) = wifi::save_info(&info) {
                    tracing::warn!("could not cache device info for Wi-Fi: {e:#}");
                }
                // In the background: mirroring must not wait for it, and the
                // phone may hold pair-setup open until the user answers its
                // question (which then shows up in the mirror). Cancelling
                // early withdraws that question, so it gets the full budget.
                if extras.start(Extra::WifiPair) {
                    match wifi::PairingRun::begin() {
                        Some(run) => {
                            let (p, udid) = (provider.clone(), dev.udid.clone());
                            let limit = wifi::PAIR_QUICK + wifi::PAIR_CONSENT + Duration::from_secs(2);
                            // Own task: a panic in third-party pairing code must not
                            // take the network thread (and reconnects) down with it.
                            let task = tokio::spawn(async move {
                                setup::step("Wi-Fi pairing over USB", limit, wifi::pair_over_usb(&p, &udid, || ())).await
                            });
                            tokio::spawn(async move {
                                let result = task.await;
                                let failure = match result {
                                    Ok(Ok(())) => None,
                                    Ok(Err(e)) => Some(format!("{e:#}")),
                                    Err(e) => Some(format!("crashed: {e}")),
                                };
                                if let Some(e) = &failure {
                                    tracing::warn!("Wi-Fi pairing failed (USB still works): {e}");
                                }
                                run.finish(failure);
                            });
                        }
                        None => tracing::info!("Wi-Fi pairing already in progress"),
                    }
                }
            }
            let tunnel = open_tunnel(&provider).await?;
            let services = Connector::usb(provider.clone(), &tunnel);
            (tunnel, info, Some(provider), services)
        }
        // Several iPhones on USB: the user has to pick one.
        Err(e) if e.to_string().contains(SEVERAL_ON_USB) => return Err(e),
        Err(usb_err) if order != WifiOrder::Off => {
            let (tunnel, info, services) = match wifi_first {
                // Connected first; or Wi-Fi failed and no USB phone either:
                // its reason is the one to show, as when it was tried second.
                Some(attempt) => attempt?,
                None if !any_paired => {
                    let why = match wifi::last_failure() {
                        Some(e) => format!("no Wi-Fi pairing yet: connect the iPhone by USB once ({}{e})", wifi::LAST_PAIRING_FAILED),
                        None => "no Wi-Fi pairing yet: connect the iPhone by USB once".to_string(),
                    };
                    return Err(usb_err.context(why));
                }
                None if paired.is_empty() && !any_unrejected => return Err(wifi::PairingRejected::waiting().into()),
                None if paired.is_empty() => return Err(wifi::PairingDeferred.into()),
                None => connect_wifi(on_event, paired, None).await?,
            };
            (tunnel, info, None, services)
        }
        Err(usb_err) => return Err(usb_err),
    };
    for (stage, ms) in &t.timings {
        tracing::info!("{:?} tunnel: {stage} {ms:.0} ms", info.transport);
    }
    // Apple's remote screen and control service needs iOS/iPadOS 27: older
    // devices refuse it ("Remote control requires iOS 27.0 or later on this
    // device", CoreDevice 9021, seen on iPadOS 26.1).
    // Only judged on fresh details (USB): over Wi-Fi the version is the one
    // remembered from the last USB connection, possibly before an update;
    // there the device's own refusal is shown instead.
    let major = info.ios_version.split('.').next().and_then(|m| m.parse::<u32>().ok());
    if info.transport == Transport::Usb && major.is_some_and(|m| m < 27) {
        let class = if info.product_type.starts_with("iPad") { "iPad" } else { "iPhone" };
        let os = if class == "iPad" { "iPadOS" } else { "iOS" };
        bail!("{NEEDS_27}: this {class} has {os} {}", info.ios_version);
    }
    if !t.handshake.services.contains_key(DISPLAY_SERVICE) {
        if ddi::installed(&mut t).await?.is_some() {
            bail!("the phone offers no display service even with the Developer Disk Image installed");
        }
        if !opts.auto_install_ddi {
            bail!("Developer Disk Image not installed (run with --install-ddi)");
        }
        on_event(DeviceEvent::Status("Installing the Developer Disk Image…".into()));
        ddi::install(&mut t).await.context("installing the Developer Disk Image")?;
        // The RSD service list is fixed at handshake time: reconnect.
        return Ok(Err(DDI_RETRY.into()));
    }

    let route = select_audio_route(extras.for_usb(info.transport == Transport::Usb), media::audio_route);
    starting.store(true, Ordering::Relaxed);
    let started = media::start_with_audio_route(&mut t, 1, route).await;
    starting.store(false, Ordering::Relaxed);
    let m = match started {
        Err(error) if info.transport == Transport::Usb && setup::retry_media(&error) => {
            tracing::warn!(error = %format!("{error:#}"), "USB media setup failed; retrying once with a fresh tunnel");
            // A cancelled SYN or partial RemoteXPC reply must never be reused.
            drop(t);
            let device = usb_device_for_setup(Some(&info.udid), true).await?;
            let mut provider = usb.as_ref().context("USB provider missing")?.clone();
            provider.device_id = device.device_id;
            t = open_tunnel(&provider).await?;
            usb = Some(provider.clone());
            services = Connector::usb(provider, &t);
            starting.store(true, Ordering::Relaxed);
            let started = media::start_with_audio_route(&mut t, 1, route).await;
            starting.store(false, Ordering::Relaxed);
            started?
        }
        result => result?,
    };
    let rtcp_port = m.rtcp_port.ok_or_else(|| anyhow!("device answer has no RTCP port"))?;
    let fb = feedback::spawn(m.video.clone(), rtcp_port, m.our_ssrc, opts.rctl, true);
    tracing::info!("media stream up in {:.0} ms", m.start_ms);
    Ok(Ok(Prepared { tunnel: t, usb, media: m, fb, info, services }))
}

/// When a connection attempt tries Wi-Fi, relative to USB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WifiOrder {
    /// Before USB; USB is the fallback.
    First,
    /// Only if no USB phone is found (explicit Wi-Fi skips USB itself).
    AfterUsb,
    Off,
}

/// Automatic selection prefers Wi-Fi once this PC holds a Wi-Fi pairing for
/// the phone (the chosen one, or any). Without one (first run) only USB can
/// connect, and creates it. Explicit requests keep their transport.
fn wifi_order(transport: Option<Transport>, wifi_enabled: bool, paired: bool) -> WifiOrder {
    match transport {
        _ if !wifi_enabled => WifiOrder::Off,
        Some(Transport::Usb) => WifiOrder::Off,
        None if paired => WifiOrder::First,
        None | Some(Transport::Wifi) => WifiOrder::AfterUsb,
    }
}

/// Find a paired phone on the network and open its tunnel. `limit` bounds
/// the tunnel setup; discovery has its own deadline.
async fn connect_wifi(
    on_event: &impl Fn(DeviceEvent),
    mut paired: Vec<wifi::Paired>,
    limit: Option<Duration>,
) -> Result<(crate::conn::Tunnel, DeviceInfo, Connector)> {
    on_event(DeviceEvent::Status("Looking for the iPhone on Wi-Fi…".into()));
    let found = {
        let snapshot: Vec<wifi::Paired> = std::mem::take(&mut paired);
        let (found, snapshot) = tokio::task::spawn_blocking(move || {
            let r = wifi::discover(&snapshot, WIFI_DISCOVERY);
            (r, snapshot)
        })
        .await?;
        paired = snapshot;
        found?
    };
    let Some((ip, port, idx)) = found else {
        #[cfg(target_os = "linux")]
        bail!(wifi::linux_discovery_help());
        #[cfg(not(target_os = "linux"))]
        bail!(
            "no iPhone on USB, and none found on Wi-Fi (same network? phone unlocked? Windows network set to Private?)"
        );
    };
    on_event(DeviceEvent::Status(format!("Connecting over Wi-Fi ({ip})…")));
    let p = paired.swap_remove(idx);
    let info = p.info;
    let mut record = p.record;
    #[cfg(target_os = "linux")]
    let services = linux::wifi_connector(&ip, port, &record);
    #[cfg(not(target_os = "linux"))]
    let services = Connector::Wifi { ip, port, record: Box::new(record.clone()) };
    let tunnel = isolated(async move { wifi::open_tunnel(ip, port, &mut record).await });
    let tunnel = match limit {
        Some(limit) => tokio::time::timeout(limit, tunnel).await.map_err(|_| anyhow!("Wi-Fi tunnel setup timed out"))?,
        None => tunnel.await,
    };
    let tunnel = tunnel.map_err(|e| anyhow!("Wi-Fi tunnel setup crashed: {e}"))??;
    #[cfg(windows)]
    {
        *WIFI_PEER.lock().unwrap() = Some(ip);
    }
    Ok((tunnel, info, services))
}

/// The address of the phone last reached over Wi-Fi (local patch: the
/// control channel's `--open-url` picks the PC address that reaches it).
#[cfg(windows)]
static WIFI_PEER: std::sync::Mutex<Option<std::net::IpAddr>> = std::sync::Mutex::new(None);

/// The phone's address on the network, from its last Wi-Fi connection:
/// meaningful while the session's transport is Wi-Fi.
#[cfg(windows)]
pub fn wifi_peer() -> Option<std::net::IpAddr> {
    *WIFI_PEER.lock().unwrap()
}

async fn rx_loop<S: MediaSink>(
    mut sink: S,
    video: Arc<UdpSocketHandle>,
    fb: Feedback,
    now_us: fn() -> u64,
    mut cancel: oneshot::Receiver<()>,
    bytes: Arc<std::sync::atomic::AtomicU64>,
) -> (S, String) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut pkts_in_frame = 0u32;
    #[cfg(target_os = "linux")]
    let mut timing = linux::RxTiming::default();
    let debug_api = std::env::var("MIRROR_DEBUG_DEVICE_API").as_deref() == Ok("1");
    let (mut previous_frame, mut report_at, mut max_gap, mut frames) = (0u64, 0u64, 0u64, 0u32);
    loop {
        let dg = tokio::select! {
            _ = &mut cancel => return (sink, "stopped".into()),
            r = tokio::time::timeout(Duration::from_secs(5), video.recv()) => match r {
                Err(_) => {
                    #[cfg(target_os = "linux")]
                    timing.stalled(&fb.rx_state);
                    return (sink, "no video for 5 s (is the phone locked?)".into());
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e,
                        "video tunnel unexpectedly closed: media adapter lost its transport; see preceding video tunnel transport failure for socket cause");
                    return (sink, format!("video socket closed: {e}"));
                }
                Ok(Ok(dg)) => dg,
            },
        };
        let rx = now_us();
        #[cfg(target_os = "linux")]
        timing.datagram();
        if is_rtcp(&dg.data) {
            continue;
        }
        let Some(p) = RtpPacket::parse(&dg.data) else { continue };
        if p.payload_type != VIDEO_PT {
            continue;
        }
        #[cfg(target_os = "linux")]
        timing.video();
        bytes.fetch_add(p.payload.len() as u64, Relaxed);
        fb.rx_state.on_packet(p.ssrc, p.sequence_number, p.timestamp);
        pkts_in_frame += 1;
        if p.marker {
            #[cfg(target_os = "linux")]
            crate::usb_linux::first_video_frame();
            if debug_api {
                if previous_frame != 0 { max_gap = max_gap.max(rx.saturating_sub(previous_frame)); }
                previous_frame = rx;
                frames += 1;
                if report_at == 0 { report_at = rx; }
                if rx.saturating_sub(report_at) >= 1_000_000 {
                    tracing::info!(frames, max_frame_gap_ms = max_gap as f64 / 1000.0,
                        "device API video cadence");
                    report_at = rx;
                    max_gap = 0;
                    frames = 0;
                }
            }
            fb.frame_ack(p.timestamp);
            fb.rx_state.frames.fetch_add(1, Relaxed);
            fb.rx_state.last_frame_pkts.store(pkts_in_frame, Relaxed);
            pkts_in_frame = 0;
        }
        if sink.rtp(p.sequence_number, p.timestamp, p.marker, p.payload, rx) {
            fb.request_keyframe();
        }
    }
}

/// The device doesn't know this PC (InvalidHostID), this PC has no record
/// for it, or the records don't match (the session's TLS handshake fails:
/// the device was paired again elsewhere).
#[cfg(not(target_os = "linux"))]
fn needs_pairing(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(c.downcast_ref::<idevice::IdeviceError>(), Some(idevice::IdeviceError::InvalidHostID))
            || c.to_string().starts_with("no pairing record")
            || c.to_string().contains("tls handshake")
    })
}

async fn read_info(provider: &NoDelayUsbmux, udid: &str) -> Result<DeviceInfo> {
    let pairing = provider.get_pairing_file().await.context("no pairing record: unlock the phone and tap Trust")?;
    #[cfg(not(target_os = "linux"))]
    let mut lockdown = LockdownClient::connect(provider).await?;
    #[cfg(not(target_os = "linux"))]
    lockdown.start_session(&pairing).await.context("lockdown session (is the phone trusted?)")?;
    #[cfg(target_os = "linux")]
    let mut lockdown = linux::lockdown(provider, &pairing).await?;
    let s = |v: Result<plist::Value, idevice::IdeviceError>| match v {
        Ok(plist::Value::String(s)) => s,
        _ => String::new(),
    };
    let name = s(lockdown.get_value(Some("DeviceName"), None).await);
    let product_type = s(lockdown.get_value(Some("ProductType"), None).await);
    let ios_version = s(lockdown.get_value(Some("ProductVersion"), None).await);
    let device_color = s(lockdown.get_value(Some("DeviceColor"), None).await);
    let enclosure_color = s(lockdown.get_value(Some("DeviceEnclosureColor"), None).await);
    let int =|v: Result<plist::Value, idevice::IdeviceError>| match v {
        Ok(plist::Value::Integer(i)) => i.as_unsigned().map(|u| u as u32),
        _ => None,
    };
    let screen_w = int(lockdown.get_value(Some("ScreenWidth"), Some("com.apple.mobile.iTunes")).await);
    let screen_h = int(lockdown.get_value(Some("ScreenHeight"), Some("com.apple.mobile.iTunes")).await);
    let dev_mode = lockdown
        .get_value(Some("DeveloperModeStatus"), Some("com.apple.security.mac.amfi"))
        .await;
    #[cfg(target_os = "linux")]
    lockdown.finish().await;
    if matches!(dev_mode, Ok(plist::Value::Boolean(false))) {
        // The switch is hidden in Settings until a developer tool asks iOS to
        // show it. This changes no setting; the user still turns it on.
        #[cfg(target_os = "linux")]
        linux::reveal_developer_mode(provider).await;
        #[cfg(not(target_os = "linux"))]
        if let Ok(mut amfi) = idevice::amfi::AmfiClient::connect(provider).await {
            let _ = amfi.reveal_developer_mode_option_in_ui().await;
        }
        bail!("Developer Mode is off: Settings > Privacy & Security > Developer Mode");
    }
    let (screen_w, screen_h) = match (screen_w, screen_h) {
        (Some(w), Some(h)) => (w, h),
        _ => bail!("lockdown did not report the screen size"),
    };
    #[cfg(target_os = "linux")]
    linux::remember_validated(provider, &pairing);
    Ok(DeviceInfo {
        udid: udid.to_string(),
        name,
        product_type,
        ios_version,
        screen_w,
        screen_h,
        transport: Transport::Usb,
        device_color,
        enclosure_color,
    })
}

#[cfg(test)]
mod transport_order_tests {
    use super::*;

    #[test]
    fn automatic_selection_tries_wifi_first_only_once_paired() {
        assert_eq!(wifi_order(None, true, true), WifiOrder::First);
        // First run: USB connects and creates the Wi-Fi pairing.
        assert_eq!(wifi_order(None, true, false), WifiOrder::AfterUsb);
    }

    #[test]
    fn explicit_transports_and_no_wifi_keep_their_order() {
        for paired in [false, true] {
            assert_eq!(wifi_order(Some(Transport::Usb), true, paired), WifiOrder::Off);
            assert_eq!(wifi_order(Some(Transport::Wifi), true, paired), WifiOrder::AfterUsb);
            for transport in [None, Some(Transport::Usb), Some(Transport::Wifi)] {
                assert_eq!(wifi_order(transport, false, paired), WifiOrder::Off);
            }
        }
    }
}

#[cfg(test)]
mod usb_extra_tests {
    use super::*;

    #[tokio::test]
    async fn pairing_retry_waits_without_usb_and_wakes_for_usb() {
        let wait = pairing_retry(std::future::pending(), Duration::from_millis(50));
        tokio::pin!(wait);
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut wait).await.is_err());
        tokio::time::timeout(Duration::from_secs(1), wait).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), pairing_retry(async {}, Duration::from_secs(30))).await.unwrap();
    }

    #[test]
    fn forced_wifi_allows_usb_recovery_only_for_the_matching_blocked_record() {
        let record = idevice::remote_pairing::RpPairingFile::generate("forced-wifi-recovery");
        let info = DeviceInfo {
            udid: "00008110-0011223344556677".into(), name: "test".into(),
            product_type: String::new(), ios_version: "27".into(), screen_w: 1, screen_h: 1,
            transport: Transport::Wifi, device_color: String::new(), enclosure_color: String::new(),
        };
        let paired = [wifi::Paired { record, info }];
        let forced = Some(Transport::Wifi);
        assert_eq!(setup_transport(forced, None, &paired), forced);
        // Use the real classifier so this covers the rejection -> next setup
        // transition with a persisted explicit Wi-Fi request on both OSes.
        wifi::reject_for_test(&paired[0].record);
        assert_eq!(setup_transport(forced, Some("000081100011223344556677"), &paired), None);
        assert_eq!(setup_transport(forced, None, &paired), None);
        assert_eq!(setup_transport(forced, Some("another-phone"), &paired), forced);
        assert_eq!(setup_transport(Some(Transport::Usb), None, &paired), Some(Transport::Usb));
        assert_eq!(setup_transport(None, None, &paired), None);
    }

    #[test]
    fn disabled_audio_route_ignores_all_experimental_overrides() {
        let extras = UsbExtras::parse(Some("none")).unwrap();
        assert_eq!(select_audio_route(extras, || panic!("audio override read")), media::AudioRoute::Both);
        let experiment = || media::AudioRoute::Features(0);
        assert_eq!(select_audio_route(extras.for_usb(false), experiment), experiment());
        assert_eq!(select_audio_route(UsbExtras::parse(None).unwrap(), experiment), experiment());
    }

    #[tokio::test]
    async fn none_does_not_spawn_optional_usb_workers() {
        let extras = UsbExtras::parse(Some("none")).unwrap();
        for extra in [Extra::Clipboard, Extra::Orientation, Extra::Panel, Extra::Battery, Extra::Apps, Extra::WifiPair, Extra::AudioRoute] {
            let task = spawn_extra(extras, extra, async { panic!("disabled USB extra ran") });
            assert!(task.is_none());
        }
        let source = apps::Source::default();
        assert!(source.apps(true, false).is_err());
        assert!(source.icon("com.apple.Preferences".into()).is_err());
    }
}
