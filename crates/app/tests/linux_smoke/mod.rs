//! Shared X11 and process helpers. Every session owns its process groups,
//! sandbox directories, logs and X connection; Drop cleans up after panics too.
mod pixels;

use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
    fs::{self, File, Permissions},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        xproto::{
            self, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState, Window,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

const POLL: Duration = Duration::from_millis(50);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

fn signal(pid: i32, number: i32) -> Result<()> {
    // SAFETY: kill accepts integer PID/signal arguments; groups are created by
    // this harness. Never signal a discovered global Lumipane process.
    let result = unsafe { kill(pid, number) };
    if result == -1 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Result<Self> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        // Keep below sockaddr_un's 108-byte path limit even with long TMPDIR.
        let directory = PathBuf::from(format!(
            "/tmp/lumipane-v1-{}-{}-{:x}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&directory).context("create exclusive test sandbox")?;
        let sandbox = Self(directory);
        fs::set_permissions(&sandbox.0, Permissions::from_mode(0o700))?;
        for name in ["config", "data", "state", "runtime", "cache"] {
            let path = sandbox.0.join(name);
            fs::create_dir(&path)?;
            fs::set_permissions(path, Permissions::from_mode(0o700))?;
        }
        Ok(sandbox)
    }

    fn command(&self, executable: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(executable);
        for (variable, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "runtime"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            command.env(variable, self.0.join(directory));
        }
        // Preserve DISPLAY/XAUTHORITY and the real font/GPU configuration.
        // Suppress inherited application overrides and activation timestamps.
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("MIRROR_") {
                command.env_remove(key);
            }
        }
        command
            .env(
                "USBMUXD_SOCKET_ADDRESS",
                format!("UNIX:{}", self.0.join("absent-usbmuxd.sock").display()),
            )
            .env("WINIT_UNIX_BACKEND", "x11")
            .env("RUST_LOG", "info")
            .env("NO_COLOR", "1")
            .env_remove("DESKTOP_STARTUP_ID")
            .env_remove("XDG_ACTIVATION_TOKEN")
            .stdin(Stdio::null())
            .process_group(0);
        command
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Process {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}
impl Process {
    fn spawn(mut command: Command, directory: &Path, label: &str) -> Result<Self> {
        let stdout = directory.join(format!("{label}.stdout"));
        let stderr = directory.join(format!("{label}.stderr"));
        let child = command
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?)
            .spawn()
            .with_context(|| format!("spawn {label}"))?;
        Ok(Self {
            child,
            stdout,
            stderr,
        })
    }
    fn wait(&mut self, timeout: Duration) -> Result<ExitStatus> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            ensure!(
                start.elapsed() < timeout,
                "PID {} did not exit within {timeout:?}",
                self.child.id()
            );
            thread::sleep(POLL);
        }
    }
    fn logs(&self) {
        for (name, path) in [("stdout", &self.stdout), ("stderr", &self.stderr)] {
            let text = fs::read_to_string(path).unwrap_or_default();
            // Avoid flooding CI with an unbounded driver log; retain its tail.
            let start = text.len().saturating_sub(64 * 1024);
            let start = (start..=text.len())
                .find(|i| text.is_char_boundary(*i))
                .unwrap();
            eprintln!("PID {} {name}:\n{}", self.child.id(), &text[start..]);
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        // The leader may have exited while leaving descendants in its group.
        let _ = signal(-(self.child.id() as i32), 9);
        let _ = self.child.wait();
    }
}

#[derive(Debug, Clone)]
struct XWindow {
    id: Window,
    parent: Window,
    pid: Option<u32>,
    transient: Option<Window>,
    class: Vec<u8>,
    title: String,
    mapped: bool,
}

pub(super) struct Desktop {
    connection: RustConnection,
    screen: usize,
}
impl Desktop {
    fn root(&self) -> Window {
        self.connection.setup().roots[self.screen].root
    }
    fn atom(&self, name: &str) -> Result<u32> {
        Ok(self
            .connection
            .intern_atom(false, name.as_bytes())?
            .reply()?
            .atom)
    }
    fn property(
        &self,
        window: Window,
        name: &str,
        ty: AtomEnum,
    ) -> Result<xproto::GetPropertyReply> {
        Ok(self
            .connection
            .get_property(false, window, self.atom(name)?, ty, 0, 16384)?
            .reply()?)
    }
    fn number(&self, window: Window, name: &str, ty: AtomEnum) -> Option<u32> {
        self.property(window, name, ty).ok()?.value32()?.next()
    }
    fn windows(&self) -> Result<Vec<XWindow>> {
        // KDE reparents managed clients under decoration/frame windows.
        let mut todo = vec![self.root()];
        let mut seen = BTreeSet::new();
        let mut windows = Vec::new();
        while let Some(parent) = todo.pop() {
            if !seen.insert(parent) {
                continue;
            }
            let Ok(cookie) = self.connection.query_tree(parent) else {
                continue;
            };
            let Ok(tree) = cookie.reply() else { continue };
            for id in tree.children {
                todo.push(id);
                let Ok(attrs) = self.connection.get_window_attributes(id)?.reply() else {
                    continue;
                };
                let title = self
                    .property(id, "_NET_WM_NAME", AtomEnum::ANY)
                    .ok()
                    .filter(|r| !r.value.is_empty())
                    .or_else(|| self.property(id, "WM_NAME", AtomEnum::ANY).ok())
                    .map(|r| String::from_utf8_lossy(&r.value).into_owned())
                    .unwrap_or_default();
                windows.push(XWindow {
                    id,
                    parent,
                    pid: self.number(id, "_NET_WM_PID", AtomEnum::CARDINAL),
                    transient: self.number(id, "WM_TRANSIENT_FOR", AtomEnum::WINDOW),
                    class: self
                        .property(id, "WM_CLASS", AtomEnum::STRING)
                        .map(|r| r.value)
                        .unwrap_or_default(),
                    title,
                    mapped: attrs.map_state == MapState::VIEWABLE,
                });
            }
        }
        Ok(windows)
    }
    fn geometry(&self, window: Window) -> Result<(i32, i32, u32, u32)> {
        let geometry = self.connection.get_geometry(window)?.reply()?;
        let at = self
            .connection
            .translate_coordinates(window, self.root(), 0, 0)?
            .reply()?;
        Ok((
            i32::from(at.dst_x),
            i32::from(at.dst_y),
            u32::from(geometry.width),
            u32::from(geometry.height),
        ))
    }
    fn dump(&self) {
        eprintln!(
            "X11 window tree (DISPLAY={:?}):",
            std::env::var_os("DISPLAY")
        );
        match self.windows() {
            Ok(windows) => {
                for w in windows {
                    eprintln!(
                        "  xid={:#x} parent={:#x} pid={:?} transient={:?} mapped={} class={:?} title={:?} geometry={:?}",
                        w.id,
                        w.parent,
                        w.pid,
                        w.transient,
                        w.mapped,
                        String::from_utf8_lossy(&w.class),
                        w.title,
                        self.geometry(w.id)
                    );
                }
            }
            Err(error) => eprintln!("  tree unavailable: {error:#}"),
        }
    }
    fn send(&self, target: Window, name: &str, data: [u32; 5], root: bool) -> Result<()> {
        let event = ClientMessageEvent::new(32, target, self.atom(name)?, data);
        self.connection
            .send_event(
                false,
                if root { self.root() } else { target },
                if root {
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY
                } else {
                    EventMask::NO_EVENT
                },
                event,
            )?
            .check()?;
        self.connection.flush()?;
        Ok(())
    }
    fn work_area(&self, window: Window) -> Result<(i32, i32, u32, u32)> {
        let (x, y, w, h) = self.geometry(window)?;
        let (cx, cy) = (x + w as i32 / 2, y + h as i32 / 2);
        let screen = &self.connection.setup().roots[self.screen];
        let mut room = (
            0,
            0,
            u32::from(screen.width_in_pixels),
            u32::from(screen.height_in_pixels),
        );
        if let Ok(cookie) = self.connection.randr_get_monitors(self.root(), true)
            && let Ok(reply) = cookie.reply()
            && let Some(m) = reply.monitors.iter().find(|m| {
                cx >= i32::from(m.x)
                    && cy >= i32::from(m.y)
                    && cx < i32::from(m.x) + i32::from(m.width)
                    && cy < i32::from(m.y) + i32::from(m.height)
            })
        {
            room = (
                i32::from(m.x),
                i32::from(m.y),
                u32::from(m.width),
                u32::from(m.height),
            );
        }
        let desktop = self
            .number(self.root(), "_NET_CURRENT_DESKTOP", AtomEnum::CARDINAL)
            .unwrap_or(0) as usize;
        if let Some(values) = self
            .property(self.root(), "_NET_WORKAREA", AtomEnum::CARDINAL)?
            .value32()
        {
            let values: Vec<_> = values.collect();
            if let Some(v) = values.get(desktop * 4..desktop * 4 + 4) {
                let left = room.0.max(v[0] as i32);
                let top = room.1.max(v[1] as i32);
                let right = (room.0 + room.2 as i32).min((v[0] as i32).saturating_add(v[2] as i32));
                let bottom =
                    (room.1 + room.3 as i32).min((v[1] as i32).saturating_add(v[3] as i32));
                if right > left && bottom > top {
                    room = (left, top, (right - left) as u32, (bottom - top) as u32);
                }
            }
        }
        Ok(room)
    }
}

pub(super) struct Session {
    desktop: Desktop,
    processes: Vec<Process>, // dropped before the sandbox/logs
    sandbox: Sandbox,
    window: Window,
    owned: BTreeSet<Window>,
    exited: bool,
    page_size: Option<u64>,
}

pub(super) fn smoke(body: impl FnOnce(&mut Session) -> Result<()>) {
    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        eprintln!(
            "SKIP real X11 desktop: DISPLAY is unset; run in KDE/XWayland with DISPLAY=:0 and --test-threads=1"
        );
        return;
    }
    let (connection, screen) = x11rb::connect(None).unwrap_or_else(|error| {
        panic!("real X11 desktop: cannot connect to DISPLAY={:?}: {error}; check XWayland and XAUTHORITY", std::env::var_os("DISPLAY"))
    });
    let mut session = Session {
        desktop: Desktop { connection, screen },
        processes: Vec::new(),
        sandbox: Sandbox::new().expect("create isolated XDG directories"),
        window: 0,
        owned: BTreeSet::new(),
        exited: false,
        page_size: None,
    };
    let result = session
        .start()
        .and_then(|()| body(&mut session))
        .and_then(|()| session.close());
    if let Err(error) = result {
        panic!("Linux smoke failed: {error:#}");
    }
}

impl Session {
    fn pid(&self) -> u32 {
        self.processes[0].child.id()
    }
    fn app_command(&self) -> Command {
        let mut command = self.sandbox.command(env!("CARGO_BIN_EXE_Lumipane"));
        command.args(["--console", "--no-wifi", "--no-auto-ddi", "--rctl", "off"]);
        command
    }
    fn start(&mut self) -> Result<()> {
        let start = Instant::now();
        let process = Process::spawn(self.app_command(), &self.sandbox.0, "main")?;
        self.processes.push(process);
        loop {
            self.alive()?;
            let windows = self.desktop.windows()?;
            if let Some(w) = windows.iter().find(|w| {
                w.pid == Some(self.pid())
                    && w.transient.is_none()
                    && w.mapped
                    && w.class == b"Lumipane\0Lumipane\0"
            }) {
                ensure!(
                    start.elapsed() <= START_TIMEOUT,
                    "Lumipane window was first observed after the 10s startup deadline"
                );
                // Require the EWMH title itself, not only the legacy WM_NAME.
                let title = self.desktop.property(w.id, "_NET_WM_NAME", AtomEnum::ANY)?;
                ensure!(
                    title.format == 8 && title.value == b"Lumipane",
                    "unexpected _NET_WM_NAME: {:?}",
                    title.value
                );
                self.window = w.id;
                self.remember_windows()?;
                eprintln!(
                    "Lumipane PID={} xid={:#x} mapped after {:?}; isolated XDG={}",
                    self.pid(),
                    self.window,
                    start.elapsed(),
                    self.sandbox.0.display()
                );
                // Mapping precedes Vulkan/audio/device initialization. Wait for
                // the real device loop before injecting keys or measuring idle.
                loop {
                    self.alive()?;
                    let stdout = fs::read_to_string(&self.processes[0].stdout)?;
                    let stderr = fs::read_to_string(&self.processes[0].stderr)?;
                    if stdout.contains("cannot reach usbmuxd")
                        || stderr.contains("cannot reach usbmuxd")
                    {
                        return Ok(());
                    }
                    ensure!(
                        start.elapsed() < START_TIMEOUT,
                        "mapped window never reached usbmuxd-unreachable welcome state within 10s"
                    );
                    thread::sleep(POLL);
                }
            }
            ensure!(
                start.elapsed() < START_TIMEOUT,
                "no mapped top-level WM_CLASS=Lumipane window with _NET_WM_PID={} in 10s",
                self.pid()
            );
            thread::sleep(POLL);
        }
    }
    fn alive(&mut self) -> Result<()> {
        ensure!(
            self.processes[0].child.try_wait()?.is_none(),
            "Lumipane PID {} exited before assertion",
            self.pid()
        );
        Ok(())
    }
    pub(super) fn pause_alive(&mut self, duration: Duration) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < duration {
            self.alive()?;
            thread::sleep(POLL);
        }
        Ok(())
    }
    fn remember_windows(&mut self) -> Result<Vec<XWindow>> {
        let windows = self.desktop.windows()?;
        loop {
            let count = self.owned.len();
            for w in &windows {
                if w.pid == Some(self.pid())
                    || w.transient.is_some_and(|id| self.owned.contains(&id))
                {
                    self.owned.insert(w.id);
                }
            }
            if count == self.owned.len() {
                break;
            }
        }
        Ok(windows)
    }
    pub(super) fn check_geometry(&mut self) -> Result<()> {
        // Let the asynchronous X11 resize and KDE placement settle.
        self.pause_alive(Duration::from_millis(500))?;
        let room = self.desktop.work_area(self.window)?;
        let actual = self.desktop.geometry(self.window)?;
        let expected = pixels::expected_size((room.2, room.3))?;
        eprintln!(
            "work area={room:?}; actual={actual:?}; expected size={expected:?} (main.rs SIZES[DEFAULT_SIZE], sharp ratios)"
        );
        ensure!(
            actual.2.abs_diff(expected.0) <= 2 && actual.3.abs_diff(expected.1) <= 2,
            "client size {:?} differs from expected {expected:?}",
            (actual.2, actual.3)
        );
        ensure!(
            actual.0 >= room.0
                && actual.1 >= room.1
                && actual.0 + actual.2 as i32 <= room.0 + room.2 as i32
                && actual.1 + actual.3 as i32 <= room.1 + room.3 as i32,
            "window {actual:?} is outside monitor work area {room:?}"
        );
        Ok(())
    }
    pub(super) fn terminate(&mut self) -> Result<()> {
        self.remember_windows()?;
        signal(self.pid() as i32, 15)
    }
    pub(super) fn close(&mut self) -> Result<()> {
        if self.exited {
            return Ok(());
        }
        self.remember_windows()?;
        self.desktop.send(
            self.window,
            "WM_PROTOCOLS",
            [
                self.desktop.atom("WM_DELETE_WINDOW")?,
                x11rb::CURRENT_TIME,
                0,
                0,
                0,
            ],
            false,
        )?;
        self.check_exit()
    }
    pub(super) fn check_exit(&mut self) -> Result<()> {
        let status = self.processes[0].wait(EXIT_TIMEOUT)?;
        // Check leaks even on a signal exit so the report shows both defects.
        let start = Instant::now();
        let leaks = loop {
            let windows = self.desktop.windows()?;
            let left: Vec<_> = windows
                .iter()
                .filter(|w| self.owned.contains(&w.id) || w.pid == Some(self.pid()))
                .map(|w| w.id)
                .collect();
            let children = group_members(self.pid())?;
            let sockets = sockets_under(&self.sandbox.0)?;
            if (left.is_empty() && children.is_empty() && sockets.is_empty())
                || start.elapsed() >= Duration::from_secs(1)
            {
                break (left, children, sockets);
            }
            thread::sleep(POLL);
        };
        self.exited = true;
        ensure!(
            status.code() == Some(0)
                && leaks.0.is_empty()
                && leaks.1.is_empty()
                && leaks.2.is_empty(),
            "expected exit=0 and no leaks; status={status}; X windows={:?}; process-group members={:?}; IPC sockets={:?}",
            leaks.0,
            leaks.1,
            leaks.2
        );
        Ok(())
    }
    pub(super) fn check_second_instance(&mut self) -> Result<()> {
        self.pause_alive(Duration::from_millis(500))?;
        let before: BTreeSet<_> = self.remember_windows()?.iter().map(|w| w.id).collect();
        let second = Process::spawn(self.app_command(), &self.sandbox.0, "second")?;
        let second_pid = second.child.id();
        self.processes.push(second);
        let start = Instant::now();
        loop {
            self.alive()?;
            let windows = self.desktop.windows()?;
            ensure!(
                !windows.iter().any(|w| w.pid == Some(second_pid)
                    || (!before.contains(&w.id) && w.class == b"Lumipane\0Lumipane\0")),
                "second instance created an X window"
            );
            if let Some(status) = self.processes[1].child.try_wait()? {
                ensure!(status.code() == Some(0), "second instance status={status}");
                break;
            }
            ensure!(
                start.elapsed() < EXIT_TIMEOUT,
                "second instance did not exit within 5s"
            );
            thread::sleep(Duration::from_millis(10));
        }
        ensure!(
            group_members(second_pid)?.is_empty(),
            "second instance left descendants"
        );
        self.pause_alive(Duration::from_millis(300))?;
        let after = self.desktop.windows()?;
        ensure!(
            after.iter().any(|w| w.id == self.window && w.mapped),
            "first instance lost its window"
        );
        ensure!(
            !after.iter().any(|w| w.pid == Some(second_pid)),
            "second instance left a window"
        );
        // The second copy must not remove the first copy's IPC endpoint.
        ensure!(
            self.sandbox.0.join("data/Lumipane/instance.sock").exists(),
            "second instance removed owner's activation socket"
        );
        eprintln!(
            "second PID={second_pid} exited in {:?}; first PID={} remains mapped",
            start.elapsed(),
            self.pid()
        );
        Ok(())
    }
    pub(super) fn usage(&mut self) -> Result<Usage> {
        self.alive()?;
        let page_size = match self.page_size {
            Some(value) => value,
            None => {
                let value = getconf("PAGESIZE")?;
                self.page_size = Some(value);
                value
            }
        };
        parse_stat(
            &fs::read_to_string(format!("/proc/{}/stat", self.pid()))?,
            page_size,
        )
    }
    pub(super) fn check_panel(&mut self) -> Result<()> {
        if !self
            .desktop
            .connection
            .query_extension(b"XTEST")?
            .reply()?
            .present
        {
            eprintln!("SKIP Ctrl+F10: X server has no XTEST extension (xdotool also needs it)");
            return Ok(());
        }
        self.desktop.connection.xtest_get_version(2, 2)?.reply()?;
        self.desktop.send(
            self.window,
            "_NET_ACTIVE_WINDOW",
            [2, x11rb::CURRENT_TIME, 0, 0, 0],
            true,
        )?;
        let start = Instant::now();
        while self
            .desktop
            .number(self.desktop.root(), "_NET_ACTIVE_WINDOW", AtomEnum::WINDOW)
            != Some(self.window)
            || self.desktop.connection.get_input_focus()?.reply()?.focus != self.window
        {
            self.alive()?;
            ensure!(
                start.elapsed() < Duration::from_secs(3),
                "KDE did not focus Lumipane via _NET_ACTIVE_WINDOW"
            );
            thread::sleep(POLL);
        }
        self.pause_alive(Duration::from_millis(500))?;
        let before = self.panel_coverage()?;
        self.send_ctrl_f10()?;
        let start = Instant::now();
        let (id, shown) = loop {
            self.alive()?;
            if let Some((id, coverage)) = self.panel_coverage()?.into_iter().find(|(id, count)| {
                *count > 10000
                    && *count
                        > before
                            .iter()
                            .find(|(old, _)| old == id)
                            .map_or(0, |(_, n)| *n)
                            + 8000
            }) {
                break (id, coverage);
            }
            ensure!(
                start.elapsed() < Duration::from_secs(3),
                "Ctrl+F10 did not display the separate information card; before={before:?}"
            );
            thread::sleep(POLL);
        };
        self.send_ctrl_f10()?;
        let start = Instant::now();
        loop {
            self.alive()?;
            let now = self
                .panel_coverage()?
                .into_iter()
                .find(|(window, _)| *window == id)
                .map_or(0, |(_, count)| count);
            // The handle can remain mapped. A mapped handle is not an open card.
            if now < shown / 4 {
                break;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(3),
                "second Ctrl+F10 did not hide card xid={id:#x}: visible pixels={now}/{shown}"
            );
            thread::sleep(POLL);
        }
        eprintln!("information panel xid={id:#x} opened and closed (handle may remain)");
        Ok(())
    }
    fn send_ctrl_f10(&self) -> Result<()> {
        let c = &self.desktop.connection;
        ensure!(
            c.get_input_focus()?.reply()?.focus == self.window,
            "Lumipane lost keyboard focus before XTest input"
        );
        let setup = c.setup();
        let first = setup.min_keycode;
        let mapping = c
            .get_keyboard_mapping(first, setup.max_keycode - first + 1)?
            .reply()?;
        let keycode = |keysym| -> Result<u8> {
            mapping
                .keysyms
                .chunks(usize::from(mapping.keysyms_per_keycode))
                .position(|symbols| symbols.contains(&keysym))
                .map(|index| first + index as u8)
                .with_context(|| format!("keyboard has no keysym {keysym:#x}"))
        };
        let ctrl = keycode(0xffe3)?; // Control_L
        let f10 = keycode(0xffc7)?;
        let pressed = c.query_keymap()?.reply()?.keys;
        ensure!(
            !pressed.iter().any(|byte| *byte != 0),
            "keyboard is in use; release all keys before the XTest smoke scenario"
        );
        let fake = |event, key| -> Result<()> {
            c.xtest_fake_input(
                event,
                key,
                x11rb::CURRENT_TIME,
                self.desktop.root(),
                0,
                0,
                0,
            )?
            .check()?;
            c.flush()?;
            Ok(())
        };
        let result = (|| -> Result<()> {
            fake(xproto::KEY_PRESS_EVENT, ctrl)?;
            fake(xproto::KEY_PRESS_EVENT, f10)?;
            thread::sleep(Duration::from_millis(50));
            Ok(())
        })();
        // Always release both injected keys, including on an X protocol error.
        let release_f10 = fake(xproto::KEY_RELEASE_EVENT, f10);
        let release_ctrl = fake(xproto::KEY_RELEASE_EVENT, ctrl);
        result.and(release_f10).and(release_ctrl)
    }
    fn panel_coverage(&mut self) -> Result<Vec<(Window, usize)>> {
        let mut result = Vec::new();
        for w in self.remember_windows()? {
            if w.transient == Some(self.window) && w.mapped {
                let (_, _, width, height) = self.desktop.geometry(w.id)?;
                if width > 100 && height > 200 {
                    result.push((w.id, self.desktop.capture(w.id)?.visible_rgb()));
                }
            }
        }
        Ok(result)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for process in &self.processes {
                process.logs();
            }
            self.desktop.dump();
        }
        // Explicitly destroy process groups before deleting their XDG paths.
        self.processes.clear();
    }
}

pub(super) fn getconf(name: &str) -> Result<u64> {
    let output = Command::new("getconf")
        .arg(name)
        .output()
        .context("run POSIX getconf")?;
    ensure!(output.status.success(), "getconf {name} failed");
    let value: u64 = std::str::from_utf8(&output.stdout)?.trim().parse()?;
    ensure!(value > 0, "getconf {name} returned zero");
    Ok(value)
}

pub(super) struct Usage {
    pub cpu_ticks: u64,
    pub rss_bytes: u64,
}
pub(super) fn parse_stat(stat: &str, page_size: u64) -> Result<Usage> {
    let (_, fields) = stat
        .rsplit_once(')')
        .context("/proc stat missing comm closing parenthesis")?;
    let fields: Vec<_> = fields.split_whitespace().collect();
    ensure!(fields.len() >= 22, "truncated /proc stat");
    // After comm, field 3 (state) is index 0; utime=14, stime=15, rss=24.
    Ok(Usage {
        cpu_ticks: fields[11].parse::<u64>()? + fields[12].parse::<u64>()?,
        rss_bytes: fields[21]
            .parse::<u64>()?
            .checked_mul(page_size)
            .context("RSS overflow")?,
    })
}
fn group_members(group: u32) -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    for entry in fs::read_dir("/proc")?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, fields)) = stat.rsplit_once(')') else {
            continue;
        };
        if fields
            .split_whitespace()
            .nth(2)
            .and_then(|p| p.parse::<u32>().ok())
            == Some(group)
        {
            pids.push(pid);
        }
    }
    Ok(pids)
}
fn sockets_under(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_socket() {
            result.push(entry.path());
        } else if ty.is_dir() {
            result.extend(sockets_under(&entry.path())?);
        }
    }
    Ok(result)
}
