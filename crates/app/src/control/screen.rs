//! Where terminal coordinates land. They are points, as agent-device uses
//! for iOS: screen pixels / the display's scale, origin at the top-left of
//! the screen as shown (rotation included). Screenshots are saved turned
//! the same way, so pixel / scale on one is a point to tap.

use std::path::Path;

use input::geom::{Rotation, to_u16};

/// A position in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "up" => Self::Up,
            "down" => Self::Down,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// The screen as a terminal sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    /// Pixels, as shown (the portrait panel turned by `rotation`).
    pub pixels: (u32, u32),
    /// Pixels per point.
    pub scale: f64,
    pub rotation: Rotation,
}

impl Screen {
    /// `panel` is the phone's portrait panel in pixels; `scale` its model's
    /// (None: unknown model).
    pub fn new(panel: (u32, u32), rotation: Rotation, scale: Option<f64>) -> Self {
        let pixels = match rotation {
            Rotation::R90 | Rotation::R270 => (panel.1, panel.0),
            _ => panel,
        };
        Self { pixels, scale: scale.filter(|s| *s >= 1.0).unwrap_or_else(|| fallback_scale(panel)), rotation }
    }

    /// Size in points (rounded down, as UIKit reports 402 for 1206 / 3).
    pub fn points(&self) -> (u32, u32) {
        let pt = |px: u32| (px as f64 / self.scale + 1e-6).floor() as u32;
        (pt(self.pixels.0), pt(self.pixels.1))
    }

    pub fn orientation(&self) -> &'static str {
        match self.rotation {
            Rotation::R0 => "portrait",
            Rotation::R180 => "portrait-upside-down",
            Rotation::R90 | Rotation::R270 => "landscape",
        }
    }

    /// A point -> the panel position HID touches use.
    pub fn panel_at(&self, p: Point) -> Result<(u16, u16), String> {
        let (w, h) = (self.pixels.0 as f64 / self.scale, self.pixels.1 as f64 / self.scale);
        if self.pixels.0 == 0 || self.pixels.1 == 0 {
            return Err("the screen size is not known yet".into());
        }
        if !(0.0..w).contains(&p.x) || !(0.0..h).contains(&p.y) {
            let (pw, ph) = self.points();
            return Err(format!("{},{} is outside the screen ({pw}x{ph} points)", p.x, p.y));
        }
        Ok(self.fraction_to_panel(p.x / w, p.y / h))
    }

    /// A place on the shown screen (0..1 across and down) -> panel.
    fn fraction_to_panel(&self, u: f64, v: f64) -> (u16, u16) {
        let (x, y) = self.rotation.picture_to_panel(u, v);
        (to_u16(x), to_u16(y))
    }

    /// A scroll is a swipe through the middle of the screen, `amount` of
    /// its size long. Scrolling down moves the finger up (the content
    /// follows it, showing what is below).
    pub fn scroll(&self, direction: Direction, amount: f64) -> ((u16, u16), (u16, u16)) {
        let half = amount.clamp(0.0, 1.0) / 2.0;
        let (from, to) = match direction {
            Direction::Down => ((0.5, 0.5 + half), (0.5, 0.5 - half)),
            Direction::Up => ((0.5, 0.5 - half), (0.5, 0.5 + half)),
            Direction::Right => ((0.5 + half, 0.5), (0.5 - half, 0.5)),
            Direction::Left => ((0.5 - half, 0.5), (0.5 + half, 0.5)),
        };
        (self.fraction_to_panel(from.0, from.1), self.fraction_to_panel(to.0, to.1))
    }
}

/// Pixels per point when the model isn't in the table: iPads and the
/// 2x iPhones (750 or 828 px wide) are 2x, other iPhones 3x.
pub fn fallback_scale(panel: (u32, u32)) -> f64 {
    let (w, h) = (panel.0.min(panel.1), panel.0.max(panel.1));
    let tablet = h > 0 && w as f64 / h as f64 > 0.6;
    if tablet || w <= 828 { 2.0 } else { 3.0 }
}

/// Turn pixels (`bpp` bytes each, rows of `w`) clockwise the way the
/// picture is shown, as `record::to_rgb` turns video frames.
pub fn rotate_pixels(data: &[u8], w: u32, h: u32, bpp: usize, rotation: Rotation) -> (Vec<u8>, u32, u32) {
    let (w, h) = (w as usize, h as usize);
    let (ow, oh) = match rotation {
        Rotation::R90 | Rotation::R270 => (h, w),
        _ => (w, h),
    };
    let mut out = vec![0u8; w * h * bpp];
    for y in 0..h {
        for x in 0..w {
            let (ox, oy) = match rotation {
                Rotation::R0 => (x, y),
                Rotation::R90 => (h - 1 - y, x),
                Rotation::R180 => (w - 1 - x, h - 1 - y),
                Rotation::R270 => (y, w - 1 - x),
            };
            let (s, o) = ((y * w + x) * bpp, (oy * ow + ox) * bpp);
            out[o..o + bpp].copy_from_slice(&data[s..s + bpp]);
        }
    }
    (out, ow as u32, oh as u32)
}

/// A screenshot target the running Lumipane will write: an absolute
/// `.png` path in a folder that exists.
pub fn check_png_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("the screenshot path must be absolute".into());
    }
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        return Err("the screenshot file name must end in .png".into());
    }
    match path.parent() {
        Some(dir) if dir.is_dir() => {}
        Some(dir) => return Err(format!("the folder {} does not exist", dir.display())),
        None => return Err("the screenshot path has no folder".into()),
    }
    if path.is_dir() {
        return Err(format!("{} is a folder", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: [Rotation; 4] = [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270];

    fn near(a: (u16, u16), b: (f64, f64)) {
        let d = |v: u16, w: f64| (v as f64 / 65535.0 - w).abs();
        assert!(d(a.0, b.0) < 0.01 && d(a.1, b.1) < 0.01, "{a:?} vs {b:?}");
    }

    #[test]
    fn sizes_in_pixels_and_points_turn_with_the_picture() {
        let s = Screen::new((1206, 2622), Rotation::R0, Some(3.0));
        assert_eq!((s.pixels, s.points(), s.orientation()), ((1206, 2622), (402, 874), "portrait"));
        let s = Screen::new((1206, 2622), Rotation::R90, Some(3.0));
        assert_eq!((s.pixels, s.points(), s.orientation()), ((2622, 1206), (874, 402), "landscape"));
        let s = Screen::new((1206, 2622), Rotation::R270, Some(3.0));
        assert_eq!(s.pixels, (2622, 1206));
        let s = Screen::new((1206, 2622), Rotation::R180, Some(3.0));
        assert_eq!((s.pixels, s.orientation()), ((1206, 2622), "portrait-upside-down"));
        // The minis: 1080 px on 375 pt.
        assert_eq!(Screen::new((1080, 2340), Rotation::R0, Some(2.88)).points(), (375, 812));
    }

    #[test]
    fn unknown_models_get_a_likely_scale() {
        assert_eq!(fallback_scale((828, 1792)), 2.0);
        assert_eq!(fallback_scale((750, 1334)), 2.0);
        assert_eq!(fallback_scale((1179, 2556)), 3.0);
        assert_eq!(fallback_scale((2556, 1179)), 3.0);
        assert_eq!(fallback_scale((1640, 2360)), 2.0);
        assert_eq!(Screen::new((1179, 2556), Rotation::R0, None).scale, 3.0);
        assert_eq!(Screen::new((1179, 2556), Rotation::R0, Some(0.0)).scale, 3.0);
    }

    #[test]
    fn points_map_to_the_panel() {
        // 100x200 px at 2x: 50x100 points.
        let at = |x, y, r| Screen::new((100, 200), r, Some(2.0)).panel_at(Point { x, y }).unwrap();
        near(at(0.0, 0.0, Rotation::R0), (0.0, 0.0));
        near(at(25.0, 50.0, Rotation::R0), (0.5, 0.5));
        near(at(49.9, 99.9, Rotation::R0), (1.0, 1.0));
        // Turned clockwise (landscape, 100x50 points shown): the shown
        // top-left is the panel's bottom-left, the shown top-right its top-left.
        near(at(0.0, 0.0, Rotation::R90), (0.0, 1.0));
        near(at(99.9, 0.0, Rotation::R90), (0.0, 0.0));
        near(at(0.0, 0.0, Rotation::R270), (1.0, 0.0));
        near(at(0.0, 0.0, Rotation::R180), (1.0, 1.0));
        near(at(50.0, 25.0, Rotation::R90), (0.5, 0.5));
    }

    #[test]
    fn points_off_the_screen_are_refused() {
        let s = Screen::new((100, 200), Rotation::R0, Some(2.0));
        assert_eq!(s.panel_at(Point { x: 50.0, y: 5.0 }).unwrap_err(), "50,5 is outside the screen (50x100 points)");
        assert!(s.panel_at(Point { x: 5.0, y: 100.0 }).is_err());
        assert!(s.panel_at(Point { x: -1.0, y: 5.0 }).is_err());
        let turned = Screen::new((100, 200), Rotation::R90, Some(2.0));
        assert!(turned.panel_at(Point { x: 75.0, y: 5.0 }).is_ok());
        assert!(turned.panel_at(Point { x: 5.0, y: 75.0 }).is_err());
        assert!(Screen::new((0, 0), Rotation::R0, Some(2.0)).panel_at(Point { x: 0.0, y: 0.0 }).is_err());
    }

    #[test]
    fn scrolling_down_swipes_up_whatever_the_turn() {
        // Upright: the finger goes from below the middle to above it.
        let up = Screen::new((100, 200), Rotation::R0, Some(2.0));
        let (a, b) = up.scroll(Direction::Down, 0.5);
        near(a, (0.5, 0.75));
        near(b, (0.5, 0.25));
        let (a, b) = up.scroll(Direction::Right, 0.5);
        near(a, (0.75, 0.5));
        near(b, (0.25, 0.5));
        // Turned, the same gesture as seen: start and end are those of the
        // upright case, mapped like any point.
        for r in R {
            let s = Screen::new((100, 200), r, Some(2.0));
            let (a, b) = s.scroll(Direction::Down, 0.5);
            let (w, h) = (s.pixels.0 as f64 / 2.0, s.pixels.1 as f64 / 2.0);
            assert_eq!(a, s.panel_at(Point { x: w * 0.5, y: h * 0.75 }).unwrap(), "{r:?}");
            assert_eq!(b, s.panel_at(Point { x: w * 0.5, y: h * 0.25 }).unwrap(), "{r:?}");
        }
    }

    #[test]
    fn a_turned_screenshot_and_a_tap_agree() {
        // One marked pixel on a 4x6 panel (1x): turned for display, a tap
        // where it shows lands on the same panel pixel.
        let (pw, ph) = (4u32, 6u32);
        for r in R {
            for (mx, my) in [(0u32, 0u32), (3, 1), (2, 5)] {
                let mut panel = vec![0u8; (pw * ph) as usize];
                panel[(my * pw + mx) as usize] = 1;
                let (shown, sw, sh) = rotate_pixels(&panel, pw, ph, 1, r);
                let s = Screen::new((pw, ph), r, Some(1.0));
                assert_eq!((sw, sh), s.pixels);
                let i = shown.iter().position(|&v| v == 1).unwrap() as u32;
                // The pixel's centre.
                let (x, y) = s.panel_at(Point { x: (i % sw) as f64 + 0.5, y: (i / sw) as f64 + 0.5 }).unwrap();
                let back = ((x as f64 / 65535.0 * pw as f64) as u32, (y as f64 / 65535.0 * ph as f64) as u32);
                assert_eq!(back, (mx, my), "{r:?}");
            }
        }
    }

    #[test]
    fn rotation_agrees_with_video_frames() {
        // record::to_rgb turns a 2x2 grey frame the same way.
        for r in R {
            let nv12 = crate::record::Nv12 { data: vec![10, 20, 30, 40, 128, 128], width: 2, height: 2 };
            let (rgb, w, h) = crate::record::to_rgb(&nv12, r);
            let grey: Vec<u8> = rgb.chunks(3).map(|p| p[0]).collect();
            let (mine, mw, mh) = rotate_pixels(&[10, 20, 30, 40], 2, 2, 1, r);
            assert_eq!((w, h), (mw, mh));
            assert_eq!(grey, mine, "{r:?}");
        }
    }

    #[test]
    fn screenshot_paths_are_checked() {
        let dir = std::env::temp_dir();
        assert!(check_png_path(&dir.join("lumipane-test.png")).is_ok());
        assert!(check_png_path(&dir.join("LUMIPANE-TEST.PNG")).is_ok());
        assert!(check_png_path(&dir.join("lumipane-test.jpg")).is_err());
        assert!(check_png_path(&dir.join("lumipane-test")).is_err());
        assert!(check_png_path(Path::new("relative.png")).is_err());
        let missing = check_png_path(&dir.join("lumipane-no-such-folder").join("x.png")).unwrap_err();
        assert!(missing.contains("does not exist"), "{missing}");
    }
}
