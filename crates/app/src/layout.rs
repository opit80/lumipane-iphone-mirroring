//! Geometry of the window chrome, shared by hit-testing (main thread) and
//! drawing (present thread) so the two can never disagree. All values are
//! physical pixels.
//!
//! Like macOS iPhone Mirroring, the bar is a strip *above* the phone screen
//! (the window grows to show it), so it never covers the screen's top edge,
//! where Notification Center and Control Center are pulled down.

use input::geom::Rect;

use crate::models::Margin;

/// A simple source-to-video ratio and its client size in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharpSize {
    pub numerator: u32,
    pub denominator: u32,
    pub window: (u32, u32),
}

/// Pick the fitting ratio nearest the old work-area-percentage size. The
/// source is already rotated; decoder texture padding is not picture.
/// Body margins scale with the video, fixed margins already include DPI.
/// `work` is the monitor's physical work area, excluding the taskbar.
pub fn sharp_window_size(source: (u32, u32), work: (u32, u32), fraction: f64, margin: Margin) -> Option<SharpSize> {
    if source.0 == 0 || source.1 == 0 || work.0 == 0 || work.1 == 0 || !fraction.is_finite() || fraction <= 0.0 {
        return None;
    }
    let (base, extra) = match margin {
        Margin::Body(m) if m.is_finite() && m >= 0.0 => ((source.0 as f64 + 2.0 * m, source.1 as f64 + 2.0 * m), 0.0),
        Margin::Fixed(b) if b.is_finite() && b >= 0.0 => ((source.0 as f64, source.1 as f64), 2.0 * b),
        _ => return None,
    };
    let target = ((work.0 as f64 * fraction - extra) / base.0).min((work.1 as f64 * fraction - extra) / base.1);
    // Reciprocals stop when the short side reaches one video pixel.
    let ratios = [(1, 1), (3, 4), (2, 3)].into_iter().chain((2..=source.0.min(source.1)).map(|n| (1, n)));
    let mut best = None;
    let mut distance = f64::INFINITY;
    for (numerator, denominator) in ratios {
        let scale = numerator as f64 / denominator as f64;
        // Round outward; View::mapper leaves fractional pixels in the margin.
        let w = (base.0 * scale + extra).ceil();
        let h = (base.1 * scale + extra).ceil();
        if w > work.0 as f64 || h > work.1 as f64 {
            continue;
        }
        let delta = (scale - target).abs();
        if delta < distance {
            distance = delta;
            best = Some(SharpSize { numerator, denominator, window: (w as u32, h as u32) });
        }
    }
    best
}

/// The old percentage size, bounded even when fixed margins exceed the room.
pub fn percentage_window_size(source: (u32, u32), work: (u32, u32), fraction: f64, margin: Margin) -> (u32, u32) {
    let f = fraction.clamp(0.0, 1.0);
    let (w, h) = margin.window((work.0 as f64 * f, work.1 as f64 * f), (source.0 as f64, source.1 as f64));
    (w.round().clamp(1.0, work.0.max(1) as f64) as u32, h.round().clamp(1.0, work.1.max(1) as f64) as u32)
}

/// Preserve logical size across DPI changes, shrinking uniformly only to fit.
pub fn dpi_scaled_window_size(current: (u32, u32), old_scale: f64, new_scale: f64, work: (u32, u32)) -> (u32, u32) {
    let ratio = new_scale / old_scale;
    let w = (current.0 as f64 * ratio).round().max(1.0);
    let h = (current.1 as f64 * ratio).round().max(1.0);
    let fit = (work.0.max(1) as f64 / w).min(work.1.max(1) as f64 / h).min(1.0);
    ((w * fit).round().max(1.0) as u32, (h * fit).round().max(1.0) as u32)
}

/// Keep a borderless window inside a work area, including negative origins.
pub fn clamp_window_position(position: (i32, i32), window: (u32, u32), origin: (i32, i32), work: (u32, u32)) -> (i32, i32) {
    let x = position.0.clamp(origin.0, origin.0 + work.0.saturating_sub(window.0) as i32);
    let y = position.1.clamp(origin.1, origin.1 + work.1.saturating_sub(window.1) as i32);
    (x, y)
}

/// Height of the hover bar, logical px.
pub const BAR_HEIGHT: f64 = 36.0;

/// Home, App Switcher, Rotate and Power come first in `Toolbar::icons`.
pub const PHONE_CONTROLS: usize = 4;
/// Extra logical px between the phone controls and the capture controls.
pub const GROUP_GAP: f64 = 12.0;

/// Things on the hover bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Close,
    Minimize,
    Zoom,
    Rotate,
    AppSwitcher,
    Home,
    /// Disconnect from the iPhone, or connect again (the bar button).
    Power,
    /// The Connect button on the disconnected page.
    Connect,
    /// A phone in the picker (index into the list): connect to it.
    Phone(usize),
    /// Forget that phone.
    Forget(usize),
    /// What was copied on the iPhone: press and drag it out of the window.
    Shelf,
    /// Use the iPad as a second monitor (bar button, iPads only).
    Display,
    /// Save the phone's screen as a picture.
    Screenshot,
    /// Start or stop recording the phone's screen.
    Record,
    /// Mute or unmute the phone's sound on this PC.
    Sound,
    /// Stop that (the button on the display page).
    StopDisplay,
    /// The settings menu (bar button, Windows only).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Settings,
}

#[derive(Debug, Clone)]
pub struct Toolbar {
    /// The whole bar; pressing its background drags the window.
    pub bar: Rect,
    /// Traffic lights are circles: (centre x, centre y, radius).
    pub lights: [(Control, f64, f64, f64); 3],
    /// Icon buttons, right-aligned (right to left): square hit boxes.
    pub icons: Vec<(Control, Rect)>,
    /// The copied-on-iPhone chip, centred in the free middle of the bar.
    pub shelf: Option<Rect>,
}

/// Screen corner radius. iPhone corners are ~10 % of the panel width
/// (iPhone 11: 41.5 pt on a 414 pt wide screen); iPad corners are far
/// tighter (iPad 10th generation: 18 pt on 820 pt, ~2.2 %). iPads are much
/// squarer (short/long side above 0.6, iPhones below 0.5), which tells them
/// apart without knowing the model.
pub fn corner_radius(view: Rect) -> f64 {
    let (short, long) = (view.w.min(view.h), view.w.max(view.h));
    let tablet = long > 0.0 && short / long > 0.6;
    short * if tablet { 0.022 } else { 0.10 }
}

/// Lay out the controls inside `bar`, with the shelf chip when something
/// copied on the iPhone is waiting, the display button for an iPad and the
/// sound button while there is phone sound to mute.
/// Icon buttons that don't fit beside the window buttons are left out,
/// least needed first.
pub fn toolbar(bar: Rect, scale: f64, shelf: bool, display: bool, sound: bool) -> Toolbar {
    let cy = bar.y + bar.h / 2.0;
    let r = 6.0 * scale;
    let step = 20.0 * scale;
    let x0 = bar.x + 14.0 * scale + r;
    let lights = [
        (Control::Close, x0, cy, r),
        (Control::Minimize, x0 + step, cy, r),
        (Control::Zoom, x0 + 2.0 * step, cy, r),
    ];
    let size = (28.0 * scale).min(bar.h);
    let gap = 2.0 * scale;
    let right = bar.x + bar.w - 10.0 * scale;
    // Phone controls (the first PHONE_CONTROLS) and capture controls are
    // separate groups.
    let group = |i: f64| if i >= PHONE_CONTROLS as f64 { GROUP_GAP * scale } else { 0.0 };
    let icon = |i: f64| Rect { x: right - (i + 1.0) * size - i * gap - group(i), y: cy - size / 2.0, w: size, h: size };
    // Right to left, in order of need.
    let wanted = [
        Control::Home,
        Control::AppSwitcher,
        Control::Rotate,
        Control::Power,
        Control::Sound,
        Control::Screenshot,
        Control::Record,
        Control::Display,
        #[cfg(windows)]
        Control::Settings,
    ];
    let lights_end = x0 + 2.0 * step + r + 10.0 * scale;
    let icons: Vec<(Control, Rect)> = wanted
        .into_iter()
        .filter(|c| (*c != Control::Display || display) && (*c != Control::Sound || sound))
        // The chip needs the room more: the settings are also on a
        // right-click of the bar.
        .filter(|c| *c != Control::Settings || !shelf)
        .enumerate()
        .map(|(i, c)| (c, icon(i as f64)))
        .take_while(|(_, rect)| rect.x >= lights_end)
        .collect();
    let leftmost = icons.last().map(|i| i.1.x).unwrap_or(right);
    let shelf = shelf.then(|| {
        let left = x0 + 2.0 * step + r + 12.0 * scale;
        let right = leftmost - 10.0 * scale;
        let w = (150.0 * scale).min(right - left);
        let h = (24.0 * scale).min(bar.h - 4.0 * scale);
        Rect { x: left + (right - left - w) / 2.0, y: cy - h / 2.0, w, h }
    });
    let shelf = shelf.filter(|r| r.w >= 60.0 * scale);
    Toolbar { bar, lights, icons, shelf }
}

impl Toolbar {
    /// The middle of a control, along the bar (its tip points there).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn middle(&self, c: Control) -> Option<f64> {
        let light = self.lights.iter().find(|l| l.0 == c).map(|l| l.1);
        let icon = || self.icons.iter().find(|i| i.0 == c).map(|i| i.1.x + i.1.w / 2.0);
        let shelf = || self.shelf.filter(|_| c == Control::Shelf).map(|r| r.x + r.w / 2.0);
        light.or_else(icon).or_else(shelf)
    }

    /// Which control is under (x, y), if any. Light hit areas are a bit
    /// larger than the drawn circle.
    pub fn hit(&self, x: f64, y: f64) -> Option<Control> {
        for &(c, cx, cy, r) in &self.lights {
            if (x - cx).hypot(y - cy) <= r * 1.6 {
                return Some(c);
            }
        }
        if self.shelf.is_some_and(|r| inside(r, x, y)) {
            return Some(Control::Shelf);
        }
        self.icons.iter().find(|(_, rect)| inside(*rect, x, y)).map(|(c, _)| *c)
    }
}

/// The Connect button on the disconnected page, under the page's text. It
/// stays inside a view too short for its usual place (a small window with
/// the picture on its side).
pub fn connect_button(view: Rect, scale: f64) -> Rect {
    let (w, h) = ((150.0 * scale).min(view.w * 0.84), 38.0 * scale);
    let y = (view.y + view.h * 0.42 + 112.0 * scale).min(view.y + view.h - h - 16.0 * scale).max(view.y);
    Rect { x: view.x + (view.w - w) / 2.0, y, w, h }
}

/// Height of the picker's header (title and hint) above the rows.
pub const PICKER_HEADER: f64 = 96.0;

/// Rows of the iPhone picker on the disconnected page: (row, Forget button)
/// for as many of `n` phones as fit.
pub fn picker_rows(view: Rect, scale: f64, n: usize) -> Vec<(Rect, Rect)> {
    let pad = 18.0 * scale;
    let (h, gap) = (60.0 * scale, 10.0 * scale);
    let top = picker_top(view, scale) + PICKER_HEADER * scale;
    let bottom = view.y + view.h - 24.0 * scale;
    (0..n)
        .map(|i| Rect { x: view.x + pad, y: top + i as f64 * (h + gap), w: view.w - 2.0 * pad, h })
        .take_while(|r| r.y + r.h <= bottom)
        .map(|r| {
            let fw = (72.0 * scale).min(r.w * 0.36);
            (r, Rect { x: r.x + r.w - fw - 8.0 * scale, y: r.y + (r.h - 30.0 * scale) / 2.0, w: fw, h: 30.0 * scale })
        })
        .collect()
}

/// Where the picker's title sits.
pub fn picker_top(view: Rect, _scale: f64) -> f64 {
    view.y + view.h * 0.16
}

pub fn inside(r: Rect, x: f64, y: f64) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_video(size: SharpSize, source: (u32, u32), monitor: (u32, u32), margin: Margin) {
        assert!(size.window.0 <= monitor.0 && size.window.1 <= monitor.1, "body must fit the monitor: {size:?}");
        let content = (source.0 as f64, source.1 as f64);
        let b = margin.bezel(size.window, content);
        let video = crate::state::View { screen: source, window: size.window, bezel: b, ..Default::default() }.mapper().view;
        for value in [video.x, video.y, video.w, video.h] {
            assert_eq!(value.fract(), 0.0, "physical pixel edges: {video:?}");
        }
        let scale = size.numerator as f64 / size.denominator as f64;
        for (actual, native) in [(video.w, content.0), (video.h, content.1)] {
            let error = actual - native * scale;
            assert!(error.abs() < 1.0, "less than one pixel of rounding: {error}, {size:?}");
            if (native * scale).fract() == 0.0 {
                assert_eq!(actual, native * scale, "integral sharp ratio: {size:?}");
            }
        }
    }

    #[test]
    fn connect_button_stays_in_the_view() {
        for (w, h) in [(828.0, 1792.0), (276.0, 597.0), (597.0, 276.0), (414.0, 896.0)] {
            for scale in [1.0, 1.25, 1.75, 2.0] {
                let view = Rect { x: 32.0, y: 32.0, w, h };
                let b = connect_button(view, scale);
                assert!(b.x >= view.x && b.x + b.w <= view.x + w + 1e-9, "{b:?} in {view:?}");
                assert!(b.y >= view.y && b.y + b.h <= view.y + h + 1e-9, "{b:?} in {view:?}");
            }
        }
    }

    #[test]
    fn logged_iphone_size_depends_on_physical_work_area_not_dpi() {
        let source = (828, 1792);
        let view = crate::state::View { screen: source, ..Default::default() };
        let margin = crate::present::margin(&view, 1.75);
        assert_eq!(margin, crate::present::margin(&view, 1.0));
        let full = sharp_window_size(source, (3840, 2160), 0.85, margin).unwrap();
        assert_eq!((full.numerator, full.denominator), (1, 1));
        assert_eq!(full.window, (1019, 1983), "the logged size fits the live monitor");
        let smaller = sharp_window_size(source, (2856, 1522), 0.85, margin).unwrap();
        assert_eq!((smaller.numerator, smaller.denominator), (2, 3));
        assert_eq!(smaller.window, (680, 1322));
        check_video(smaller, source, (2856, 1522), margin);
    }

    #[test]
    fn dpi_change_from_175_to_200_reselects_sharp_size_in_physical_work_area() {
        let source = (828, 1792);
        let view = crate::state::View { screen: source, ..Default::default() };
        let work = (3840, 2080);
        let before = sharp_window_size(source, work, 0.85, crate::present::margin(&view, 1.75)).unwrap();
        assert_eq!(before.window, (1019, 1983));
        let default_height = (before.window.1 as f64 / 1.75 * 2.0).round() as u32;
        assert_eq!(default_height, 2266);
        assert!(default_height > work.1);
        let margin = crate::present::margin(&view, 2.0);
        let after = sharp_window_size(source, work, 0.85, margin).unwrap();
        assert_eq!(after, before, "DPI must not enlarge the phone body");
        check_video(after, source, work, margin);
        assert_eq!(clamp_window_position((3000, 300), after.window, (0, 0), work), (2821, 97));
    }

    #[test]
    fn dpi_change_to_another_monitor_uses_its_work_area_and_origin() {
        let source = (828, 1792);
        let view = crate::state::View { screen: source, ..Default::default() };
        let before = sharp_window_size(source, (3840, 2080), 0.85, crate::present::margin(&view, 1.75)).unwrap();
        let work = (1920, 1040);
        let margin = crate::present::margin(&view, 1.0);
        let after = sharp_window_size(source, work, 0.85, margin).unwrap();
        assert_eq!((after.numerator, after.denominator), (1, 2));
        assert_eq!(after.window, (510, 992));
        assert_ne!(before.window, after.window);
        check_video(after, source, work, margin);
        assert_eq!(clamp_window_position((-200, -100), after.window, (-1920, 40), work), (-510, 40));
        assert_eq!(clamp_window_position((-2000, 900), after.window, (-1920, 40), work), (-1920, 88));
    }

    #[test]
    fn dpi_change_reselects_sharp_size_with_new_fixed_margin() {
        let source = (1640, 2360);
        let work = (1920, 1080);
        let before = sharp_window_size(source, work, 0.55, Margin::Fixed(crate::BEZEL * 1.75)).unwrap();
        let margin = Margin::Fixed(crate::BEZEL * 2.0);
        let after = sharp_window_size(source, work, 0.55, margin).unwrap();
        assert_eq!(before.window, (419, 563));
        assert_eq!(after.window, (432, 576));
        check_video(after, source, work, margin);
    }

    #[test]
    fn dpi_scaling_without_sharp_sizes_preserves_logical_size_when_it_fits() {
        assert_eq!(dpi_scaled_window_size((800, 1200), 1.75, 2.0, (3840, 2080)), (914, 1371));
        assert_eq!(dpi_scaled_window_size((800, 1200), 2.0, 1.0, (1920, 1040)), (400, 600));
        assert_eq!(dpi_scaled_window_size((800, 1200), 1.75, 1.75, (3840, 2080)), (800, 1200));
    }

    #[test]
    fn dpi_scaling_without_sharp_sizes_fits_both_axes_on_destination_monitor() {
        for (current, old, new, work) in [
            ((1019, 1983), 1.75, 2.0, (3840, 2080)),
            ((1019, 1983), 1.75, 1.0, (1920, 1040)),
            ((1983, 1019), 1.0, 2.0, (1040, 1920)),
        ] {
            let window = dpi_scaled_window_size(current, old, new, work);
            assert!(window.0 > 0 && window.0 <= work.0 && window.1 > 0 && window.1 <= work.1);
            assert!(window.0 == work.0 || window.1 == work.1, "only shrink enough to fit");
            let ratio_error = window.0 as f64 - window.1 as f64 * current.0 as f64 / current.1 as f64;
            assert!(ratio_error.abs() < 2.0, "preserve aspect apart from rounding: {window:?}");
        }
    }

    #[test]
    fn work_area_position_leaves_fitting_windows_alone_and_handles_oversized_windows() {
        let origin = (-1920, -1080);
        let work = (1920, 1040);
        assert_eq!(clamp_window_position((-1200, -900), (510, 992), origin, work), (-1200, -1032));
        assert_eq!(clamp_window_position((-1200, -1050), (510, 992), origin, work), (-1200, -1050));
        assert_eq!(clamp_window_position((-2000, -1100), (2000, 1200), origin, work), origin);
    }

    #[test]
    fn taskbar_can_disqualify_an_otherwise_fitting_ratio() {
        let source = (828, 1792);
        let margin = Margin::for_spec(crate::models::lookup("iPhone12,1", source).unwrap());
        let full = sharp_window_size(source, (3840, 2160), 0.95, margin).unwrap();
        let work = (3840, full.window.1 - 1);
        let size = sharp_window_size(source, work, 0.95, margin).unwrap();
        assert_eq!((size.numerator, size.denominator), (3, 4));
        check_video(size, source, work, margin);
    }

    #[test]
    fn work_area_bounds_hold_across_dpi_rotation_and_presets() {
        for source in [(828, 1792), (1290, 2796), (1792, 828), (1640, 2360)] {
            for work in [(2856, 1522), (1920, 1040), (1040, 1920), (1366, 728)] {
                for dpi in [1.0, 1.25, 1.75, 2.5] {
                    for margin in [Margin::Fixed(crate::BEZEL * dpi), Margin::Body(95.5)] {
                        for fraction in crate::SIZES {
                            let size = sharp_window_size(source, work, fraction, margin).unwrap();
                            check_video(size, source, work, margin);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn percentage_fallback_fits_when_no_sharp_ratio_fits() {
        for (source, margin, expected) in [
            ((1, 100), Margin::Body(0.0), (1, 34)),
            ((828, 1792), Margin::Fixed(45.5), (40, 40)),
        ] {
            let work = (40, 40);
            assert!(sharp_window_size(source, work, 0.85, margin).is_none());
            assert_eq!(percentage_window_size(source, work, 0.85, margin), expected);
        }
        assert_eq!(percentage_window_size((1200, 2400), (1920, 1080), 0.85, Margin::Fixed(50.0)), (509, 918));
    }

    #[test]
    fn iphone_presets_choose_physical_ratios_on_1440p_and_1080p() {
        let source = (1179, 2556);
        let view = crate::state::View { screen: source, ..Default::default() };
        for (monitor, denominators) in [((2560, 1440), [4, 3, 2, 2]), ((1920, 1080), [5, 4, 3, 3])] {
            // The phone body uses source pixels, so DPI must not scale it again.
            for dpi in [1.0, 1.5] {
                let margin = crate::present::margin(&view, dpi);
                assert_eq!(margin, crate::present::margin(&view, 1.0));
                for (fraction, denominator) in crate::SIZES.into_iter().zip(denominators) {
                    let size = sharp_window_size(source, monitor, fraction, margin).unwrap();
                    assert_eq!((size.numerator, size.denominator), (1, denominator), "{monitor:?}, DPI {dpi}, {fraction}");
                    check_video(size, source, monitor, margin);
                }
            }
        }
    }

    #[test]
    fn ipad_fixed_bezel_includes_dpi_before_selecting_ratio() {
        let source = (1640, 2360);
        for monitor in [(2560, 1440), (1920, 1080)] {
            for dpi in [1.0, 1.5] {
                let margin = Margin::Fixed(crate::BEZEL * dpi);
                for fraction in crate::SIZES {
                    let size = sharp_window_size(source, monitor, fraction, margin).unwrap();
                    check_video(size, source, monitor, margin);
                    let scale = size.numerator as f64 / size.denominator as f64;
                    assert_eq!(size.window, ((source.0 as f64 * scale + 2.0 * crate::BEZEL * dpi).ceil() as u32,
                        (source.1 as f64 * scale + 2.0 * crate::BEZEL * dpi).ceil() as u32));
                }
            }
        }
        let a = sharp_window_size(source, (1920, 1080), 0.55, Margin::Fixed(26.0)).unwrap();
        let b = sharp_window_size(source, (1920, 1080), 0.55, Margin::Fixed(39.0)).unwrap();
        assert_eq!(a.denominator, 4);
        assert_eq!(b.denominator, 5, "the fixed bezel changes the nearest video scale");
    }

    #[test]
    fn sharp_ratios_include_simple_fractions_and_small_reciprocals() {
        let source = (1200, 2400);
        let monitor = (4000, 4000);
        for (numerator, denominator) in [(1, 1), (3, 4), (2, 3), (1, 2), (1, 3), (1, 4), (1, 5), (1, 7), (1, 16), (1, 64)] {
            let fraction = numerator as f64 / denominator as f64 * source.1 as f64 / monitor.1 as f64;
            let size = sharp_window_size(source, monitor, fraction, Margin::Fixed(0.0)).unwrap();
            assert_eq!((size.numerator, size.denominator), (numerator, denominator));
            check_video(size, source, monitor, Margin::Fixed(0.0));
        }
    }

    #[test]
    fn nearest_ratio_can_exceed_target_but_never_monitor() {
        let source = (1200, 2400);
        let a = sharp_window_size(source, (1920, 1800), 0.85, Margin::Fixed(0.0)).unwrap();
        assert_eq!((a.numerator, a.denominator), (2, 3));
        assert!(a.window.1 as f64 > 1800.0 * 0.85, "nearest may be above the target");
        let b = sharp_window_size(source, (1920, 1599), 0.99, Margin::Fixed(0.0)).unwrap();
        assert_eq!((b.numerator, b.denominator), (1, 2), "2/3 does not fit");
    }

    #[test]
    fn body_and_rounded_window_must_fit_too() {
        let source = (1200, 2400);
        let margin = Margin::Body(80.25);
        let size = sharp_window_size(source, (1920, 1280), 0.99, margin).unwrap();
        assert_eq!(size.denominator, 3, "1/2 video fits but its body rounds to 1281 px");
        check_video(size, source, (1920, 1280), margin);
    }

    #[test]
    fn rotation_and_new_source_recompute_without_cached_geometry() {
        let source = (1179, 2556);
        let monitor = (1920, 1080);
        let margin = Margin::for_spec(crate::models::lookup("iPhone16,1", source).unwrap());
        let portrait = sharp_window_size(source, monitor, 0.85, margin).unwrap();
        let landscape = sharp_window_size((source.1, source.0), monitor, 0.85, margin).unwrap();
        assert_eq!((portrait.numerator, portrait.denominator), (1, 3));
        assert_eq!((landscape.numerator, landscape.denominator), (2, 3));
        check_video(landscape, (source.1, source.0), monitor, margin);
        let other_source = (828, 1792);
        let other_margin = Margin::for_spec(crate::models::lookup("iPhone12,1", other_source).unwrap());
        let other = sharp_window_size(other_source, monitor, 0.85, other_margin).unwrap();
        check_video(other, other_source, monitor, other_margin);
        assert_ne!(other.window, portrait.window);
        assert_eq!(sharp_window_size(source, monitor, 0.85, margin), Some(portrait));
    }

    #[test]
    fn odd_source_dimensions_keep_subpixel_rounding_bounded() {
        let source = (1179, 2556);
        for margin in [Margin::Fixed(26.0), Margin::Body(54.25)] {
            let size = sharp_window_size(source, (2560, 1440), 0.95, margin).unwrap();
            assert_eq!(size.denominator, 2);
            check_video(size, source, (2560, 1440), margin);
        }
        let exact = sharp_window_size(source, (1920, 1080), 0.85, Margin::Fixed(26.0)).unwrap();
        assert_eq!(exact.window, (393 + 52, 852 + 52), "1/3 is exact when source and bezel allow it");
    }

    #[test]
    fn invalid_geometry_or_no_room_has_no_sharp_size() {
        for source in [(0, 2556), (1179, 0)] {
            assert!(sharp_window_size(source, (1920, 1080), 0.85, Margin::Fixed(0.0)).is_none());
        }
        for monitor in [(0, 1080), (1920, 0), (40, 40)] {
            assert!(sharp_window_size((1179, 2556), monitor, 0.85, Margin::Fixed(26.0)).is_none());
        }
        for fraction in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(sharp_window_size((1179, 2556), (1920, 1080), fraction, Margin::Fixed(0.0)).is_none());
        }
        for margin in [Margin::Fixed(-1.0), Margin::Fixed(f64::NAN), Margin::Body(f64::INFINITY)] {
            assert!(sharp_window_size((1179, 2556), (1920, 1080), 0.85, margin).is_none());
        }
    }

    fn bar() -> Rect {
        Rect { x: 0.0, y: 0.0, w: 412.0, h: BAR_HEIGHT }
    }

    #[test]
    fn controls_are_inside_the_bar_and_distinct() {
        let t = toolbar(bar(), 1.0, false, true, true);
        let last = if cfg!(windows) { Control::Settings } else { Control::Display };
        assert_eq!(t.icons.last().map(|i| i.0), Some(last));
        assert!(t.icons.iter().any(|i| i.0 == Control::Display));
        assert!(t.icons.iter().any(|i| i.0 == Control::Record) && t.icons.iter().any(|i| i.0 == Control::Screenshot));
        assert!(!toolbar(bar(), 1.0, false, false, true).icons.iter().any(|i| i.0 == Control::Display), "iPads only");
        assert!(t.icons.iter().any(|i| i.0 == Control::Sound));
        assert!(!toolbar(bar(), 1.0, false, true, false).icons.iter().any(|i| i.0 == Control::Sound), "only with sound");
        for &(c, cx, cy, _) in &t.lights {
            assert!(inside(t.bar, cx, cy));
            assert_eq!(t.hit(cx, cy), Some(c));
        }
        for &(c, r) in &t.icons {
            let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            assert!(inside(t.bar, cx, cy));
            assert_eq!(t.hit(cx, cy), Some(c));
        }
        // Between the window buttons and the icons is plain background
        // (the drag area).
        let gap = (t.lights[2].1 + t.lights[2].3 + t.icons.last().unwrap().1.x) / 2.0;
        assert_eq!(t.hit(gap, 18.0), None);
        assert!(inside(t.bar, gap, 18.0));
        assert!(!inside(t.bar, gap, 60.0));
    }

    #[test]
    fn a_narrow_bar_drops_the_least_needed_buttons() {
        let t = toolbar(Rect { w: 260.0, ..bar() }, 1.0, false, true, true);
        let have: Vec<Control> = t.icons.iter().map(|i| i.0).collect();
        assert_eq!(&have[..3], &[Control::Home, Control::AppSwitcher, Control::Rotate]);
        assert!(!have.contains(&Control::Display), "dropped first");
        let lights_end = t.lights[2].1 + t.lights[2].3;
        assert!(t.icons.iter().all(|(_, r)| r.x > lights_end), "never over the window buttons");
    }

    #[test]
    fn shelf_sits_between_lights_and_icons() {
        let t = toolbar(bar(), 1.0, true, true, true);
        let s = t.shelf.expect("room for the shelf");
        assert!(s.x > t.lights[2].1 + t.lights[2].3);
        assert!(s.x + s.w < t.icons.last().unwrap().1.x);
        assert_eq!(t.hit(s.x + s.w / 2.0, s.y + s.h / 2.0), Some(Control::Shelf));
        assert!(!t.icons.iter().any(|i| i.0 == Control::Settings), "makes room for the chip");
        // A narrow window has no room: no chip rather than an overlap.
        assert!(toolbar(Rect { w: 230.0, ..bar() }, 1.0, true, false, true).shelf.is_none());
    }

    #[test]
    fn picker_rows_fit_and_do_not_overlap() {
        let view = Rect { x: 6.0, y: 6.0, w: 400.0, h: 860.0 };
        let rows = picker_rows(view, 1.0, 20);
        assert!(!rows.is_empty() && rows.len() < 20, "only as many rows as fit");
        for w in rows.windows(2) {
            assert!(w[0].0.y + w[0].0.h < w[1].0.y);
        }
        for (row, forget) in &rows {
            assert!(row.y + row.h <= view.y + view.h);
            assert!(inside(*row, forget.x + 1.0, forget.y + 1.0), "Forget sits inside its row");
        }
    }

    #[test]
    fn ipad_corners_are_tighter_than_iphone_corners() {
        // iPhone 11 panel and iPad 10th generation panel, either way up.
        let iphone = corner_radius(Rect { x: 0.0, y: 0.0, w: 414.0, h: 896.0 });
        let ipad = corner_radius(Rect { x: 0.0, y: 0.0, w: 820.0, h: 1180.0 });
        let ipad_landscape = corner_radius(Rect { x: 0.0, y: 0.0, w: 1180.0, h: 820.0 });
        assert!((iphone - 41.4).abs() < 0.1);
        assert!((ipad - 18.0).abs() < 0.2);
        assert_eq!(ipad, ipad_landscape);
    }

    #[test]
    fn scales_with_dpi() {
        let a = toolbar(bar(), 1.0, false, false, true);
        let b = toolbar(Rect { h: 2.0 * BAR_HEIGHT, w: 824.0, ..bar() }, 2.0, false, false, true);
        assert!((b.lights[0].3 - 2.0 * a.lights[0].3).abs() < 1e-9);
    }
}
