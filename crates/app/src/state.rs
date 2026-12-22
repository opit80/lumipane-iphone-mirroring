//! State shared between the window (main) thread and the present thread.

use std::sync::{Arc, Mutex, atomic::AtomicBool};

use device::{hid::HidStats, orientation::Orientation};
use input::geom::{Mapper, Rotation, fit};

use crate::{layout::Control, metrics::Counters, onboarding::Welcome};

/// iPhone 11 panel, used only until the phone reports its own size.
const DEFAULT_SCREEN: (u32, u32) = (828, 1792);

#[derive(Debug, Clone, Copy)]
pub struct Indicator {
    /// Panel coordinates, 0..1.
    pub panel: (f64, f64),
    pub down_us: u64,
    pub released_us: Option<u64>,
}

#[derive(Debug)]
pub struct View {
    /// Back-buffer / client area size in physical pixels.
    pub window: (u32, u32),
    /// Size of the decoder texture holding the latest picture.
    pub tex: Option<(u32, u32)>,
    /// Panel size in pixels, portrait, as reported by the phone.
    pub screen: (u32, u32),
    /// How the picture is turned for display. The phone always streams the
    /// panel in portrait (verified at GATE 1: landscape apps arrive sideways),
    /// so this follows SpringBoard's orientation when it answers
    /// ([`AutoRotate`]), or the user picks it.
    pub rotation: Rotation,
    pub indicator: Option<Indicator>,
    /// Dark frame around the screen, physical px.
    pub bezel: f64,
}

impl Default for View {
    fn default() -> Self {
        Self {
            window: (1, 1),
            tex: None,
            screen: DEFAULT_SCREEN,
            rotation: Rotation::R0,
            indicator: None,
            bezel: 0.0,
        }
    }
}

impl View {
    /// An iPad: its panel is much squarer than an iPhone's (short/long side
    /// above 0.6; iPhones are below 0.5).
    pub fn is_tablet(&self) -> bool {
        let (w, h) = (self.screen.0 as f64, self.screen.1 as f64);
        w.min(h) / w.max(h).max(1.0) > 0.6
    }

    pub fn sideways(&self) -> bool {
        matches!(self.rotation, Rotation::R90 | Rotation::R270)
    }

    /// Size of the picture as displayed (after rotation).
    pub fn content(&self) -> (f64, f64) {
        let (w, h) = (self.screen.0 as f64, self.screen.1 as f64);
        if self.sideways() { (h, w) } else { (w, h) }
    }

    /// The screen sits inside the window, inset by the bezel, on physical
    /// pixel edges. (The hover bar is a window of its own above this one.)
    pub fn mapper(&self) -> Mapper {
        let (cw, ch) = self.content();
        let b = self.bezel;
        let mut view = fit(self.window.0 as f64 - 2.0 * b, self.window.1 as f64 - 2.0 * b, cw, ch);
        // Leave fractional pixels in the margin. Outward-rounded sharp
        // windows then retain exact video ratios when both axes are integral.
        // The epsilon only absorbs floating-point error at integer edges.
        view.w = (view.w + 1e-9).floor();
        view.h = (view.h + 1e-9).floor();
        view.x = ((self.window.0 as f64 - view.w) / 2.0).round();
        view.y = ((self.window.1 as f64 - view.h) / 2.0).round();
        Mapper { view, rotation: self.rotation }
    }

    /// Fraction of the texture that is real picture. The content sits in the
    /// top-left (Phase 1 measurement on the iPhone 11: 828x1792 inside a
    /// 832x1808 coded frame, inside a larger, aligned decoder texture).
    pub fn uv_max(&self) -> (f32, f32) {
        match self.tex {
            Some((w, h)) if w > 0 && h > 0 => (
                (self.screen.0 as f64 / w as f64).min(1.0) as f32,
                (self.screen.1 as f64 / h as f64).min(1.0) as f32,
            ),
            _ => (1.0, 1.0),
        }
    }
}

/// Photos or files copied on the iPhone, waiting on the bar to be dragged
/// out.
#[derive(Debug, Clone)]
pub struct Shelf {
    pub label: String,
    /// Only photos and videos (picks the chip's icon).
    pub media: bool,
}

/// Window chrome state, written by the main thread, drawn by the present
/// thread.
#[derive(Debug, Default)]
pub struct Chrome {
    /// Control under the pointer (bar buttons, picker rows).
    pub hover: Option<Control>,
    /// Status page (title, detail) shown while there is no video.
    pub status: (String, String),
    /// First-run checklist, shown instead of the plain status page.
    pub welcome: Option<Welcome>,
    /// DPI scale of the window.
    pub scale: f64,
    pub shelf: Option<Shelf>,
    /// Files from the PC are being dragged over the window.
    pub drop_hover: bool,
    /// A short message at the bottom of the screen (file transfer).
    pub toast: Option<String>,
    /// The user disconnected: the page offers Connect, the bar button too.
    pub disconnected: bool,
    /// iPhones to choose from on the disconnected page.
    pub phones: Vec<device::phones::Phone>,
    /// The iPad is a display: the address to open in its Safari.
    pub display: Option<String>,
    /// Light or dark, as Windows' app mode is.
    pub theme: &'static crate::theme::Theme,
}

#[derive(Default)]
pub struct Shared {
    pub chrome: Mutex<Chrome>,
    pub view: Mutex<View>,
    /// Debug overlay on/off (F10).
    pub overlay: AtomicBool,
    pub counters: Counters,
    /// The current session's input statistics, once a device is running.
    pub hid_stats: Mutex<Option<Arc<HidStats>>>,
    /// "USB" / "Wi-Fi" while connected.
    pub transport: Mutex<Option<&'static str>>,
    /// While recording: where the network thread hands each access unit.
    pub recording: Mutex<Option<std::sync::mpsc::Sender<crate::record::Msg>>>,
}

#[derive(Debug, Clone)]
pub struct StatusSnapshot {
    pub device: device::session::panel::Snapshot,
    pub fps: f64,
    /// Received video RTP payload rate; excludes RTP headers and audio.
    pub bitrate_bps: f64,
    pub latency: video::audio::LatencySnapshot,
    pub video_lost_packets: u64,
    pub audio_counters: video::audio::PlaybackCounters,
    pub connected_for_us: Option<u64>,
}

impl Shared {
    /// One cached view for the panel. All counters are process totals; latencies
    /// are arrival-based estimates. No device queries run on the caller's thread.
    pub fn status_snapshot(&self, device: &device::DeviceHandle, now_us: u64) -> StatusSnapshot {
        let phone = device.panel_view();
        let since = phone.connected_since_us;
        let stream = since.map(|t| crate::metrics::stream_snapshot(now_us, t)).unwrap_or_default();
        let mut latency = video::audio::latency(now_us);
        if let Some(since) = since {
            latency.audio = latency.audio.filter(|a| a.at_us >= since);
            latency.video = latency.video.filter(|v| v.at_us >= since);
            if latency.audio.is_none() || latency.video.is_none() { latency.audio_minus_video_us = None; }
        } else {
            latency = video::audio::LatencySnapshot::default();
        }
        StatusSnapshot {
            connected_for_us: since.map(|t| now_us.saturating_sub(t)),
            fps: stream.fps,
            bitrate_bps: phone.video_bitrate_bps,
            device: phone,
            latency,
            video_lost_packets: self.counters.lost_packets.load(std::sync::atomic::Ordering::Relaxed),
            audio_counters: video::audio::playback_counters(),
        }
    }
}

/// Turning the view with the phone (SpringBoard's interface orientation).
/// A turn by hand pauses it for the rest of the connection; Ctrl+F12 turns
/// it off until turned on again, or back on.
#[derive(Debug, Default)]
pub struct AutoRotate {
    /// Turned off by the user.
    pub off: bool,
    /// Turned by hand during this connection.
    pub paused: bool,
    /// The phone's latest orientation this connection; None until it
    /// answers (and for good when the service is unavailable).
    pub reading: Option<Orientation>,
}

impl AutoRotate {
    pub fn active(&self) -> bool {
        !self.off && !self.paused
    }

    /// A new connection follows the phone again, unless turned off.
    pub fn connected(&mut self) {
        self.paused = false;
        self.reading = None;
    }

    pub fn disconnected(&mut self) {
        self.reading = None;
    }

    /// A reading from the phone: the rotation to show, if following it.
    pub fn read(&mut self, o: Orientation) -> Option<Rotation> {
        self.reading = Some(o);
        self.target()
    }

    fn target(&self) -> Option<Rotation> {
        if !self.active() {
            return None;
        }
        Some(match self.reading?.clockwise_degrees()? {
            90 => Rotation::R90,
            180 => Rotation::R180,
            270 => Rotation::R270,
            _ => Rotation::R0,
        })
    }

    /// Turned by hand. True if that paused a working auto-rotate (worth
    /// telling the user; without readings there is nothing to pause).
    pub fn turned_by_hand(&mut self) -> bool {
        let was_following = self.active() && self.reading.is_some();
        self.paused = true;
        was_following
    }

    /// On or off. Returns whether it is now on, and the rotation to show.
    pub fn toggle(&mut self) -> (bool, Option<Rotation>) {
        if self.active() {
            self.off = true;
            (false, None)
        } else {
            self.off = false;
            self.paused = false;
            (true, self.target())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_pixel_edges(view: input::geom::Rect) {
        for value in [view.x, view.y, view.w, view.h] {
            assert_eq!(value.fract(), 0.0, "physical pixel edges: {view:?}");
        }
    }

    #[test]
    fn iphone_15_pro_third_scale_keeps_exact_video_and_body_alignment() {
        let screen = (1179, 2556);
        let spec = crate::models::lookup("iPhone16,1", screen).unwrap();
        let margin = crate::models::Margin::for_spec(spec);
        let size = crate::layout::sharp_window_size(screen, (1920, 1080), 0.85, margin).unwrap();
        assert_eq!((size.numerator, size.denominator), (1, 3));
        assert_eq!(size.window, (448, 907));
        let mut v = View { screen, window: size.window, ..Default::default() };
        v.bezel = margin.bezel(v.window, v.content());
        let m = v.mapper();
        assert_eq!(m.view, input::geom::Rect { x: 28.0, y: 28.0, w: 393.0, h: 852.0 });
        let p = crate::models::place(spec, screen, m.view, v.rotation);
        // The body's shader maps the same viewport edges to its screen rect.
        for (x, y) in [(0.0, 0.0), (1.0, 1.0)] {
            let (wx, wy) = m.to_window(x, y);
            let actual = p.to_mm.map(|row| row[0] * wx + row[1] * wy + row[2]);
            assert!((actual[0] - (p.screen.0 + x * p.screen.2)).abs() < 1e-9);
            assert!((actual[1] - (p.screen.1 + y * p.screen.3)).abs() < 1e-9);
        }
    }

    #[test]
    fn sharp_viewport_follows_all_rotations_at_fractional_dpi() {
        for dpi in [1.0, 1.5] {
            for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
                let mut v = View { screen: (1179, 2556), rotation, ..Default::default() };
                let (cw, ch) = v.content();
                let margin = crate::present::margin(&v, dpi);
                let size = crate::layout::sharp_window_size((cw as u32, ch as u32), (1920, 1080), 0.85, margin).unwrap();
                v.window = size.window;
                crate::present::sync_bezel(&mut v, dpi);
                let m = v.mapper();
                let scale = size.numerator as f64 / size.denominator as f64;
                assert_pixel_edges(m.view);
                assert_eq!((m.view.w, m.view.h), (cw * scale, ch * scale));
                for (x, y) in [(0.0, 0.0), (1.0, 1.0), (0.25, 0.75)] {
                    let (wx, wy) = m.to_window(x, y);
                    assert_eq!(m.to_panel(wx, wy, false), Some((x, y)));
                }
            }
        }
    }

    #[test]
    fn ipad_half_scale_uses_physical_pixels_at_fractional_dpi() {
        for dpi in [1.0, 1.5] {
            for rotation in [Rotation::R0, Rotation::R90] {
                let mut v = View { screen: (1640, 2360), rotation, ..Default::default() };
                let (cw, ch) = v.content();
                let margin = crate::present::margin(&v, dpi);
                assert_eq!(margin, crate::models::Margin::Fixed(crate::BEZEL * dpi));
                let monitor = if v.sideways() { (1440, 2560) } else { (2560, 1440) };
                let size = crate::layout::sharp_window_size((cw as u32, ch as u32), monitor, 0.85, margin).unwrap();
                assert_eq!((size.numerator, size.denominator), (1, 2));
                v.window = size.window;
                crate::present::sync_bezel(&mut v, dpi);
                let view = v.mapper().view;
                assert_pixel_edges(view);
                assert_eq!((view.w, view.h), (cw / 2.0, ch / 2.0));
                assert_eq!((view.x, view.y), (crate::BEZEL * dpi, crate::BEZEL * dpi));
            }
        }
    }

    #[test]
    fn manual_sizes_leave_rounding_in_the_margin() {
        for screen in [(1179, 2556), (1640, 2360)] {
            for window in [(1, 1), (448, 907), (777, 666), (1000, 480)] {
                for rotation in [Rotation::R0, Rotation::R90] {
                    let mut v = View { screen, window, rotation, ..Default::default() };
                    crate::present::sync_bezel(&mut v, 1.5);
                    let (cw, ch) = v.content();
                    let fitted = fit(window.0 as f64 - 2.0 * v.bezel, window.1 as f64 - 2.0 * v.bezel, cw, ch);
                    let view = v.mapper().view;
                    assert_pixel_edges(view);
                    for (actual, ideal, extent, origin) in [
                        (view.w, fitted.w, window.0 as f64, view.x),
                        (view.h, fitted.h, window.1 as f64, view.y),
                    ] {
                        assert!((-1e-9..1.0).contains(&(ideal - actual)));
                        assert!(origin >= 0.0 && origin + actual <= extent);
                        assert!((origin - (extent - actual) / 2.0).abs() <= 0.5);
                    }
                }
            }
        }
    }

    #[test]
    fn follows_the_phone_until_turned_by_hand() {
        let mut a = AutoRotate::default();
        assert!(!a.turned_by_hand(), "nothing to pause before the phone answers");
        a.connected();
        assert_eq!(a.read(Orientation::LandscapeLeft), Some(Rotation::R90));
        assert_eq!(a.read(Orientation::Unknown), None, "unknown keeps the current turn");
        assert_eq!(a.read(Orientation::PortraitUpsideDown), Some(Rotation::R180));
        assert!(a.turned_by_hand());
        assert!(!a.turned_by_hand(), "said once");
        assert_eq!(a.read(Orientation::Portrait), None);
        // The next connection follows the phone again.
        a.disconnected();
        a.connected();
        assert_eq!(a.read(Orientation::LandscapeRight), Some(Rotation::R270));
    }

    #[test]
    fn toggle_resumes_at_the_latest_reading_and_off_outlasts_reconnects() {
        let mut a = AutoRotate::default();
        a.connected();
        a.read(Orientation::Portrait);
        a.turned_by_hand();
        a.read(Orientation::LandscapeLeft);
        assert_eq!(a.toggle(), (true, Some(Rotation::R90)));
        assert_eq!(a.toggle(), (false, None));
        a.connected();
        assert_eq!(a.read(Orientation::LandscapeLeft), None);
        assert_eq!(a.toggle(), (true, Some(Rotation::R90)));
    }
}
