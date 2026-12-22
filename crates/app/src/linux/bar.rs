//! Nonactivating X11 hover bar above the mirror, drawn into an ARGB canvas.
//! Geometry and input belong to the shared toolbar; the app owns all actions,
//! including background window moves and dragging files out of the shelf.
//! Winit's live X11 Moved events call place(), including during a window drag.

use std::time::{Duration, Instant};

use anyhow::Result;
use input::geom::Rect;
use tiny_skia::Pixmap;

use crate::{
    layout::{self, Control, Toolbar},
    linux::{
        canvas::Canvas,
        layered::{Layered, LayeredEvent},
        platform::{self, Rect as RECT},
    },
    state::Shelf,
};

#[path = "bar/paint.rs"]
pub(crate) mod paint;
#[path = "bar/text.rs"]
pub(crate) mod text;

const SHOW: Duration = Duration::from_millis(180);
const HIDE: Duration = Duration::from_millis(140);
const SLIDE: f64 = 7.0;
/// How often the shown bar rereads the device line; the battery itself is
/// sampled far less often by the session.
const STATUS_POLL: Duration = Duration::from_secs(1);
/// Logical pixels extending down over the mirror's frame.
pub const OVERLAP: f64 = 5.0;

/// Mouse input in physical client pixels, forwarded unchanged to main.rs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BarInput {
    Move(f64, f64),
    Leave,
    Down(f64, f64),
}

/// What the bar shows; it is redrawn when this changes.
#[derive(Debug, Clone, PartialEq)]
pub struct BarState {
    pub hover: Option<Control>,
    pub shelf: Option<String>,
    pub shelf_media: bool,
    pub disconnected: bool,
    /// An iPad is connected: offer "Use as display".
    pub display: bool,
    /// Recording the screen: the record button is a red stop button.
    pub recording: bool,
    /// None hides the sound button.
    pub muted: Option<bool>,
    /// Device line in the free middle of the bar; None leaves it empty.
    /// Hidden while the shelf chip is offered.
    pub status: Option<BarStatus>,
}

/// The connected device, as summarized in the middle of the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarStatus {
    pub name: String,
    /// Connected over Wi-Fi rather than USB.
    pub wifi: bool,
    /// Percent; None omits the battery.
    pub battery: Option<u8>,
}

/// Last device line read from the session, so the event loop reads it at
/// most once per STATUS_POLL and not at all while the bar is hidden.
#[derive(Default)]
struct StatusCache {
    read_at: Option<Instant>,
    status: Option<BarStatus>,
}

impl StatusCache {
    fn get(
        &mut self,
        shown: bool,
        now: Instant,
        read: impl FnOnce() -> Option<BarStatus>,
    ) -> Option<BarStatus> {
        if !shown {
            // Read afresh as soon as the bar appears again.
            self.read_at = None;
        } else if self.read_at.is_none_or(|t| now >= t + STATUS_POLL) {
            self.status = read();
            self.read_at = Some(now);
        }
        self.status.clone()
    }

    fn due(&self, shown: bool) -> Option<Instant> {
        self.read_at.filter(|_| shown).map(|t| t + STATUS_POLL)
    }
}

/// The device line from the session's panel snapshot: none until a device
/// is connected. The battery is only known over USB.
pub fn status_of(snapshot: &device::session::panel::Snapshot) -> Option<BarStatus> {
    let info = snapshot.info.as_ref()?;
    snapshot.connected_since_us?;
    let wifi = info.transport == device::Transport::Wifi;
    let name = info.name.trim();
    Some(BarStatus {
        name: if name.is_empty() { "iPhone" } else { name }.to_owned(),
        wifi,
        battery: snapshot.battery_percent.filter(|_| !wifi),
    })
}

#[derive(Default)]
struct Animation {
    shown: f64,
    flight: Option<(f64, f64, Instant, Duration)>,
}

impl Animation {
    fn show(&mut self, on: bool, now: Instant) -> bool {
        let target = if on { 1.0 } else { 0.0 };
        let heading = self.flight.map(|a| a.1).unwrap_or(self.shown);
        if heading == target {
            return false;
        }
        let full = if on { SHOW } else { HIDE };
        let duration = full.mul_f64((target - self.shown).abs().max(0.05));
        self.flight = Some((self.shown, target, now, duration));
        true
    }

    fn is_shown(&self) -> bool {
        self.shown > 0.0 || self.flight.is_some_and(|a| a.1 > 0.0)
    }

    fn tick(&mut self, now: Instant) -> bool {
        let Some((from, to, start, duration)) = self.flight else {
            return false;
        };
        let t = (now.saturating_duration_since(start).as_secs_f64()
            / duration.as_secs_f64().max(1e-3))
        .min(1.0);
        let eased = if to > from {
            1.0 - (1.0 - t).powi(3)
        } else {
            t * t
        };
        self.shown = from + (to - from) * eased;
        if t >= 1.0 {
            self.shown = to;
            self.flight = None;
        }
        self.flight.is_some()
    }
}

pub struct Bar {
    window: Layered,
    canvas: Canvas,
    faded: Pixmap,
    text: text::Text,
    scale: f64,
    size: (i32, i32),
    /// Top-left when fully shown, in physical screen pixels.
    at: (i32, i32),
    animation: Animation,
    drawn: Option<BarState>,
    desired: Option<BarState>,
    /// Bound the native window to the painted silhouette, even if the WM
    /// temporarily keeps an old size while processing a resize request.
    shape_dirty: bool,
    /// Failed X11 uploads/placement are retried by tick without caching success.
    dirty: bool,
    status: StatusCache,
}

impl Bar {
    /// The callback runs on Layered's event thread; the app forwards it through
    /// its EventLoopProxy. It must not perform UI work on that thread.
    pub fn new(
        owner: isize,
        scale: f64,
        on_input: impl Fn(BarInput) + Send + 'static,
    ) -> Result<Self> {
        let window = Layered::new(owner, move |event| {
            if let Some(input) = input_of(event) {
                on_input(input);
            }
        })?;
        window.set_focusable(false)?;
        Ok(Self {
            window,
            canvas: Canvas::new(1, 1)?,
            faded: Pixmap::new(1, 1).unwrap(),
            text: text::Text::new(),
            scale,
            size: (0, 0),
            at: (0, 0),
            animation: Animation::default(),
            drawn: None,
            desired: None,
            shape_dirty: true,
            dirty: false,
            status: StatusCache::default(),
        })
    }

    /// The device line, read through `read` at most every STATUS_POLL while
    /// the bar is shown and right after it appears.
    pub fn device_status(
        &mut self,
        read: impl FnOnce() -> Option<BarStatus>,
    ) -> Option<BarStatus> {
        let shown = self.is_shown();
        self.status.get(shown, Instant::now(), read)
    }

    /// When the shown bar next rereads the device line (battery, transport).
    pub fn status_due(&self) -> Option<Instant> {
        self.status.due(self.is_shown())
    }

    /// Release this connection's implicit grab before XDND or a WM move.
    pub fn release_pointer(&self) -> Result<()> {
        self.window.release_pointer()
    }

    /// Height without the overlap, in physical pixels.
    pub fn height(&self) -> f64 {
        (layout::BAR_HEIGHT * self.scale).round()
    }

    pub fn toolbar(&self, shelf: bool, display: bool, sound: bool) -> Toolbar {
        layout::toolbar(
            Rect {
                x: 0.0,
                y: 0.0,
                w: self.size.0.max(1) as f64,
                h: self.height(),
            },
            self.scale,
            shelf,
            display,
            sound,
        )
    }

    /// Sit above the mirror, or inside its top at the work-area boundary.
    pub fn place(&mut self, client: RECT, top_limit: i32, scale: f64) {
        if (scale - self.scale).abs() > 1e-6 {
            self.scale = scale;
            self.drawn = None;
            self.shape_dirty = true;
        }
        let (at, size) = placement(client, top_limit, self.scale);
        self.at = at;
        if self.size != size {
            self.size = size;
            self.drawn = None;
            self.shape_dirty = true;
        }
        self.dirty = true;
        self.update();
    }

    /// Interruptible fade/slide with Windows' distance-scaled timing.
    pub fn show(&mut self, on: bool) {
        if !self.animation.show(on, Instant::now()) {
            return;
        }
        self.dirty = true;
        self.update();
    }

    pub fn is_shown(&self) -> bool {
        self.animation.is_shown()
    }

    pub fn tick(&mut self) -> bool {
        let was_animating = self.animation.flight.is_some();
        self.animation.tick(Instant::now());
        self.dirty |= was_animating;
        self.update();
        self.animation.flight.is_some() || self.dirty
    }

    pub fn sync(&mut self, state: &BarState) {
        if self.desired.as_ref() != Some(state) {
            self.desired = Some(state.clone());
            self.dirty = true;
        }
        // Hidden bars retain state, without shaping text or allocating pixels.
        self.update();
    }

    fn draw(&mut self, state: &BarState) -> Result<()> {
        let (w, h) = (self.size.0.max(1) as u32, self.size.1.max(1) as u32);
        self.canvas.resize(w, h)?;
        if (self.faded.width(), self.faded.height()) != (w, h) {
            self.faded = Pixmap::new(w, h)
                .ok_or_else(|| anyhow::anyhow!("invalid bar canvas size {w}x{h}"))?;
        }
        let toolbar = self.toolbar(state.shelf.is_some(), state.display, state.muted.is_some());
        paint::draw(
            &mut self.canvas,
            &mut self.text,
            &toolbar,
            self.scale,
            state,
        );
        Ok(())
    }

    fn update(&mut self) {
        if !self.dirty {
            return;
        }
        if let Err(e) = self.present() {
            tracing::debug!("bar presentation: {e:#}");
        } else {
            self.dirty = false;
        }
    }

    fn present(&mut self) -> Result<()> {
        if self.animation.shown <= 0.0 && self.animation.flight.is_none() {
            if self.window.is_shown() {
                self.window.hide()?;
                self.canvas.resize(1, 1)?;
                self.faded = Pixmap::new(1, 1).unwrap();
                self.drawn = None;
                self.shape_dirty = true;
            }
            return Ok(());
        }
        if self.drawn != self.desired {
            if let Some(state) = self.desired.clone() {
                self.draw(&state)?;
                self.drawn = Some(state);
            } else {
                return Ok(());
            }
        }
        if self.drawn.is_none() {
            return Ok(());
        }
        let slide = ((1.0 - self.animation.shown) * SLIDE * self.scale).round() as i32;
        self.window.set_rect(
            self.at.0,
            self.at.1 + slide,
            self.canvas.pixmap.width(),
            self.canvas.pixmap.height(),
        )?;
        if self.shape_dirty {
            // A server-side background pixmap tiles if KWin keeps the window
            // wider than the uploaded image during asynchronous resizing.
            // Clip the bar itself to its canvas; do not shape the video owner.
            let region = input_region(&self.canvas.pixmap)
                .into_iter()
                .map(|r| x11rb::protocol::xproto::Rectangle {
                    x: r.left as i16,
                    y: r.top as i16,
                    width: (r.right - r.left) as u16,
                    height: (r.bottom - r.top) as u16,
                })
                .collect::<Vec<_>>();
            platform::set_shape(self.window.xid(), &region)?;
            self.shape_dirty = false;
        }
        fade(&self.canvas.pixmap, &mut self.faded, self.animation.shown);
        // X Shape provides Windows layered-window hit testing: transparent
        // corners do not intercept the mirror or windows behind the bar.
        let region = input_region(&self.faded);
        self.window.set_input_region(Some(&region))?;
        self.window.present(&self.faded)?;
        self.window.show()?;
        Ok(())
    }
}

fn placement(client: RECT, top_limit: i32, scale: f64) -> ((i32, i32), (i32, i32)) {
    let height = (layout::BAR_HEIGHT * scale).round() as i32;
    let overlap = (OVERLAP * scale).round() as i32;
    (
        (client.left, (client.top - height).max(top_limit)),
        (
            (client.right - client.left).max(1),
            (height + overlap).max(1),
        ),
    )
}

fn input_of(event: LayeredEvent) -> Option<BarInput> {
    match event {
        LayeredEvent::Move { x, y, .. } | LayeredEvent::Enter { x, y, .. } => {
            Some(BarInput::Move(x as f64, y as f64))
        }
        LayeredEvent::Leave { .. } => Some(BarInput::Leave),
        LayeredEvent::Button {
            x,
            y,
            button: 1,
            pressed: true,
            ..
        } => Some(BarInput::Down(x as f64, y as f64)),
        _ => None,
    }
}

/// Multiply all premultiplied channels, always from the original canvas.
fn fade(source: &Pixmap, target: &mut Pixmap, shown: f64) {
    let alpha = (shown.clamp(0.0, 1.0) * 255.0).round() as u32;
    for (dst, src) in target.data_mut().iter_mut().zip(source.data()) {
        *dst = ((*src as u32 * alpha + 127) / 255) as u8;
    }
}

/// Exercise the production painter and fade without creating an X11 window.
#[cfg(test)]
pub(crate) fn preview(scale: f64, width: f64, state: &BarState, shown: f64) -> Result<Pixmap> {
    let w = (width * scale).round() as u32;
    let h = (layout::BAR_HEIGHT * scale).round() as u32;
    let mut canvas = Canvas::new(w, h + (OVERLAP * scale).round() as u32)?;
    let toolbar = layout::toolbar(
        Rect {
            x: 0.0,
            y: 0.0,
            w: w as f64,
            h: h as f64,
        },
        scale,
        state.shelf.is_some(),
        state.display,
        state.muted.is_some(),
    );
    paint::draw(&mut canvas, &mut text::Text::new(), &toolbar, scale, state);
    let mut out = canvas.pixmap.clone();
    fade(&canvas.pixmap, &mut out, shown);
    Ok(out)
}

/// Coalesce identical scanline spans into local input rectangles.
fn input_region(pixmap: &Pixmap) -> Vec<RECT> {
    let mut regions: Vec<RECT> = Vec::new();
    for (y, row) in pixmap
        .data()
        .chunks_exact(pixmap.width() as usize * 4)
        .enumerate()
    {
        let pixels = row.as_chunks::<4>().0;
        let Some(left) = pixels.iter().position(|p| p[3] > 0) else {
            continue;
        };
        let right = pixels.iter().rposition(|p| p[3] > 0).unwrap() + 1;
        let (left, right, y) = (left as i32, right as i32, y as i32);
        if let Some(previous) = regions.last_mut()
            && previous.left == left
            && previous.right == right
            && previous.bottom == y
        {
            previous.bottom += 1;
        } else {
            regions.push(RECT {
                left,
                top: y,
                right,
                bottom: y + 1,
            });
        }
    }
    regions
}

/// The bar state for the current chrome; shelf ownership stays in Shared.
pub fn state_of(
    c: &crate::state::Chrome,
    hover: Option<Control>,
    display: bool,
    recording: bool,
    muted: Option<bool>,
) -> BarState {
    let shelf: Option<&Shelf> = c.shelf.as_ref();
    BarState {
        hover,
        shelf: shelf.map(|s| s.label.clone()),
        shelf_media: shelf.is_some_and(|s| s.media),
        disconnected: c.disconnected,
        display,
        recording,
        muted,
        status: None,
    }
}

#[cfg(test)]
#[path = "bar/tests.rs"]
mod tests;
