//! A decorated X11 editor with its own connection and bounded event loop.
//! The mirror and presentation threads never own or draw this window.
use super::model::Point;
use super::{
    Session,
    model::*,
    paint::{self, Image},
};
use crate::{
    linux::{canvas::Canvas, platform::Rect},
    winclip,
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::Cell,
    collections::HashMap,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, atomic::Ordering, mpsc},
    time::Duration,
};
use tiny_skia::{Pixmap, Transform};
use x11rb::{
    connection::{Connection, RequestConnection},
    properties::{WmHints, WmSizeHints, WmSizeHintsSpecification},
    protocol::{Event, xproto::*},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};
use zbus::{
    blocking::{Connection as BusConnection, MessageIterator, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

const TOP: f32 = 108.0;
const FOOT: f32 = 34.0;
const BG: [u8; 3] = [29, 30, 35];
const TEXT: [u8; 3] = [233, 234, 241];
const ACCENT: [u8; 3] = [100, 119, 250];

struct Drag {
    before: Edit,
    start: Point,
    anchor: Option<(Point, bool, bool)>,
    stroke: Option<Stroke>,
}
struct Editor {
    hwnd: u32,
    connection: Option<Arc<RustConnection>>,
    image: Image,
    base: Pixmap,
    canvas: Canvas,
    text: crate::bar::text::Text,
    history: History,
    drag: Option<Drag>,
    tool: Tool,
    color: usize,
    thickness: usize,
    scale: f32,
    size: (u32, u32),
    hover: Option<usize>,
    path: Option<PathBuf>,
    status: String,
    status_error: bool,
    closing: bool,
    dirty: Cell<bool>,
    session: Arc<Session>,
}
impl Editor {
    fn new(
        image: Image,
        path: Option<PathBuf>,
        scale: f32,
        size: (u32, u32),
        status: String,
        session: Arc<Session>,
    ) -> Result<Self> {
        Ok(Self {
            hwnd: 0,
            connection: None,
            history: History::new(image.width, image.height),
            base: paint::bitmap(&image)?,
            canvas: Canvas::new(size.0, size.1)?,
            text: crate::bar::text::Text::new(),
            image,
            drag: None,
            tool: Tool::Crop,
            color: 0,
            thickness: 1,
            scale,
            size,
            hover: None,
            path,
            status,
            status_error: false,
            closing: false,
            dirty: Cell::new(true),
            session,
        })
    }
    fn view(&self) -> View {
        View::fit(
            self.image.width,
            self.image.height,
            Area {
                left: 18.0 * self.scale,
                top: (TOP + 12.0) * self.scale,
                right: self.size.0 as f32 - 18.0 * self.scale,
                bottom: self.size.1 as f32 - (FOOT + 12.0) * self.scale,
            },
        )
    }

    fn buttons(&self) -> Vec<(usize, Area, String, bool, bool)> {
        let mut buttons = Vec::new();
        let s = self.scale;
        // Six columns fit the smallest useful editor width.
        let cell = ((self.size.0 as f32 / s - 24.0) / 6.0).min(108.0);
        for (i, (tool, label)) in TOOLS.iter().enumerate() {
            buttons.push((
                i,
                Area {
                    left: (12.0 + i as f32 * cell) * s,
                    top: 10.0 * s,
                    right: (8.0 + (i + 1) as f32 * cell) * s,
                    bottom: 42.0 * s,
                },
                label.to_string(),
                self.tool == *tool,
                true,
            ));
        }
        for i in 0..6 {
            buttons.push((
                6 + i,
                Area {
                    left: (12.0 + i as f32 * 30.0) * s,
                    top: 60.0 * s,
                    right: (36.0 + i as f32 * 30.0) * s,
                    bottom: 84.0 * s,
                },
                String::new(),
                self.color == i,
                true,
            ));
        }
        let labels = [
            format!("{} px", WIDTHS[self.thickness]),
            "Undo".into(),
            "Redo".into(),
            "Copy".into(),
            "Save as".into(),
            "Done".into(),
        ];
        let action_width = ((self.size.0 as f32 / s - 212.0) / 6.0).min(88.0);
        for (i, label) in labels.into_iter().enumerate() {
            buttons.push((
                12 + i,
                Area {
                    left: (200.0 + i as f32 * action_width) * s,
                    top: 55.0 * s,
                    right: (196.0 + (i + 1) as f32 * action_width) * s,
                    bottom: 90.0 * s,
                },
                label,
                false,
                match i {
                    1 => self.history.can_undo(),
                    2 => self.history.can_redo(),
                    _ => true,
                },
            ));
        }
        buttons
    }

    fn invalidate(&self) {
        self.dirty.set(true);
    }

    fn draw(&mut self) -> Result<()> {
        self.canvas.resize(self.size.0.max(1), self.size.1.max(1))?;
        self.canvas
            .pixmap
            .fill(tiny_skia::Color::from_rgba8(BG[0], BG[1], BG[2], 255));
        let v = self.view();
        let transform = Transform::from_row(v.scale, 0.0, 0.0, v.scale, v.x, v.y);
        paint::preview(
            &mut self.canvas.pixmap,
            &self.base,
            &self.history.current.strokes,
            transform,
        );
        if let Some(s) = self.drag.as_ref().and_then(|d| d.stroke.as_ref()) {
            paint::strokes(&mut self.canvas.pixmap, std::slice::from_ref(s), transform);
        }
        let c = self.history.current.crop;
        let (w, h) = (self.image.width as f32, self.image.height as f32);
        for r in [
            Area {
                left: 0.0,
                top: 0.0,
                right: w,
                bottom: c.top,
            },
            Area {
                left: 0.0,
                top: c.bottom,
                right: w,
                bottom: h,
            },
            Area {
                left: 0.0,
                top: c.top,
                right: c.left,
                bottom: c.bottom,
            },
            Area {
                left: c.right,
                top: c.top,
                right: w,
                bottom: c.bottom,
            },
        ] {
            paint::fill(&mut self.canvas.pixmap, r, BG, 0.72, transform);
        }
        paint::outline(
            &mut self.canvas.pixmap,
            c,
            ACCENT,
            1.5 * self.scale / v.scale,
            transform,
        );
        let handle = 3.5 * self.scale / v.scale;
        for (x, y) in [
            (c.left, c.top),
            ((c.left + c.right) / 2.0, c.top),
            (c.right, c.top),
            (c.left, (c.top + c.bottom) / 2.0),
            (c.right, (c.top + c.bottom) / 2.0),
            (c.left, c.bottom),
            ((c.left + c.right) / 2.0, c.bottom),
            (c.right, c.bottom),
        ] {
            paint::fill(
                &mut self.canvas.pixmap,
                Area {
                    left: x - handle,
                    top: y - handle,
                    right: x + handle,
                    bottom: y + handle,
                },
                ACCENT,
                1.0,
                transform,
            );
        }
        crate::bar::paint::rounded(
            &mut self.canvas,
            input::geom::Rect {
                x: 0.0,
                y: 0.0,
                w: self.size.0 as f64,
                h: (TOP * self.scale) as f64,
            },
            0.0,
            [39, 40, 47, 255],
        );
        for (id, area, label, selected, enabled) in self.buttons() {
            let fill = if (6..12).contains(&id) {
                COLORS[id - 6]
            } else if selected {
                [66, 76, 143]
            } else if self.hover == Some(id) && enabled {
                [63, 65, 78]
            } else {
                [47, 48, 57]
            };
            crate::bar::paint::rounded(
                &mut self.canvas,
                canvas_rect(area),
                5.0 * self.scale as f64,
                [fill[0], fill[1], fill[2], if enabled { 255 } else { 115 }],
            );
            if selected {
                // Stroke a rounded outline using the same radius as the fill.
                rounded_outline(
                    &mut self.canvas.pixmap,
                    area,
                    5.0 * self.scale,
                    2.0 * self.scale,
                    ACCENT,
                );
            }
            self.text(&label, area, if enabled { TEXT } else { [125, 127, 141] });
        }
        let hint = self.hover.map(|id| match id {
            0 => "Crop: drag a new area or resize its edges",
            1 => "Freehand pen",
            2 => "Straight line",
            3 => "Arrow",
            4 => "Rectangle",
            5 => "Translucent highlighter",
            6..=11 => "Drawing colour",
            12 => "Cycle thickness (image pixels), or press [ / ]",
            13 => "Undo (Ctrl+Z)",
            14 => "Redo (Ctrl+Y)",
            15 => "Copy (Ctrl+C)",
            16 => "Save as PNG (Ctrl+S)",
            _ => "Copy and close (Enter)",
        });
        let message = format!(
            "{} × {}   ·   {}",
            (c.right - c.left) as u32,
            (c.bottom - c.top) as u32,
            self.footer_message(hint)
        );
        self.text(
            &message,
            Area {
                left: 12.0 * self.scale,
                top: self.size.1 as f32 - FOOT * self.scale,
                right: self.size.0 as f32 - 12.0 * self.scale,
                bottom: self.size.1 as f32,
            },
            TEXT,
        );
        Ok(())
    }
    fn footer_message<'a>(&'a self, hint: Option<&'a str>) -> &'a str {
        if self.status_error {
            &self.status
        } else {
            hint.unwrap_or(&self.status)
        }
    }
    fn text(&mut self, text: &str, area: Area, color: [u8; 3]) {
        self.text.formatted(
            &mut self.canvas,
            text,
            canvas_rect(area),
            crate::bar::text::Format {
                size: 12.0 * self.scale,
                family: "Segoe UI",
                weight: cosmic_text::Weight::NORMAL,
                align: cosmic_text::Align::Center,
                center_y: true,
                wrap: false,
                line_height: None,
            },
            [color[0], color[1], color[2], 255],
        );
    }

    fn down(&mut self, p: Point) {
        if let Some((id, _, _, _, enabled)) = self
            .buttons()
            .into_iter()
            .find(|(_, r, _, _, _)| r.contains(p))
        {
            if enabled {
                self.action(id);
            }
            return;
        }
        let v = self.view();
        let end = v.screen(Point {
            x: self.image.width as f32,
            y: self.image.height as f32,
        });
        let screen = Area {
            left: v.x,
            top: v.y,
            right: end.x,
            bottom: end.y,
        };
        if !screen.contains(p) {
            return;
        }
        let p = v.image(p, self.image.width, self.image.height);
        let crop = self.history.current.crop;
        if self.tool != Tool::Crop && !crop.contains(p) {
            return;
        }
        self.drag = Some(Drag {
            before: self.history.current.clone(),
            start: p,
            anchor: (self.tool == Tool::Crop)
                .then(|| crop_anchor(crop, p, 7.0 * self.scale / v.scale))
                .flatten(),
            stroke: (self.tool != Tool::Crop).then(|| Stroke {
                tool: self.tool,
                points: vec![p],
                color: COLORS[self.color],
                width: WIDTHS[self.thickness],
            }),
        });
        self.invalidate();
    }

    fn motion(&mut self, p: Point) {
        let hover = self
            .buttons()
            .into_iter()
            .find(|(_, r, _, _, _)| r.contains(p))
            .map(|b| b.0);
        if hover != self.hover {
            self.hover = hover;
            self.invalidate();
        }
        let p = self.view().image(p, self.image.width, self.image.height);
        let Some(drag) = &mut self.drag else {
            return;
        };
        if let Some(stroke) = &mut drag.stroke {
            let c = drag.before.crop;
            let p = Point {
                x: p.x.clamp(c.left, c.right),
                y: p.y.clamp(c.top, c.bottom),
            };
            if matches!(stroke.tool, Tool::Pen | Tool::Highlight) {
                if stroke
                    .points
                    .last()
                    .is_none_or(|q| (q.x - p.x).hypot(q.y - p.y) >= 0.5)
                {
                    stroke.points.push(p);
                }
            } else {
                stroke.points.truncate(1);
                stroke.points.push(p);
            }
        } else {
            let c = drag.before.crop;
            let (a, p) = if let Some((anchor, x, y)) = drag.anchor {
                (
                    anchor,
                    Point {
                        x: if x { p.x } else { c.right },
                        y: if y { p.y } else { c.bottom },
                    },
                )
            } else {
                (drag.start, p)
            };
            self.history.current.crop = Area::between(a, p, self.image.width, self.image.height);
        }
        self.invalidate();
    }

    fn finish(&mut self) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let mut edit = self.history.current.clone();
        if let Some(stroke) = drag.stroke {
            edit.strokes.push(stroke);
        }
        self.history.current = drag.before;
        if let Some(conn) = &self.connection {
            // Release before export or a modal save dialog can block this loop.
            let release = (|| -> Result<()> {
                conn.ungrab_pointer(x11rb::CURRENT_TIME)?.check()?;
                conn.flush()?;
                Ok(())
            })();
            if let Err(e) = release {
                tracing::warn!("screenshot pointer release: {e:#}");
            }
        }
        if self.history.commit(edit) {
            self.publish();
        }
        self.invalidate();
    }

    fn publish(&mut self) -> bool {
        let result = (|| -> Result<(bool, bool)> {
            let image = paint::export(&self.image, &self.history.current)?;
            let png = image.png()?;
            anyhow::ensure!(!self.session.files.cancelled(), "screenshot export stopped");
            let copied = winclip::write_screenshot(
                self.hwnd as isize,
                &png,
                image.width,
                image.height,
                &image.bgra,
            )
            .is_some();
            let saved = match &self.path {
                Some(p) => self.session.files.update(p, &png).is_ok(),
                None => match self.session.files.save(&png) {
                    Ok(p) => {
                        self.path = Some(p);
                        true
                    }
                    Err(_) => false,
                },
            };
            tracing::info!(
                copied,
                saved,
                width = image.width,
                height = image.height,
                "screenshot edit published; clipboard bridge suppressed"
            );
            Ok((copied, saved))
        })();
        let (message, success) = match result {
            Ok((true, true)) => ("Copied and saved · Enter: done · Esc: close", true),
            Ok((false, true)) => ("Saved, clipboard busy. Ctrl+C to retry", false),
            Ok((true, false)) => ("Copied, save failed. Ctrl+S to save elsewhere", true),
            Ok((false, false)) => ("Copy and save failed. Ctrl+C to retry", false),
            Err(e) => {
                tracing::warn!("screenshot export: {e:#}");
                ("Couldn't render screenshot. Ctrl+C to retry", false)
            }
        };
        self.status = message.into();
        self.status_error = !success;
        self.invalidate();
        success
    }

    fn save_as(&mut self) -> Result<()> {
        if self.session.stopping() {
            return Ok(());
        }
        let initial = self.path.clone().unwrap_or_else(|| {
            directories::UserDirs::new()
                .map(|user| {
                    user.picture_dir()
                        .unwrap_or(user.home_dir())
                        .join("Screenshot.png")
                })
                .unwrap_or_else(|| std::env::temp_dir().join("Screenshot.png"))
        });
        let Some(path) = save_dialog(self.hwnd, &initial, &self.session)? else {
            return Ok(());
        };
        if self.session.stopping() {
            return Ok(());
        }
        let image = paint::export(&self.image, &self.history.current)?;
        self.session.files.update(&path, &image.png()?)?;
        self.status = "Saved a separate PNG · Original keeps updating".into();
        self.status_error = false;
        self.invalidate();
        Ok(())
    }
    fn action(&mut self, id: usize) {
        self.finish();
        if self.session.stopping() {
            return;
        }
        match id {
            0..=5 => self.tool = TOOLS[id].0,
            6..=11 => self.color = id - 6,
            12 => self.thickness = (self.thickness + 1) % WIDTHS.len(),
            13 => {
                if self.history.undo() {
                    self.publish();
                }
            }
            14 => {
                if self.history.redo() {
                    self.publish();
                }
            }
            15 => {
                self.publish();
            }
            16 => {
                if let Err(e) = self.save_as() {
                    tracing::warn!("screenshot save as: {e:#}");
                    self.status = if e.is::<SaveDialogUnavailable>() {
                        "Save as unavailable. Install kdialog or zenity. Ctrl+S to retry"
                    } else {
                        "Couldn't save PNG. Ctrl+S to retry"
                    }
                    .into();
                    self.status_error = true;
                }
            }
            17 if self.publish() => self.close(),
            _ => {}
        }
        self.invalidate();
    }

    fn key(&mut self, key: usize, ctrl: bool) {
        match (ctrl, key) {
            (true, 0x5A) => self.action(13),
            (true, 0x59) => self.action(14),
            (true, 0x43) => self.action(15),
            (true, 0x53) => self.action(16),
            (_, 0x0D) => self.action(17),
            (_, 0x1B) => {
                self.finish();
                self.close();
            }
            (false, 0x31..=0x36) => self.action(key - 0x31),
            (false, 0xDB) => {
                self.thickness = (self.thickness + WIDTHS.len() - 1) % WIDTHS.len();
            }
            (false, 0xDD) => self.action(12),
            _ => {}
        }
        self.invalidate();
    }

    fn close(&mut self) {
        self.closing = true;
    }
}

fn canvas_rect(a: Area) -> input::geom::Rect {
    input::geom::Rect {
        x: a.left as f64,
        y: a.top as f64,
        w: (a.right - a.left) as f64,
        h: (a.bottom - a.top) as f64,
    }
}
fn rounded_outline(out: &mut Pixmap, a: Area, r: f32, width: f32, rgb: [u8; 3]) {
    if let Some(path) = crate::bar::paint::rounded_path(canvas_rect(a), r as f64) {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
        out.stroke_path(
            &path,
            &paint,
            &tiny_skia::Stroke {
                width,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }
}

#[derive(Debug)]
struct SaveDialogUnavailable;
impl std::fmt::Display for SaveDialogUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Save as requires a desktop portal, kdialog or zenity")
    }
}
impl std::error::Error for SaveDialogUnavailable {}

fn save_dialog(owner: u32, initial: &Path, session: &Session) -> Result<Option<PathBuf>> {
    select_save_dialog(|backend| {
        if session.stopping() {
            return Ok(None);
        }
        match backend {
            SaveBackend::Portal => portal_save_dialog(owner, initial, session),
            SaveBackend::Kdialog => native_save_dialog(true, owner, initial, session),
            SaveBackend::Zenity => native_save_dialog(false, owner, initial, session),
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveBackend {
    Portal,
    Kdialog,
    Zenity,
}

fn select_save_dialog(
    mut open: impl FnMut(SaveBackend) -> Result<Option<PathBuf>>,
) -> Result<Option<PathBuf>> {
    let mut failure = None;
    for backend in [
        SaveBackend::Portal,
        SaveBackend::Kdialog,
        SaveBackend::Zenity,
    ] {
        match open(backend) {
            Ok(path) => return Ok(path), // Cancellation must not open another dialog.
            Err(e) => {
                tracing::debug!(?backend, "PNG save dialog unavailable: {e:#}");
                if backend != SaveBackend::Portal
                    && !e
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    failure = Some(e);
                }
            }
        }
    }
    Err(failure.unwrap_or_else(|| SaveDialogUnavailable.into()))
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// A private connection lives until Response, including while the user thinks.
/// Closing it wakes the signal reader on every exit path, including errors.
struct PortalRequest {
    connection: BusConnection,
    handle: Option<OwnedObjectPath>,
    readers: Vec<std::thread::JoinHandle<()>>,
}
impl Drop for PortalRequest {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle
            && let Ok(request) = Proxy::new(&self.connection, PORTAL, handle.as_str(), REQUEST)
        {
            let _ = request.call_noreply("Close", &());
        }
        let _ = self.connection.clone().close();
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

fn portal_save_dialog(owner: u32, initial: &Path, session: &Session) -> Result<Option<PathBuf>> {
    let mut initial = initial.to_path_buf();
    loop {
        let connection = zbus::blocking::connection::Builder::session()?
            .method_timeout(Duration::from_secs(1))
            .build()?;
        let Some(raw) = portal_save_request(connection, owner, &initial, session)? else {
            return Ok(None);
        };
        let (path, appended) = png_destination(raw);
        if !appended || !path.exists() {
            return Ok(Some(path));
        }
        // The portal confirmed the extensionless name, not the existing PNG.
        // Ask again with the actual target so its overwrite prompt covers it.
        initial = path;
    }
}

fn portal_save_request(
    connection: BusConnection,
    owner: u32,
    initial: &Path,
    session: &Session,
) -> Result<Option<PathBuf>> {
    let mut request = PortalRequest {
        connection,
        handle: None,
        readers: Vec::new(),
    };
    // Subscribe before SaveFile: a fast backend may respond before the method
    // reply. Filter by the returned handle afterwards, including older portals.
    let response_rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL)?
        .interface(REQUEST)?
        .member("Response")?
        .build();
    let owner_rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")?
        .path("/org/freedesktop/DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, PORTAL)?
        .build();
    let (tx, rx) = mpsc::channel();
    for (name, rule) in [
        ("png-portal-response", response_rule),
        ("png-portal-owner", owner_rule),
    ] {
        let signals = MessageIterator::for_match_rule(rule, &request.connection, Some(8))?;
        let tx = tx.clone();
        let reader = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for signal in signals {
                    if tx.send(signal).is_err() {
                        break;
                    }
                }
            })?;
        request.readers.push(reader);
    }
    drop(tx);
    if session.stopping() {
        return Ok(None);
    }
    let token = {
        use std::io::Read;
        let mut random = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        format!("lumipane_{:032x}", u128::from_ne_bytes(random))
    };
    let sender = request
        .connection
        .unique_name()
        .context("PNG portal bus name")?;
    request.handle = Some(
        format!(
            "{PORTAL_PATH}/request/{}/{token}",
            sender.as_str().trim_start_matches(':').replace('.', "_")
        )
        .try_into()?,
    );
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("modal", Value::from(true));
    options.insert("accept_label", Value::from("Save"));
    let name = initial.file_name().unwrap_or_default().to_string_lossy();
    options.insert("current_name", Value::from(name.as_ref()));
    if let Some(folder) = initial.parent() {
        let mut bytes = folder.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        options.insert("current_folder", Value::from(bytes));
    }
    options.insert(
        "filters",
        Value::from(vec![("PNG image", vec![(0u32, "*.[pP][nN][gG]")])]),
    );
    let reply = request.connection.call_method(
        Some(PORTAL),
        PORTAL_PATH,
        Some("org.freedesktop.portal.FileChooser"),
        "SaveFile",
        &(format!("x11:{owner:x}"), "Lumipane · Screenshot", options),
    )?;
    let portal_sender = reply
        .header()
        .sender()
        .context("PNG portal reply omitted sender")?
        .to_owned();
    let handle: OwnedObjectPath = reply.body().deserialize()?;
    request.handle = Some(handle.clone());
    loop {
        if session.stopping() {
            return Ok(None);
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(signal) => {
                let signal = signal?;
                let header = signal.header();
                if header.sender().map(|s| s.as_str()) == Some("org.freedesktop.DBus")
                    && header.interface().map(|i| i.as_str()) == Some("org.freedesktop.DBus")
                    && header.member().map(|m| m.as_str()) == Some("NameOwnerChanged")
                {
                    let (name, old, new): (String, String, String) = signal.body().deserialize()?;
                    ensure!(
                        name != PORTAL || old != portal_sender.as_str() || old == new,
                        "PNG portal stopped or restarted"
                    );
                    continue;
                }
                if header.interface().map(|i| i.as_str()) != Some(REQUEST)
                    || header.member().map(|m| m.as_str()) != Some("Response")
                    || header.sender() != Some(&portal_sender)
                    || header.path().map(|p| p.as_str()) != Some(handle.as_str())
                {
                    continue;
                }
                request.handle = None; // Response already destroyed the request.
                let (code, results) = signal.body().deserialize()?;
                return portal_response(code, results);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                ensure!(!request.connection.is_closed(), "PNG portal disconnected");
            }
            Err(e) => return Err(e).context("PNG portal response stream ended"),
        }
    }
}

fn portal_response(code: u32, mut results: HashMap<String, OwnedValue>) -> Result<Option<PathBuf>> {
    if code == 1 {
        return Ok(None);
    }
    ensure!(code == 0, "PNG portal failed with response {code}");
    let uris = Vec::<String>::try_from(results.remove("uris").context("PNG portal omitted uris")?)?;
    ensure!(uris.len() == 1, "PNG portal must return exactly one file");
    Ok(Some(winclip::file_uri_path(&uris[0]).context(
        "PNG portal returned an invalid local file URI",
    )?))
}

/// Native KDE/GTK dialogs provide overwrite confirmation; no shell interpolation.
fn native_save_dialog(
    kde: bool,
    owner: u32,
    initial: &Path,
    session: &Session,
) -> Result<Option<PathBuf>> {
    let mut command = dialog_command(kde, owner);
    if kde {
        command
            .arg("--getsavefilename")
            .arg(initial)
            .arg("*.png|PNG image");
    } else {
        command
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                "--file-filter=PNG image | *.png",
                "--filename",
            ])
            .arg(initial);
    }
    let spawn = |cmd: &mut Command| cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let Some(bytes) = wait_dialog(
        spawn(&mut command).context("open PNG save dialog")?,
        session,
    )?
    else {
        return Ok(None);
    };
    let Some(raw) = dialog_path(bytes)? else {
        return Ok(None);
    };
    let (path, appended) = png_destination(raw);
    // Zenity may return an extensionless name. Confirm the actual PNG target,
    // rather than overwriting a different file after its overwrite prompt.
    if appended && path.exists() {
        let mut confirm = dialog_command(kde, owner);
        let text = format!("{} already exists. Replace it?", path.display());
        if kde {
            confirm.args(["--warningyesno", &text, "--defaultno"]);
        } else {
            confirm.args(["--question", "--no-markup", "--text", &text]);
        }
        if wait_dialog(
            spawn(&mut confirm).context("confirm PNG replacement")?,
            session,
        )?
        .is_none()
        {
            return Ok(None);
        }
    }
    Ok(Some(path))
}

fn dialog_command(kde: bool, owner: u32) -> Command {
    if kde {
        let mut command = Command::new("kdialog");
        command.env("QT_QPA_PLATFORM", "xcb").args([
            "--attach",
            &owner.to_string(),
            "--title",
            "Lumipane · Screenshot",
        ]);
        command
    } else {
        let mut command = Command::new("zenity");
        command
            .env("GDK_BACKEND", "x11")
            .arg("--title=Lumipane · Screenshot");
        command
    }
}

fn wait_dialog(child: std::process::Child, session: &Session) -> Result<Option<Vec<u8>>> {
    let mut child = DialogChild(child);
    // Drain stdout concurrently so even a long filename cannot fill the pipe.
    let output = child.0.stdout.take().context("PNG dialog stdout")?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut bytes = Vec::new();
        output.take(1 << 20).read_to_end(&mut bytes).map(|_| bytes)
    });
    loop {
        if session.stopping() {
            let _ = child.0.kill();
            let _ = child.0.wait();
            let _ = reader.join();
            return Ok(None);
        }
        if let Some(status) = child.0.try_wait()? {
            let bytes = reader
                .join()
                .map_err(|_| anyhow::anyhow!("PNG dialog reader panicked"))??;
            if status.code() == Some(1) {
                return Ok(None);
            }
            ensure!(status.success(), "PNG dialog failed: {status}");
            return Ok(Some(bytes));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn png_destination(mut path: PathBuf) -> (PathBuf, bool) {
    let appended = path.extension().is_none();
    if appended {
        path.set_extension("png");
    }
    (path, appended)
}

struct DialogChild(std::process::Child);
impl Drop for DialogChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn dialog_path(mut bytes: Vec<u8>) -> Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    ensure!(path.is_absolute(), "PNG dialog returned a relative path");
    Ok(Some(path))
}

/// Server pixel format for the root visual (normally 24-bit RGB in 32 bits).
#[derive(Clone, Copy)]
struct Pixels {
    depth: u8,
    bpp: u8,
    pad: u8,
    lsb: bool,
    masks: [u32; 3],
}
impl Pixels {
    fn stride(self, width: usize) -> usize {
        (width * self.bpp as usize).div_ceil(self.pad as usize) * (self.pad as usize / 8)
    }
    fn encode(self, rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
        let stride = self.stride(width);
        let mut bytes = vec![0; stride * height];
        let size = self.bpp as usize / 8;
        for y in 0..height {
            for x in 0..width {
                let rgb = &rgba[(y * width + x) * 4..][..3];
                let mut pixel = 0u32;
                for (&c, mask) in rgb.iter().zip(self.masks) {
                    let max = mask >> mask.trailing_zeros();
                    pixel |= ((((c as u64 * max as u64 + 127) / 255) as u32)
                        << mask.trailing_zeros())
                        & mask;
                }
                let value = if self.lsb {
                    pixel.to_le_bytes()
                } else {
                    pixel.to_be_bytes()
                };
                let value = if self.lsb {
                    &value[..size]
                } else {
                    &value[4 - size..]
                };
                bytes[y * stride + x * size..][..size].copy_from_slice(value);
            }
        }
        bytes
    }
}
struct NativeWindow {
    conn: Arc<RustConnection>,
    id: u32,
    cursor: Option<u32>,
    gc: u32,
    buffer: Option<(u32, u16, u16)>,
    pixels: Pixels,
    delete: u32,
    protocols: u32,
    session: Arc<Session>,
}
impl Drop for NativeWindow {
    fn drop(&mut self) {
        self.session.hwnd.store(0, Ordering::Release);
        if let Some((id, _, _)) = self.buffer {
            let _ = self.conn.free_pixmap(id);
        }
        if let Some(cursor) = self.cursor {
            let _ = self.conn.free_cursor(cursor);
        }
        let _ = self.conn.free_gc(self.gc);
        let _ = self.conn.destroy_window(self.id);
        let _ = self.conn.flush();
    }
}
impl NativeWindow {
    fn new(size: (u32, u32), scale: f32, work: Rect, session: Arc<Session>) -> Result<Self> {
        let (conn, screen) = x11rb::connect(None).context("screenshot X11 connection")?;
        let root = &conn.setup().roots[screen];
        let visual = root
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == root.root_visual)
            .context("screenshot root visual")?;
        ensure!(
            visual.class == VisualClass::TRUE_COLOR,
            "screenshot requires a TrueColor X11 visual"
        );
        let format = conn
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == root.root_depth)
            .context("screenshot X11 pixel format")?;
        ensure!(
            [16, 24, 32].contains(&format.bits_per_pixel)
                && [8, 16, 32].contains(&format.scanline_pad),
            "unsupported X11 pixel layout"
        );
        let pixels = Pixels {
            depth: root.root_depth,
            bpp: format.bits_per_pixel,
            pad: format.scanline_pad,
            lsb: conn.setup().image_byte_order == ImageOrder::LSB_FIRST,
            masks: [visual.red_mask, visual.green_mask, visual.blue_mask],
        };
        ensure!(
            pixels.masks.iter().all(|m| *m != 0),
            "invalid X11 RGB masks"
        );
        let id = conn.generate_id()?;
        let gc = conn.generate_id()?;
        let x = work.left + (work.right - work.left - size.0 as i32) / 2;
        let y = work.top + (work.bottom - work.top - size.1 as i32) / 2;
        conn.create_window(
            root.root_depth,
            id,
            root.root,
            x as i16,
            y as i16,
            size.0 as u16,
            size.1 as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            root.root_visual,
            &CreateWindowAux::new()
                .background_pixel(root.black_pixel)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::STRUCTURE_NOTIFY
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::KEY_PRESS
                        | EventMask::FOCUS_CHANGE
                        | EventMask::LEAVE_WINDOW,
                ),
        )?
        .check()?;
        // Own resources immediately so initialization errors cannot leak a window.
        let mut native = Self {
            conn: Arc::new(conn),
            id,
            cursor: None,
            gc,
            buffer: None,
            pixels,
            delete: 0,
            protocols: 0,
            session,
        };
        native
            .conn
            .create_gc(gc, id, &CreateGCAux::new().graphics_exposures(0))?
            .check()?;
        native.protocols = native.atom("WM_PROTOCOLS")?;
        native.delete = native.atom("WM_DELETE_WINDOW")?;
        native
            .conn
            .change_property32(
                PropMode::REPLACE,
                id,
                native.protocols,
                AtomEnum::ATOM,
                &[native.delete],
            )?
            .check()?;
        let utf8 = native.atom("UTF8_STRING")?;
        native
            .conn
            .change_property8(
                PropMode::REPLACE,
                id,
                native.atom("_NET_WM_NAME")?,
                utf8,
                "Lumipane · Screenshot".as_bytes(),
            )?
            .check()?;
        native
            .conn
            .change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                b"Lumipane - Screenshot",
            )?
            .check()?;
        native
            .conn
            .change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                b"lumipane\0Lumipane\0",
            )?
            .check()?;
        native
            .conn
            .change_property32(
                PropMode::REPLACE,
                id,
                native.atom("_NET_WM_WINDOW_TYPE")?,
                AtomEnum::ATOM,
                &[native.atom("_NET_WM_WINDOW_TYPE_NORMAL")?],
            )?
            .check()?;
        native
            .conn
            .change_property32(
                PropMode::REPLACE,
                id,
                native.atom("_NET_WM_PID")?,
                AtomEnum::CARDINAL,
                &[std::process::id()],
            )?
            .check()?;
        let font = native.conn.generate_id()?;
        native.conn.open_font(font, b"cursor")?.check()?;
        let cursor = native.conn.generate_id()?;
        let created = native
            .conn
            .create_glyph_cursor(cursor, font, font, 34, 35, 0, 0, 0, 65535, 65535, 65535)?
            .check();
        native.conn.close_font(font)?.check()?;
        created?;
        native.cursor = Some(cursor);
        native
            .conn
            .change_window_attributes(id, &ChangeWindowAttributesAux::new().cursor(cursor))?
            .check()?;
        let mut hints = WmSizeHints::new();
        hints.position = Some((WmSizeHintsSpecification::UserSpecified, x, y));
        hints.min_size = Some(((660.0 * scale) as i32, (360.0 * scale) as i32));
        hints.set_normal_hints(&*native.conn, id)?.check()?;
        let mut hints = WmHints::new();
        hints.input = Some(true);
        hints.set(&*native.conn, id)?.check()?;
        native.session.hwnd.store(id as isize, Ordering::Release);
        Ok(native)
    }
    fn atom(&self, name: &str) -> Result<u32> {
        Ok(self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
    }
    fn present(&mut self, pixmap: &Pixmap) -> Result<()> {
        let (width, height) = (
            u16::try_from(pixmap.width())?,
            u16::try_from(pixmap.height())?,
        );
        if self
            .buffer
            .is_none_or(|(_, w, h)| (w, h) != (width, height))
        {
            let id = self.conn.generate_id()?;
            self.conn
                .create_pixmap(self.pixels.depth, id, self.id, width, height)?
                .check()?;
            if let Some((old, _, _)) = self.buffer.replace((id, width, height)) {
                self.conn.free_pixmap(old)?.check()?;
            }
        }
        let drawable = self.buffer.unwrap().0;
        let budget = self.conn.maximum_request_bytes().saturating_sub(32);
        ensure!(budget >= 4, "X11 request limit too small");
        let tile_width = (width as usize).min(budget / 4);
        for x in (0..width as usize).step_by(tile_width) {
            let w = tile_width.min(width as usize - x);
            let rows = (budget / self.pixels.stride(w)).max(1).min(height as usize);
            for y in (0..height as usize).step_by(rows) {
                let h = rows.min(height as usize - y);
                let mut rgba = Vec::with_capacity(w * h * 4);
                for row in y..y + h {
                    let offset = (row * width as usize + x) * 4;
                    rgba.extend_from_slice(&pixmap.data()[offset..offset + w * 4]);
                }
                self.conn
                    .put_image(
                        ImageFormat::Z_PIXMAP,
                        drawable,
                        self.gc,
                        w as u16,
                        h as u16,
                        x as i16,
                        y as i16,
                        0,
                        self.pixels.depth,
                        &self.pixels.encode(&rgba, w, h),
                    )?
                    .check()?;
            }
        }
        self.conn
            .copy_area(drawable, self.id, self.gc, 0, 0, 0, 0, width, height)?
            .check()?;
        self.conn.flush()?;
        Ok(())
    }
    fn grab(&self) -> Result<()> {
        self.conn
            .grab_pointer(
                false,
                self.id,
                EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )?
            .reply()?;
        Ok(())
    }
}

struct Keyboard {
    min: u8,
    stride: usize,
    symbols: Vec<u32>,
}
impl Keyboard {
    fn load(c: &RustConnection) -> Result<Self> {
        let s = c.setup();
        let count = u8::try_from(u16::from(s.max_keycode) - u16::from(s.min_keycode) + 1)?;
        let keys = c.get_keyboard_mapping(s.min_keycode, count)?.reply()?;
        ensure!(keys.keysyms_per_keycode > 0, "empty X11 keyboard mapping");
        Ok(Self {
            min: s.min_keycode,
            stride: keys.keysyms_per_keycode as usize,
            symbols: keys.keysyms,
        })
    }
    fn key(&self, code: u8) -> Option<usize> {
        let i = code.checked_sub(self.min)? as usize * self.stride;
        // Windows shortcuts use the base key, regardless of Shift/Caps Lock.
        match *self.symbols.get(i)? {
            0xff0d | 0xff8d => Some(0x0d),
            0xff1b => Some(0x1b),
            0x5b => Some(0xdb),
            0x5d => Some(0xdd),
            k @ 0x61..=0x7a => Some((k - 0x20) as usize),
            k => Some(k as usize),
        }
    }
}

pub(super) fn run(
    image: Image,
    path: Option<PathBuf>,
    scale: f32,
    work: Rect,
    status: String,
    session: Arc<Session>,
) -> Result<()> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let size = (
        ((960.0 * scale)
            .min((work.right - work.left) as f32 * 0.94)
            .max(400.0) as u32)
            .min(32767),
        ((900.0 * scale)
            .min((work.bottom - work.top) as f32 * 0.92)
            .max(300.0) as u32)
            .min(32767),
    );
    let mut native = NativeWindow::new(size, scale, work, session.clone())?;
    let mut keys = Keyboard::load(&native.conn)?;
    let mut editor = Editor::new(image, path, scale, size, status, session.clone())?;
    editor.hwnd = native.id;
    editor.connection = Some(native.conn.clone());
    if session.stopping() {
        return Ok(());
    }
    native.conn.map_window(native.id)?.check()?;
    native.conn.flush()?;
    tracing::info!("screenshot editor opened");
    while !editor.closing {
        if session.stopping() {
            editor.finish();
            break;
        }
        // Bound each batch so motion floods cannot starve shutdown or repaint.
        for _ in 0..128 {
            let Some(event) = native.conn.poll_for_event()? else {
                break;
            };
            let held = editor.drag.is_some();
            match event {
                Event::Expose(_) => editor.invalidate(),
                Event::ConfigureNotify(e) => {
                    let size = (u32::from(e.width).max(1), u32::from(e.height).max(1));
                    if size != editor.size {
                        editor.size = size;
                        editor.invalidate();
                    }
                }
                Event::ButtonPress(e) if e.detail == 1 => {
                    native
                        .conn
                        .set_input_focus(InputFocus::PARENT, native.id, x11rb::CURRENT_TIME)?
                        .check()?;
                    editor.down(Point {
                        x: e.event_x as f32,
                        y: e.event_y as f32,
                    });
                }
                Event::MotionNotify(e) => {
                    if editor.drag.is_some() && !e.state.contains(KeyButMask::BUTTON1) {
                        editor.finish();
                    }
                    editor.motion(Point {
                        x: e.event_x as f32,
                        y: e.event_y as f32,
                    });
                }
                Event::ButtonRelease(e) if e.detail == 1 => {
                    editor.motion(Point {
                        x: e.event_x as f32,
                        y: e.event_y as f32,
                    });
                    editor.finish();
                }
                Event::FocusOut(e)
                    if e.mode != NotifyMode::GRAB && e.mode != NotifyMode::UNGRAB =>
                {
                    editor.finish()
                }
                Event::LeaveNotify(_) if editor.drag.is_none() => {
                    editor.hover = None;
                    editor.invalidate();
                }
                Event::KeyPress(e) => {
                    if let Some(key) = keys.key(e.detail) {
                        editor.key(key, e.state.contains(KeyButMask::CONTROL));
                    }
                }
                Event::MappingNotify(_) => keys = Keyboard::load(&native.conn)?,
                Event::ClientMessage(e)
                    if e.window == native.id
                        && e.format == 32
                        && e.type_ == native.protocols
                        && e.data.as_data32()[0] == native.delete =>
                {
                    editor.finish();
                    editor.close();
                }
                Event::DestroyNotify(e) if e.window == native.id => {
                    editor.finish();
                    editor.close();
                }
                Event::Error(e) => anyhow::bail!("screenshot X11: {e:?}"),
                _ => {}
            }
            if !held && editor.drag.is_some() {
                native.grab()?;
            }
            if editor.closing || session.stopping() {
                break;
            }
        }
        if !editor.closing && editor.dirty.replace(false) {
            editor.draw()?;
            native.present(&editor.canvas.pixmap)?;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    tracing::info!("screenshot editor closed");
    Ok(())
}

/// The editor's actual draw path, with a synthetic image and no window/clipboard.
#[cfg(test)]
pub(super) fn preview(scale: f32) -> Result<Pixmap> {
    let mut image = Image {
        width: 800,
        height: 1600,
        bgra: vec![255; 800 * 1600 * 4],
    };
    for (i, pixel) in image.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *pixel = if i / 800 % 320 < 160 {
            [225, 217, 204, 255]
        } else {
            [245, 244, 241, 255]
        };
    }
    let mut editor = Editor::new(
        image,
        None,
        scale,
        (
            (800.0 * scale).round() as u32,
            (700.0 * scale).round() as u32,
        ),
        "Ready".into(),
        Arc::new(Session::default()),
    )?;
    editor.history.current.crop = Area {
        left: 80.0,
        top: 160.0,
        right: 720.0,
        bottom: 1440.0,
    };
    editor.history.current.strokes.push(Stroke {
        tool: Tool::Arrow,
        points: vec![
            Point {
                x: 160.0,
                y: 1040.0,
            },
            Point { x: 640.0, y: 480.0 },
        ],
        color: COLORS[0],
        width: 32.0,
    });
    editor.draw()?;
    Ok(editor.canvas.pixmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn editor(scale: f32, size: (u32, u32)) -> Editor {
        Editor::new(
            Image {
                width: 100,
                height: 200,
                bgra: vec![255; 100 * 200 * 4],
            },
            None,
            scale,
            size,
            "Ready".into(),
            Arc::new(Session::default()),
        )
        .unwrap()
    }
    #[test]
    fn toolbar_fits_without_overlap_at_common_dpi() {
        for (scale, size) in [
            (1.0, (660, 600)),
            (1.5, (1100, 900)),
            (1.75, (1155, 900)),
            (2.0, (1320, 1000)),
        ] {
            let e = editor(scale, size);
            let buttons = e.buttons();
            assert_eq!(buttons.len(), 18);
            for (i, (_, a, _, _, _)) in buttons.iter().enumerate() {
                assert!(
                    a.left >= 0.0
                        && a.right <= size.0 as f32
                        && a.top >= 0.0
                        && a.bottom <= TOP * scale
                );
                for (_, b, _, _, _) in &buttons[i + 1..] {
                    assert!(
                        a.right <= b.left
                            || a.left >= b.right
                            || a.bottom <= b.top
                            || a.top >= b.bottom
                    );
                }
            }
        }
    }
    #[test]
    fn editor_preview_renders_opaque_chrome_and_image_at_fractional_dpi() {
        let mut e = editor(1.75, (1400, 1200));
        for (i, pixel) in e.image.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *pixel = if i / 100 % 40 < 20 {
                [225, 217, 204, 255]
            } else {
                [245, 244, 241, 255]
            };
        }
        e.base = paint::bitmap(&e.image).unwrap();
        e.history.current.crop = Area {
            left: 10.0,
            top: 20.0,
            right: 90.0,
            bottom: 180.0,
        };
        e.history.current.strokes.push(Stroke {
            tool: Tool::Arrow,
            points: vec![Point { x: 20.0, y: 130.0 }, Point { x: 80.0, y: 60.0 }],
            color: COLORS[0],
            width: 4.0,
        });
        e.draw().unwrap();
        assert_eq!(&e.canvas.pixmap.data()[..4], &[39, 40, 47, 255]);
        assert!(
            e.canvas
                .pixmap
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 255)
        );
        if let Some(path) = std::env::var_os("LUMIPANE_TEST_SHOT_PREVIEW") {
            let mut bgra = e.canvas.pixmap.data().to_vec();
            for p in bgra.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
            std::fs::write(
                path,
                Image {
                    width: e.size.0,
                    height: e.size.1,
                    bgra,
                }
                .png()
                .unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn drawing_stays_within_crop_and_shortcuts_match_windows() {
        let mut e = editor(1.75, (1400, 1200));
        e.session.files.cancel(); // Exercise interaction without disk or clipboard effects.
        e.key(0x32, false);
        assert_eq!(e.tool, Tool::Pen);
        e.key(0xdd, false);
        assert_eq!(e.thickness, 2);
        e.key(0xdb, false);
        assert_eq!(e.thickness, 1);
        e.history.current.crop = Area {
            left: 10.0,
            top: 20.0,
            right: 70.0,
            bottom: 150.0,
        };
        let v = e.view();
        e.down(v.screen(Point { x: 20.0, y: 30.0 }));
        e.motion(v.screen(Point { x: 100.0, y: 200.0 }));
        e.finish();
        assert_eq!(
            e.history.current.strokes[0].points.last(),
            Some(&Point { x: 70.0, y: 150.0 })
        );
        e.key(0x5a, true);
        assert!(e.history.current.strokes.is_empty());
        e.key(0x59, true);
        assert_eq!(e.history.current.strokes.len(), 1);
        e.key(0x1b, false);
        assert!(e.closing);
    }
    #[test]
    fn pixel_formats_handle_masks_padding_and_endianness() {
        let mut p = Pixels {
            depth: 24,
            bpp: 32,
            pad: 32,
            lsb: true,
            masks: [0xff0000, 0xff00, 0xff],
        };
        let rgb = [10, 20, 30, 255];
        assert_eq!(p.encode(&rgb, 1, 1), [30, 20, 10, 0]);
        p.lsb = false;
        assert_eq!(p.encode(&rgb, 1, 1), [0, 10, 20, 30]);
        p.bpp = 24;
        assert_eq!(p.encode(&rgb, 1, 1), [10, 20, 30, 0]);
        p = Pixels {
            depth: 16,
            bpp: 16,
            pad: 32,
            lsb: true,
            masks: [0xf800, 0x7e0, 0x1f],
        };
        assert_eq!(p.encode(&[255, 0, 0, 255], 1, 1), [0, 248, 0, 0]);
    }
    #[test]
    fn dialog_paths_keep_spaces_and_default_png_extension_is_explicit() {
        assert_eq!(
            dialog_path(b"/tmp/a b\n".to_vec()).unwrap(),
            Some(PathBuf::from("/tmp/a b"))
        );
        assert_eq!(
            dialog_path(b"/tmp/a.PNG\n".to_vec()).unwrap(),
            Some(PathBuf::from("/tmp/a.PNG"))
        );
        assert!(dialog_path(b"relative.png\n".to_vec()).is_err());
        assert!(dialog_path(vec![]).unwrap().is_none());
        assert_eq!(
            png_destination(PathBuf::from("/tmp/a b")),
            (PathBuf::from("/tmp/a b.png"), true)
        );
        assert_eq!(
            png_destination(PathBuf::from("/tmp/a.PNG")),
            (PathBuf::from("/tmp/a.PNG"), false)
        );
    }
    #[test]
    fn save_error_remains_visible_while_save_button_is_hovered() {
        let mut e = editor(1.0, (660, 600));
        e.hover = Some(16);
        e.status = "Save as unavailable. Install kdialog or zenity. Ctrl+S to retry".into();
        e.status_error = true;
        assert_eq!(e.footer_message(Some("Save as PNG (Ctrl+S)")), e.status);
        e.status_error = false;
        assert_eq!(
            e.footer_message(Some("Save as PNG (Ctrl+S)")),
            "Save as PNG (Ctrl+S)"
        );
    }

    #[test]
    fn save_dialog_fallback_order_and_cancellation_are_preserved() {
        let backends = [
            SaveBackend::Portal,
            SaveBackend::Kdialog,
            SaveBackend::Zenity,
        ];
        for (selected, backend) in backends.iter().enumerate() {
            // Both success and cancellation terminate the chain immediately.
            for path in [Some(PathBuf::from("/tmp/a.png")), None] {
                let mut attempted = Vec::new();
                let result = select_save_dialog(|current| {
                    attempted.push(current);
                    if current == *backend {
                        Ok(path.clone())
                    } else {
                        anyhow::bail!("backend unavailable")
                    }
                })
                .unwrap();
                assert_eq!(result, path);
                assert_eq!(attempted, backends[..=selected]);
            }
        }
    }

    #[test]
    fn save_dialog_missing_helpers_offer_installation_and_runtime_failures_survive() {
        let result = select_save_dialog(|backend| match backend {
            SaveBackend::Portal => anyhow::bail!("no portal backend"),
            _ => Err(std::io::Error::from(std::io::ErrorKind::NotFound))
                .context("open PNG save dialog"),
        });
        assert!(result.unwrap_err().is::<SaveDialogUnavailable>());

        let result = select_save_dialog(|backend| match backend {
            SaveBackend::Kdialog => anyhow::bail!("native dialog failed"),
            _ => Err(std::io::Error::from(std::io::ErrorKind::NotFound).into()),
        });
        assert_eq!(result.unwrap_err().to_string(), "native dialog failed");
    }

    fn portal_results(uris: &[&str]) -> HashMap<String, OwnedValue> {
        HashMap::from([(
            "uris".into(),
            Value::from(uris.to_vec()).try_to_owned().unwrap(),
        )])
    }

    #[test]
    fn portal_response_distinguishes_cancel_failure_and_local_file_uris() {
        use std::os::unix::ffi::OsStringExt;
        assert!(portal_response(1, HashMap::new()).unwrap().is_none());
        for code in [2, 3, u32::MAX] {
            assert!(portal_response(code, portal_results(&["file:///tmp/a.png"])).is_err());
        }
        assert!(portal_response(0, HashMap::new()).is_err());
        for uris in [
            vec![],
            vec!["file:///tmp/a.png", "file:///tmp/b.png"],
            vec!["https://example.org/a.png"],
            vec!["file://remote/tmp/a.png"],
            vec!["file:///tmp/%00.png"],
            vec!["file:///tmp/%GG.png"],
            vec!["file:///tmp/a.png#fragment"],
            vec!["file:///tmp/a.png\nfile:///tmp/b.png"],
        ] {
            assert!(
                portal_response(0, portal_results(&uris)).is_err(),
                "{uris:?}"
            );
        }
        assert_eq!(
            portal_response(0, portal_results(&["file:///tmp/a%20b%23%C4%B1%FF.png"])).unwrap(),
            Some(PathBuf::from(std::ffi::OsString::from_vec(
                b"/tmp/a b#\xc4\xb1\xff.png".to_vec()
            )))
        );
    }

    /// A private bus avoids claiming the real desktop portal's name. It also
    /// lets the mock send Response before the SaveFile reply, deterministically.
    #[test]
    #[ignore = "requires dbus-daemon and permission to open a private Unix socket"]
    fn portal_private_bus_handles_early_response_cancel_failure_and_shutdown() {
        use std::io::{BufRead, BufReader};
        use std::sync::atomic::AtomicU32;
        use std::time::Instant;
        let mut daemon = DialogChild(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut address = String::new();
        BufReader::new(daemon.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim();
        assert!(!address.is_empty(), "private D-Bus did not start");
        let connect = || {
            zbus::blocking::connection::Builder::address(address)
                .unwrap()
                .method_timeout(Duration::from_secs(1))
                .build()
                .unwrap()
        };
        let service = connect();
        service.request_name(PORTAL).unwrap();
        let calls = MessageIterator::for_match_rule(
            zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::MethodCall)
                .build(),
            &service,
            Some(8),
        )
        .unwrap();
        let mode = Arc::new(AtomicU32::new(0));
        let mock_mode = mode.clone();
        let (opened, requests) = mpsc::channel();
        let (closed, closes) = mpsc::channel();
        let server = service.clone();
        let outsider = connect();
        let mock = std::thread::spawn(move || {
            for call in calls {
                let call = match call {
                    Ok(call) => call,
                    Err(_) => break, // Explicit connection close ends the mock.
                };
                let header = call.header();
                match header.member().map(|m| m.as_str()) {
                    Some("SaveFile") => {
                        let (parent, title, options): (
                            String,
                            String,
                            HashMap<String, OwnedValue>,
                        ) = call.body().deserialize().unwrap();
                        assert_eq!(parent, "x11:1234");
                        assert_eq!(title, "Lumipane · Screenshot");
                        assert_eq!(
                            <&str>::try_from(&options["current_name"]).unwrap(),
                            "a b.png"
                        );
                        assert_eq!(
                            Vec::<u8>::try_from(options["current_folder"].try_clone().unwrap())
                                .unwrap(),
                            b"/tmp\0"
                        );
                        assert!(bool::try_from(&options["modal"]).unwrap());
                        let filters = Vec::<(String, Vec<(u32, String)>)>::try_from(
                            options["filters"].try_clone().unwrap(),
                        )
                        .unwrap();
                        assert_eq!(filters[0].1, [(0, "*.[pP][nN][gG]".into())]);
                        let token = <&str>::try_from(&options["handle_token"]).unwrap();
                        let sender = header.sender().unwrap();
                        // Deliberately differs from the predicted handle to
                        // exercise compatibility with older portal versions.
                        let path = format!(
                            "{PORTAL_PATH}/request/{}/{token}_old",
                            sender.as_str().trim_start_matches(':').replace('.', "_")
                        );
                        let mode = mock_mode.load(Ordering::Acquire);
                        if mode == 4 {
                            server
                                .reply_error(
                                    &header,
                                    "org.freedesktop.DBus.Error.Failed",
                                    &"no backend",
                                )
                                .unwrap();
                            continue;
                        }
                        if mode != 3 {
                            // Unicast signals are delivered regardless of bus
                            // match rules. Only the SaveFile reply's sender may
                            // complete this request, even at the correct path.
                            outsider
                                .emit_signal(
                                    Some(sender.as_str()),
                                    path.as_str(),
                                    REQUEST,
                                    "Response",
                                    &(1u32, HashMap::<String, OwnedValue>::new()),
                                )
                                .unwrap();
                            // An unrelated response must not win the race.
                            for response_path in [format!("{path}_unrelated"), path.clone()] {
                                server
                                    .emit_signal(
                                        Some(sender.as_str()),
                                        response_path.as_str(),
                                        REQUEST,
                                        "Response",
                                        &(mode, portal_results(&["file:///tmp/a%20b.png"])),
                                    )
                                    .unwrap();
                            }
                        }
                        let path = OwnedObjectPath::try_from(path).unwrap();
                        server.reply(&header, &path).unwrap();
                        opened.send(()).unwrap();
                    }
                    Some("Close") => {
                        closed.send(header.path().unwrap().to_string()).unwrap();
                    }
                    _ => {
                        let _ = server.reply_error(
                            &header,
                            "org.freedesktop.DBus.Error.UnknownMethod",
                            &"mock",
                        );
                    }
                }
            }
        });
        let session = Session::default();
        for code in [0, 1, 2, 4] {
            mode.store(code, Ordering::Release);
            let result =
                portal_save_request(connect(), 0x1234, Path::new("/tmp/a b.png"), &session);
            match code {
                0 => assert_eq!(result.unwrap(), Some(PathBuf::from("/tmp/a b.png"))),
                1 => assert!(result.unwrap().is_none()),
                _ => assert!(result.is_err()),
            }
            if code != 4 {
                requests.recv_timeout(Duration::from_secs(2)).unwrap();
            }
        }
        // Method failure causes a best-effort Close of the predicted handle.
        closes.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(closes.try_recv().is_err());
        mode.store(3, Ordering::Release);
        let session = Arc::new(Session::default());
        let worker_session = session.clone();
        let connection = connect();
        let worker = std::thread::spawn(move || {
            portal_save_request(
                connection,
                0x1234,
                Path::new("/tmp/a b.png"),
                &worker_session,
            )
        });
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        session.stopping.store(true, Ordering::Release);
        assert!(worker.join().unwrap().unwrap().is_none());
        assert!(
            closes
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .ends_with("_old")
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        // Losing the portal's bus name must trigger fallback rather than leave
        // a live client connection waiting forever for a vanished service.
        let connection = connect();
        let (done, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let response = portal_save_request(
                connection,
                0x1234,
                Path::new("/tmp/a b.png"),
                &Session::default(),
            );
            done.send(response).unwrap();
        });
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        service.release_name(PORTAL).unwrap();
        assert!(
            result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_err()
        );
        worker.join().unwrap();
        service.close().unwrap();
        mock.join().unwrap();
    }

    #[test]
    fn shutdown_terminates_a_pending_native_dialog_process() {
        let session = Session::default();
        session.stopping.store(true, Ordering::Release);
        let child = Command::new("sleep")
            .arg("30")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        assert!(wait_dialog(child, &session).unwrap().is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    #[ignore = "requires an X11/XWayland display"]
    fn shutdown_joins_a_real_editor() {
        let _guard = crate::winclip::x11_test_lock();
        use super::super::{Editors, Worker};
        use std::time::Instant;
        let session = Arc::new(Session::default());
        let worker = session.clone();
        let thread = std::thread::spawn(move || {
            run(
                Image {
                    width: 2,
                    height: 2,
                    bgra: vec![255; 16],
                },
                None,
                1.0,
                Rect {
                    left: 0,
                    top: 0,
                    right: 1200,
                    bottom: 1000,
                },
                "Shutdown test".into(),
                worker,
            )
            .unwrap()
        });
        let mut editors = Editors {
            workers: vec![Worker {
                thread,
                session: session.clone(),
            }],
            stopping: false,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.hwnd.load(Ordering::Acquire) == 0 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        editors.shutdown();
        assert!(editors.workers.is_empty());
        assert_eq!(session.hwnd.load(Ordering::Acquire), 0);
        assert!(!session.files.cancelled());
    }
}
