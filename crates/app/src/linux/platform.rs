//! X11 helpers shared by the main window and future auxiliary windows.
use anyhow::Result;
use std::sync::OnceLock;
#[path = "platform/instance.rs"]
mod instance;
use instance::Activation;
pub use instance::already_running;
use x11rb::rust_connection::RustConnection;
use x11rb::{
    connection::Connection,
    protocol::xproto::{self, AtomEnum, ClientMessageEvent, ConnectionExt, EventMask},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// A separate, thread-safe X11 connection; winit owns its own event connection.
pub fn x11() -> Result<&'static (RustConnection, usize)> {
    static X: OnceLock<Result<(RustConnection, usize), String>> = OnceLock::new();
    X.get_or_init(|| x11rb::connect(None).map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| anyhow::anyhow!("X11: {e}"))
}
pub fn atom(name: &str) -> Result<u32> {
    let (c, _) = x11()?;
    Ok(c.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

pub fn window_attributes(
    attrs: winit::window::WindowAttributes,
) -> winit::window::WindowAttributes {
    use winit::platform::x11::WindowAttributesExtX11;
    attrs
        .with_name("Lumipane", "Lumipane")
        .with_transparent(true)
}

fn activate_instance(pid: u32, activation: &Activation) -> Result<bool> {
    let (c, screen) = x11()?;
    let root = c.setup().roots[*screen].root;
    let clients = c
        .get_property(
            false,
            root,
            atom("_NET_CLIENT_LIST")?,
            AtomEnum::WINDOW,
            0,
            65536,
        )?
        .reply()?;
    if let Some(windows) = clients.value32() {
        for window in windows {
            // Windows can disappear between reading the list and their
            // properties. Verify both class and lock-holder PID, so an old
            // XID or another user's/display's Lumipane cannot be activated.
            if instance_window(c, window, pid).unwrap_or(false) {
                activate_window(c, root, window, activation)?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn instance_window(c: &RustConnection, window: u32, pid: u32) -> Result<bool> {
    let class = c
        .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)?
        .reply()?;
    if class.format != 8 || !class.value.split(|b| *b == 0).any(|s| s == b"Lumipane") {
        return Ok(false);
    }
    let process = c
        .get_property(
            false,
            window,
            atom("_NET_WM_PID")?,
            AtomEnum::CARDINAL,
            0,
            1,
        )?
        .reply()?;
    Ok(process.value32().and_then(|mut p| p.next()) == Some(pid))
}

fn activate_window(
    c: &RustConnection,
    root: u32,
    window: u32,
    activation: &Activation,
) -> Result<()> {
    use x11rb::wrapper::ConnectionExt as _;
    let startup_id = activation.startup_id();
    // Use the launcher's user-action time, never replace a stale/zero time
    // with a freshly manufactured one. Opaque tokens have no X timestamp.
    let timestamp = match startup_id.and_then(instance::startup_time) {
        Some(time) => time,
        None => server_time()?,
    };
    let source = if let Some(id) = startup_id {
        c.change_property8(
            xproto::PropMode::REPLACE,
            window,
            atom("_NET_STARTUP_ID")?,
            atom("UTF8_STRING")?,
            id.as_bytes(),
        )?
        .check()?;
        1
    } else {
        2
    };
    // ICCCM MapWindow restores iconic clients. HIDDEN is WM-owned and KWin
    // explicitly ignores requests to remove it; do not edit that property.
    c.map_window(window)?.check()?;
    c.configure_window(
        window,
        &xproto::ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE),
    )?
    .check()?;
    c.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ClientMessageEvent::new(
            32,
            window,
            atom("_NET_ACTIVE_WINDOW")?,
            [source, timestamp, 0, 0, 0],
        ),
    )?
    .check()?;
    // End the launch only after the WM has received the window's startup ID
    // and activation request. Each message owns a distinct sender XID.
    if let Some(id) = startup_id {
        finish_startup(c, root, id)?;
    }
    c.flush()?;
    tracing::debug!(
        window,
        timestamp,
        source,
        has_startup_id = startup_id.is_some(),
        "Requested existing Lumipane activation"
    );
    Ok(())
}

fn finish_startup(c: &RustConnection, root: u32, id: &str) -> Result<()> {
    let sender = c.generate_id()?;
    c.create_window(
        0,
        sender,
        root,
        0,
        0,
        1,
        1,
        0,
        xproto::WindowClass::INPUT_ONLY,
        0,
        &xproto::CreateWindowAux::new(),
    )?
    .check()?;
    let send = || -> Result<()> {
        for (index, chunk) in instance::startup_remove(id).chunks(20).enumerate() {
            let mut data = [0; 20];
            data[..chunk.len()].copy_from_slice(chunk);
            c.send_event(
                false,
                root,
                EventMask::PROPERTY_CHANGE,
                ClientMessageEvent::new(
                    8,
                    sender,
                    atom(if index == 0 {
                        "_NET_STARTUP_INFO_BEGIN"
                    } else {
                        "_NET_STARTUP_INFO"
                    })?,
                    data,
                ),
            )?
            .check()?;
        }
        Ok(())
    };
    let result = send();
    let destroy = c.destroy_window(sender)?.check();
    result?;
    destroy?;
    Ok(())
}

fn server_time() -> Result<u32> {
    use std::time::{Duration, Instant};
    use x11rb::{protocol::Event, wrapper::ConnectionExt as _};
    // Own the event queue and temporary window. Dropping this connection
    // destroys the window, including on error; never drain winit/platform events.
    let (c, screen) = x11rb::connect(None)?;
    let window = c.generate_id()?;
    c.create_window(
        0,
        window,
        c.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        xproto::WindowClass::INPUT_ONLY,
        0,
        &xproto::CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?
    .check()?;
    c.change_property8(
        xproto::PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        b"time",
    )?
    .check()?;
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        if let Some(Event::PropertyNotify(event)) = c.poll_for_event()?
            && event.window == window
            && event.time != x11rb::CURRENT_TIME
        {
            return Ok(event.time);
        }
        anyhow::ensure!(Instant::now() < deadline, "X11 server timestamp timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub fn client_screen_rect(hwnd: isize) -> Option<Rect> {
    let (c, s) = x11().ok()?;
    let g = c.get_geometry(hwnd as u32).ok()?.reply().ok()?;
    let p = c
        .translate_coordinates(hwnd as u32, c.setup().roots[*s].root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    Some(Rect {
        left: p.dst_x as i32,
        top: p.dst_y as i32,
        right: p.dst_x as i32 + g.width as i32,
        bottom: p.dst_y as i32 + g.height as i32,
    })
}

pub fn drag_window(hwnd: isize) {
    let send = || -> Result<()> {
        let (c, s) = x11()?;
        let root = c.setup().roots[*s].root;
        let p = c.query_pointer(root)?.reply()?;
        c.ungrab_pointer(x11rb::CURRENT_TIME)?;
        let event = ClientMessageEvent::new(
            32,
            hwnd as u32,
            atom("_NET_WM_MOVERESIZE")?,
            [p.root_x as u32, p.root_y as u32, 8, 1, 1],
        );
        c.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?;
        c.flush()?;
        Ok(())
    };
    if let Err(e) = send() {
        tracing::warn!("X11 window drag: {e:#}");
    }
}

pub fn work_area(hwnd: isize) -> Rect {
    let read = || -> Result<Rect> {
        use x11rb::protocol::randr::ConnectionExt as _;
        let (c, s) = x11()?;
        let root = &c.setup().roots[*s];
        let rect = client_screen_rect(hwnd).unwrap_or_default();
        let (cx, cy) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
        let mut room = Rect {
            left: 0,
            top: 0,
            right: root.width_in_pixels as i32,
            bottom: root.height_in_pixels as i32,
        };
        if let Ok(cookie) = c.randr_get_monitors(root.root, true)
            && let Ok(reply) = cookie.reply()
            && let Some(m) = reply.monitors.iter().find(|m| {
                cx >= m.x as i32
                    && cy >= m.y as i32
                    && cx < m.x as i32 + m.width as i32
                    && cy < m.y as i32 + m.height as i32
            })
        {
            room = Rect {
                left: m.x as i32,
                top: m.y as i32,
                right: m.x as i32 + m.width as i32,
                bottom: m.y as i32 + m.height as i32,
            };
        }
        let desktop = c
            .get_property(
                false,
                root.root,
                atom("_NET_CURRENT_DESKTOP")?,
                AtomEnum::CARDINAL,
                0,
                1,
            )?
            .reply()?
            .value32()
            .and_then(|mut v| v.next())
            .unwrap_or(0);
        let prop = c
            .get_property(
                false,
                root.root,
                atom("_NET_WORKAREA")?,
                AtomEnum::CARDINAL,
                desktop * 4,
                4,
            )?
            .reply()?;
        if let Some(v) = prop.value32() {
            let v: Vec<u32> = v.collect();
            if v.len() == 4 {
                let area = Rect {
                    left: v[0] as i32,
                    top: v[1] as i32,
                    right: (v[0] as i32).saturating_add(v[2] as i32),
                    bottom: (v[1] as i32).saturating_add(v[3] as i32),
                };
                room = intersection(room, area).unwrap_or(room);
            }
        }
        Ok(room)
    };
    read().unwrap_or_default()
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let r = Rect {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// Fallback for Vulkan surfaces without alpha. Called only on geometry changes.
pub fn set_shape(hwnd: isize, rects: &[xproto::Rectangle]) -> Result<()> {
    use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
    let (c, _) = x11()?;
    c.shape_rectangles(
        SO::SET,
        SK::BOUNDING,
        xproto::ClipOrdering::UNSORTED,
        hwnd as u32,
        0,
        0,
        rects,
    )?
    .check()?;
    c.flush()?;
    Ok(())
}

pub fn read_back(pic: &video::DecodedPicture, w: u32, h: u32) -> Result<crate::record::Nv12> {
    anyhow::ensure!(
        w <= pic.width && h <= pic.height && w.is_multiple_of(2) && h.is_multiple_of(2),
        "invalid NV12 crop"
    );
    let mut data = Vec::with_capacity((w * h * 3 / 2) as usize);
    for row in pic.y.chunks_exact(pic.tex_width as usize).take(h as usize) {
        data.extend_from_slice(&row[..w as usize]);
    }
    for row in pic
        .uv
        .chunks_exact(pic.tex_width.div_ceil(2) as usize * 2)
        .take(h as usize / 2)
    {
        data.extend_from_slice(&row[..w as usize]);
    }
    Ok(crate::record::Nv12 {
        data,
        width: w,
        height: h,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use instance::{Instance, acquire_instance};

    /// winit 0.30 queues DestroyWindow without flushing, and its X11 connection
    /// is process-global. Flush/fence that same display, not platform::x11().
    /// The event loop keeps the native display alive throughout this call.
    pub(crate) fn sync_winit(event_loop: &winit::event_loop::EventLoop<()>) -> Result<()> {
        use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
        #[link(name = "X11")]
        unsafe extern "C" {
            fn XSync(display: *mut std::ffi::c_void, discard: std::ffi::c_int) -> std::ffi::c_int;
        }
        let RawDisplayHandle::Xlib(handle) = event_loop.display_handle()?.as_raw() else {
            anyhow::bail!("test cleanup requires winit's Xlib display");
        };
        let display = handle
            .display
            .ok_or_else(|| anyhow::anyhow!("null Xlib display"))?;
        // SAFETY: display belongs to the borrowed, live X11 event loop. XSync
        // flushes the shared Xlib/XCB connection and fences queued destruction;
        // discard=false preserves backend events. No display ownership transfer.
        unsafe {
            XSync(display.as_ptr(), 0);
        }
        Ok(())
    }

    /// Declare before the winit Window/GPU resources: it runs after their Drop,
    /// including when setup returns an error or a pixel assertion panics.
    pub(crate) struct WinitFlush<'a>(pub(crate) &'a winit::event_loop::EventLoop<()>);

    impl Drop for WinitFlush<'_> {
        fn drop(&mut self) {
            if let Err(error) = sync_winit(self.0) {
                eprintln!("X11 TEST cleanup: winit display sync failed: {error:#}");
            }
        }
    }

    pub(crate) fn trace_window(c: &RustConnection, window: u32, role: &str) {
        let thread = std::thread::current();
        let name = c
            .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 128)
            .ok()
            .and_then(|r| r.reply().ok())
            .map(|r| r.value)
            .unwrap_or_default();
        eprintln!(
            "X11 TEST {}: {role}: xid={window:#x} ({window}), name={:?}",
            thread.name().unwrap_or("unnamed"),
            String::from_utf8_lossy(&name)
        );
    }

    pub(crate) fn window_destroyed(c: &RustConnection, window: u32, role: &str) -> Result<()> {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match c.get_geometry(window)?.reply() {
                Err(x11rb::errors::ReplyError::X11Error(e))
                    if e.error_kind == x11rb::protocol::ErrorKind::Window
                        || e.error_kind == x11rb::protocol::ErrorKind::Drawable =>
                {
                    eprintln!("X11 TEST {role}: destroyed xid={window:#x} ({window})");
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
                Ok(_) => {}
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "X11 TEST {role}: leaked window xid={window:#x} ({window}) after Drop/flush"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Only for raw fixture windows. Production/winit-owned windows must be
    /// observed with window_destroyed instead, so this cannot mask their leak.
    pub(crate) struct TestWindow<'a> {
        c: &'a RustConnection,
        window: u32,
        role: &'static str,
    }

    impl<'a> TestWindow<'a> {
        pub(crate) fn new(c: &'a RustConnection, window: u32, role: &'static str) -> Self {
            trace_window(c, window, role);
            Self { c, window, role }
        }
    }

    impl Drop for TestWindow<'_> {
        fn drop(&mut self) {
            let cleanup = || -> Result<()> {
                self.c.destroy_window(self.window)?.check()?;
                self.c.flush()?;
                window_destroyed(self.c, self.window, self.role)
            };
            if let Err(error) = cleanup() {
                eprintln!(
                    "X11 TEST {}: cleanup failed for xid={:#x}: {error:#}",
                    self.role, self.window
                );
            }
        }
    }

    fn lock_path() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "lumipane-instance-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    #[test]
    fn instance_lock_replaces_stale_metadata_and_rejects_invalid_live_metadata() {
        let path = lock_path();
        std::fs::write(&path, b"stale XID and PID").unwrap();
        let Instance::Acquired(first) = acquire_instance(&path).unwrap() else {
            panic!("stale metadata must not prevent acquiring an unlocked file");
        };
        assert!(matches!(
            acquire_instance(&path).unwrap(),
            Instance::Running(Some(pid)) if pid == std::process::id()
        ));
        std::fs::write(&path, b"invalid").unwrap();
        assert!(matches!(
            acquire_instance(&path).unwrap(),
            Instance::Running(None)
        ));
        drop(first);
        let Instance::Acquired(next) = acquire_instance(&path).unwrap() else {
            panic!("closing the holder must release the lock");
        };
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            std::process::id().to_string()
        );
        drop(next);
        std::fs::remove_file(path).unwrap();
    }

    /// XWayland may not expose DPMS. Unknown is deliberately not treated as off.
    fn display_powered_off(c: &RustConnection) -> Result<Option<bool>> {
        use x11rb::{connection::RequestConnection, errors::ParseError, x11_utils::TryParse};
        struct Info(bool);
        impl TryParse for Info {
            fn try_parse(bytes: &[u8]) -> std::result::Result<(Self, &[u8]), ParseError> {
                let reply = bytes.get(..32).ok_or(ParseError::InsufficientData)?;
                let level = u16::from_ne_bytes([reply[8], reply[9]]);
                if reply[0] != 1 || reply[4..8] != [0; 4] || level > 3 || reply[10] > 1 {
                    return Err(ParseError::InvalidValue);
                }
                Ok((Info(reply[10] == 1 && level != 0), &bytes[32..]))
            }
        }
        let extension = c.query_extension(b"DPMS")?.reply()?;
        if !extension.present {
            return Ok(None);
        }
        // DPMS Info, minor opcode 7, request length 1 (four bytes).
        let length = 1u16.to_ne_bytes();
        let request = [extension.major_opcode, 7, length[0], length[1]];
        let reply = c
            .send_request_with_reply::<Info>(&[std::io::IoSlice::new(&request)], vec![])?
            .reply()?;
        Ok(Some(reply.0))
    }

    #[test]
    #[ignore = "requires an X11/XWayland DISPLAY and an EWMH window manager; changes focus"]
    fn x11_second_instance_restores_and_activates_matching_window() {
        second_instance_activation(Activation::default());
    }

    #[test]
    #[ignore = "requires active KWin/XWayland, Unix IPC and a fresh launcher DESKTOP_STARTUP_ID or XDG_ACTIVATION_TOKEN; changes focus"]
    fn kwin_second_instance_forwards_startup_id_and_activates() {
        let activation = Activation::from_env();
        assert!(
            activation.startup_id().is_some(),
            "Launch this test with a fresh startup ID/token supplied by Plasma; a fabricated ID does not prove user intent"
        );
        second_instance_activation(activation);
    }

    /// Test-only retry policy. Each attempt still goes through the real IPC and
    /// production activation handler; a persistent WM refusal remains a failure.
    fn retry_activation(
        mut request: impl FnMut() -> Result<()>,
        mut verify: impl FnMut(std::time::Duration) -> bool,
    ) -> Result<bool> {
        for millis in [650, 650, 700] {
            request()?;
            if verify(std::time::Duration::from_millis(millis)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[test]
    fn activation_retry_recovers_but_preserves_refusal_and_ipc_errors() {
        use std::{cell::Cell, time::Duration};
        for success_on in [Some(1), Some(2), Some(3), None] {
            let attempts = Cell::new(0);
            let mut budget = Duration::ZERO;
            let activated = retry_activation(
                || {
                    attempts.set(attempts.get() + 1);
                    Ok(())
                },
                |wait| {
                    budget += wait;
                    Some(attempts.get()) == success_on
                },
            )
            .unwrap();
            assert_eq!(activated, success_on.is_some());
            assert_eq!(attempts.get(), success_on.unwrap_or(3));
            assert!(budget <= Duration::from_secs(2));
            if success_on.is_none() {
                assert_eq!(budget, Duration::from_secs(2));
            }
        }
        let result = retry_activation(
            || anyhow::bail!("IPC disconnected"),
            |_| panic!("must not hide an IPC error by waiting or retrying"),
        );
        assert!(result.unwrap_err().to_string().contains("IPC disconnected"));
    }

    fn second_instance_activation(activation: Activation) {
        use std::time::{Duration, Instant};
        use x11rb::{protocol::xproto::*, wrapper::ConnectionExt as _};

        let (c, screen) = x11rb::connect(None).unwrap();
        let root = &c.setup().roots[screen];
        let wait_for = |timeout, condition: &dyn Fn() -> bool| {
            let deadline = Instant::now() + timeout;
            while !condition() {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            true
        };
        let wait = |condition: &dyn Fn() -> bool| wait_for(Duration::from_secs(5), condition);
        let property = |window, name: &str| {
            c.get_property(false, window, atom(name).unwrap(), AtomEnum::ANY, 0, 65536)
                .unwrap()
                .reply()
                .unwrap()
                .value32()
                .map(|v| v.collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let matching = || {
            property(root.root, "_NET_CLIENT_LIST")
                .into_iter()
                .filter(|&w| instance_window(&c, w, std::process::id()).unwrap_or(false))
                .collect::<Vec<_>>()
        };
        // Let the WM retire destroyed clients from earlier serial tests. Never
        // destroy somebody else's window to make a test pass.
        let clean = wait(&|| matching().is_empty());
        if !clean {
            for window in matching() {
                trace_window(&c, window, "left over before activation fixture");
            }
        }
        assert!(
            clean,
            "previous tests left matching Lumipane windows: {:?}",
            matching()
        );
        let window = c.generate_id().unwrap();
        c.create_window(
            root.root_depth,
            window,
            root.root,
            100,
            100,
            180,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            root.root_visual,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        let window_guard = TestWindow::new(&c, window, "activation fixture");
        let timestamp = server_time().unwrap();
        // This ID identifies only the synthetic fixture's initial map. It is
        // not a launcher authorization token. The default forwarding test
        // continues to exercise source=2; the KWin test forwards its real token.
        let fixture_startup_id = format!(
            "lumipane-test-{}-{window}_TIME{timestamp}",
            std::process::id()
        );
        c.change_property8(
            PropMode::REPLACE,
            window,
            atom("_NET_STARTUP_ID").unwrap(),
            atom("UTF8_STRING").unwrap(),
            fixture_startup_id.as_bytes(),
        )
        .unwrap()
        .check()
        .unwrap();
        let refresh_user_time = || -> Result<()> {
            c.change_property32(
                PropMode::REPLACE,
                window,
                atom("_NET_WM_USER_TIME")?,
                AtomEnum::CARDINAL,
                &[server_time()?],
            )?
            .check()?;
            Ok(())
        };
        refresh_user_time().unwrap();
        c.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"Lumipane\0Lumipane\0",
        )
        .unwrap()
        .check()
        .unwrap();
        c.change_property32(
            PropMode::REPLACE,
            window,
            atom("_NET_WM_PID").unwrap(),
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )
        .unwrap()
        .check()
        .unwrap();
        c.map_window(window).unwrap().check().unwrap();
        c.flush().unwrap();
        assert!(
            wait(&|| property(root.root, "_NET_CLIENT_LIST").contains(&window)),
            "WM did not manage the test window (_NET_CLIENT_LIST); requires an EWMH WM"
        );
        assert_eq!(
            matching(),
            [window],
            "activation target must be unambiguous"
        );
        assert!(instance_window(&c, window, std::process::id()).unwrap());
        assert!(!instance_window(&c, window, std::process::id().wrapping_add(1)).unwrap());
        c.send_event(
            false,
            root.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            ClientMessageEvent::new(
                32,
                window,
                atom("WM_CHANGE_STATE").unwrap(),
                [3, 0, 0, 0, 0],
            ),
        )
        .unwrap();
        c.flush().unwrap();
        assert!(
            wait(&|| property(window, "WM_STATE").first() == Some(&3)),
            "WM did not minimize the test window: WM_STATE={:?}, _NET_WM_STATE={:?}",
            property(window, "WM_STATE"),
            property(window, "_NET_WM_STATE")
        );

        let dir = lock_path();
        std::fs::create_dir(&dir).unwrap();
        struct DirectoryGuard(std::path::PathBuf);
        impl Drop for DirectoryGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir_guard = DirectoryGuard(dir.clone());
        let path = dir.join("instance.lock");
        let Instance::Acquired(holder) = acquire_instance(&path).unwrap() else {
            panic!("new lock")
        };
        let Instance::Running(Some(pid)) = acquire_instance(&path).unwrap() else {
            panic!("second instance")
        };
        let server = instance::test_server(&dir, &holder).unwrap();
        let activated = retry_activation(
            || {
                refresh_user_time()?;
                instance::forward(&dir, Some(pid), &activation)
            },
            |timeout| {
                wait_for(timeout, &|| {
                    property(root.root, "_NET_ACTIVE_WINDOW").first() == Some(&window)
                        && property(window, "WM_STATE").first() == Some(&1)
                })
            },
        )
        .unwrap();
        if let Some(id) = activation.startup_id() {
            let applied = c
                .get_property(
                    false,
                    window,
                    atom("_NET_STARTUP_ID").unwrap(),
                    atom("UTF8_STRING").unwrap(),
                    0,
                    4096,
                )
                .unwrap()
                .reply()
                .unwrap();
            assert!(
                applied.format == 8 && applied.value == id.as_bytes(),
                "The lock owner did not apply the forwarded startup ID to its window"
            );
        }
        let wm_state = property(window, "WM_STATE");
        let net_state = property(window, "_NET_WM_STATE");
        let active = property(root.root, "_NET_ACTIVE_WINDOW");
        let display_off = display_powered_off(&c).unwrap();
        let confirmed_off = display_off == Some(true)
            || std::env::var("MIRROR_TEST_DISPLAY_OFF").as_deref() == Ok("1");
        if !activated && confirmed_off {
            eprintln!(
                "SKIP: activation cannot be verified with a confirmed off display; DPMS={display_off:?}, WM_STATE={wm_state:?}, _NET_WM_STATE={net_state:?}, active={active:?}"
            );
        } else {
            assert!(
                activated,
                "WM refused restore/activation (startup-id={}, launch-time={:?}): target={window:#x}, WM_STATE={wm_state:?}, _NET_WM_STATE={net_state:?}, active={active:?}, DPMS={display_off:?}. This is a failure on an active desktop; if DPMS is hidden by XWayland, set MIRROR_TEST_DISPLAY_OFF=1 only when the display is independently confirmed off.",
                activation.startup_id().is_some(),
                activation.startup_id().and_then(instance::startup_time)
            );
        }
        drop(window_guard);
        assert!(
            wait(&|| !property(root.root, "_NET_CLIENT_LIST").contains(&window)),
            "WM retained the destroyed fixture window"
        );
        // An XID that no longer exists must never be trusted.
        assert!(instance_window(&c, window, pid).is_err());
        assert!(!activate_instance(pid, &Activation::default()).unwrap());
        drop(server);
        drop(holder);
        std::fs::remove_dir_all(dir).unwrap();
        drop(dir_guard);
    }

    #[test]
    fn work_area_intersection_keeps_negative_monitor_origins() {
        let monitor = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert_eq!(
            intersection(
                monitor,
                Rect {
                    left: -1920,
                    top: 30,
                    right: 3840,
                    bottom: 1080
                }
            )
            .unwrap()
            .top,
            30
        );
        assert!(
            intersection(
                monitor,
                Rect {
                    left: 0,
                    top: 0,
                    right: 100,
                    bottom: 100
                }
            )
            .is_none()
        );
    }
    #[test]
    fn crop_uses_both_plane_strides() {
        let pic = video::DecodedPicture {
            y: (0..24).collect(),
            uv: (24..36).collect(),
            width: 6,
            height: 4,
            tex_width: 6,
            tex_height: 4,
            colour: Default::default(),
        };
        let p = read_back(&pic, 4, 2).unwrap();
        assert_eq!(p.data, [0, 1, 2, 3, 6, 7, 8, 9, 24, 25, 26, 27]);
    }
}
