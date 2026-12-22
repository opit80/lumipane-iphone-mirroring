// Shared panel geometry, state and content; included to preserve private
// drawing helpers and the existing panel API in each platform module.
#[derive(Clone, Copy)]
struct PanelBounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// Card size and the strips around it, logical px. CARD_H is the tallest
/// card (two rows of favorites, every detail row); the drawn card fits its
/// content, see `card_height`.
const CARD_W: f64 = 256.0;
const CARD_H: f64 = 632.0;
/// Column beside the phone's frame that holds the handle.
const HANDLE_ZONE: f64 = 16.0;
/// The handle: how far it stands out of the frame, and its length.
const HANDLE_W: f64 = 5.0;
const HANDLE_H: f64 = 46.0;
/// The handle answers this far above and below itself, and across the
/// whole column beside it.
const HANDLE_REACH: f64 = 30.0;
const GAP: f64 = 4.0;
/// Room around the card for its shadow.
const PAD: f64 = 12.0;
const INSET: f64 = 14.0;
/// Card sections, logical px from its top: the USB / Wi-Fi switch, the key
/// numbers, the phone controls, the favorite apps, then the details.
const LINK_Y: f64 = 62.0;
const LINK_H: f64 = 30.0;
const TILES_Y: f64 = 104.0;
const TILE_H: f64 = 54.0;
const TILE_GAP: f64 = 6.0;
const PHONE_Y: f64 = 174.0;
const ROW_H: f64 = 34.0;
const APPS_Y: f64 = 310.0;
/// "Edit" beside the APPS label: its width, and its top above APPS_Y. On
/// Windows it has a background, which stays clear of the tiles.
const EDIT_W: f64 = if cfg!(target_os = "linux") { 48.0 } else { 40.0 };
const EDIT_UP: f64 = if cfg!(target_os = "linux") { 6.0 } else { 10.0 };
const EDIT_H: f64 = 24.0;
const FAV_Y: f64 = 328.0;
const FAV_STEP: f64 = 58.0;
const DETAIL_H: f64 = 24.0;
/// A section's label and the space under it, and the space between sections.
const LABEL: f64 = 18.0;
const SECTION: f64 = 16.0;
/// The key numbers, shown as tiles (row label, tile caption).
pub const KEY_STATS: [(&str, &str); 3] = [
    ("Frame rate", "Frame rate"),
    ("Video delay", "Delay"),
    ("Bitrate", "Bitrate"),
];
/// The handle's place on the window's edge (0 top, 1 bottom) where no side
/// button tells where it goes: the upper third.
const HANDLE_AT: f64 = 0.30;
/// Space between the lowest side button and the handle, mm.
const HANDLE_CLEAR_MM: f64 = 2.5;
/// Critically damped slide: about a third of a second to settle, no
/// overshoot, and a click mid-way reverses it from where it is.
const OMEGA: f64 = 20.0;
/// The handle fades in and out with the hover bar.
const FADE: Duration = Duration::from_millis(150);
/// How often the numbers refresh while open.
pub const REFRESH: Duration = Duration::from_millis(250);

fn fitted_scale(scale: f64, work_w: f64, work_h: f64) -> f64 {
    scale
        .min(work_w.max(1.0) / (HANDLE_ZONE + GAP + PAD + CARD_W))
        .min(work_h.max(1.0) / (CARD_H + 2.0 * PAD))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Right,
    Left,
}

/// What can be clicked on the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Handle,
    Close,
    Usb,
    Wifi,
    Brightness,
    Sound,
    AutoRotate,
    Favorite(usize),
    EditApps,
    AppRow(usize),
    DoneApps,
    /// The agent setup guide (guide.rs; drawn by the Windows panel only).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Guide(GuideItem),
}

/// What can be clicked for the agent setup guide.
#[cfg_attr(target_os = "linux", allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideItem {
    /// The card's "AI agents" button.
    Open,
    Done,
    Check,
    /// Copy a "Try it" command.
    Copy(usize),
}

/// Mouse input on the panel, in its client pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PanelInput {
    Move(f64, f64),
    Leave,
    Down(f64, f64),
    Character(char),
    Scroll(i32),
    Toggle,
}

/// Geometry of the panel window, physical px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub scale: f64,
    pub side: Side,
    pub size: (f64, f64),
    /// Window top relative to the mirror window's client top.
    pub y_offset: f64,
    pub handle: Rect,
    /// The card when fully open.
    pub card: Rect,
    /// How far the card moves between hidden behind the phone and open.
    pub travel: f64,
}

/// Where the handle goes on either side of the mirror window, and how far
/// the phone's frame sits inside the window's left and right edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HandleAt {
    /// The handle's middle on the right / left edge, as a fraction of the
    /// window's height.
    pub right: f64,
    pub left: f64,
    /// The frame's distance from the window's side edges, as a fraction of
    /// its width (0: no phone body is drawn).
    pub inset: f64,
}

impl HandleAt {
    pub const fn fallback() -> Self {
        Self {
            right: HANDLE_AT,
            left: HANDLE_AT,
            inset: 0.0,
        }
    }
}

/// Physical screen geometry; overlap is preferable to shrinking for a narrow side gap.
/// The panel window reaches into the mirror window's margin so that the
/// handle sits right on the phone's frame and the card comes from behind it.
fn placement_core(
    client: PanelBounds,
    work: PanelBounds,
    scale: f64,
    handle: HandleAt,
) -> (Layout, (i32, i32), (i32, i32)) {
    let scale = fitted_scale(
        scale,
        (work.right - work.left) as f64,
        (work.bottom - work.top) as f64,
    );
    let client_h = (client.bottom - client.top) as f64;
    let client_w = (client.right - client.left) as f64;
    // One more pixel covers the frame's anti-aliased edge.
    let overlap = if handle.inset > 0.0 {
        ((handle.inset * client_w).round() as i32 + 1).min((client_w / 2.0) as i32)
    } else {
        0
    };
    let w = Layout::new(scale, Side::Right, client_h, handle.right)
        .size
        .0
        .ceil() as i32;
    let right = work.right - client.right + overlap;
    let left = client.left - work.left + overlap;
    let side = if right >= w {
        Side::Right
    } else if left >= w || left > right {
        Side::Left
    } else {
        Side::Right
    };
    let at = match side {
        Side::Right => handle.right,
        Side::Left => handle.left,
    };
    let layout = Layout::new(scale, side, client_h, at);
    let size = (w, layout.size.1.ceil() as i32);
    let x = match side {
        Side::Right => client.right - overlap,
        Side::Left => client.left - w + overlap,
    };
    let x = x.clamp(work.left, (work.right - w).max(work.left));
    let y = client.top + layout.y_offset.round() as i32;
    let top = work.top - layout.card.y.floor() as i32;
    let bottom = work.bottom - (layout.card.y + layout.card.h).ceil() as i32;
    let clamped = y.clamp(top, bottom.max(top));
    // Keeping the card on screen moves the window: the handle stays put on
    // the frame, below the side buttons.
    let mut layout = layout;
    let shift = (clamped - y) as f64;
    layout.handle.y = (layout.handle.y - shift).clamp(0.0, (layout.size.1 - layout.handle.h).max(0.0));
    (layout, size, (x, clamped))
}

impl Layout {
    pub fn new(scale: f64, side: Side, client_h: f64, handle_at: f64) -> Self {
        let s = scale;
        let (cw, ch) = (CARD_W * s, CARD_H * s);
        let w = (HANDLE_ZONE + GAP + PAD) * s + cw;
        let h = client_h.max(ch + 2.0 * PAD * s);
        let y_offset = (client_h - h) / 2.0;
        let (hw, hh) = (HANDLE_W * s, HANDLE_H * s);
        let hy = (handle_at * client_h - y_offset - hh / 2.0).clamp(0.0, h - hh);
        let card_y = (h - ch) / 2.0;
        // The window's inner edge is the phone's frame: the handle stands on it.
        let (handle, card, travel) = match side {
            Side::Right => {
                let x = (HANDLE_ZONE + GAP) * s;
                (
                    Rect {
                        x: 0.0,
                        y: hy,
                        w: hw,
                        h: hh,
                    },
                    Rect {
                        x,
                        y: card_y,
                        w: cw,
                        h: ch,
                    },
                    x + cw,
                )
            }
            Side::Left => {
                let x = w - (HANDLE_ZONE + GAP) * s - cw;
                (
                    Rect {
                        x: w - hw,
                        y: hy,
                        w: hw,
                        h: hh,
                    },
                    Rect {
                        x,
                        y: card_y,
                        w: cw,
                        h: ch,
                    },
                    w - x,
                )
            }
        };
        Self {
            scale,
            side,
            size: (w, h),
            y_offset,
            handle,
            card,
            travel,
        }
    }

    /// The card at `shown` (0 hidden .. 1 open): it slides out from behind
    /// the phone, so the part still behind it is cut off by the window edge.
    pub fn card_at(&self, shown: f64) -> Rect {
        let d = (1.0 - shown.clamp(0.0, 1.0)) * self.travel;
        let x = match self.side {
            Side::Right => self.card.x - d,
            Side::Left => self.card.x + d,
        };
        Rect { x, ..self.card }
    }

    /// The clickable things on a card drawn at `card`.
    pub fn items(&self, card: Rect) -> Vec<(Item, Rect)> {
        let s = self.scale;
        let at = |x: f64, y: f64, w: f64, h: f64| Rect {
            x: card.x + x * s,
            y: card.y + y * s,
            w: w * s,
            h: h * s,
        };
        let inner = CARD_W - 2.0 * INSET;
        let rows = PHONE_Y + LABEL;
        let mut items = vec![
            (Item::Close, at(CARD_W - INSET - 24.0, 14.0, 24.0, 24.0)),
            (Item::Usb, at(INSET, LINK_Y, inner / 2.0, LINK_H)),
            (
                Item::Wifi,
                at(INSET + inner / 2.0, LINK_Y, inner / 2.0, LINK_H),
            ),
            (Item::Brightness, at(INSET, rows, inner, ROW_H)),
            (Item::Sound, at(INSET, rows + ROW_H, inner, ROW_H)),
            (Item::AutoRotate, at(INSET, rows + 2.0 * ROW_H, inner, ROW_H)),
            (
                Item::EditApps,
                at(CARD_W - INSET - EDIT_W, APPS_Y - EDIT_UP, EDIT_W, EDIT_H),
            ),
        ];
        for i in 0..favorites::LIMIT {
            items.push((
                Item::Favorite(i),
                at(
                    INSET + (i % 4) as f64 * 58.0,
                    FAV_Y + (i / 4) as f64 * FAV_STEP,
                    54.0,
                    FAV_STEP - 4.0,
                ),
            ));
        }
        items
    }

    /// Where the handle answers: the whole column between the frame and
    /// the card, a little above and below the handle.
    pub fn handle_hit(&self) -> Rect {
        let s = self.scale;
        let reach = (HANDLE_ZONE + GAP) * s;
        Rect {
            x: match self.side {
                Side::Right => 0.0,
                Side::Left => self.size.0 - reach,
            },
            y: self.handle.y - HANDLE_REACH * s,
            w: reach,
            h: self.handle.h + 2.0 * HANDLE_REACH * s,
        }
    }

    pub fn picker_items(&self, card: Rect) -> Vec<(Item, Rect)> {
        let s = self.scale;
        let at = |x, y, w, h| Rect {
            x: card.x + x * s,
            y: card.y + y * s,
            w: w * s,
            h: h * s,
        };
        let mut items = vec![(Item::DoneApps, at(CARD_W - INSET - 48.0, 10.0, 48.0, 28.0))];
        for i in 0..favorites::PAGE {
            items.push((
                Item::AppRow(i),
                at(INSET, 96.0 + i as f64 * 38.0, CARD_W - INSET * 2.0, 36.0),
            ));
        }
        items
    }

    /// What is under (x, y) with the card at `shown`. The card's controls
    /// only answer once it has (nearly) arrived.
    pub fn hit(&self, x: f64, y: f64, shown: f64) -> Option<Item> {
        if inside(self.handle_hit(), x, y) {
            return Some(Item::Handle);
        }
        if shown < 0.9 {
            return None;
        }
        self.items(self.card_at(shown))
            .into_iter()
            .find(|(_, r)| inside(*r, x, y))
            .map(|(i, _)| i)
    }
}

fn inside(r: Rect, x: f64, y: f64) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

/// Where the handle goes on a mirror window whose client area is `client`
/// (physical px) at `scale`: on the frame like one more side button, just
/// under the lowest button on that side of the phone (toward the phone's
/// bottom, so upside down it sits above them). Only an upright or
/// upside-down phone has buttons on the window's left and right edges.
pub fn handle_at(
    spec: Option<&Spec>,
    rotation: Rotation,
    client: (f64, f64),
    scale: f64,
) -> HandleAt {
    let Some(s) = spec else {
        return HandleAt::fallback();
    };
    let (w, h) = (client.0.max(1.0), client.1.max(1.0));
    let (sw, sh) = s.screen_mm(s.panel);
    let margin = s.margin_mm();
    let upright = matches!(rotation, Rotation::R0 | Rotation::R180);
    // Window-aligned sizes, mm: the client area, and the body in it.
    let ((cw, ch), (bw, bh)) = if upright {
        ((sw, sh), s.body)
    } else {
        ((sh, sw), (s.body.1, s.body.0))
    };
    // px per mm: the phone keeps its proportions inside the window.
    let k = (w / (cw + 2.0 * margin)).min(h / (ch + 2.0 * margin));
    let inset = ((w - bw * k) / 2.0 / w).max(0.0);
    if !upright {
        return HandleAt {
            inset,
            ..HandleAt::fallback()
        };
    }
    let top = (h - bh * k) / 2.0;
    let half = HANDLE_H * scale / 2.0;
    let corner = s.body_radius() * k + half;
    let edge = |right: bool| {
        let phone_right = right == (rotation == Rotation::R0);
        let Some(lowest) = s
            .buttons
            .iter()
            .filter(|b| b.right() == phone_right)
            .map(|b| b.top + b.len)
            .reduce(f64::max)
        else {
            return HANDLE_AT;
        };
        // From the body's top with the phone upright, px.
        let y = ((lowest + HANDLE_CLEAR_MM) * k + half)
            .min(bh * k - corner)
            .max(corner);
        let y = if rotation == Rotation::R180 {
            bh * k - y
        } else {
            y
        };
        (top + y) / h
    };
    HandleAt {
        right: edge(true),
        left: edge(false),
        inset,
    }
}

/// The toast for a failed USB / Wi-Fi switch; the backend's text starts
/// with the transport it tried.
pub fn switch_failed(error: &str) -> String {
    match [Transport::Usb, Transport::Wifi]
        .into_iter()
        .find(|t| error.starts_with(&format!("{}:", transport_name(*t))))
    {
        Some(t) => format!("Couldn't switch to {}", transport_name(t)),
        None => "Couldn't switch the connection".into(),
    }
}

/// Video / audio loss and audio dropouts since the current connection
/// began (the counters themselves run for the whole process).
#[derive(Debug, Default)]
pub struct Baseline {
    since: Option<u64>,
    at: (u64, u64, u64),
}

impl Baseline {
    pub fn counts(&mut self, since: Option<u64>, now: (u64, u64, u64)) -> (u64, u64, u64) {
        if since != self.since {
            self.since = since;
            self.at = now;
        }
        (
            now.0.saturating_sub(self.at.0),
            now.1.saturating_sub(self.at.1),
            now.2.saturating_sub(self.at.2),
        )
    }
}

/// Everything the panel shows, ready to draw; it is redrawn when this
/// changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub title: String,
    pub subtitle: String,
    /// The transport in use, while connected.
    pub link: Option<Transport>,
    /// Where a switch under way is heading. The old connection is closed
    /// first, so `link` is None for most of it.
    pub switching: Option<Transport>,
    /// USB availability hint; it does not block a switch.
    pub usb: Option<&'static str>,
    /// Why Wi-Fi can't be picked now; None: it can.
    pub wifi: Option<&'static str>,
    /// Connected and no phone operation (switch, brightness) under way: the
    /// backend takes one at a time.
    pub idle: bool,
    pub rows: Vec<(&'static str, String)>,
    pub brightness: Brightness,
    /// Phone sound on this PC: on, or None when sound couldn't start.
    pub sound: Option<bool>,
    pub auto_rotate: bool,
    pub apps: favorites::View,
}

impl Info {
    /// The Linux panel's row (the Windows one has a button with a verb).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn brightness_label(&self) -> &'static str {
        match self.brightness.toggle_command() {
            Some(BrightnessCommand::Restore) => "Restore brightness",
            None if self.brightness == Brightness::Busy => "Adjusting…",
            _ => "Dim screen",
        }
    }

    /// A row's value, or a dash.
    pub fn value(&self, label: &str) -> &str {
        self.rows
            .iter()
            .find(|r| r.0 == label)
            .map_or("—", |r| r.1.as_str())
    }

    /// The rows not shown as tiles.
    pub fn details(&self) -> impl Iterator<Item = &(&'static str, String)> {
        self.rows
            .iter()
            .filter(|r| KEY_STATS.iter().all(|k| k.0 != r.0))
    }

    /// Whether `item` does something now (else it is drawn greyed out).
    pub fn enabled(&self, item: Item) -> bool {
        let pick = |t: Transport, reason: Option<&str>| {
            self.idle && self.link.is_some_and(|l| l != t) && reason.is_none()
        };
        // During a switch the other side takes it back (or redirects it).
        let back = |t: Transport, reason: Option<&str>| {
            self.switching.is_some_and(|s| s != t) && reason.is_none()
        };
        match item {
            Item::Handle | Item::Close | Item::AutoRotate => true,
            Item::Usb if self.switching.is_some() => back(Transport::Usb, None),
            Item::Wifi if self.switching.is_some() => back(Transport::Wifi, self.wifi),
            Item::Usb => self.idle && self.link == Some(Transport::Wifi),
            Item::Wifi => pick(Transport::Wifi, self.wifi),
            Item::Brightness => self.idle && self.brightness.toggle_command().is_some(),
            Item::Sound => self.sound.is_some(),
            Item::EditApps | Item::DoneApps | Item::Guide(_) => true,
            Item::Favorite(i) => {
                !self.apps.editing && self.idle && !self.apps.launching && i < self.apps.tiles.len()
            }
            Item::AppRow(i) => self.apps.editing && self.idle && i < self.apps.rows.len(),
        }
    }
}

/// Whether a click on `item` does something. The handle and the close
/// button always work: the content is only loaded once the card is out, so
/// the first click on the handle comes before there is any.
pub fn clickable(info: Option<&Info>, item: Item) -> bool {
    matches!(item, Item::Handle | Item::Close) || info.is_some_and(|i| i.enabled(item))
}

pub fn transport_name(t: Transport) -> &'static str {
    match t {
        Transport::Usb => "USB",
        Transport::Wifi => "Wi-Fi",
    }
}

/// A value's number and unit ("8.4 Mbit/s": "8.4", "Mbit/s").
pub fn split_value(v: &str) -> (&str, &str) {
    v.split_once(' ').unwrap_or((v, ""))
}

/// Where the details section starts, under one or two rows of favorites.
pub fn details_y(info: &Info) -> f64 {
    let rows = info.apps.tiles.len().div_ceil(4).clamp(1, 2) as f64;
    FAV_Y + rows * FAV_STEP - 4.0 + SECTION
}

/// The drawn card's height, logical px: it ends under its content.
pub fn card_height(info: &Info) -> f64 {
    if info.apps.editing {
        return CARD_H;
    }
    (details_y(info) + LABEL + info.details().count() as f64 * DETAIL_H + INSET).min(CARD_H)
}

pub fn fmt_rate(bps: f64) -> String {
    if bps <= 0.0 {
        "—".into()
    } else if bps >= 1e6 {
        format!("{:.1} Mbit/s", bps / 1e6)
    } else {
        format!("{:.0} kbit/s", bps / 1e3)
    }
}

pub fn fmt_ms(us: u64) -> String {
    format!("{:.0} ms", us as f64 / 1e3)
}

pub fn fmt_offset(us: i64) -> String {
    format!("{:+.0} ms", us as f64 / 1e3)
}

pub fn fmt_elapsed(us: u64) -> String {
    let s = us / 1_000_000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn usb_reason(p: &Snapshot) -> Option<&'static str> {
    match p.availability.usb_attached {
        Some(true) => None,
        Some(false) => Some("USB not detected. Click to try"),
        None => Some("USB status unknown. Click to try"),
    }
}

fn wifi_reason(p: &Snapshot) -> Option<&'static str> {
    let a = &p.availability;
    if !p.wifi_enabled {
        Some("Wi-Fi is turned off (--no-wifi)")
    } else if a.sampled_us == 0 {
        Some("Checking Wi-Fi…")
    } else if !a.wifi_paired {
        Some("Wi-Fi isn't set up yet")
    } else {
        match a.wifi_reachable {
            Some(true) => None,
            Some(false) => Some("iPhone not found on this network"),
            None => Some("Checking Wi-Fi…"),
        }
    }
}

/// The panel's content. `model` is the drawn model's name, `wanted` whether
/// the user wants a connection, `lost` (video, audio, dropouts) this
/// connection.
pub fn info(
    s: &StatusSnapshot,
    model: Option<&str>,
    wanted: bool,
    lost: (u64, u64, u64),
    sound: Option<bool>,
    auto_rotate: bool,
) -> Info {
    let p = &s.device;
    let live = p.info.as_ref().filter(|_| wanted);
    let switching = p.switch_target.filter(|_| p.switch_pending && wanted);
    let dash = || "—".to_string();
    let (title, subtitle) = match live {
        Some(i) => {
            let model = model
                .map(str::to_string)
                .unwrap_or_else(|| i.product_type.clone());
            (i.name.clone(), format!("{model} · iOS {}", i.ios_version))
        }
        None => (
            "iPhone".into(),
            match switching {
                Some(t) => format!("Switching to {}…", transport_name(t)),
                None if wanted => "Connecting…".into(),
                None => "Disconnected".into(),
            },
        ),
    };
    let link = live.map(|i| i.transport);
    let (usb, wifi) = match link {
        Some(Transport::Usb) => (None, wifi_reason(p)),
        Some(Transport::Wifi) => (usb_reason(p), None),
        None if switching.is_some() => (
            None,
            (!p.wifi_enabled).then_some("Wi-Fi is turned off (--no-wifi)"),
        ),
        None => (Some("Not connected"), Some("Not connected")),
    };
    let idle = live.is_some() && p.brightness != Brightness::Busy && !p.switch_pending;
    let rows = if live.is_some() {
        let l = &s.latency;
        vec![
            ("Frame rate", format!("{:.0} fps", s.fps)),
            ("Bitrate", fmt_rate(s.bitrate_bps)),
            (
                "Video delay",
                l.video.map(|v| fmt_ms(v.delay_us)).unwrap_or_else(dash),
            ),
            (
                "Sound delay",
                l.audio.map(|a| fmt_ms(a.delay_us())).unwrap_or_else(dash),
            ),
            (
                "Sound vs. picture",
                l.audio_minus_video_us.map(fmt_offset).unwrap_or_else(dash),
            ),
            (
                "Lost packets",
                format!("{} video · {} sound", lost.0, lost.1),
            ),
            ("Sound dropouts", lost.2.to_string()),
            (
                "Connected for",
                s.connected_for_us.map(fmt_elapsed).unwrap_or_else(dash),
            ),
            (
                "Battery",
                p.battery_percent
                    .map(|b| format!("{b}%"))
                    .unwrap_or_else(dash),
            ),
        ]
    } else {
        [
            "Frame rate",
            "Bitrate",
            "Video delay",
            "Sound delay",
            "Sound vs. picture",
            "Lost packets",
            "Sound dropouts",
            "Connected for",
            "Battery",
        ]
        .into_iter()
        .map(|l| (l, dash()))
        .collect()
    };
    // The battery level is only readable over USB.
    let rows = rows
        .into_iter()
        .filter(|r| r.0 != "Battery" || (link != Some(Transport::Wifi) && switching.is_none()))
        .collect();
    Info {
        title,
        subtitle,
        link,
        switching,
        usb,
        wifi,
        idle,
        rows,
        brightness: p.brightness,
        sound,
        auto_rotate,
        apps: favorites::View::default(),
    }
}

/// One step of a critically damped spring toward `target`: (position,
/// velocity) after `dt` seconds. Exact, so frame timing doesn't matter.
pub fn spring(x: f64, v: f64, target: f64, dt: f64) -> (f64, f64) {
    let c1 = x - target;
    let c2 = v + OMEGA * c1;
    let e = (-OMEGA * dt).exp();
    (
        target + (c1 + c2 * dt) * e,
        (c2 - OMEGA * (c1 + c2 * dt)) * e,
    )
}
