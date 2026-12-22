//! X11 CLIPBOARD bridge. XFixes wakes the same UserEvent path as Windows;
//! a dedicated connection keeps ownership and serves selection requests.

#[path = "winclip/cache.rs"]
mod cache;
#[path = "winclip/formats.rs"]
mod formats;
#[path = "winclip/x11.rs"]
pub(super) mod x11;

use self::x11::{Endpoint, SelectionOwner};
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::Duration,
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::{ClientMessageEvent, ConnectionExt as _, EventMask},
    },
};

pub const MAX_TEXT_BYTES: usize = 8 << 20;
pub const MAX_IMAGE_BYTES: usize = 32 << 20;
static SEQUENCE: AtomicU32 = AtomicU32::new(0);
static SHOT_SEQUENCE: AtomicU32 = AtomicU32::new(0);

// Clipboard and XDND tests share the X server and the process-wide bridge.
// Hold this guard until all of a test's X11 workers have joined.
#[cfg(test)]
pub(crate) fn x11_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static X11_TEST_LOCK: Mutex<()> = Mutex::new(());
    X11_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone)]
pub enum WinClip {
    Text(String),
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
}
pub fn screenshot_sequence(seq: u32) -> bool {
    seq != 0 && seq == SHOT_SEQUENCE.load(Ordering::Acquire)
}

enum Command {
    Listen(Box<dyn Fn(u32) + Send>, mpsc::SyncSender<()>),
    ReadReady(u32, Option<WinClip>),
    Write(Vec<(u32, Vec<u8>)>, bool, mpsc::SyncSender<Option<u32>>),
}

struct Bridge {
    control: Mutex<x11rb::rust_connection::RustConnection>,
    window: u32,
    wake: u32,
    tx: mpsc::Sender<Command>,
    cache: Arc<cache::Cache>,
}

impl Bridge {
    fn send(&self, command: Command) -> Result<()> {
        self.tx
            .send(command)
            .map_err(|_| anyhow::anyhow!("clipboard worker stopped"))?;
        let c = self
            .control
            .lock()
            .map_err(|_| anyhow::anyhow!("clipboard control poisoned"))?;
        let e = ClientMessageEvent::new(32, self.window, self.wake, [0; 5]);
        c.send_event(false, self.window, EventMask::NO_EVENT, e)?;
        c.flush()?;
        Ok(())
    }
    fn atom(&self, name: &str) -> Result<u32> {
        let c = self
            .control
            .lock()
            .map_err(|_| anyhow::anyhow!("clipboard control poisoned"))?;
        Ok(c.intern_atom(false, name.as_bytes())?.reply()?.atom)
    }
}

fn bridge() -> Result<&'static Bridge> {
    static BRIDGE: OnceLock<Arc<Bridge>> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());
    let _guard = INIT
        .lock()
        .map_err(|_| anyhow::anyhow!("clipboard initialization poisoned"))?;
    if let Some(b) = BRIDGE.get() {
        return Ok(b);
    }
    let endpoint = Endpoint::new()?;
    let c = &endpoint.conn;
    c.xfixes_query_version(5, 0)?.reply()?;
    c.xfixes_select_selection_input(
        endpoint.window,
        endpoint.atoms.clipboard,
        SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE,
    )?
    .check()?;
    let wake = endpoint.atom("_LUMIPANE_CLIPBOARD_WAKE")?;
    let owner = c
        .get_selection_owner(endpoint.atoms.clipboard)?
        .reply()?
        .owner;
    c.flush()?;
    SEQUENCE.store(1, Ordering::Release);
    let (tx, rx) = mpsc::channel();
    let window = endpoint.window;
    let b = Arc::new(Bridge {
        control: Mutex::new(x11rb::connect(None)?.0),
        window,
        wake,
        tx,
        cache: Arc::new(cache::Cache::default()),
    });
    let read_bridge = b.clone();
    b.cache.start(
        move |request| read_selection(window, request.owner),
        move |seq, content| {
            if let Err(e) = read_bridge.send(Command::ReadReady(seq, content)) {
                tracing::debug!("X11 clipboard result: {e:#}");
            }
        },
    )?;
    let worker_bridge = b.clone();
    std::thread::Builder::new()
        .name("x11-clipboard".into())
        .spawn(move || {
            if let Err(e) = run(endpoint, wake, rx, owner, &worker_bridge.cache) {
                tracing::warn!("X11 clipboard stopped: {e:#}");
            }
        })?;
    let _ = BRIDGE.set(b);
    Ok(BRIDGE.get().expect("initialized clipboard"))
}

fn advance() -> u32 {
    let next = SEQUENCE.load(Ordering::Acquire).wrapping_add(1).max(1);
    SEQUENCE.store(next, Ordering::Release);
    next
}

fn run(
    ep: Endpoint,
    wake: u32,
    rx: mpsc::Receiver<Command>,
    mut owner: u32,
    cache: &cache::Cache,
) -> Result<()> {
    let mut callback: Option<Box<dyn Fn(u32) + Send>> = None;
    let mut selection = SelectionOwner::new(ep.atoms.clipboard);
    loop {
        let Some(event) = ep.event(selection.deadline())? else {
            selection.expire(&ep);
            continue;
        };
        match event {
            Event::XfixesSelectionNotify(e) if e.selection == ep.atoms.clipboard => {
                if owner != e.owner || e.owner != ep.window {
                    advance();
                }
                owner = e.owner;
                if owner == ep.window {
                    selection.timestamp = e.selection_timestamp;
                }
                cache.request(SEQUENCE.load(Ordering::Acquire), owner);
            }
            Event::ClientMessage(e) if e.type_ == wake => {
                for command in rx.try_iter() {
                    match command {
                        Command::Listen(cb, reply) => {
                            callback = Some(cb);
                            cache.request(SEQUENCE.load(Ordering::Acquire), owner);
                            let _ = reply.send(());
                        }
                        Command::ReadReady(seq, content) => {
                            if cache.complete(seq, content)
                                && let Some(cb) = &callback
                            {
                                cb(seq);
                            }
                        }
                        Command::Write(items, screenshot, reply) => {
                            let result =
                                selection
                                    .publish(&ep, items, x11rb::CURRENT_TIME)
                                    .map(|()| {
                                        owner = ep.window;
                                        let seq = advance();
                                        cache.request(seq, owner);
                                        if screenshot {
                                            SHOT_SEQUENCE.store(seq, Ordering::Release);
                                        }
                                        seq
                                    });
                            if let Err(e) = &result {
                                tracing::warn!("X11 clipboard write: {e:#}");
                            }
                            let _ = reply.send(result.ok());
                        }
                    }
                }
            }
            event => {
                selection.event(&ep, &event)?;
            }
        }
        selection.expire(&ep);
    }
}

/// The callback forwards to winit's event proxy; it runs on the X11 worker.
pub fn listen(_hwnd: isize, on_change: impl Fn(u32) + Send + 'static) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(1);
    bridge()?.send(Command::Listen(Box::new(on_change), tx))?;
    rx.recv_timeout(Duration::from_secs(3))?;
    Ok(())
}

pub fn sequence() -> u32 {
    SEQUENCE.load(Ordering::Acquire)
}

/// A pending read must not be marked as consumed by the shared UI path.
pub fn ready(seq: u32) -> bool {
    bridge().is_ok_and(|b| b.cache.ready(seq))
}

/// Only copy a ready result. All X11 conversions run on the read worker.
pub fn read(_hwnd: isize) -> Option<WinClip> {
    bridge().ok()?.cache.read(sequence())
}

/// Request the privacy hint before user data; reject ownership races.
fn read_selection(bridge_window: u32, expected_owner: u32) -> Option<WinClip> {
    let read = || -> Result<Option<WinClip>> {
        if expected_owner == 0 || expected_owner == bridge_window {
            return Ok(None);
        }
        let mut ep = Endpoint::new()?;
        let selection = ep.atoms.clipboard;
        ep.watch(selection)?;
        let owner = ep.conn.get_selection_owner(selection)?.reply()?.owner;
        if owner != expected_owner {
            return Ok(None);
        }
        let targets = ep.convert(selection, ep.atoms.targets, 64 << 10)?;
        let Some(targets) = targets else {
            return Ok(None);
        };
        let targets = x11::atom_list(&targets);
        let secret = ep.atom("x-kde-passwordManagerHint")?;
        if targets.contains(&secret) {
            let hint = ep.convert(selection, secret, 1024)?;
            if hint.as_deref().is_none_or(formats::is_secret) {
                return Ok(None);
            }
        }
        let mut content = None;
        for name in ["text/uri-list", "x-special/gnome-copied-files"] {
            let atom = ep.atom(name)?;
            if targets.contains(&atom)
                && let Some(data) = ep.convert(selection, atom, MAX_TEXT_BYTES)?
                && let Some(files) = formats::parse_files(&data, name.starts_with("x-special"))
            {
                content = Some(WinClip::Files(files));
                break;
            }
        }
        if content.is_none() {
            let png = ep.atom("image/png")?;
            if targets.contains(&png)
                && let Some(data) = ep.convert(selection, png, MAX_IMAGE_BYTES)?
                && data.starts_with(b"\x89PNG\r\n\x1a\n")
            {
                content = Some(WinClip::Image(data));
            }
        }
        if content.is_none() {
            for name in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
                let atom = ep.atom(name)?;
                if targets.contains(&atom)
                    && let Some(data) = ep.convert(selection, atom, MAX_TEXT_BYTES)?
                    && let Ok(text) = String::from_utf8(data)
                    && !text.is_empty()
                {
                    content = Some(WinClip::Text(text));
                    break;
                }
            }
        }
        if targets.contains(&secret) {
            let hint = ep.convert(selection, secret, 1024)?;
            if hint.as_deref().is_none_or(formats::is_secret) {
                return Ok(None);
            }
        }
        ep.verify_owner(selection, owner)?;
        Ok(content)
    };
    match read() {
        Ok(content) => content,
        Err(e) => {
            tracing::debug!("X11 clipboard read: {e:#}");
            None
        }
    }
}

fn write(items: Vec<(&str, Vec<u8>)>, screenshot: bool) -> Option<u32> {
    let b = bridge().ok()?;
    let items = items
        .into_iter()
        .map(|(name, data)| b.atom(name).map(|a| (a, data)))
        .collect::<Result<Vec<_>>>()
        .ok()?;
    let (tx, rx) = mpsc::sync_channel(1);
    b.send(Command::Write(items, screenshot, tx)).ok()?;
    rx.recv_timeout(Duration::from_secs(3)).ok().flatten()
}

pub fn write_text(_hwnd: isize, text: &str) -> Option<u32> {
    if text.len() > MAX_TEXT_BYTES {
        return None;
    }
    write(
        vec![
            ("UTF8_STRING", text.as_bytes().to_vec()),
            ("text/plain;charset=utf-8", text.as_bytes().to_vec()),
            ("text/plain", text.as_bytes().to_vec()),
            ("x-kde-passwordManagerHint", b"secret".to_vec()),
        ],
        false,
    )
}

pub fn write_screenshot(_hwnd: isize, png: &[u8], w: u32, h: u32, bgra: &[u8]) -> Option<u32> {
    if w == 0
        || h == 0
        || w > i32::MAX as u32
        || h > i32::MAX as u32
        || u64::from(w) * u64::from(h) * 4 != bgra.len() as u64
        || png.len() > MAX_IMAGE_BYTES
        || !png.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return None;
    }
    write(vec![("image/png", png.to_vec())], true)
}

pub fn write_files(files: &[PathBuf]) -> Option<u32> {
    let uris = formats::file_uris(files).ok()?;
    let gnome = formats::gnome_files(&uris);
    let mut items = vec![
        ("text/uri-list", uris),
        ("x-special/gnome-copied-files", gnome),
    ];
    if let [file] = files
        && let Some(png) = formats::image_png(file)
    {
        items.push(("image/png", png));
    }
    write(items, false)
}

#[allow(dead_code)]
pub fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    formats::dib_to_png(dib)
}

pub(super) fn file_uris(files: &[PathBuf]) -> Result<Vec<u8>> {
    formats::file_uris(files)
}

pub(super) fn file_uri_path(uri: &str) -> Option<PathBuf> {
    formats::parse_uri(uri.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore = "requires an X11/XWayland DISPLAY; takes over CLIPBOARD"]
    fn x11_unresponsive_targets_owner_does_not_block_ui_or_writes() {
        let _guard = x11_test_lock();
        struct ResetListener;
        impl Drop for ResetListener {
            fn drop(&mut self) {
                let _ = listen(0, |_| {});
            }
        }
        let _listener = ResetListener;
        let owner = Endpoint::new().unwrap();
        owner
            .conn
            .set_selection_owner(owner.window, owner.atoms.clipboard, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        listen(0, move |seq| {
            let _ = tx.send(seq);
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let event = owner
                .event(Some(deadline))
                .unwrap()
                .expect("TARGETS request");
            if let Event::SelectionRequest(e) = event {
                assert_eq!(e.target, owner.atoms.targets);
                break; // Deliberately never answer this request.
            }
        }
        let start = Instant::now();
        let pending_seq = sequence();
        assert!(!ready(pending_seq));
        assert!(read(0).is_none());
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "UI waited for TARGETS"
        );

        // The selection-serving worker must also remain available while the
        // separate reader waits. Publishing invalidates the pending result.
        let start = Instant::now();
        let written_seq = write_text(0, "Lumipane async clipboard test").unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "write waited for the reader"
        );
        assert_ne!(pending_seq, written_seq);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            written_seq
        );
        assert!(ready(written_seq));
        assert!(read(0).is_none()); // Lumipane's own/private write cannot echo.
    }
}
