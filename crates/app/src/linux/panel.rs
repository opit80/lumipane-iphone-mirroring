//! Information panel on an owned X11 ARGB window. Matches the Windows card,
//! spring, handle, live data and app picker; only app search takes keyboard focus.
use crate::linux::platform::Rect as RECT;
use crate::linux::{
    canvas::Canvas,
    layered::{Layered, LayeredEvent},
    platform,
};
use crate::{favorites, models::Spec, state::StatusSnapshot};
use anyhow::Result;
use device::{
    Transport,
    session::panel::{Brightness, BrightnessCommand, Snapshot},
};
use input::geom::{Rect, Rotation};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use x11rb::protocol::xproto::{ConnectionExt, KeyButMask, MapState};
#[path = "panel/draw.rs"]
mod draw;
use draw::Drawing;
#[path = "panel/paint.rs"]
mod paint;
use paint::{ACCENT, ACCENT_TEXT, BODY, Color, Fonts, GREEN, Painter, grow, rgba, white};
#[path = "panel/window.rs"]
mod window;
use window::PanelWindow;
include!("../panel/common.rs");

fn placement(
    client: RECT,
    work: RECT,
    scale: f64,
    handle: HandleAt,
) -> (Layout, (i32, i32), (i32, i32)) {
    let bounds = |r: RECT| PanelBounds {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    placement_core(bounds(client), bounds(work), scale, handle)
}

fn input_event(event: LayeredEvent, editing: bool) -> Option<PanelInput> {
    match event {
        LayeredEvent::Move { x, y, .. } | LayeredEvent::Enter { x, y, .. } => {
            Some(PanelInput::Move(x as f64, y as f64))
        }
        LayeredEvent::Leave { .. } => Some(PanelInput::Leave),
        LayeredEvent::Button {
            x,
            y,
            button: 1,
            pressed: true,
            ..
        } => Some(PanelInput::Down(x as f64, y as f64)),
        LayeredEvent::Scroll { dy, .. } if editing && dy != 0 => {
            Some(PanelInput::Scroll(dy.saturating_mul(-3)))
        }
        LayeredEvent::Key {
            keysym: 0xffc7,
            pressed: true,
            modifiers,
            ..
        } if editing && modifiers.contains(KeyButMask::CONTROL) => Some(PanelInput::Toggle),
        LayeredEvent::Key {
            text: Some(c),
            pressed: true,
            ..
        } if editing => Some(PanelInput::Character(c)),
        LayeredEvent::CloseRequested => Some(PanelInput::Toggle),
        _ => None,
    }
}

/// Plasma's duration factor is shared by KDE animation settings. Default to
/// animation when the desktop does not supply it; do not launch a settings tool.
fn animations_on() -> bool {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")));
    dir.and_then(|p| std::fs::read_to_string(p.join("kdeglobals")).ok())
        .is_none_or(|config| animation_factor(&config) != Some(0.0))
}

fn animation_factor(config: &str) -> Option<f64> {
    let mut kde = false;
    let mut value = None;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            kde = line == "[KDE]";
        }
        if kde
            && let Some((key, v)) = line.split_once('=')
            && key.trim() == "AnimationDurationFactor"
        {
            value = v.trim().parse().ok();
        }
    }
    value
}

type Drawn = (Option<Info>, Option<Item>, f64, f64, bool);

pub struct Panel<W = Layered> {
    window: W,
    owner: isize,
    drawing: Drawing,
    at: (i32, i32),
    size: (i32, i32),
    velocity: f64,
    handle_on: bool,
    animate: bool,
    last_tick: Instant,
    drawn: Option<Drawn>,
    pushed: Option<((i32, i32), (i32, i32))>,
    info: Option<Info>,
    editing: Arc<AtomicBool>,
}

impl Panel {
    // Layered delivers input on its own thread; the app callback sends a winit
    // user event. Send is the only extra bound relative to the Windows API.
    pub fn new(
        owner: isize,
        scale: f64,
        on_input: impl Fn(PanelInput) + Send + 'static,
    ) -> Result<Self> {
        let editing = Arc::new(AtomicBool::new(false));
        let active = editing.clone();
        let window = Layered::new(owner, move |event| {
            if let Some(input) = input_event(event, active.load(Ordering::Acquire)) {
                on_input(input);
            }
        })?;
        Self::with_window(owner, scale, window, editing)
    }
}

impl<W: PanelWindow> Panel<W> {
    fn with_window(owner: isize, scale: f64, window: W, editing: Arc<AtomicBool>) -> Result<Self> {
        Ok(Self {
            window,
            owner,
            drawing: Drawing::new(scale)?,
            editing,
            at: (0, 0),
            size: (1, 1),
            velocity: 0.0,
            handle_on: false,
            animate: animations_on(),
            last_tick: Instant::now(),
            drawn: None,
            pushed: None,
            info: None,
        })
    }

    /// Prefer the right, then the left; overlap when neither side fits.
    pub fn place(&mut self, client: RECT, work: RECT, scale: f64, handle: HandleAt) {
        let (layout, size, at) = placement(client, work, scale, handle);
        self.at = at;
        if layout != self.drawing.layout || size != self.size {
            self.drawing.layout = layout;
            self.size = size;
            self.drawn = None;
        }
        self.render();
    }

    pub fn is_open(&self) -> bool {
        self.drawing.open
    }
    pub fn card_visible(&self) -> bool {
        self.drawing.open || self.drawing.shown > 0.0
    }
    pub fn is_visible(&self) -> bool {
        self.drawing.open || self.drawing.shown > 0.0 || self.drawing.handle > 0.0 || self.handle_on
    }
    pub fn hide_now(&mut self) {
        self.focus_editor(false);
        self.drawing.open = false;
        self.handle_on = false;
        (self.drawing.shown, self.velocity, self.drawing.handle) = (0.0, 0.0, 0.0);
        self.render();
    }
    pub fn set_open(&mut self, open: bool) {
        if self.drawing.open == open {
            return;
        }
        self.drawing.open = open;
        if !open {
            self.focus_editor(false);
        }
        if !self.animate {
            self.drawing.shown = if open { 1.0 } else { 0.0 };
            self.velocity = 0.0;
        }
        self.last_tick = Instant::now();
        self.render();
    }
    pub fn show_handle(&mut self, on: bool) {
        if self.handle_on == on {
            return;
        }
        self.handle_on = on;
        if !self.animate {
            self.drawing.handle = if on { 1.0 } else { 0.0 };
        }
        self.last_tick = Instant::now();
        self.render();
    }
    /// Live content is supplied by main.rs at REFRESH; motion draws each tick.
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().min(0.05);
        self.last_tick = now;
        let target = if self.drawing.open { 1.0 } else { 0.0 };
        let mut moving = false;
        if self.drawing.shown != target || self.velocity != 0.0 {
            let (x, v) = spring(self.drawing.shown, self.velocity, target, dt);
            (self.drawing.shown, self.velocity) = (x, v);
            if (x - target).abs() < 1e-3 && v.abs() < 1e-2 {
                (self.drawing.shown, self.velocity) = (target, 0.0);
            }
            moving = true;
        }
        let h = if self.handle_on { 1.0 } else { 0.0 };
        if self.drawing.handle != h {
            let step = dt / FADE.as_secs_f64();
            self.drawing.handle = if h > self.drawing.handle {
                (self.drawing.handle + step).min(1.0)
            } else {
                (self.drawing.handle - step).max(0.0)
            };
            moving = true;
        }
        // A WM MapRequest can complete after set_open/sync. Retry the missing
        // frame on the next UI tick even when desktop animations are disabled.
        // Do not request an animation timer just for a hidden/minimized owner.
        if moving || (self.is_visible() && self.drawn.is_none()) {
            self.render();
        }
        self.drawing.shown != target || self.drawing.handle != h
    }
    pub fn enabled(&self, item: Item) -> bool {
        clickable(self.info.as_ref(), item)
    }
    pub fn hit(&self, x: f64, y: f64) -> Option<Item> {
        if !self.is_visible() {
            return None;
        }
        if self.info.as_ref().is_some_and(|i| i.apps.editing) && self.drawing.shown >= 0.9 {
            if self.drawing.layout.hit(x, y, self.drawing.shown) == Some(Item::Handle) {
                return Some(Item::Handle);
            }
            self.drawing
                .layout
                .picker_items(self.drawing.layout.card_at(self.drawing.shown))
                .into_iter()
                .find(|(_, r)| inside(*r, x, y))
                .map(|(i, _)| i)
        } else {
            self.drawing.layout.hit(x, y, self.drawing.shown)
        }
    }
    pub fn sync(&mut self, info: Info) {
        self.focus_editor(info.apps.editing && self.drawing.open);
        self.drawing.icons.retain(|id, _| {
            info.apps
                .tiles
                .iter()
                .chain(&info.apps.rows)
                .any(|t| &t.id == id && t.icon.is_some())
        });
        self.info = Some(info);
        self.render();
    }
    fn focus_editor(&mut self, editing: bool) {
        if self.editing.load(Ordering::Acquire) == editing {
            return;
        }
        if let Err(e) = self.window.set_focusable(editing) {
            tracing::warn!("panel focus: {e:#}");
        } else {
            self.editing.store(editing, Ordering::Release);
        }
    }
    pub fn set_hover(&mut self, hover: Option<Item>) {
        if self.drawing.hover != hover {
            self.drawing.hover = hover;
            self.render();
        }
    }
    fn owner_shown(&self) -> bool {
        self.window.owner_shown(self.owner)
    }

    fn render(&mut self) {
        if !self.is_visible() || !self.owner_shown() {
            self.drawn = None;
            // No CPU backing or decoded app icons while the panel is hidden.
            let _ = self.drawing.paint.canvas.resize(1, 1);
            self.drawing.icons.clear();
            if self.pushed.take().is_some()
                && let Err(e) = self.window.hide()
            {
                tracing::warn!("panel hide: {e:#}");
            }
            return;
        }
        let key = (
            self.info.clone().filter(|_| self.drawing.shown > 0.0),
            self.drawing.hover,
            self.drawing.shown,
            self.drawing.handle,
            self.drawing.open,
        );
        let redraw = self.drawn.as_ref() != Some(&key);
        if let Err(e) = self.update(&key, redraw) {
            self.drawn = None;
            tracing::warn!("panel: {e:#}");
        } else if redraw {
            self.drawn = Some(key);
        }
    }
    fn update(&mut self, key: &Drawn, redraw: bool) -> Result<()> {
        if redraw {
            self.drawing
                .paint
                .canvas
                .resize(self.size.0 as u32, self.size.1 as u32)?;
            self.drawing.draw(key.0.as_ref())?;
        }
        let placed = (self.at, self.size);
        if self.pushed != Some(placed) {
            self.window
                .set_rect(self.at.0, self.at.1, self.size.0 as u32, self.size.1 as u32)?;
        }
        if redraw {
            self.window.set_input_region(Some(&paint::input_region(
                &self.drawing.paint.canvas.pixmap,
            )))?;
            self.window.present(&self.drawing.paint.canvas.pixmap)?;
        }
        if !self.window.is_shown() {
            self.window.show()?;
        }
        self.pushed = Some(placed);
        Ok(())
    }
}

/// Draw the real card/handle without opening an X11 connection.
#[cfg(test)]
pub(crate) fn preview(
    scale: f64,
    side: Side,
    info: Option<&Info>,
    hover: Option<Item>,
) -> Result<tiny_skia::Pixmap> {
    let mut drawing = Drawing::new(scale)?;
    drawing.layout = Layout::new(scale, side, 800.0 * scale, HANDLE_AT);
    drawing.paint.canvas.resize(
        drawing.layout.size.0.ceil() as u32,
        drawing.layout.size.1.ceil() as u32,
    )?;
    drawing.open = info.is_some();
    drawing.shown = if info.is_some() { 1.0 } else { 0.0 };
    drawing.handle = 1.0;
    drawing.hover = hover;
    drawing.draw(info)?;
    Ok(drawing.paint.canvas.pixmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("../panel/tests.rs");
    include!("panel/lifecycle_tests.rs");

    #[test]
    fn linux_input_preserves_coordinates_and_gates_search_keyboard() {
        let mods = KeyButMask::default();
        assert_eq!(
            input_event(
                LayeredEvent::Enter {
                    x: 123,
                    y: -4,
                    modifiers: mods
                },
                false
            ),
            Some(PanelInput::Move(123.0, -4.0))
        );
        assert_eq!(
            input_event(
                LayeredEvent::Button {
                    x: 44,
                    y: 55,
                    button: 1,
                    pressed: true,
                    modifiers: mods
                },
                false
            ),
            Some(PanelInput::Down(44.0, 55.0))
        );
        assert_eq!(
            input_event(
                LayeredEvent::Button {
                    x: 44,
                    y: 55,
                    button: 1,
                    pressed: false,
                    modifiers: mods
                },
                true
            ),
            None
        );
        for c in ['A', 'ı', 'ş', '😀', '\u{8}', '\u{1b}'] {
            let event = LayeredEvent::Key {
                keycode: 10,
                keysym: 0,
                text: Some(c),
                pressed: true,
                modifiers: mods,
            };
            assert_eq!(
                input_event(event.clone(), true),
                Some(PanelInput::Character(c))
            );
            assert_eq!(input_event(event, false), None);
        }
        for dy in [-2, -1, 1, 2] {
            let event = LayeredEvent::Scroll {
                x: 0,
                y: 0,
                dx: 0,
                dy,
                modifiers: mods,
            };
            assert_eq!(
                input_event(event.clone(), true),
                Some(PanelInput::Scroll(-3 * dy))
            );
            assert_eq!(input_event(event, false), None);
        }
        assert_eq!(
            input_event(
                LayeredEvent::Key {
                    keycode: 76,
                    keysym: 0xffc7,
                    text: None,
                    pressed: true,
                    modifiers: KeyButMask::CONTROL
                },
                true
            ),
            Some(PanelInput::Toggle)
        );
        assert_eq!(
            input_event(LayeredEvent::CloseRequested, false),
            Some(PanelInput::Toggle)
        );
        assert_eq!(input_event(LayeredEvent::Focus(false), true), None);
        assert_eq!(input_event(LayeredEvent::Expose, true), None);
    }

    #[test]
    fn kde_animation_setting_is_scoped_to_the_desktop_group() {
        assert_eq!(
            animation_factor("[KDE]\nAnimationDurationFactor=0\n"),
            Some(0.0)
        );
        assert_eq!(
            animation_factor("[KDE]\nAnimationDurationFactor=0.5\n"),
            Some(0.5)
        );
        assert_eq!(
            animation_factor("[Other]\nAnimationDurationFactor=0\n"),
            None
        );
        assert_eq!(
            animation_factor("[KDE]\nAnimationDurationFactor=invalid\n"),
            None
        );
    }

    #[test]
    #[ignore = "requires an X server and system fonts; run on X11/XWayland"]
    fn x11_panel_draws_both_views_and_releases_search_focus() {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{CreateWindowAux, WindowClass};
        let (c, screen) = x11rb::connect(None).unwrap();
        let root = &c.setup().roots[screen];
        let owner = c.generate_id().unwrap();
        c.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            owner,
            root.root,
            100,
            100,
            600,
            900,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        c.map_window(owner).unwrap().check().unwrap();
        c.flush().unwrap();
        // MapWindow.check() only fences the X server's MapRequest; KWin maps
        // the managed owner asynchronously. Require that setup to complete,
        // just as the bar's live test does, before testing synchronous sync().
        let deadline = Instant::now() + Duration::from_secs(3);
        while c
            .get_window_attributes(owner)
            .unwrap()
            .reply()
            .unwrap()
            .map_state
            != MapState::VIEWABLE
        {
            assert!(Instant::now() < deadline, "owner did not become viewable");
            std::thread::sleep(Duration::from_millis(10));
        }
        for scale in [1.0, 1.5, 1.75, 2.0] {
            let mut p = Panel::new(owner as isize, scale, |_| {}).unwrap();
            p.place(
                RECT {
                    left: 100,
                    top: 100,
                    right: 700,
                    bottom: 1000,
                },
                RECT {
                    left: 0,
                    top: 0,
                    right: 3840,
                    bottom: 2160,
                },
                scale,
                HandleAt::fallback(),
            );
            assert_eq!(
                (
                    p.drawing.paint.canvas.pixmap.width(),
                    p.drawing.paint.canvas.pixmap.height()
                ),
                (1, 1)
            );
            p.animate = false;
            p.set_open(true);
            let mut info = info(
                &snapshot(Transport::Usb),
                None,
                true,
                (0, 0, 0),
                Some(true),
                true,
            );
            let tile = favorites::Tile {
                id: "com.apple.camera".into(),
                name: "Camera".into(),
                starred: true,
                icon: Some(Arc::new(favorites::Icon {
                    width: 1,
                    height: 1,
                    bgra: vec![200, 120, 40, 255],
                })),
            };
            info.apps.tiles.push(tile.clone());
            info.apps.rows.push(tile);
            info.apps.total = 1;
            p.sync(info.clone());
            assert!(
                p.window.is_shown() && p.drawn.is_some(),
                "sync must paint and show in one call: scale={scale}, owner_shown={}, canvas={}x{}, size={:?}",
                p.owner_shown(),
                p.drawing.paint.canvas.pixmap.width(),
                p.drawing.paint.canvas.pixmap.height(),
                p.size
            );
            assert_eq!(p.drawing.icons.len(), 1);
            assert!(!p.editing.load(Ordering::Acquire));
            info.apps.editing = true;
            p.sync(info);
            assert!(p.editing.load(Ordering::Acquire));
            for (item, r) in p.drawing.layout.picker_items(p.drawing.layout.card) {
                assert_eq!(p.hit(r.x + r.w / 2.0, r.y + r.h / 2.0), Some(item));
            }
            p.hide_now();
            assert!(!p.window.is_shown() && !p.card_visible() && !p.is_visible());
            assert!(!p.editing.load(Ordering::Acquire));
            assert_eq!(
                (
                    p.drawing.paint.canvas.pixmap.width(),
                    p.drawing.paint.canvas.pixmap.height()
                ),
                (1, 1)
            );
            assert!(p.drawing.icons.is_empty());
            p.set_open(true);
            assert!(p.window.is_shown());
            assert_eq!(
                (
                    p.drawing.paint.canvas.pixmap.width(),
                    p.drawing.paint.canvas.pixmap.height()
                ),
                (p.size.0 as u32, p.size.1 as u32)
            );
        }
        c.destroy_window(owner).unwrap().check().unwrap();
    }

    #[test]
    fn the_handle_takes_clicks_across_its_reach_and_nowhere_else() {
        for scale in [1.0, 1.75] {
            for side in [Side::Right, Side::Left] {
                let mut drawing = Drawing::new(scale).unwrap();
                drawing.layout = Layout::new(scale, side, 800.0 * scale, HANDLE_AT);
                let l = drawing.layout;
                drawing
                    .paint
                    .canvas
                    .resize(l.size.0.ceil() as u32, l.size.1.ceil() as u32)
                    .unwrap();
                drawing.handle = 1.0;
                drawing.draw(None).unwrap();
                let region = paint::input_region(&drawing.paint.canvas.pixmap);
                let covered = |x: f64, y: f64| {
                    let (x, y) = (x as i32, y as i32);
                    region
                        .iter()
                        .any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
                };
                let r = l.handle_hit();
                for (x, y) in [
                    (r.x + 1.0, r.y + 1.0),
                    (r.x + r.w - 2.0, r.y + r.h - 2.0),
                    (l.handle.x + 1.0, l.handle.y + l.handle.h / 2.0),
                ] {
                    assert!(covered(x, y), "{side:?} {scale}: ({x}, {y})");
                    assert_eq!(l.hit(x, y, 0.0), Some(Item::Handle));
                }
                for (x, y) in [
                    (r.x + r.w / 2.0, r.y - 3.0),
                    (r.x + r.w / 2.0, r.y + r.h + 3.0),
                    (l.card.x + l.card.w / 2.0, r.y + r.h / 2.0),
                ] {
                    assert!(!covered(x, y), "{side:?} {scale}: ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn headless_card_and_picker_render_at_fractional_dpi_on_both_sides() {
        for scale in [1.0, 1.5, 1.75, 2.0] {
            let mut drawing = Drawing::new(scale).unwrap();
            for side in [Side::Right, Side::Left] {
                drawing.layout = Layout::new(scale, side, 800.0 * scale, HANDLE_AT);
                drawing
                    .paint
                    .canvas
                    .resize(
                        drawing.layout.size.0.ceil() as u32,
                        drawing.layout.size.1.ceil() as u32,
                    )
                    .unwrap();
                drawing.shown = 1.0;
                drawing.open = true;
                let mut info = info(
                    &snapshot(Transport::Usb),
                    Some("iPhone 11"),
                    true,
                    (2, 0, 1),
                    Some(true),
                    true,
                );
                let tile = favorites::Tile {
                    id: "com.apple.camera".into(),
                    name: "Camera".into(),
                    starred: true,
                    icon: Some(Arc::new(favorites::Icon {
                        width: 1,
                        height: 1,
                        bgra: vec![20, 40, 80, 128],
                    })),
                };
                info.apps.tiles.push(tile.clone());
                info.apps.rows.push(tile);
                info.apps.total = 1;
                drawing.draw(Some(&info)).unwrap();
                assert_eq!(drawing.icons.len(), 1);
                let card_pixels = drawing.paint.canvas.pixmap.data().to_vec();
                let center = drawing.layout.card;
                let x = (center.x + center.w / 2.0) as usize;
                let y = (center.y + 166.0 * scale) as usize;
                let offset = (y * drawing.paint.canvas.pixmap.width() as usize + x) * 4;
                assert_eq!(&card_pixels[offset..offset + 4], &paint::bytes(BODY));
                info.apps.editing = true;
                info.apps.query = "çağrı 😀".into();
                drawing.draw(Some(&info)).unwrap();
                assert_ne!(drawing.paint.canvas.pixmap.data(), &card_pixels);
                assert!(
                    drawing
                        .paint
                        .canvas
                        .pixmap
                        .data()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| p[..3].iter().all(|&channel| channel <= p[3]))
                );
                // With no content, only the handle remains; no stale card pixels.
                drawing.draw(None).unwrap();
                assert_eq!(
                    &drawing.paint.canvas.pixmap.data()[offset..offset + 4],
                    &[0; 4]
                );
                drawing.shown = 0.5;
                drawing.draw(Some(&info)).unwrap();
                assert!(!paint::input_region(&drawing.paint.canvas.pixmap).is_empty());
            }
        }
    }
}
