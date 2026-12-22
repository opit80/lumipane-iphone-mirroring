//! Local patch: iPhone models, for drawing the phone's body around the
//! mirrored screen (render.rs `ps_body`). Body sizes, panels and pixel
//! densities are Apple's published specs; screen corner radii are the
//! system's display corner radius in points. Button positions, frame colours
//! and the visible frame width are estimates from product photos (marked
//! "est."). Unknown iPhones are matched by panel size; iPads get no body.

use std::sync::Mutex;

use input::geom::{Rect, Rotation};

/// Room beyond the widest body border for the side buttons and the soft
/// shadow under the phone, mm.
const CLEAR: f64 = 1.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Rounded sides (iPhone X to 11, SE).
    Round,
    /// Flat sides (iPhone 12 and later).
    Flat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Material {
    Aluminum,
    Steel,
    Titanium,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// Anodised aluminium.
    Matte,
    /// Mirror-polished steel (or titanium).
    Polished,
    /// Brushed titanium.
    Brushed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Ring/Silent switch.
    Switch,
    Action,
    VolumeUp,
    VolumeDown,
    Side,
    /// Camera Control (sapphire, almost flush).
    Camera,
}

/// A side button, mm from the body's top edge (phone upright).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Button {
    pub key: Key,
    pub top: f64,
    pub len: f64,
}

impl Button {
    /// On the right side (seen from the front).
    pub fn right(&self) -> bool {
        matches!(self.key, Key::Side | Key::Camera)
    }

    /// How far it stands out of the frame, mm (est.).
    pub fn protrusion(&self) -> f64 {
        match self.key {
            Key::Camera => 0.15,
            Key::Switch => 0.65,
            _ => 0.55,
        }
    }
}

const fn b(key: Key, top: f64, len: f64) -> Button {
    Button { key, top, len }
}

/// Frame colour as seen from the front, approximate sRGB (est.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finish {
    pub name: &'static str,
    pub rgb: [u8; 3],
}

const fn f(name: &'static str, rgb: u32) -> Finish {
    Finish { name, rgb: [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8] }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    pub name: &'static str,
    /// Lockdown ProductType values.
    pub types: &'static [&'static str],
    /// Body width and height, mm.
    pub body: (f64, f64),
    pub depth: f64,
    /// Panel, pixels (portrait).
    pub panel: (u32, u32),
    pub ppi: f64,
    /// Panel pixels per point.
    pub scale: f64,
    /// Display corner radius, points.
    pub corner_pt: f64,
    pub profile: Profile,
    pub material: Material,
    pub surface: Surface,
    pub buttons: &'static [Button],
    /// Official colours; the first is the default.
    pub finishes: &'static [Finish],
    /// Home button and forehead (iPhone SE).
    pub home_button: bool,
}

impl Spec {
    /// Active area of `panel` at this model's pixel density, mm.
    pub fn screen_mm(&self, panel: (u32, u32)) -> (f64, f64) {
        (panel.0 as f64 * 25.4 / self.ppi, panel.1 as f64 * 25.4 / self.ppi)
    }

    /// Body beyond the active area: sides, top and bottom, mm.
    pub fn border(&self) -> (f64, f64) {
        let (w, h) = self.screen_mm(self.panel);
        ((self.body.0 - w) / 2.0, (self.body.1 - h) / 2.0)
    }

    pub fn screen_radius(&self) -> f64 {
        self.corner_pt * self.scale * 25.4 / self.ppi
    }

    /// Outer corner radius, mm. The body's corners follow the screen's
    /// (concentric, est.); the SE's are its own (est.).
    pub fn body_radius(&self) -> f64 {
        if self.home_button {
            return 9.6;
        }
        let (bx, by) = self.border();
        self.screen_radius() + bx.min(by)
    }

    /// Width of the metal seen from the front, outside the glass, mm (est.).
    pub fn frame_width(&self) -> f64 {
        match self.profile {
            Profile::Round => 0.95,
            Profile::Flat => 0.7,
        }
    }

    /// The window's margin around the screen, mm.
    pub fn margin_mm(&self) -> f64 {
        let (bx, by) = self.border();
        bx.max(by) + CLEAR
    }

    fn default_finish(&self) -> Finish {
        self.finishes[0]
    }
}

// Side buttons by family (est.: from photos, mm from the top edge).
const KEYS_X: &[Button] = &[
    b(Key::Switch, 21.5, 5.6),
    b(Key::VolumeUp, 33.5, 9.6),
    b(Key::VolumeDown, 45.5, 9.6),
    b(Key::Side, 33.5, 16.5),
];
const KEYS_XR: &[Button] = &[
    b(Key::Switch, 24.0, 5.8),
    b(Key::VolumeUp, 36.5, 10.0),
    b(Key::VolumeDown, 49.0, 10.0),
    b(Key::Side, 36.5, 17.0),
];
const KEYS_SE: &[Button] = &[
    b(Key::Switch, 14.5, 5.4),
    b(Key::VolumeUp, 26.5, 9.0),
    b(Key::VolumeDown, 38.0, 9.0),
    b(Key::Side, 26.5, 11.0),
];
const KEYS_MINI: &[Button] = &[
    b(Key::Switch, 20.5, 5.4),
    b(Key::VolumeUp, 31.5, 9.4),
    b(Key::VolumeDown, 42.5, 9.4),
    b(Key::Side, 32.0, 15.0),
];
const KEYS_12: &[Button] = &[
    b(Key::Switch, 23.5, 5.8),
    b(Key::VolumeUp, 35.0, 10.0),
    b(Key::VolumeDown, 47.0, 10.0),
    b(Key::Side, 35.5, 16.4),
];
const KEYS_15_PRO: &[Button] = &[
    b(Key::Action, 24.5, 6.4),
    b(Key::VolumeUp, 35.0, 10.0),
    b(Key::VolumeDown, 47.0, 10.0),
    b(Key::Side, 35.5, 16.4),
];
const KEYS_16E: &[Button] = &[
    b(Key::Action, 23.5, 5.8),
    b(Key::VolumeUp, 35.0, 10.0),
    b(Key::VolumeDown, 47.0, 10.0),
    b(Key::Side, 35.5, 16.4),
];
const KEYS_16: &[Button] = &[
    b(Key::Action, 30.5, 5.3),
    b(Key::VolumeUp, 41.4, 10.3),
    b(Key::VolumeDown, 54.3, 10.3),
    b(Key::Side, 45.7, 16.2),
    b(Key::Camera, 92.8, 12.0),
];
const KEYS_AIR: &[Button] = &[
    b(Key::Action, 31.0, 5.3),
    b(Key::VolumeUp, 42.0, 10.3),
    b(Key::VolumeDown, 55.0, 10.3),
    b(Key::Side, 46.0, 16.2),
    b(Key::Camera, 95.0, 12.0),
];

// Colours (est.: frame colour from product photos).
const RED: Finish = f("(PRODUCT)RED", 0xA8142A);
const FIN_X: &[Finish] = &[f("Space Gray", 0x5A5A5D), f("Silver", 0xD8D8D5)];
const FIN_XS: &[Finish] = &[f("Space Gray", 0x5A5A5D), f("Silver", 0xD8D8D5), f("Gold", 0xD9BE98)];
const FIN_XR: &[Finish] = &[
    f("Black", 0x2E2E30),
    f("White", 0xE9E8E4),
    f("Blue", 0x4F93C4),
    f("Yellow", 0xF2CF4A),
    f("Coral", 0xF06A5A),
    RED,
];
const FIN_11: &[Finish] = &[
    f("Black", 0x2E2E30),
    f("White", 0xE9E8E4),
    f("Green", 0xA9D8C3),
    f("Yellow", 0xF5DF7A),
    f("Purple", 0xCBC4DA),
    RED,
];
const FIN_11_PRO: &[Finish] =
    &[f("Space Gray", 0x5A5856), f("Silver", 0xD9D9D4), f("Gold", 0xE0C3A0), f("Midnight Green", 0x50594F)];
const FIN_SE2: &[Finish] = &[f("Black", 0x2A2A2C), f("White", 0xDCDCD8), RED];
const FIN_SE3: &[Finish] = &[f("Midnight", 0x2F343B), f("Starlight", 0xE3DDD3), RED];
const FIN_12: &[Finish] = &[
    f("Black", 0x2A2C2E),
    f("White", 0xE6E6E2),
    f("Blue", 0x2D5A82),
    f("Green", 0xC9E2C5),
    f("Purple", 0xB8B0DD),
    RED,
];
const FIN_12_PRO: &[Finish] =
    &[f("Graphite", 0x55534F), f("Silver", 0xDCDDDA), f("Gold", 0xD8BE96), f("Pacific Blue", 0x34505F)];
const FIN_13: &[Finish] = &[
    f("Midnight", 0x2A3038),
    f("Starlight", 0xE3DDD3),
    f("Blue", 0x2F6A8A),
    f("Pink", 0xF0D2CC),
    f("Green", 0x3D4E3C),
    RED,
];
const FIN_13_PRO: &[Finish] = &[
    f("Graphite", 0x55534F),
    f("Gold", 0xD8BE96),
    f("Silver", 0xDCDDDA),
    f("Sierra Blue", 0x9AB3CB),
    f("Alpine Green", 0x56665A),
];
const FIN_14: &[Finish] = &[
    f("Midnight", 0x2A3038),
    f("Starlight", 0xE3DDD3),
    f("Blue", 0x9EB2C6),
    f("Purple", 0xD9CFE2),
    f("Yellow", 0xF2E3A0),
    RED,
];
const FIN_14_PRO: &[Finish] =
    &[f("Space Black", 0x45423F), f("Silver", 0xDCDDDA), f("Gold", 0xD9C7A2), f("Deep Purple", 0x5B5165)];
const FIN_15: &[Finish] =
    &[f("Black", 0x3A3D40), f("Blue", 0xC9D3D8), f("Green", 0xC6D1C0), f("Yellow", 0xE9E1BF), f("Pink", 0xE3C6C8)];
const FIN_15_PRO: &[Finish] = &[
    f("Black Titanium", 0x45454A),
    f("White Titanium", 0xD6D5D0),
    f("Blue Titanium", 0x4D5465),
    f("Natural Titanium", 0xA9A49B),
];
const FIN_16: &[Finish] = &[
    f("Black", 0x3B3E41),
    f("White", 0xE4E4E1),
    f("Pink", 0xE3B3C6),
    f("Teal", 0x9CC8C2),
    f("Ultramarine", 0x8A9BE0),
];
const FIN_16_PRO: &[Finish] = &[
    f("Black Titanium", 0x434346),
    f("White Titanium", 0xD8D6D1),
    f("Natural Titanium", 0xB9B3A8),
    f("Desert Titanium", 0xBA9F87),
];
const FIN_16E: &[Finish] = &[f("Black", 0x2F2F31), f("White", 0xE6E6E3)];
const FIN_17: &[Finish] = &[
    f("Black", 0x333436),
    f("White", 0xE6E6E3),
    f("Mist Blue", 0x9DB0C6),
    f("Sage", 0xB0BA9E),
    f("Lavender", 0xC4B5D6),
];
const FIN_AIR: &[Finish] =
    &[f("Space Black", 0x2E2E31), f("Cloud White", 0xE8E8E4), f("Light Gold", 0xDDCBA9), f("Sky Blue", 0xC3D6E6)];
const FIN_17_PRO: &[Finish] = &[f("Silver", 0xDADAD8), f("Cosmic Orange", 0xE0702C), f("Deep Blue", 0x2F3C58)];

#[allow(clippy::too_many_arguments)]
const fn spec(
    name: &'static str,
    types: &'static [&'static str],
    body: (f64, f64),
    depth: f64,
    panel: (u32, u32),
    ppi: f64,
    corner_pt: f64,
    material: Material,
    buttons: &'static [Button],
    finishes: &'static [Finish],
) -> Spec {
    // Panels at 326 ppi are 2x; the minis are 2.88 (1080 px on 375 pt).
    let scale = if ppi < 400.0 {
        2.0
    } else if ppi > 470.0 {
        2.88
    } else {
        3.0
    };
    let surface = match material {
        Material::Aluminum => Surface::Matte,
        Material::Steel => Surface::Polished,
        Material::Titanium => Surface::Brushed,
    };
    Spec {
        name,
        types,
        body,
        depth,
        panel,
        ppi,
        scale,
        corner_pt,
        profile: Profile::Flat,
        material,
        surface,
        buttons,
        finishes,
        home_button: corner_pt == 0.0,
    }
}

const fn round(s: Spec) -> Spec {
    Spec { profile: Profile::Round, ..s }
}

use Material::{Aluminum as AL, Steel as ST, Titanium as TI};

/// Oldest first; for an unknown model the newest with its panel is used.
pub const SPECS: &[Spec] = &[
    round(spec("iPhone X", &["iPhone10,3", "iPhone10,6"], (70.9, 143.6), 7.7, (1125, 2436), 458.0, 39.0, ST, KEYS_X, FIN_X)),
    round(spec("iPhone XS", &["iPhone11,2"], (70.9, 143.6), 7.7, (1125, 2436), 458.0, 39.0, ST, KEYS_X, FIN_XS)),
    round(spec("iPhone XS Max", &["iPhone11,4", "iPhone11,6"], (77.4, 157.5), 7.7, (1242, 2688), 458.0, 39.0, ST, KEYS_X, FIN_XS)),
    round(spec("iPhone XR", &["iPhone11,8"], (75.7, 150.9), 8.3, (828, 1792), 326.0, 41.5, AL, KEYS_XR, FIN_XR)),
    round(spec("iPhone 11", &["iPhone12,1"], (75.7, 150.9), 8.3, (828, 1792), 326.0, 41.5, AL, KEYS_XR, FIN_11)),
    round(spec("iPhone 11 Pro", &["iPhone12,3"], (71.4, 144.0), 8.1, (1125, 2436), 458.0, 39.0, ST, KEYS_X, FIN_11_PRO)),
    round(spec("iPhone 11 Pro Max", &["iPhone12,5"], (77.8, 158.0), 8.1, (1242, 2688), 458.0, 39.0, ST, KEYS_X, FIN_11_PRO)),
    round(spec("iPhone SE (2nd generation)", &["iPhone12,8"], (67.3, 138.4), 7.3, (750, 1334), 326.0, 0.0, AL, KEYS_SE, FIN_SE2)),
    spec("iPhone 12 mini", &["iPhone13,1"], (64.2, 131.5), 7.4, (1080, 2340), 476.0, 44.0, AL, KEYS_MINI, FIN_12),
    spec("iPhone 12", &["iPhone13,2"], (71.5, 146.7), 7.4, (1170, 2532), 460.0, 47.33, AL, KEYS_12, FIN_12),
    spec("iPhone 12 Pro", &["iPhone13,3"], (71.5, 146.7), 7.4, (1170, 2532), 460.0, 47.33, ST, KEYS_12, FIN_12_PRO),
    spec("iPhone 12 Pro Max", &["iPhone13,4"], (78.1, 160.8), 7.4, (1284, 2778), 458.0, 53.33, ST, KEYS_12, FIN_12_PRO),
    spec("iPhone 13 mini", &["iPhone14,4"], (64.2, 131.5), 7.65, (1080, 2340), 476.0, 44.0, AL, KEYS_MINI, FIN_13),
    spec("iPhone 13", &["iPhone14,5"], (71.5, 146.7), 7.65, (1170, 2532), 460.0, 47.33, AL, KEYS_12, FIN_13),
    spec("iPhone 13 Pro", &["iPhone14,2"], (71.5, 146.7), 7.65, (1170, 2532), 460.0, 47.33, ST, KEYS_12, FIN_13_PRO),
    spec("iPhone 13 Pro Max", &["iPhone14,3"], (78.1, 160.8), 7.65, (1284, 2778), 458.0, 53.33, ST, KEYS_12, FIN_13_PRO),
    round(spec("iPhone SE (3rd generation)", &["iPhone14,6"], (67.3, 138.4), 7.3, (750, 1334), 326.0, 0.0, AL, KEYS_SE, FIN_SE3)),
    spec("iPhone 14", &["iPhone14,7"], (71.5, 146.7), 7.8, (1170, 2532), 460.0, 47.33, AL, KEYS_12, FIN_14),
    spec("iPhone 14 Plus", &["iPhone14,8"], (78.1, 160.8), 7.8, (1284, 2778), 458.0, 53.33, AL, KEYS_12, FIN_14),
    spec("iPhone 14 Pro", &["iPhone15,2"], (71.5, 147.5), 7.85, (1179, 2556), 460.0, 55.0, ST, KEYS_12, FIN_14_PRO),
    spec("iPhone 14 Pro Max", &["iPhone15,3"], (77.6, 160.7), 7.85, (1290, 2796), 460.0, 55.0, ST, KEYS_12, FIN_14_PRO),
    spec("iPhone 15", &["iPhone15,4"], (71.6, 147.6), 7.8, (1179, 2556), 460.0, 55.0, AL, KEYS_12, FIN_15),
    spec("iPhone 15 Plus", &["iPhone15,5"], (77.8, 160.9), 7.8, (1290, 2796), 460.0, 55.0, AL, KEYS_12, FIN_15),
    spec("iPhone 15 Pro", &["iPhone16,1"], (70.6, 146.6), 8.25, (1179, 2556), 460.0, 55.0, TI, KEYS_15_PRO, FIN_15_PRO),
    spec("iPhone 15 Pro Max", &["iPhone16,2"], (76.7, 159.9), 8.25, (1290, 2796), 460.0, 55.0, TI, KEYS_15_PRO, FIN_15_PRO),
    spec("iPhone 16", &["iPhone17,3"], (71.6, 147.6), 7.8, (1179, 2556), 460.0, 55.0, AL, KEYS_16, FIN_16),
    spec("iPhone 16 Plus", &["iPhone17,4"], (77.8, 160.9), 7.8, (1290, 2796), 460.0, 55.0, AL, KEYS_16, FIN_16),
    spec("iPhone 16 Pro", &["iPhone17,1"], (71.5, 149.6), 8.25, (1206, 2622), 460.0, 62.0, TI, KEYS_16, FIN_16_PRO),
    spec("iPhone 16 Pro Max", &["iPhone17,2"], (77.6, 163.0), 8.25, (1320, 2868), 460.0, 62.0, TI, KEYS_16, FIN_16_PRO),
    spec("iPhone 16e", &["iPhone17,5"], (71.5, 146.7), 7.8, (1170, 2532), 460.0, 47.33, AL, KEYS_16E, FIN_16E),
    // 2025 models: ProductTypes and the 62 pt corners are unverified.
    spec("iPhone 17", &["iPhone18,3"], (71.5, 149.6), 7.95, (1206, 2622), 460.0, 62.0, AL, KEYS_16, FIN_17),
    Spec {
        // Titanium frame, polished to a mirror finish (est.).
        surface: Surface::Polished,
        ..spec("iPhone Air", &["iPhone18,4"], (74.7, 156.2), 5.64, (1260, 2736), 460.0, 62.0, TI, KEYS_AIR, FIN_AIR)
    },
    spec("iPhone 17 Pro", &["iPhone18,1"], (71.9, 150.0), 8.75, (1206, 2622), 460.0, 62.0, AL, KEYS_16, FIN_17_PRO),
    spec("iPhone 17 Pro Max", &["iPhone18,2"], (78.0, 163.4), 8.75, (1320, 2868), 460.0, 62.0, AL, KEYS_16, FIN_17_PRO),
];

/// An iPhone not in the table, with a panel that matches none either: a
/// current flat aluminium phone (borders and corners carry over; the screen
/// comes from the real panel).
pub const FALLBACK: Spec = spec(
    "iPhone",
    &[],
    (71.5, 149.6),
    7.95,
    (1206, 2622),
    460.0,
    62.0,
    AL,
    KEYS_16,
    &[f("Black", 0x333436)],
);

/// The body to draw for a device: by ProductType, else (unknown iPhone) the
/// newest model with this panel, else [`FALLBACK`]. None for iPads and other
/// non-phones.
pub fn lookup(product_type: &str, panel: (u32, u32)) -> Option<&'static Spec> {
    if !product_type.is_empty() && !product_type.starts_with("iPhone") {
        return None;
    }
    if let Some(s) = SPECS.iter().find(|s| s.types.contains(&product_type)) {
        return Some(s);
    }
    let portrait = (panel.0.min(panel.1), panel.0.max(panel.1));
    if let Some(s) = SPECS.iter().rev().find(|s| s.panel == portrait) {
        return Some(s);
    }
    let (w, h) = (portrait.0 as f64, portrait.1 as f64);
    // iPads are much squarer (short/long side above 0.6).
    (h > 0.0 && w / h < 0.6).then_some(&FALLBACK)
}

/// A colour as lockdown reports it (DeviceEnclosureColor, DeviceColor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockdownColor {
    /// "#rrggbb".
    Rgb([u8; 3]),
    /// "1", "2", ...: a per-model index. Taken as 1-based into the model's
    /// colour list in Apple's order (unverified).
    Index(usize),
    /// "black", "white", "silver", ... (older devices).
    Name(String),
}

pub fn parse_color(s: &str) -> Option<LockdownColor> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        let v = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6)?;
        return Some(LockdownColor::Rgb([(v >> 16) as u8, (v >> 8) as u8, v as u8]));
    }
    if let Ok(n) = s.parse() {
        return Some(LockdownColor::Index(n));
    }
    Some(LockdownColor::Name(s.to_ascii_lowercase()))
}

/// The frame colour: the user's choice (`MIRROR_BODY_COLOR`, a colour name
/// or #rrggbb) first, then what lockdown reports, then the model's default.
pub fn finish(spec: &Spec, choice: Option<&str>, reported: &[&str]) -> Finish {
    if let Some(c) = choice.and_then(parse_color) {
        if let LockdownColor::Rgb(rgb) = c {
            return Finish { name: "custom", rgb };
        }
        if let Some(f) = resolve(spec, &c) {
            return f;
        }
    }
    reported
        .iter()
        .filter_map(|s| parse_color(s))
        .find_map(|c| resolve(spec, &c))
        .unwrap_or_else(|| spec.default_finish())
}

fn resolve(spec: &Spec, c: &LockdownColor) -> Option<Finish> {
    match c {
        LockdownColor::Index(n) => n.checked_sub(1).and_then(|i| spec.finishes.get(i)).copied(),
        LockdownColor::Name(n) => {
            let n = n.replace("grey", "gray");
            spec.finishes
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(&n))
                .or_else(|| spec.finishes.iter().find(|f| f.name.to_ascii_lowercase().contains(&n)))
                .copied()
        }
        // Lockdown's hex is the back's colour: the nearest official colour
        // gives the frame.
        LockdownColor::Rgb(rgb) => spec
            .finishes
            .iter()
            .min_by_key(|f| (0..3).map(|i| (f.rgb[i] as i32 - rgb[i] as i32).pow(2)).sum::<i32>())
            .copied(),
    }
}

/// The phone being mirrored, as drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Device {
    pub spec: &'static Spec,
    pub finish: Finish,
}

static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

/// A session started: remember the model and colour. Over Wi-Fi lockdown
/// is unavailable (no colour): the colour seen over USB this run stays.
pub fn connected(product_type: &str, panel: (u32, u32), device_color: &str, enclosure_color: &str) {
    let mut d = DEVICE.lock().unwrap();
    let Some(spec) = lookup(product_type, panel) else {
        *d = None;
        return;
    };
    let choice = std::env::var("MIRROR_BODY_COLOR").ok();
    let unreported = device_color.is_empty() && enclosure_color.is_empty();
    let finish = match *d {
        Some(prev) if unreported && choice.is_none() && std::ptr::eq(prev.spec, spec) => prev.finish,
        _ => finish(spec, choice.as_deref(), &[enclosure_color, device_color]),
    };
    tracing::info!(
        "body: {} ({product_type}), {} (lockdown DeviceEnclosureColor {enclosure_color:?}, DeviceColor {device_color:?})",
        spec.name,
        finish.name
    );
    *d = Some(Device { spec, finish });
}

/// What to draw around a `panel` screen: the connected phone, or (before
/// one connects) the model with that panel. None for an iPad.
pub fn device(panel: (u32, u32)) -> Option<Device> {
    let current = *DEVICE.lock().unwrap();
    let (w, h) = (panel.0.min(panel.1), panel.0.max(panel.1));
    if h == 0 || w as f64 / h as f64 > 0.6 {
        return None;
    }
    current.or_else(|| lookup("", panel).map(|spec| Device { spec, finish: spec.default_finish() }))
}

/// Where the body goes around a screen drawn at `view` (window px).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Window px -> phone space: mm from the body's top-left corner, phone
    /// upright (rows of a 2x3 affine map).
    pub to_mm: [[f64; 3]; 2],
    pub mm_per_px: f64,
    /// Body width and height, mm.
    pub body: (f64, f64),
    /// The active area in the body: x, y, w, h, mm.
    pub screen: (f64, f64, f64, f64),
}

pub fn place(spec: &Spec, panel: (u32, u32), view: Rect, rotation: Rotation) -> Placement {
    let (sw, sh) = spec.screen_mm(panel);
    let (bx, by) = spec.border();
    // picture (u, v) -> panel (x, y) is affine: x = c + a u + b v.
    let c = rotation.picture_to_panel(0.0, 0.0);
    let a = rotation.picture_to_panel(1.0, 0.0);
    let b = rotation.picture_to_panel(0.0, 1.0);
    let (w, h) = (view.w.max(1e-9), view.h.max(1e-9));
    let row = |size: f64, off: f64, c: f64, a: f64, b: f64| {
        let (kx, ky) = (size * (a - c) / w, size * (b - c) / h);
        [kx, ky, off + size * c - kx * view.x - ky * view.y]
    };
    let to_mm = [row(sw, bx, c.0, a.0, b.0), row(sh, by, c.1, a.1, b.1)];
    let mm_per_px = (to_mm[0][0].hypot(to_mm[0][1]) + to_mm[1][0].hypot(to_mm[1][1])) / 2.0;
    Placement { to_mm, mm_per_px, body: (sw + 2.0 * bx, sh + 2.0 * by), screen: (bx, by, sw, sh) }
}

impl Placement {
    /// A window-space direction in phone space, unit length.
    pub fn direction(&self, dx: f64, dy: f64) -> (f64, f64) {
        let m = self.to_mm;
        let (x, y) = (m[0][0] * dx + m[0][1] * dy, m[1][0] * dx + m[1][1] * dy);
        let l = x.hypot(y).max(1e-12);
        (x / l, y / l)
    }
}

/// The window's margin around the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Margin {
    /// Physical px (iPads: no body).
    Fixed(f64),
    /// In the picture's own pixels: grows and shrinks with the window, so
    /// the body keeps its real proportions.
    Body(f64),
}

impl Margin {
    pub fn for_spec(spec: &Spec) -> Self {
        Margin::Body(spec.margin_mm() * spec.ppi / 25.4)
    }

    /// The margin in physical px for a `window` showing a `content` sized
    /// picture (rotated as displayed).
    pub fn bezel(self, window: (u32, u32), content: (f64, f64)) -> f64 {
        match self {
            Margin::Fixed(px) => px,
            Margin::Body(m) => {
                let (cw, ch) = (content.0 + 2.0 * m, content.1 + 2.0 * m);
                if cw <= 0.0 || ch <= 0.0 {
                    return 0.0;
                }
                m * (window.0 as f64 / cw).min(window.1 as f64 / ch)
            }
        }
    }

    /// Window size (physical px) for the picture at its largest within
    /// `room`.
    pub fn window(self, room: (f64, f64), content: (f64, f64)) -> (f64, f64) {
        match self {
            Margin::Fixed(b) => {
                let r = input::geom::fit(room.0 - 2.0 * b, room.1 - 2.0 * b, content.0, content.1);
                (r.w + 2.0 * b, r.h + 2.0 * b)
            }
            Margin::Body(m) => {
                let r = input::geom::fit(room.0, room.1, content.0 + 2.0 * m, content.1 + 2.0 * m);
                (r.w, r.h)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use input::geom::fit;

    #[test]
    fn known_models() {
        let s = lookup("iPhone12,1", (828, 1792)).unwrap();
        assert_eq!((s.name, s.profile, s.material, s.surface), ("iPhone 11", Profile::Round, AL, Surface::Matte));
        let s = lookup("iPhone17,1", (1206, 2622)).unwrap();
        assert_eq!((s.name, s.profile, s.surface), ("iPhone 16 Pro", Profile::Flat, Surface::Brushed));
        assert!(s.buttons.iter().any(|b| b.key == Key::Camera && b.right()));
        assert!(lookup("iPhone12,8", (750, 1334)).unwrap().home_button);
        assert_eq!(lookup("iPhone18,4", (1260, 2736)).unwrap().surface, Surface::Polished);
        assert_eq!(lookup("iPhone10,6", (1125, 2436)).unwrap().material, ST);
        // iPhone 11: 41.5 pt corners at 2x, 326 ppi.
        let r = lookup("iPhone12,1", (828, 1792)).unwrap().screen_radius();
        assert!((r - 6.47).abs() < 0.01, "{r}");
    }

    #[test]
    fn table_is_consistent() {
        let mut seen = std::collections::HashSet::new();
        for s in SPECS {
            for t in s.types {
                assert!(seen.insert(*t), "{t} twice");
            }
            assert!(!s.finishes.is_empty() && !s.buttons.is_empty(), "{}", s.name);
            let (bx, by) = s.border();
            if s.home_button {
                assert!(by > 15.0 && (3.0..6.0).contains(&bx), "{}: {bx} {by}", s.name);
                continue;
            }
            // Full-screen iPhones have even borders, 2.3 to 6 mm.
            assert!((2.2..6.0).contains(&bx) && (2.2..6.0).contains(&by), "{}: {bx} {by}", s.name);
            assert!((bx - by).abs() < 0.4, "{}: {bx} {by}", s.name);
            for k in s.buttons {
                assert!(k.top > 10.0 && k.top + k.len < s.body.1 - 10.0, "{}", s.name);
            }
        }
    }

    #[test]
    fn unknown_models_fall_back() {
        // A newer iPhone with a known panel: the newest model with it.
        assert_eq!(lookup("iPhone99,1", (1206, 2622)).unwrap().name, "iPhone 17 Pro");
        assert_eq!(lookup("", (828, 1792)).unwrap().name, "iPhone 11");
        assert_eq!(lookup("iPhone99,1", (1000, 2200)).unwrap().name, "iPhone");
        assert!(lookup("iPad13,18", (1640, 2360)).is_none());
        assert!(lookup("", (1640, 2360)).is_none());
        assert!(device((1640, 2360)).is_none());
    }

    #[test]
    fn lockdown_colours() {
        assert_eq!(parse_color("#e4e4e2"), Some(LockdownColor::Rgb([0xe4, 0xe4, 0xe2])));
        assert_eq!(parse_color(" 3 "), Some(LockdownColor::Index(3)));
        assert_eq!(parse_color("Black"), Some(LockdownColor::Name("black".into())));
        assert_eq!(parse_color(""), None);
        assert_eq!(parse_color("#12345"), None);
        let pro11 = lookup("iPhone12,3", (1125, 2436)).unwrap();
        assert_eq!(finish(pro11, None, &["#4e5851", ""]).name, "Midnight Green");
        assert_eq!(finish(pro11, None, &["2"]).name, "Silver");
        assert_eq!(finish(pro11, None, &["9", "silver"]).name, "Silver", "index out of range: next value");
        assert_eq!(finish(pro11, None, &["", ""]).name, "Space Gray");
        let pro16 = lookup("iPhone17,1", (1206, 2622)).unwrap();
        assert_eq!(finish(pro16, Some("natural"), &["1"]).name, "Natural Titanium");
        assert_eq!(finish(pro16, Some("#102030"), &[]), Finish { name: "custom", rgb: [0x10, 0x20, 0x30] });
        assert_eq!(finish(pro16, Some("nonsense"), &["2"]).name, "White Titanium");
        let x = lookup("iPhone10,3", (1125, 2436)).unwrap();
        assert_eq!(finish(x, None, &["space grey"]).name, "Space Gray");
    }

    /// The 15 Pro's panel, 400 px wide, at (30, 20).
    fn view() -> Rect {
        Rect { x: 30.0, y: 20.0, w: 400.0, h: 400.0 * 2556.0 / 1179.0 }
    }

    #[test]
    fn placement_follows_rotation() {
        let s = lookup("iPhone16,1", (1179, 2556)).unwrap();
        let v0 = view();
        let at = |p: &Placement, x: f64, y: f64| {
            let m = p.to_mm;
            (m[0][0] * x + m[0][1] * y + m[0][2], m[1][0] * x + m[1][1] * y + m[1][2])
        };
        let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;
        let p = place(s, s.panel, view(), Rotation::R0);
        let (bx, by, sw, sh) = p.screen;
        assert!(close(at(&p, 30.0, 20.0), (bx, by)));
        assert!(close(at(&p, v0.x + v0.w, v0.y + v0.h), (bx + sw, by + sh)));
        assert!((p.body.0 - 70.6).abs() < 1e-6 && (p.body.1 - 146.6).abs() < 1e-6);
        assert!((p.mm_per_px - sw / 400.0).abs() < 1e-9);
        // Turned a quarter clockwise: the picture's top-left is the panel's
        // bottom-left, the phone's top points left (screen-down is phone +x).
        let side = Rect { x: 20.0, y: 30.0, w: v0.h, h: v0.w };
        for r in [Rotation::R90, Rotation::R180, Rotation::R270] {
            let p = place(s, s.panel, if r == Rotation::R180 { view() } else { side }, r);
            let v = if r == Rotation::R180 { view() } else { side };
            let (x, y) = r.picture_to_panel(0.0, 0.0);
            assert!(close(at(&p, v.x, v.y), (bx + x * sw, by + y * sh)), "{r:?}");
            assert!((p.mm_per_px - sw / v.w.min(v.h)).abs() < 1e-9);
        }
        let p = place(s, s.panel, side, Rotation::R90);
        let down = p.direction(0.0, 1.0);
        assert!((down.0 - 1.0).abs() < 1e-9 && down.1.abs() < 1e-9, "{down:?}");
    }

    #[test]
    fn margin_keeps_the_body_in_proportion() {
        let s = lookup("iPhone12,1", (828, 1792)).unwrap();
        let m = Margin::for_spec(s);
        for (window, r) in [((500, 1000), Rotation::R0), ((1000, 480), Rotation::R90), ((300, 300), Rotation::R0)] {
            let content = if r == Rotation::R0 { (828.0, 1792.0) } else { (1792.0, 828.0) };
            let b = m.bezel(window, content);
            let v = fit(window.0 as f64 - 2.0 * b, window.1 as f64 - 2.0 * b, content.0, content.1);
            let p = place(s, s.panel, v, r);
            assert!((b * p.mm_per_px - s.margin_mm()).abs() < 1e-6, "{window:?}: {b}");
        }
        // The window for a room fits it exactly around the picture.
        let (w, h) = m.window((900.0, 900.0), (828.0, 1792.0));
        assert!((h - 900.0).abs() < 1e-6 && w < h);
        let (w, h) = (w.round(), h.round());
        let b = m.bezel((w as u32, h as u32), (828.0, 1792.0));
        let v = fit(w - 2.0 * b, h - 2.0 * b, 828.0, 1792.0);
        assert!(v.x < 1.0 && v.y < 1.0, "no letterbox: {v:?} {b}");
        let fixed = Margin::Fixed(26.0);
        assert_eq!(fixed.bezel((800, 600), (1.0, 1.0)), 26.0);
        let (w, h) = fixed.window((900.0, 900.0), (820.0, 1180.0));
        assert!((h - 900.0).abs() < 1e-6 && (w - (26.0 * 2.0 + 848.0 * 820.0 / 1180.0)).abs() < 1e-6);
    }
}
