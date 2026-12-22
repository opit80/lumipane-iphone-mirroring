//! tiny-skia/cosmic-text counterpart of the Windows status overlay.
use crate::bar::text::{Format, Text};
use crate::{
    layout::{self, Control},
    linux::canvas::Canvas,
    onboarding::{self, StepState, Welcome},
};
use anyhow::Result;
use cosmic_text::{Align, Weight};
use input::geom::Rect;
pub struct UiFrame<'a> {
    pub view: Rect,
    /// Status page (title, detail) when there is no video.
    pub status: Option<(&'a str, &'a str)>,
    /// First-run checklist (drawn instead of the plain status page).
    pub welcome: Option<&'a Welcome>,
    /// Files are being dragged over the window.
    pub drop_hover: bool,
    pub toast: Option<&'a str>,
    /// Disconnected by the user: Connect button on the page and the bar.
    pub disconnected: bool,
    /// Control under the pointer (for the page's buttons).
    pub hover: Option<Control>,
    /// iPhones to choose from while disconnected.
    pub phones: &'a [device::phones::Phone],
    /// The iPad is a display: the address for its Safari (replaces the page).
    pub display: Option<&'a str>,
    pub stats: Option<&'a str>,
}

impl UiFrame<'_> {
    pub fn is_empty(&self) -> bool {
        self.status.is_none()
            && self.stats.is_none()
            && !self.drop_hover
            && self.toast.is_none()
            && self.display.is_none()
    }
}

pub struct Ui {
    pub canvas: Canvas,
    pub revision: u64,
    scale: f32,
    key: String,
    text: Text,
    // Present owns this shaper: changing counters never waits for panel/editor text.
    stats_text: Text,
}
const WHITE: [u8; 4] = [255, 255, 255, 255];
const GREY: [u8; 4] = [158, 158, 168, 255];
fn rgba(r: f32, g: f32, b: f32, a: f32) -> [u8; 4] {
    [r, g, b, a].map(|v| (v * 255.0).round() as u8)
}
#[derive(Clone, Copy)]
enum Font {
    Title,
    Body,
    Heading,
    StepTitle,
    StepDetail,
    StepNum,
    Chip,
    Toast,
    Mono,
}
impl Font {
    fn format(self, scale: f32) -> Format {
        let size = match self {
            Self::Title => 18.0,
            Self::Body => 13.0,
            Self::Heading => 21.0,
            Self::StepTitle => 13.5,
            Self::StepDetail => 12.0,
            Self::StepNum => 11.5,
            Self::Chip => 12.0,
            Self::Toast => 12.5,
            Self::Mono => 12.5,
        };
        Format {
            size: size * scale,
            family: match self {
                Self::Title | Self::Heading => "Segoe UI Variable Display",
                Self::Mono => "Consolas",
                _ => "Segoe UI Variable Text",
            },
            weight: if matches!(self, Self::Body | Self::StepDetail | Self::Toast) {
                Weight::NORMAL
            } else {
                Weight::SEMIBOLD
            },
            align: if matches!(
                self,
                Self::Mono | Self::StepTitle | Self::StepDetail | Self::Chip
            ) {
                Align::Left
            } else {
                Align::Center
            },
            center_y: !matches!(
                self,
                Self::Body | Self::Mono | Self::StepTitle | Self::StepDetail
            ),
            wrap: !matches!(self, Self::Chip),
            line_height: None,
        }
    }
}
impl Ui {
    pub fn new(_: &crate::gpu::Context, scale: f32) -> Result<Self> {
        Ok(Self {
            canvas: Canvas::new(1, 1)?,
            revision: 0,
            scale,
            key: String::new(),
            text: Text::new(),
            stats_text: Text::independent(),
        })
    }
    pub fn release_target(&mut self) {
        self.key.clear();
        // The next paint reconstructs the target at its actual dimensions.
        let _ = self.canvas.resize(1, 1);
    }
    pub fn set_scale(&mut self, scale: f32) {
        if self.scale != scale {
            self.scale = scale;
            self.key.clear();
        }
    }
    pub fn draw(&mut self, sc: &crate::gpu::Swapchain, f: &UiFrame) -> Result<()> {
        self.paint((sc.config.width, sc.config.height), f)
    }
    fn paint(&mut self, size: (u32, u32), f: &UiFrame) -> Result<()> {
        let key = format!(
            "{:?}",
            (
                size,
                self.scale,
                f.view,
                f.status,
                f.welcome.map(|w| w.active),
                f.drop_hover,
                f.toast,
                f.disconnected,
                f.hover,
                f.phones,
                f.display,
                f.stats
            )
        );
        if self.key == key {
            return Ok(());
        }
        self.key = key;
        self.canvas.resize(size.0, size.1)?;
        self.canvas.clear();
        if f.is_empty() {
            self.revision = self.revision.wrapping_add(1);
            return Ok(());
        }
        let v = f.view;
        let s = self.scale as f64;
        if let Some(url) = f.display {
            // This Linux-only unsupported-feature notice has no Windows parity
            // target; keep the basic canvas path available for platform notices.
            self.canvas.text(
                "iPad second display is not supported on Linux",
                Rect {
                    y: v.y + v.h * 0.42,
                    h: 60.0 * s,
                    ..v
                },
                18.0 * self.scale,
                WHITE,
                true,
                true,
            );
            self.canvas.text(
                url,
                Rect {
                    y: v.y + v.h * 0.42 + 60.0 * s,
                    h: 100.0 * s,
                    ..v
                },
                13.0 * self.scale,
                GREY,
                false,
                true,
            );
        } else if let (Some(w), Some((title, detail))) = (f.welcome, f.status) {
            if !f.disconnected {
                self.welcome(v, w);
            } else if !f.phones.is_empty() {
                self.picker(v, f.phones, f.hover);
            } else {
                self.status(v, title, detail);
                self.button(
                    layout::connect_button(v, s),
                    "Connect",
                    f.hover == Some(Control::Connect),
                );
            }
        } else if f.status.is_some() && f.disconnected && !f.phones.is_empty() {
            self.picker(v, f.phones, f.hover);
        } else if let Some((title, detail)) = f.status {
            self.status(v, title, detail);
            if f.disconnected {
                self.button(
                    layout::connect_button(v, s),
                    "Connect",
                    f.hover == Some(Control::Connect),
                );
            }
        }
        if f.drop_hover {
            self.drop_target(v);
        }
        if let Some(text) = f.toast {
            self.toast(v, text);
        }
        if let Some(text) = f.stats {
            self.stats(v, text);
        }
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }
    fn text(&mut self, text: &str, rect: Rect, font: Font, color: [u8; 4]) {
        self.text
            .formatted(&mut self.canvas, text, rect, font.format(self.scale), color);
    }
    fn fill(&mut self, rect: Rect, radius: f64, color: [u8; 4]) {
        crate::bar::paint::rounded(&mut self.canvas, rect, radius, color);
    }
    fn outline(&mut self, rect: Rect, radius: f64, width: f64, color: [u8; 4]) {
        if let Some(path) = crate::bar::paint::rounded_path(rect, radius) {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
            self.canvas.pixmap.stroke_path(
                &path,
                &paint,
                &tiny_skia::Stroke {
                    width: width as f32,
                    ..Default::default()
                },
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
    fn circle(&mut self, rect: Rect, color: [u8; 4]) {
        let mut path = tiny_skia::PathBuilder::new();
        path.push_circle(
            (rect.x + rect.w / 2.0) as f32,
            (rect.y + rect.h / 2.0) as f32,
            (rect.w / 2.0) as f32,
        );
        self.path(path, color, None);
    }
    fn path(&mut self, path: tiny_skia::PathBuilder, color: [u8; 4], width: Option<f32>) {
        if let Some(path) = path.finish() {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
            if let Some(width) = width {
                self.canvas.pixmap.stroke_path(
                    &path,
                    &paint,
                    &tiny_skia::Stroke {
                        width,
                        line_cap: tiny_skia::LineCap::Round,
                        line_join: tiny_skia::LineJoin::Round,
                        ..Default::default()
                    },
                    tiny_skia::Transform::identity(),
                    None,
                );
            } else {
                self.canvas.pixmap.fill_path(
                    &path,
                    &paint,
                    tiny_skia::FillRule::Winding,
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }
    }
    fn icon(&mut self, glyph: &str, rect: Rect, size: f32, color: [u8; 4]) {
        if self
            .text
            .symbol(&mut self.canvas, glyph, rect, size * self.scale, color)
        {
            return;
        }
        // The same icon slots remain usable without Microsoft's optional fonts.
        // Segoe glyph outlines are preferred whenever those fonts are installed.
        let size = size as f64 * self.scale as f64;
        let x = rect.x + (rect.w - size) / 2.0;
        let y = rect.y + (rect.h - size) / 2.0;
        if glyph == "\u{E73E}" {
            let mut p = tiny_skia::PathBuilder::new();
            p.move_to((x + size * 0.15) as f32, (y + size * 0.5) as f32);
            p.line_to((x + size * 0.4) as f32, (y + size * 0.75) as f32);
            p.line_to((x + size * 0.85) as f32, (y + size * 0.2) as f32);
            self.path(p, color, Some((size / 10.0) as f32));
        } else {
            let r = Rect {
                x: x + size * 0.25,
                y: y + size * 0.04,
                w: size * 0.5,
                h: size * 0.92,
            };
            self.outline(r, size * 0.06, size / 22.0, color);
            if glyph == "\u{E77F}" {
                self.fill(
                    Rect {
                        x: x + size * 0.36,
                        y,
                        w: size * 0.28,
                        h: size * 0.16,
                    },
                    size * 0.03,
                    color,
                );
                for i in 0..3 {
                    self.fill(
                        Rect {
                            x: x + size * 0.35,
                            y: y + size * (0.35 + i as f64 * 0.15),
                            w: size * 0.30,
                            h: size * 0.035,
                        },
                        0.0,
                        color,
                    );
                }
            } else {
                self.fill(
                    Rect {
                        x: x + size * 0.42,
                        y: y + size * 0.83,
                        w: size * 0.16,
                        h: size * 0.025,
                    },
                    0.0,
                    color,
                );
            }
        }
    }
    fn status(&mut self, v: Rect, title: &str, detail: &str) {
        let s = self.scale as f64;
        let cx = v.x + v.w / 2.0;
        let cy = v.y + v.h * 0.42;
        let width = v.w * 0.8;
        self.icon(
            "\u{E8EA}",
            Rect {
                x: cx - 40.0 * s,
                y: cy - 90.0 * s,
                w: 80.0 * s,
                h: 70.0 * s,
            },
            44.0,
            rgba(0.6, 0.6, 0.63, 1.0),
        );
        self.text(
            title,
            Rect {
                x: cx - width / 2.0,
                y: cy - 10.0 * s,
                w: width,
                h: 30.0 * s,
            },
            Font::Title,
            WHITE,
        );
        self.text(
            detail,
            Rect {
                x: cx - width / 2.0,
                y: cy + 28.0 * s,
                w: width,
                h: v.h * 0.4,
            },
            Font::Body,
            GREY,
        );
    }
    fn button(&mut self, r: Rect, label: &str, hover: bool) {
        self.fill(
            r,
            r.h / 2.0,
            rgba(0.30, 0.42, 1.0, if hover { 1.0 } else { 0.88 }),
        );
        self.text(label, Rect { y: r.y - 1.0, ..r }, Font::Title, WHITE);
    }
    fn drop_target(&mut self, v: Rect) {
        let s = self.scale as f64;
        self.fill(v, layout::corner_radius(v), rgba(0.07, 0.09, 0.20, 0.78));
        self.outline(
            v,
            layout::corner_radius(v),
            3.0 * s,
            rgba(0.40, 0.52, 1.0, 1.0),
        );
        let cx = v.x + v.w / 2.0;
        let cy = v.y + v.h * 0.45;
        let width = v.w * 0.84;
        self.icon(
            "\u{E77F}",
            Rect {
                x: cx - 40.0 * s,
                y: cy - 86.0 * s,
                w: 80.0 * s,
                h: 70.0 * s,
            },
            44.0,
            rgba(0.55, 0.65, 1.0, 1.0),
        );
        self.text(
            "Drop to paste on iPhone",
            Rect {
                x: cx - width / 2.0,
                y: cy - 10.0 * s,
                w: width,
                h: 30.0 * s,
            },
            Font::Title,
            WHITE,
        );
        self.text("It goes into the app that is open, as if you pressed ⌘V there: a chat, a note, a Files folder.", Rect { x: cx - width / 2.0, y: cy + 28.0 * s, w: width, h: 80.0 * s }, Font::Body, rgba(0.75, 0.77, 0.85, 1.0));
    }
    fn toast(&mut self, v: Rect, text: &str) {
        let s = self.scale as f64;
        let w = (v.w * 0.88).min(360.0 * s);
        let h = 34.0 * s;
        let r = Rect {
            x: v.x + (v.w - w) / 2.0,
            y: v.y + v.h - h - 44.0 * s,
            w,
            h,
        };
        self.fill(r, h / 2.0, rgba(0.10, 0.10, 0.11, 0.92));
        self.text(
            text,
            Rect {
                x: r.x + 12.0 * s,
                w: r.w - 24.0 * s,
                ..r
            },
            Font::Toast,
            WHITE,
        );
    }
    fn stats(&mut self, v: Rect, text: &str) {
        let s = self.scale as f64;
        let lines = text.lines().count().max(1) as f64;
        let pad = 6.0 * s;
        let r = Rect {
            x: v.x,
            y: v.y,
            w: (380.0 * s).min(v.w),
            h: lines * 15.0 * s + 2.0 * pad,
        };
        self.fill(r, 0.0, rgba(0.0, 0.0, 0.0, 0.72));
        self.stats_text.formatted(
            &mut self.canvas,
            text,
            Rect {
                x: r.x + pad,
                y: r.y + pad,
                w: r.w - 2.0 * pad,
                h: r.h - pad,
            },
            Font::Mono.format(self.scale),
            rgba(0.6, 1.0, 0.6, 1.0),
        );
    }
    fn welcome(&mut self, v: Rect, welcome: &Welcome) {
        let s = self.scale as f64;
        let pad = 26.0 * s;
        let x = v.x + pad;
        let width = v.w - 2.0 * pad;
        let mut y = v.y + v.h * 0.09;
        let badge = 58.0 * s;
        let br = Rect {
            x: v.x + (v.w - badge) / 2.0,
            y,
            w: badge,
            h: badge,
        };
        self.fill(br, 14.0 * s, rgba(0.30, 0.38, 0.98, 1.0));
        self.icon(
            "\u{E8EA}",
            Rect {
                y: br.y + 2.0 * s,
                ..br
            },
            15.0,
            WHITE,
        );
        y += badge + 18.0 * s;
        self.text(
            "Welcome to Lumipane",
            Rect {
                x: v.x,
                y,
                w: v.w,
                h: 30.0 * s,
            },
            Font::Heading,
            WHITE,
        );
        y += 32.0 * s;
        self.text(
            "See and control your iPhone from this PC.",
            Rect {
                x,
                y,
                w: width,
                h: 22.0 * s,
            },
            Font::Body,
            GREY,
        );
        y += 44.0 * s;
        let circle = 22.0 * s;
        let text_x = x + circle + 12.0 * s;
        let text_w = width - circle - 12.0 * s;
        for (i, ((name, help), state)) in onboarding::STEPS.iter().zip(welcome.states()).enumerate()
        {
            let c = Rect {
                x,
                y,
                w: circle,
                h: circle,
            };
            let (title_color, detail_color) = match state {
                StepState::Done => {
                    self.circle(c, rgba(0.20, 0.78, 0.35, 1.0));
                    self.icon("\u{E73E}", c, 11.0, WHITE);
                    (rgba(0.75, 0.75, 0.78, 1.0), rgba(0.48, 0.48, 0.52, 1.0))
                }
                StepState::Active => {
                    self.circle(c, rgba(0.30, 0.47, 1.0, 1.0));
                    self.text(&(i + 1).to_string(), c, Font::StepNum, WHITE);
                    (WHITE, rgba(0.70, 0.70, 0.74, 1.0))
                }
                StepState::Pending => {
                    let mut p = tiny_skia::PathBuilder::new();
                    p.push_circle(
                        (c.x + c.w / 2.0) as f32,
                        (c.y + c.h / 2.0) as f32,
                        (circle / 2.0) as f32,
                    );
                    self.path(p, rgba(0.40, 0.40, 0.44, 1.0), Some((1.5 * s) as f32));
                    self.text(
                        &(i + 1).to_string(),
                        c,
                        Font::StepNum,
                        rgba(0.55, 0.55, 0.6, 1.0),
                    );
                    (GREY, rgba(0.45, 0.45, 0.49, 1.0))
                }
            };
            self.text(
                name,
                Rect {
                    x: text_x,
                    y: y + s,
                    w: text_w,
                    h: 20.0 * s,
                },
                Font::StepTitle,
                title_color,
            );
            self.text(
                help,
                Rect {
                    x: text_x,
                    y: y + 21.0 * s,
                    w: text_w,
                    h: 44.0 * s,
                },
                Font::StepDetail,
                detail_color,
            );
            y += 70.0 * s;
        }
    }
    fn picker(&mut self, v: Rect, phones: &[device::phones::Phone], hover: Option<Control>) {
        let s = self.scale as f64;
        let top = layout::picker_top(v, s);
        self.text(
            "Choose an iPhone",
            Rect {
                y: top,
                h: 30.0 * s,
                ..v
            },
            Font::Heading,
            WHITE,
        );
        self.text(
            "Lumipane is disconnected. Click the iPhone to mirror.",
            Rect {
                x: v.x + 20.0 * s,
                y: top + 38.0 * s,
                w: v.w - 40.0 * s,
                h: 40.0 * s,
            },
            Font::Body,
            GREY,
        );
        for (i, (r, forget)) in layout::picker_rows(v, s, phones.len())
            .into_iter()
            .enumerate()
        {
            let p = &phones[i];
            let over_row = hover == Some(Control::Phone(i));
            let over_forget = hover == Some(Control::Forget(i));
            self.fill(
                r,
                14.0 * s,
                rgba(1.0, 1.0, 1.0, if over_row { 0.14 } else { 0.07 }),
            );
            if over_row {
                self.outline(r, 14.0 * s, 1.5 * s, rgba(0.40, 0.52, 1.0, 0.9));
            }
            let icon = Rect {
                x: r.x + 10.0 * s,
                y: r.y,
                w: 34.0 * s,
                h: r.h,
            };
            self.icon("\u{E8EA}", icon, 15.0, rgba(0.80, 0.84, 1.0, 1.0));
            let text_x = icon.x + icon.w + 8.0 * s;
            let text_w = forget.x - text_x - 8.0 * s;
            self.text(
                &p.name,
                Rect {
                    x: text_x,
                    y: r.y + 9.0 * s,
                    w: text_w,
                    h: 22.0 * s,
                },
                Font::Chip,
                WHITE,
            );
            let how = if p.usb {
                "Plugged in"
            } else {
                "Wi-Fi, when nearby"
            };
            let detail = if p.ios_version.is_empty() {
                how.into()
            } else {
                format!("iOS {} · {how}", p.ios_version)
            };
            if p.usb {
                self.circle(
                    Rect {
                        x: text_x,
                        y: r.y + 33.0 * s,
                        w: 8.0 * s,
                        h: 8.0 * s,
                    },
                    rgba(0.20, 0.78, 0.35, 1.0),
                );
            }
            let dx = if p.usb { 13.0 * s } else { 0.0 };
            self.text(
                &detail,
                Rect {
                    x: text_x + dx,
                    y: r.y + 29.0 * s,
                    w: text_w - dx,
                    h: 20.0 * s,
                },
                Font::StepDetail,
                GREY,
            );
            if p.remembered {
                if over_forget {
                    self.fill(forget, 8.0 * s, rgba(1.0, 0.35, 0.35, 0.18));
                }
                self.text(
                    "Forget",
                    forget,
                    Font::Toast,
                    if over_forget {
                        rgba(1.0, 0.55, 0.52, 1.0)
                    } else {
                        GREY
                    },
                );
            }
        }
    }
}

/// Call the real UI painter without a swapchain, X11, GPU or device.
#[cfg(test)]
pub(crate) fn preview(
    scale: f32,
    size: (u32, u32),
    frame: &UiFrame<'_>,
) -> Result<tiny_skia::Pixmap> {
    let mut ui = Ui {
        canvas: Canvas::new(1, 1)?,
        revision: 0,
        scale,
        key: String::new(),
        text: Text::new(),
        stats_text: Text::independent(),
    };
    ui.paint(size, frame)?;
    Ok(ui.canvas.pixmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "CPU pixel parity with installed system fonts; no X11/GPU/device"]
    fn shared_text_matches_legacy_cpu_preview() {
        for scale in [1.0, 1.75, 2.0] {
            let make = |text, stats_text| Ui {
                canvas: Canvas::new(1, 1).unwrap(),
                revision: 0,
                scale,
                key: String::new(),
                text,
                stats_text,
            };
            // Independent pre-O7 FontSystem + SwashCache versus the shared
            // production painter. Compare the complete CPU preview, bytewise.
            let mut legacy = make(Text::legacy(), Text::legacy());
            let mut shared = make(Text::new(), Text::independent());
            let welcome = Welcome { active: 0 };
            let size = ((650.0 * scale) as u32, (1400.0 * scale) as u32);
            for step in 0..4 {
                let frame = UiFrame {
                    view: Rect {
                        x: 30.0 * scale as f64,
                        y: 30.0 * scale as f64,
                        w: 590.0 * scale as f64,
                        h: 1340.0 * scale as f64,
                    },
                    status: Some((
                        "Start usbmuxd",
                        "İstanbul — Bağlanıyor · 日本語 · العربية · 📱",
                    )),
                    welcome: (step < 2).then_some(&welcome),
                    drop_hover: step == 2,
                    toast: (step == 3).then_some("Dosya aktarıldı — 日本語.png"),
                    disconnected: false,
                    hover: None,
                    phones: &[],
                    display: None,
                    stats: (step == 3).then_some("60 fps · 1290×2796 · 8.2 ms"),
                };
                legacy.paint(size, &frame).unwrap();
                shared.paint(size, &frame).unwrap();
                assert!(
                    legacy.canvas.pixmap.data() == shared.canvas.pixmap.data(),
                    "CPU preview changed at scale {scale}, state {step}"
                );
            }
            shared.release_target();
            assert_eq!(
                (shared.canvas.pixmap.width(), shared.canvas.pixmap.height()),
                (1, 1)
            );
            eprintln!("O7 CPU previews match legacy bytewise: scale={scale}, four states");
        }
    }

    #[test]
    fn changing_stats_draw_while_shared_fonts_are_locked() {
        use std::{sync::mpsc, time::Duration};
        let mut ui = Ui {
            canvas: Canvas::new(1, 1).unwrap(),
            revision: 0,
            scale: 1.75,
            key: String::new(),
            text: Text::new(),
            stats_text: Text::independent(),
        };
        let (tx, rx) = mpsc::channel();
        // Hold the real panel/editor mutex for the entire worker. All stats
        // are initially uncached, and geometry/scale also change every frame.
        let (worker, completed) = crate::linux::canvas::text::with_text(|_| {
            let worker = std::thread::spawn(move || {
                for i in 0..24 {
                    ui.set_scale(if i % 2 == 0 { 1.0 } else { 1.75 });
                    let stats =
                        format!("{i} fps · 1290×2796 · 8.2 ms\nDecode 1.2 ms — İstanbul 📱");
                    let frame = UiFrame {
                        view: Rect {
                            x: i as f64 * 0.25,
                            y: 2.5,
                            w: 500.5,
                            h: 300.0,
                        },
                        status: None,
                        welcome: None,
                        drop_hover: false,
                        toast: None,
                        disconnected: false,
                        hover: None,
                        phones: &[],
                        display: None,
                        stats: Some(&stats),
                    };
                    ui.paint((530 + i, 320), &frame).unwrap();
                }
                tx.send(ui.revision).unwrap();
            });
            let completed = rx.recv_timeout(Duration::from_secs(10));
            (worker, completed)
        });
        worker.join().unwrap();
        assert_eq!(
            completed.unwrap(),
            24,
            "stats must never wait for shared fonts"
        );
    }

    #[test]
    #[ignore = "requires system fonts; run explicitly for the status-page smoke test"]
    fn status_text_is_drawn_at_fractional_scale() {
        let mut ui = Ui {
            canvas: Canvas::new(1, 1).unwrap(),
            revision: 0,
            scale: 1.75,
            key: String::new(),
            text: Text::new(),
            stats_text: Text::independent(),
        };
        let welcome = Welcome { active: 0 };
        let view = Rect {
            x: 30.0,
            y: 30.0,
            w: 590.0,
            h: 1340.0,
        };
        let frame = UiFrame {
            view,
            status: Some((
                "Start usbmuxd",
                "Install the usbmuxd package and start its service with systemctl/udev.",
            )),
            welcome: Some(&welcome),
            drop_hover: false,
            toast: None,
            disconnected: false,
            hover: None,
            phones: &[],
            display: None,
            stats: None,
        };
        ui.paint((650, 1400), &frame).unwrap();
        let glyph_pixels = ui
            .canvas
            .pixmap
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count();
        assert!(
            glyph_pixels > 2000,
            "status page must contain visible shaped text"
        );
        assert_eq!(
            &ui.canvas.pixmap.data()[..4],
            &[0; 4],
            "text clips to the viewport"
        );
        let revision = ui.revision;
        ui.paint((650, 1400), &frame).unwrap();
        assert_eq!(
            ui.revision, revision,
            "unchanged UI is cached between video frames"
        );
        if let Some(path) = std::env::var_os("MIRROR_TEST_UI_PNG") {
            ui.canvas.pixmap.save_png(path).unwrap();
        }
    }
}
