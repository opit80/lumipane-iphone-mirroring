//! Managed, undecorated ARGB windows for the hover bar and information panel.
//! Callbacks run on a private event thread; forward events to the UI thread.
//! Coordinates are physical pixels, input regions are window-local. Requires
//! an ARGB32 X Render visual and Shape 1.1; per-pixel alpha needs a compositor.
#![allow(dead_code)] // Shared API prepared before its bar/panel callers land.

#[path = "keyboard.rs"]
mod keyboard;

#[cfg(test)]
#[path = "layered/input_tests.rs"]
mod input_tests;

use self::keyboard::Keyboard;
use super::platform::Rect;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{PipeReader, PipeWriter, Read, Write},
    os::{fd::AsRawFd, unix::fs::FileExt},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
};
use x11rb::{
    connection::{Connection, RequestConnection},
    properties::{WmHints, WmSizeHints, WmSizeHintsSpecification},
    protocol::{
        Event, render, shape, shm,
        xproto::{ConnectionExt, *},
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayeredEvent {
    Move {
        x: i32,
        y: i32,
        modifiers: KeyButMask,
    },
    Enter {
        x: i32,
        y: i32,
        modifiers: KeyButMask,
    },
    Leave {
        x: i32,
        y: i32,
        modifiers: KeyButMask,
    },
    Button {
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
        modifiers: KeyButMask,
    },
    /// Unit wheel steps: positive dx is right, positive dy is up.
    Scroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        modifiers: KeyButMask,
    },
    /// Text is provided on each press/repeat after dead-key/Compose processing.
    /// Multi-scalar results produce one event per scalar; releases have no text.
    /// Ctrl/Alt/Super shortcuts are excluded (the AltGr modifier is consumed).
    Key {
        keycode: u8,
        keysym: u32,
        text: Option<char>,
        pressed: bool,
        modifiers: KeyButMask,
    },
    Focus(bool),
    Expose,
    CloseRequested,
}

/// One window and event thread. Methods can be called from any thread.
/// A callback must not wait for the thread dropping this object to finish.
pub struct Layered {
    shared: Option<Arc<Window>>,
    worker: Option<JoinHandle<()>>,
}

impl Layered {
    pub fn new(
        owner_xid: isize,
        callback: impl FnMut(LayeredEvent) + Send + 'static,
    ) -> Result<Self> {
        let owner = u32::try_from(owner_xid).context("invalid owner XID")?;
        ensure!(owner != 0, "owner XID must be a window");
        let (conn, _) = x11rb::connect(None).context("layered X11 connection")?;
        let conn = Arc::new(conn);
        let root = conn
            .get_geometry(owner)?
            .reply()
            .context("layered owner window")?
            .root;
        let screen = conn
            .setup()
            .roots
            .iter()
            .position(|s| s.root == root)
            .context("owner X11 screen")?;
        let visual = argb_visual(&conn, screen)?;
        let version = shape::query_version(&*conn)?
            .reply()
            .context("X Shape extension")?;
        ensure!(
            (version.major_version, version.minor_version) >= (1, 1),
            "X Shape 1.1 input regions required"
        );
        let atoms = Atoms::new(&conn)?;
        let mut resources = Resources {
            conn: conn.clone(),
            window: None,
            gc: None,
            colormap: None,
        };
        let colormap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?
            .check()?;
        resources.colormap = Some(colormap);
        let window = conn.generate_id()?;
        conn.create_window(
            32,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new()
                .colormap(colormap)
                .border_pixel(0)
                .background_pixel(0)
                .override_redirect(0)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::STRUCTURE_NOTIFY
                        | EventMask::POINTER_MOTION
                        | EventMask::ENTER_WINDOW
                        | EventMask::LEAVE_WINDOW
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::KEY_PRESS
                        | EventMask::KEY_RELEASE
                        | EventMask::FOCUS_CHANGE,
                ),
        )?
        .check()?;
        resources.window = Some(window);
        let gc = conn.generate_id()?;
        conn.create_gc(gc, window, &CreateGCAux::new().graphics_exposures(0))?
            .check()?;
        resources.gc = Some(gc);
        atoms.properties(&conn, window, owner)?;
        let keyboard = Keyboard::load(&conn)?;
        let (reader, writer) = std::io::pipe().context("layered event wake pipe")?;
        let shared = Arc::new(Window {
            conn,
            resources,
            owner,
            root,
            atoms,
            shown: AtomicBool::new(false),
            focusable: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            timestamp: AtomicU32::new(x11rb::CURRENT_TIME),
            wake: Wake {
                pending: AtomicBool::new(false),
                writer: Mutex::new(writer),
            },
            frame: Mutex::new(Frame {
                width: 1,
                height: 1,
                pixmap: None,
                shm: None,
                shm_disabled: false,
                input: None,
            }),
        });
        shared.conn.flush()?;
        let worker_window = shared.clone();
        let worker = thread::Builder::new()
            .name("layered-x11".into())
            .spawn(move || {
                if let Err(e) = event_loop(&worker_window, reader, keyboard, callback) {
                    tracing::warn!("layered X11 event loop: {e:#}");
                }
                worker_window.shown.store(false, Ordering::Release);
            })?;
        Ok(Self {
            shared: Some(shared),
            worker: Some(worker),
        })
    }

    /// Hand an implicit ButtonPress grab to XDND or the window manager.
    pub fn release_pointer(&self) -> Result<()> {
        self.update(|s| {
            s.conn.ungrab_pointer(x11rb::CURRENT_TIME)?.check()?;
            s.conn.flush()?;
            Ok(())
        })
    }

    pub fn xid(&self) -> isize {
        self.shared.as_ref().unwrap().xid() as isize
    }

    /// Position on the root screen; dimensions are in 1..=32767 physical pixels.
    pub fn set_rect(&self, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        self.update(|s| {
            ensure!(
                width > 0 && height > 0 && width <= i16::MAX as u32 && height <= i16::MAX as u32,
                "invalid layered window dimensions"
            );
            let (w, h) = (width as u16, height as u16);
            let mut frame = s.frame.lock().unwrap();
            let mut hints = WmSizeHints::new();
            hints.position = Some((WmSizeHintsSpecification::UserSpecified, x, y));
            hints.size = Some((
                WmSizeHintsSpecification::UserSpecified,
                width as i32,
                height as i32,
            ));
            hints.min_size = Some((width as i32, height as i32));
            hints.max_size = hints.min_size;
            hints.win_gravity = Some(Gravity::STATIC);
            hints
                .set(&*s.conn, s.xid(), AtomEnum::WM_NORMAL_HINTS)?
                .check()?;
            if (frame.width, frame.height) != (w, h) {
                // Changing the background before dropping its pixmap releases the server reference.
                s.conn
                    .change_window_attributes(
                        s.xid(),
                        &ChangeWindowAttributesAux::new().background_pixel(0),
                    )?
                    .check()?;
                frame.pixmap = None;
                frame.shm = None;
                frame.width = w;
                frame.height = h;
                s.input_region(&frame)?;
            }
            if s.shown.load(Ordering::Acquire) {
                // EWMH uses root coordinates even when KWin reparents the client.
                s.message(
                    s.xid(),
                    s.atoms.moveresize,
                    [
                        10 | (0xf << 8) | (1 << 12),
                        x as u32,
                        y as u32,
                        width,
                        height,
                    ],
                )?;
            } else {
                s.conn
                    .configure_window(
                        s.xid(),
                        &ConfigureWindowAux::new()
                            .x(x)
                            .y(y)
                            .width(width)
                            .height(height),
                    )?
                    .check()?;
            }
            s.conn.flush()?;
            Ok(())
        })
    }

    /// Upload a premultiplied RGBA pixmap of exactly the requested window size.
    /// MIT-SHM 1.2/FD transport is preferred; PutImage is split to request limits.
    pub fn present(&self, pixmap: &tiny_skia::Pixmap) -> Result<()> {
        self.update(|s| {
            let mut frame = s.frame.lock().unwrap();
            ensure!(
                (pixmap.width(), pixmap.height()) == (frame.width as u32, frame.height as u32),
                "pixmap does not match layered window size"
            );
            if frame.pixmap.is_none() {
                let id = s.conn.generate_id()?;
                s.conn
                    .create_pixmap(32, id, s.xid(), frame.width, frame.height)?
                    .check()?;
                frame.pixmap = Some(Backing {
                    conn: s.conn.clone(),
                    id,
                });
            }
            let id = frame.pixmap.as_ref().unwrap().id;
            let bgra = rgba_to_x11(
                pixmap.data(),
                s.conn.setup().image_byte_order == ImageOrder::LSB_FIRST,
            )?;
            if !frame.shm_disabled && frame.shm.as_ref().is_none_or(|b| b.bytes != bgra.len()) {
                frame.shm = None;
                match ShmBuffer::new(s.conn.clone(), bgra.len()) {
                    Ok(buffer) => frame.shm = Some(buffer),
                    Err(e) => {
                        tracing::info!("layered MIT-SHM unavailable ({e:#}); using PutImage");
                        frame.shm_disabled = true;
                    }
                }
            }
            if let Some(buffer) = frame.shm.as_ref() {
                let upload = || -> Result<()> {
                    buffer.file.write_all_at(&bgra, 0)?;
                    // A checked request fences the server read before the next CPU write.
                    shm::put_image(
                        &*s.conn,
                        id,
                        s.gc(),
                        frame.width,
                        frame.height,
                        0,
                        0,
                        frame.width,
                        frame.height,
                        0,
                        0,
                        32,
                        u8::from(ImageFormat::Z_PIXMAP),
                        false,
                        buffer.id,
                        0,
                    )?
                    .check()?;
                    Ok(())
                };
                if let Err(e) = upload() {
                    tracing::warn!("layered MIT-SHM upload failed ({e:#}); using PutImage");
                    frame.shm = None;
                    frame.shm_disabled = true;
                }
            }
            if frame.shm.is_none() {
                put_image(s, id, frame.width, frame.height, &bgra)?;
            }
            // Server-side backing survives unmap/map and repaints exposed areas.
            s.conn
                .change_window_attributes(
                    s.xid(),
                    &ChangeWindowAttributesAux::new().background_pixmap(id),
                )?
                .check()?;
            s.conn
                .copy_area(id, s.xid(), s.gc(), 0, 0, 0, 0, frame.width, frame.height)?
                .check()?;
            s.conn.flush()?;
            Ok(())
        })
    }

    pub fn show(&self) -> Result<()> {
        self.update(|s| {
            if !s.shown.swap(true, Ordering::AcqRel) {
                // The WM drops _NET_WM_STATE when the window is withdrawn, so
                // without this a remapped window shows up in the taskbar.
                let map = || -> Result<()> {
                    s.conn
                        .change_property32(
                            PropMode::REPLACE,
                            s.xid(),
                            s.atoms.state,
                            AtomEnum::ATOM,
                            &[s.atoms.skip_taskbar, s.atoms.skip_pager],
                        )?
                        .check()?;
                    s.conn.map_window(s.xid())?.check()?;
                    Ok(())
                };
                if let Err(e) = map() {
                    s.shown.store(false, Ordering::Release);
                    return Err(e);
                }
                s.restack()?;
            }
            s.conn.flush()?;
            Ok(())
        })
    }
    pub fn hide(&self) -> Result<()> {
        self.update(|s| {
            s.return_focus()?;
            s.shown.store(false, Ordering::Release);
            s.conn.unmap_window(s.xid())?.check()?;
            // ICCCM withdraw: a window the WM minimized along with the owner
            // is already unmapped, so only this tells the WM to let it go
            // instead of restoring it with the owner.
            s.conn
                .send_event(
                    false,
                    s.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    UnmapNotifyEvent {
                        response_type: UNMAP_NOTIFY_EVENT,
                        sequence: 0,
                        event: s.root,
                        window: s.xid(),
                        from_configure: false,
                    },
                )?
                .check()?;
            // The server backing pixmap preserves unmap/map pixels. The upload
            // segment is scratch storage and can be recreated on the next draw.
            s.frame.lock().unwrap().shm = None;
            s.conn.flush()?;
            Ok(())
        })
    }
    pub fn is_shown(&self) -> bool {
        self.shared.as_ref().unwrap().shown.load(Ordering::Acquire)
    }
    pub fn raise_above_owner(&self) -> Result<()> {
        self.update(|s| {
            s.restack()?;
            s.conn.flush()?;
            Ok(())
        })
    }

    /// Enabling keyboard input activates an already visible panel. Disabling
    /// it returns focus to the owner only when this window currently holds it.
    pub fn set_focusable(&self, focusable: bool) -> Result<()> {
        self.update(|s| {
            s.atoms.focus_hint(&s.conn, s.xid(), s.owner, focusable)?;
            s.focusable.store(focusable, Ordering::Release);
            if focusable {
                s.take_focus(x11rb::CURRENT_TIME)?;
            } else {
                s.return_focus()?;
            }
            s.conn.flush()?;
            Ok(())
        })
    }

    /// None restores the full input area; Some(&[]) makes the window click-through.
    /// Rectangles are clipped to the client bounds and retained across resizes.
    pub fn set_input_region(&self, rects: Option<&[Rect]>) -> Result<()> {
        self.update(|s| {
            let mut frame = s.frame.lock().unwrap();
            frame.input = rects.map(<[Rect]>::to_vec);
            s.input_region(&frame)?;
            s.conn.flush()?;
            Ok(())
        })
    }

    fn update<T>(&self, f: impl FnOnce(&Window) -> Result<T>) -> Result<T> {
        let shared = self.shared.as_ref().unwrap();
        let _notify = Notify(&shared.wake);
        f(shared)
    }
}
impl Drop for Layered {
    fn drop(&mut self) {
        let Some(shared) = self.shared.take() else {
            return;
        };
        shared.stopped.store(true, Ordering::Release);
        let worker = self.worker.take();
        retire_worker(
            shared,
            worker,
            |shared| shared.wake.notify(),
            std::time::Duration::from_secs(2),
        );
    }
}

fn retire_worker<T: Send + 'static>(
    resource: T,
    worker: Option<JoinHandle<()>>,
    wake: impl FnOnce(&T) + Send + 'static,
    timeout: std::time::Duration,
) {
    let current = thread::current().id();
    let cleanup = crate::shutdown::cleanup_worker("layered-shutdown", move || {
        // The final Arc and all native destructors stay off the dropping thread.
        wake(&resource);
        if let Some(worker) = worker
            && worker.thread().id() != current
        {
            let _ = worker.join();
        }
        drop(resource);
    });
    crate::shutdown::join_workers(&mut vec![cleanup], timeout);
}

struct Window {
    conn: Arc<RustConnection>,
    resources: Resources,
    owner: u32,
    root: u32,
    atoms: Atoms,
    shown: AtomicBool,
    focusable: AtomicBool,
    stopped: AtomicBool,
    timestamp: AtomicU32,
    wake: Wake,
    frame: Mutex<Frame>,
}
impl Window {
    fn xid(&self) -> u32 {
        self.resources.window.unwrap()
    }
    fn gc(&self) -> u32 {
        self.resources.gc.unwrap()
    }
    fn message(&self, window: u32, atom: u32, data: [u32; 5]) -> Result<()> {
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                ClientMessageEvent::new(32, window, atom, data),
            )?
            .check()?;
        Ok(())
    }
    fn restack(&self) -> Result<()> {
        self.message(
            self.xid(),
            self.atoms.restack,
            [1, self.owner, u32::from(StackMode::ABOVE), 0, 0],
        )
    }
    fn take_focus(&self, time: u32) -> Result<()> {
        if self.focusable.load(Ordering::Acquire)
            && self
                .conn
                .get_window_attributes(self.xid())?
                .reply()?
                .map_state
                == MapState::VIEWABLE
        {
            let activation_time = if time == x11rb::CURRENT_TIME {
                self.timestamp.load(Ordering::Relaxed)
            } else {
                time
            };
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    self.xid(),
                    self.atoms.user_time,
                    AtomEnum::CARDINAL,
                    &[activation_time],
                )?
                .check()?;
            self.message(
                self.xid(),
                self.atoms.active,
                [1, activation_time, self.owner, 0, 0],
            )?;
            self.conn
                .set_input_focus(InputFocus::PARENT, self.xid(), time)?
                .check()?;
        }
        Ok(())
    }
    fn return_focus(&self) -> Result<()> {
        if self.conn.get_input_focus()?.reply()?.focus == self.xid() {
            let visible = self
                .conn
                .get_window_attributes(self.owner)?
                .reply()
                .is_ok_and(|a| a.map_state == MapState::VIEWABLE);
            if visible {
                self.message(
                    self.owner,
                    self.atoms.active,
                    [1, self.timestamp.load(Ordering::Relaxed), self.xid(), 0, 0],
                )?;
            }
            self.conn
                .set_input_focus(
                    InputFocus::POINTER_ROOT,
                    if visible {
                        self.owner
                    } else {
                        u32::from(InputFocus::POINTER_ROOT)
                    },
                    x11rb::CURRENT_TIME,
                )?
                .check()?;
        }
        Ok(())
    }
    fn input_region(&self, frame: &Frame) -> Result<()> {
        if let Some(rects) = &frame.input {
            let rects = clip_rects(rects, frame.width, frame.height);
            // Keep each request within the server's limit; UNION subsequent batches.
            let batch = (self.conn.maximum_request_bytes().saturating_sub(32) / 8).max(1);
            if rects.is_empty() {
                shape::rectangles(
                    &*self.conn,
                    shape::SO::SET,
                    shape::SK::INPUT,
                    ClipOrdering::UNSORTED,
                    self.xid(),
                    0,
                    0,
                    &[],
                )?
                .check()?;
            }
            for (i, rects) in rects.chunks(batch).enumerate() {
                shape::rectangles(
                    &*self.conn,
                    if i == 0 {
                        shape::SO::SET
                    } else {
                        shape::SO::UNION
                    },
                    shape::SK::INPUT,
                    ClipOrdering::UNSORTED,
                    self.xid(),
                    0,
                    0,
                    rects,
                )?
                .check()?;
            }
        } else {
            shape::mask(
                &*self.conn,
                shape::SO::SET,
                shape::SK::INPUT,
                self.xid(),
                0,
                0,
                x11rb::NONE,
            )?
            .check()?;
        }
        Ok(())
    }
}

struct Atoms {
    motif: u32,
    window_type: u32,
    utility: u32,
    state: u32,
    skip_taskbar: u32,
    skip_pager: u32,
    protocols: u32,
    delete: u32,
    take_focus: u32,
    moveresize: u32,
    restack: u32,
    active: u32,
    user_time: u32,
}
impl Atoms {
    fn new(c: &RustConnection) -> Result<Self> {
        let atom = |name: &str| -> Result<u32> {
            Ok(c.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        Ok(Self {
            motif: atom("_MOTIF_WM_HINTS")?,
            window_type: atom("_NET_WM_WINDOW_TYPE")?,
            utility: atom("_NET_WM_WINDOW_TYPE_UTILITY")?,
            state: atom("_NET_WM_STATE")?,
            skip_taskbar: atom("_NET_WM_STATE_SKIP_TASKBAR")?,
            skip_pager: atom("_NET_WM_STATE_SKIP_PAGER")?,
            protocols: atom("WM_PROTOCOLS")?,
            delete: atom("WM_DELETE_WINDOW")?,
            take_focus: atom("WM_TAKE_FOCUS")?,
            moveresize: atom("_NET_MOVERESIZE_WINDOW")?,
            restack: atom("_NET_RESTACK_WINDOW")?,
            active: atom("_NET_ACTIVE_WINDOW")?,
            user_time: atom("_NET_WM_USER_TIME")?,
        })
    }
    fn properties(&self, c: &RustConnection, window: u32, owner: u32) -> Result<()> {
        c.change_property32(
            PropMode::REPLACE,
            window,
            self.motif,
            self.motif,
            &[2, 0, 0, 0, 0],
        )?
        .check()?;
        // A group transient (transient for the root, in the owner's group):
        // the WM still keeps it above the owner and minimizes it along, but
        // Plasma's task manager does not route a click on the owner's task
        // to it, which it does for direct transients that cannot take focus.
        let root = c.get_geometry(owner)?.reply()?.root;
        let mut hints = WmHints::get(c, owner)?.reply()?.unwrap_or_default();
        if hints.window_group.is_none() {
            hints.window_group = Some(owner);
            hints.input.get_or_insert(true);
            hints.set(c, owner)?.check()?;
        }
        c.change_property32(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            &[root],
        )?
        .check()?;
        c.change_property32(
            PropMode::REPLACE,
            window,
            self.window_type,
            AtomEnum::ATOM,
            &[self.utility],
        )?
        .check()?;
        c.change_property32(
            PropMode::REPLACE,
            window,
            self.state,
            AtomEnum::ATOM,
            &[self.skip_taskbar, self.skip_pager],
        )?
        .check()?;
        c.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"Lumipane\0Lumipane\0",
        )?
        .check()?;
        c.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"Lumipane controls",
        )?
        .check()?;
        self.focus_hint(c, window, owner, false)
    }
    fn focus_hint(
        &self,
        c: &RustConnection,
        window: u32,
        owner: u32,
        focusable: bool,
    ) -> Result<()> {
        WmHints {
            input: Some(focusable),
            window_group: Some(owner),
            ..Default::default()
        }
        .set(c, window)?
        .check()?;
        if !focusable {
            c.change_property32(
                PropMode::REPLACE,
                window,
                self.user_time,
                AtomEnum::CARDINAL,
                &[0],
            )?
            .check()?;
        }
        let protocols = if focusable {
            vec![self.delete, self.take_focus]
        } else {
            vec![self.delete]
        };
        c.change_property32(
            PropMode::REPLACE,
            window,
            self.protocols,
            AtomEnum::ATOM,
            &protocols,
        )?
        .check()?;
        Ok(())
    }
}

fn argb_visual(c: &RustConnection, screen: usize) -> Result<u32> {
    ensure!(
        c.setup()
            .pixmap_formats
            .iter()
            .any(|f| f.depth == 32 && f.bits_per_pixel == 32 && f.scanline_pad == 32),
        "X11 ARGB32 image format required"
    );
    let formats = render::query_pict_formats(c)?
        .reply()
        .context("X Render ARGB formats")?;
    let rendered = formats.screens.get(screen).context("X Render screen")?;
    for depth in &rendered.depths {
        if depth.depth != 32 {
            continue;
        }
        for visual in &depth.visuals {
            let valid = formats.formats.iter().any(|f| {
                let d = &f.direct;
                f.id == visual.format
                    && f.type_ == render::PictType::DIRECT
                    && f.depth == 32
                    && (d.red_shift, d.green_shift, d.blue_shift, d.alpha_shift) == (16, 8, 0, 24)
                    && [d.red_mask, d.green_mask, d.blue_mask, d.alpha_mask] == [255; 4]
            });
            let true_color = c.setup().roots[screen]
                .allowed_depths
                .iter()
                .flat_map(|d| &d.visuals)
                .any(|v| v.visual_id == visual.visual && v.class == VisualClass::TRUE_COLOR);
            if valid && true_color {
                return Ok(visual.visual);
            }
        }
    }
    bail!("X11 server has no TrueColor ARGB32 visual")
}

struct Resources {
    conn: Arc<RustConnection>,
    window: Option<u32>,
    gc: Option<u32>,
    colormap: Option<u32>,
}
impl Drop for Resources {
    fn drop(&mut self) {
        if let Some(id) = self.window {
            let _ = self.conn.destroy_window(id);
        }
        if let Some(id) = self.gc {
            let _ = self.conn.free_gc(id);
        }
        if let Some(id) = self.colormap {
            let _ = self.conn.free_colormap(id);
        }
        let _ = self.conn.flush();
    }
}
struct Frame {
    width: u16,
    height: u16,
    pixmap: Option<Backing>,
    shm: Option<ShmBuffer>,
    shm_disabled: bool,
    input: Option<Vec<Rect>>,
}
struct Backing {
    conn: Arc<RustConnection>,
    id: u32,
}
impl Drop for Backing {
    fn drop(&mut self) {
        let _ = self.conn.free_pixmap(self.id);
        let _ = self.conn.flush();
    }
}
struct ShmBuffer {
    conn: Arc<RustConnection>,
    id: u32,
    file: File,
    bytes: usize,
}
impl ShmBuffer {
    fn new(conn: Arc<RustConnection>, bytes: usize) -> Result<Self> {
        let version = shm::query_version(&*conn)?.reply()?;
        ensure!(
            (version.major_version, version.minor_version) >= (1, 2),
            "MIT-SHM 1.2 FD transport required"
        );
        let id = conn.generate_id()?;
        let reply = shm::create_segment(&*conn, id, u32::try_from(bytes)?, false)?.reply()?;
        Ok(Self {
            conn,
            id,
            file: File::from(reply.shm_fd),
            bytes,
        })
    }
}
impl Drop for ShmBuffer {
    fn drop(&mut self) {
        let _ = shm::detach(&*self.conn, self.id);
        let _ = self.conn.flush();
    }
}

fn rgba_to_x11(rgba: &[u8], lsb_first: bool) -> Result<Vec<u8>> {
    ensure!(rgba.len().is_multiple_of(4), "incomplete RGBA pixel");
    let mut out = Vec::with_capacity(rgba.len());
    for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&if lsb_first {
            [b, g, r, a]
        } else {
            [a, r, g, b]
        });
    }
    Ok(out)
}
fn clip_rects(rects: &[Rect], width: u16, height: u16) -> Vec<Rectangle> {
    rects
        .iter()
        .filter_map(|r| {
            let (left, top) = (r.left.max(0), r.top.max(0));
            let (right, bottom) = (r.right.min(width as i32), r.bottom.min(height as i32));
            if right <= left || bottom <= top {
                return None;
            }
            Some(Rectangle {
                x: left as i16,
                y: top as i16,
                width: (right - left) as u16,
                height: (bottom - top) as u16,
            })
        })
        .collect()
}
fn put_image(s: &Window, drawable: u32, width: u16, height: u16, bytes: &[u8]) -> Result<()> {
    let budget = s.conn.maximum_request_bytes().saturating_sub(32);
    ensure!(budget >= 4, "X11 image request limit too small");
    let tile_width = (width as usize).min(budget / 4);
    for x in (0..width as usize).step_by(tile_width) {
        let w = tile_width.min(width as usize - x);
        let rows = (budget / (w * 4)).min(height as usize).max(1);
        for y in (0..height as usize).step_by(rows) {
            let h = rows.min(height as usize - y);
            let mut tile = Vec::with_capacity(w * h * 4);
            for row in y..y + h {
                let offset = (row * width as usize + x) * 4;
                tile.extend_from_slice(&bytes[offset..offset + w * 4]);
            }
            s.conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    drawable,
                    s.gc(),
                    w as u16,
                    h as u16,
                    x as i16,
                    y as i16,
                    0,
                    32,
                    &tile,
                )?
                .check()?;
        }
    }
    Ok(())
}

// One pending byte bounds pipe writes; notify also wakes events buffered by a
// concurrent checked X request, which may already have drained the socket.
struct Wake {
    pending: AtomicBool,
    writer: Mutex<PipeWriter>,
}
impl Wake {
    fn notify(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            let _ = self.writer.lock().unwrap().write_all(&[1]);
        }
    }
}
struct Notify<'a>(&'a Wake);
impl Drop for Notify<'_> {
    fn drop(&mut self) {
        self.0.notify();
    }
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
unsafe extern "C" {
    fn poll(fds: *mut PollFd, count: usize, timeout: i32) -> i32;
}
fn wait(c: &RustConnection, reader: &mut PipeReader, wake: &Wake) -> Result<()> {
    let mut fds = [
        PollFd {
            fd: c.stream().as_raw_fd(),
            events: 1,
            revents: 0,
        },
        PollFd {
            fd: reader.as_raw_fd(),
            events: 1,
            revents: 0,
        },
    ];
    loop {
        // SAFETY: both live descriptors and the two initialized pollfd entries
        // remain valid for this call. poll only updates their revents fields.
        let result = unsafe { poll(fds.as_mut_ptr(), fds.len(), -1) };
        if result >= 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
    if fds[1].revents & 1 != 0 {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        wake.pending.store(false, Ordering::Release);
    }
    ensure!(
        fds.iter().all(|fd| fd.revents & 0x38 == 0),
        "layered X11 connection or wake pipe closed"
    );
    Ok(())
}

fn event_loop(
    s: &Window,
    mut reader: PipeReader,
    mut keyboard: Keyboard,
    mut callback: impl FnMut(LayeredEvent),
) -> Result<()> {
    while !s.stopped.load(Ordering::Acquire) {
        while let Some(event) = s.conn.poll_for_event()? {
            if s.stopped.load(Ordering::Acquire) {
                return Ok(());
            }
            let translated = match event {
                Event::MotionNotify(e) => {
                    s.timestamp.store(e.time, Ordering::Relaxed);
                    Some(LayeredEvent::Move {
                        x: e.event_x as i32,
                        y: e.event_y as i32,
                        modifiers: e.state,
                    })
                }
                Event::EnterNotify(e) => {
                    s.timestamp.store(e.time, Ordering::Relaxed);
                    Some(LayeredEvent::Enter {
                        x: e.event_x as i32,
                        y: e.event_y as i32,
                        modifiers: e.state,
                    })
                }
                Event::LeaveNotify(e) => {
                    s.timestamp.store(e.time, Ordering::Relaxed);
                    Some(LayeredEvent::Leave {
                        x: e.event_x as i32,
                        y: e.event_y as i32,
                        modifiers: e.state,
                    })
                }
                Event::ButtonPress(e) | Event::ButtonRelease(e) => {
                    s.timestamp.store(e.time, Ordering::Relaxed);
                    let pressed = e.response_type & 0x7f == BUTTON_PRESS_EVENT;
                    if (4..=7).contains(&e.detail) {
                        pressed.then_some(LayeredEvent::Scroll {
                            x: e.event_x as i32,
                            y: e.event_y as i32,
                            dx: match e.detail {
                                6 => -1,
                                7 => 1,
                                _ => 0,
                            },
                            dy: match e.detail {
                                4 => 1,
                                5 => -1,
                                _ => 0,
                            },
                            modifiers: e.state,
                        })
                    } else {
                        Some(LayeredEvent::Button {
                            x: e.event_x as i32,
                            y: e.event_y as i32,
                            button: e.detail,
                            pressed,
                            modifiers: e.state,
                        })
                    }
                }
                Event::KeyPress(e) | Event::KeyRelease(e) => {
                    s.timestamp.store(e.time, Ordering::Relaxed);
                    let pressed = e.response_type & 0x7f == KEY_PRESS_EVENT;
                    for event in key_events(&mut keyboard, e.detail, e.state, pressed) {
                        callback(event);
                    }
                    None
                }
                Event::FocusIn(_) => Some(LayeredEvent::Focus(true)),
                Event::FocusOut(_) => {
                    keyboard.reset();
                    Some(LayeredEvent::Focus(false))
                }
                Event::Expose(e) if e.count == 0 => Some(LayeredEvent::Expose),
                Event::MapNotify(e) if e.window == s.xid() => {
                    s.shown.store(true, Ordering::Release);
                    s.take_focus(x11rb::CURRENT_TIME)?;
                    s.conn.flush()?;
                    None
                }
                // Not `shown = false`: an unmap the app did not ask for is the
                // WM minimizing it with the owner, and mapping it again from
                // `show()` would bring it back on its own.
                Event::UnmapNotify(e) if e.window == s.xid() => {
                    keyboard.reset();
                    None
                }
                Event::DestroyNotify(e) if e.window == s.xid() => return Ok(()),
                Event::MappingNotify(_) => {
                    keyboard = Keyboard::load(&s.conn)?;
                    None
                }
                Event::ClientMessage(e) if e.type_ == s.atoms.protocols && e.format == 32 => {
                    let data = e.data.as_data32();
                    if data[0] == s.atoms.delete {
                        Some(LayeredEvent::CloseRequested)
                    } else {
                        if data[0] == s.atoms.take_focus {
                            s.take_focus(data[1])?;
                            s.conn.flush()?;
                        }
                        None
                    }
                }
                Event::Error(e) => {
                    tracing::warn!("layered X11 protocol error: {e:?}");
                    None
                }
                _ => None,
            };
            if let Some(event) = translated {
                callback(event);
            }
        }
        if !s.stopped.load(Ordering::Acquire) {
            wait(&s.conn, &mut reader, &s.wake)?;
        }
    }
    Ok(())
}

// Keep the existing char callback API, including lossless combining-mark and
// failed-Compose fallbacks. Never feed a release or synthetic extra scalar back
// into the keyboard state machine.
fn key_events(
    keyboard: &mut Keyboard,
    keycode: u8,
    modifiers: KeyButMask,
    pressed: bool,
) -> impl Iterator<Item = LayeredEvent> {
    let (keysym, text) = keyboard.key(keycode, modifiers, pressed);
    let event = move |text| LayeredEvent::Key {
        keycode,
        keysym,
        text,
        pressed,
        modifiers,
    };
    let mut empty = text.is_empty();
    let mut offset = 0;
    // Own the compose result but stream its scalars directly to the callback.
    // No intermediate Vec allocation, including modifier and release events.
    std::iter::from_fn(move || {
        if std::mem::take(&mut empty) {
            return Some(event(None));
        }
        let c = text[offset..].chars().next()?;
        offset += c.len_utf8();
        Some(event(Some(c)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    #[test]
    fn rgba_to_bgra_preserves_premultiplied_channels_and_alpha() {
        let rgba = [128, 32, 8, 128, 0, 0, 0, 0, 255, 255, 255, 255];
        assert_eq!(
            rgba_to_x11(&rgba, true).unwrap(),
            [8, 32, 128, 128, 0, 0, 0, 0, 255, 255, 255, 255]
        );
        assert_eq!(
            rgba_to_x11(&rgba, false).unwrap(),
            [128, 128, 32, 8, 0, 0, 0, 0, 255, 255, 255, 255]
        );
        assert!(rgba_to_x11(&[1, 2, 3], true).is_err());
    }
    #[test]
    fn input_rectangles_clip_to_local_bounds_and_discard_empty_regions() {
        let rects = [
            Rect {
                left: -10,
                top: 5,
                right: 30,
                bottom: 90,
            },
            Rect {
                left: 60,
                top: -20,
                right: 100,
                bottom: 20,
            },
            Rect {
                left: 80,
                top: 0,
                right: 100,
                bottom: 10,
            },
            Rect {
                left: 10,
                top: 10,
                right: 5,
                bottom: 5,
            },
            Rect {
                left: i32::MAX,
                top: i32::MAX,
                right: i32::MIN,
                bottom: i32::MIN,
            },
            Rect {
                left: i32::MIN,
                top: i32::MIN,
                right: i32::MAX,
                bottom: i32::MAX,
            },
        ];
        let clipped = clip_rects(&rects, 80, 60);
        let tuples: Vec<_> = clipped
            .iter()
            .map(|r| (r.x, r.y, r.width, r.height))
            .collect();
        assert_eq!(tuples, [(0, 5, 30, 55), (60, 0, 20, 20), (0, 0, 80, 60)]);
        assert!(clip_rects(&rects, 0, 0).is_empty());
    }
    #[test]
    #[ignore = "requires an X server with ARGB32, Shape and a window manager"]
    fn managed_argb_window_draws_receives_input_and_shuts_down() {
        use crate::linux::platform::tests::{TestWindow, trace_window, window_destroyed};
        let (conn, screen) = x11rb::connect(None).unwrap();
        let conn = Arc::new(conn);
        let root = conn.setup().roots[screen].root;
        let owner = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            owner,
            root,
            0,
            0,
            400,
            400,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        let owner_guard = TestWindow::new(&conn, owner, "managed ARGB owner");
        conn.map_window(owner).unwrap().check().unwrap();
        conn.flush().unwrap();
        let until = |condition: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !condition() {
                assert!(Instant::now() < deadline, "X11/WM operation timed out");
                thread::sleep(Duration::from_millis(10));
            }
        };
        until(&|| {
            conn.get_window_attributes(owner)
                .unwrap()
                .reply()
                .unwrap()
                .map_state
                == MapState::VIEWABLE
        });
        let (tx, rx) = mpsc::channel();
        let layered = Layered::new(owner as isize, move |event| {
            let _ = tx.send(event);
        })
        .unwrap();
        let id = layered.xid() as u32;
        trace_window(&conn, id, "created managed ARGB utility");
        layered.set_rect(40, 40, 80, 60).unwrap();
        let mut pixmap = tiny_skia::Pixmap::new(80, 60).unwrap();
        pixmap.fill(tiny_skia::Color::from_rgba8(200, 100, 40, 128));
        layered
            .shared
            .as_ref()
            .unwrap()
            .frame
            .lock()
            .unwrap()
            .shm_disabled = true;
        layered.present(&pixmap).unwrap();
        layered
            .set_input_region(Some(&[Rect {
                left: 10,
                top: 5,
                right: 70,
                bottom: 55,
            }]))
            .unwrap();
        layered.show().unwrap();
        until(&|| {
            conn.get_window_attributes(id)
                .unwrap()
                .reply()
                .unwrap()
                .map_state
                == MapState::VIEWABLE
        });
        assert!(
            !conn
                .get_window_attributes(id)
                .unwrap()
                .reply()
                .unwrap()
                .override_redirect
        );
        assert_eq!(conn.get_geometry(id).unwrap().reply().unwrap().depth, 32);
        assert!(
            !WmHints::get(&*conn, id)
                .unwrap()
                .reply()
                .unwrap()
                .unwrap()
                .input
                .unwrap()
        );
        assert_eq!(
            conn.get_property(
                false,
                id,
                AtomEnum::WM_TRANSIENT_FOR,
                AtomEnum::WINDOW,
                0,
                1
            )
            .unwrap()
            .reply()
            .unwrap()
            .value32()
            .unwrap()
            .next(),
            Some(root)
        );
        assert_eq!(
            WmHints::get(&*conn, owner)
                .unwrap()
                .reply()
                .unwrap()
                .unwrap()
                .window_group,
            Some(owner),
            "the owner leads the helpers' group"
        );
        let atom_values = |property| {
            conn.get_property(false, id, property, AtomEnum::ATOM, 0, 16)
                .unwrap()
                .reply()
                .unwrap()
                .value32()
                .unwrap()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            atom_values(layered.shared.as_ref().unwrap().atoms.window_type),
            [layered.shared.as_ref().unwrap().atoms.utility]
        );
        let states = atom_values(layered.shared.as_ref().unwrap().atoms.state);
        assert!(
            states.contains(&layered.shared.as_ref().unwrap().atoms.skip_taskbar)
                && states.contains(&layered.shared.as_ref().unwrap().atoms.skip_pager)
        );
        layered.set_rect(50, 70, 80, 60).unwrap();
        until(&|| {
            let p = conn
                .translate_coordinates(id, root, 0, 0)
                .unwrap()
                .reply()
                .unwrap();
            (p.dst_x, p.dst_y) == (50, 70)
        });
        assert_ne!(
            conn.get_input_focus().unwrap().reply().unwrap().focus,
            id,
            "show must not take focus"
        );
        let rects = shape::get_rectangles(&*conn, id, shape::SK::INPUT)
            .unwrap()
            .reply()
            .unwrap()
            .rectangles;
        assert_eq!(rects.len(), 1);
        assert_eq!(
            (rects[0].x, rects[0].y, rects[0].width, rects[0].height),
            (10, 5, 60, 50)
        );
        let expected = rgba_to_x11(
            pixmap.data(),
            conn.setup().image_byte_order == ImageOrder::LSB_FIRST,
        )
        .unwrap();
        let read = || {
            conn.get_image(ImageFormat::Z_PIXMAP, id, 20, 20, 1, 1, u32::MAX)
                .unwrap()
                .reply()
                .unwrap()
                .data
        };
        until(&|| {
            conn.get_geometry(id)
                .unwrap()
                .reply()
                .is_ok_and(|g| g.width == 80 && g.height == 60)
        });
        assert_eq!(read(), expected[..4]);
        layered
            .shared
            .as_ref()
            .unwrap()
            .frame
            .lock()
            .unwrap()
            .shm_disabled = false;
        layered.present(&pixmap).unwrap();
        assert_eq!(read(), expected[..4]);
        layered.hide().unwrap();
        assert!(
            layered
                .shared
                .as_ref()
                .unwrap()
                .frame
                .lock()
                .unwrap()
                .shm
                .is_none()
        );
        layered.show().unwrap();
        until(&|| {
            conn.get_window_attributes(id)
                .unwrap()
                .reply()
                .unwrap()
                .map_state
                == MapState::VIEWABLE
        });
        assert_eq!(
            read(),
            expected[..4],
            "hide/show must preserve the server backing pixels"
        );
        layered.present(&pixmap).unwrap();
        assert_eq!(
            read(),
            expected[..4],
            "upload segment must be recreatable after hide"
        );
        conn.send_event(
            false,
            id,
            EventMask::POINTER_MOTION,
            MotionNotifyEvent {
                response_type: MOTION_NOTIFY_EVENT,
                event: id,
                root,
                event_x: 12,
                event_y: 16,
                same_screen: true,
                ..Default::default()
            },
        )
        .unwrap()
        .check()
        .unwrap();
        conn.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let LayeredEvent::Move { x: 12, y: 16, .. } = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                break;
            }
        }
        layered.set_focusable(true).unwrap();
        until(&|| conn.get_input_focus().unwrap().reply().unwrap().focus == id);
        layered.set_focusable(false).unwrap();
        until(&|| conn.get_input_focus().unwrap().reply().unwrap().focus == owner);
        layered.set_input_region(Some(&[])).unwrap();
        assert!(
            shape::get_rectangles(&*conn, id, shape::SK::INPUT)
                .unwrap()
                .reply()
                .unwrap()
                .rectangles
                .is_empty()
        );
        layered.set_input_region(None).unwrap();
        layered.hide().unwrap();
        assert!(!layered.is_shown());
        until(&|| {
            conn.get_window_attributes(id)
                .unwrap()
                .reply()
                .unwrap()
                .map_state
                == MapState::UNMAPPED
        });
        layered.show().unwrap();
        until(&|| {
            conn.get_window_attributes(id)
                .unwrap()
                .reply()
                .unwrap()
                .map_state
                == MapState::VIEWABLE
        });
        assert_eq!(read(), expected[..4], "backing survives hide/show");
        drop(layered);
        window_destroyed(&conn, id, "managed ARGB utility").unwrap();
        drop(owner_guard);
        window_destroyed(&conn, owner, "managed ARGB owner").unwrap();
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn layered_timeout_retains_native_resources_until_worker_exits() {
        let resource = Arc::new(());
        let retained = Arc::downgrade(&resource);
        let (release, wait) = mpsc::channel();
        let (send, done) = mpsc::channel();
        let worker = thread::spawn(move || wait.recv().unwrap());
        struct Resource(Arc<()>, mpsc::Sender<()>);
        impl Drop for Resource {
            fn drop(&mut self) {
                assert_eq!(Arc::strong_count(&self.0), 1);
                self.1.send(()).unwrap();
            }
        }
        let start = std::time::Instant::now();
        retire_worker(
            Resource(resource, send),
            Some(worker),
            |_| {},
            Duration::from_millis(10),
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(retained.upgrade().is_some());
        assert!(done.try_recv().is_err());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(1)).unwrap();
        // The resource destructor has run; the Arc itself drops just afterwards.
    }
}
