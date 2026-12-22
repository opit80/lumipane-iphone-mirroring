//! CPU drawing details: single-line aligned text, premultiplied app icons and
//! alpha-shaped input. All geometry is in physical pixels.
use crate::bar::text::{Format as TextFormat, Text};
use crate::{
    favorites,
    linux::{canvas::Canvas, platform},
};
use cosmic_text::{Align, Attrs, Buffer, Family, Metrics, Shaping, Weight, Wrap};
use input::geom::Rect;

pub(super) type Color = [f32; 4];
pub(super) const BODY: Color = [0.155, 0.155, 0.165, 1.0];
pub(super) const ACCENT: Color = [0.30, 0.38, 0.98, 1.0];
pub(super) const GREEN: Color = [0.20, 0.78, 0.35, 1.0];
/// The accent, lighter for text on the dark card.
pub(super) const ACCENT_TEXT: Color = [0.48, 0.58, 1.0, 1.0];
pub(super) fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    [r, g, b, a]
}
pub(super) fn white(a: f32) -> Color {
    rgba(1.0, 1.0, 1.0, a)
}
pub(super) fn bytes(c: Color) -> [u8; 4] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}
pub(super) fn grow(r: Rect, d: f64) -> Rect {
    Rect {
        x: r.x - d,
        y: r.y - d,
        w: r.w + 2.0 * d,
        h: r.h + 2.0 * d,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Format {
    size: f32,
    bold: bool,
    align: Align,
    family: &'static str,
}
pub(super) struct Fonts {
    pub title: Format,
    pub body: Format,
    pub value: Format,
    pub small: Format,
    pub label: Format,
    pub center: Format,
    pub icon: Format,
    /// A tile's number, its unit and its caption.
    pub big: Format,
    pub unit: Format,
    pub caption: Format,
}
impl Fonts {
    pub fn new(scale: f64) -> Self {
        let f = |size, bold, align| Format {
            size: size * scale as f32,
            bold,
            align,
            family: "Segoe UI Variable Text",
        };
        Self {
            title: Format {
                family: "Segoe UI Variable Display",
                ..f(15.0, true, Align::Left)
            },
            body: f(12.0, false, Align::Left),
            value: f(12.0, true, Align::Right),
            small: f(11.0, false, Align::Left),
            label: f(10.5, true, Align::Left),
            center: f(12.0, true, Align::Center),
            icon: Format {
                family: "icons",
                ..f(11.0, false, Align::Center)
            },
            big: Format {
                family: "Segoe UI Variable Display",
                ..f(19.0, true, Align::Left)
            },
            unit: f(11.0, false, Align::Left),
            caption: f(10.5, false, Align::Center),
        }
    }
}

pub(super) struct Painter {
    pub canvas: Canvas,
    text: Text,
}
impl Painter {
    pub fn new(canvas: Canvas) -> Self {
        Self {
            canvas,
            text: Text::new(),
        }
    }
    /// DirectWrite's no-wrap paragraph alignment: keep a single line vertically
    /// centred and clip to its physical rectangle, including while the card slides.
    pub fn text(&mut self, text: &str, f: Format, r: Rect, color: Color) {
        // Glyph coverage replaces the colour's alpha (as in cosmic-text), so
        // a translucent colour is mixed with the card it is drawn on, the way
        // a D2D brush's alpha looks there.
        let [cr, cg, cb, a] = color;
        let mix = |c: f32, base: f32| c * a + base * (1.0 - a);
        let color = [mix(cr, BODY[0]), mix(cg, BODY[1]), mix(cb, BODY[2]), 1.0];
        if f.family == "icons"
            && self
                .text
                .symbol(&mut self.canvas, "\u{E711}", r, f.size, bytes(color))
        {
            return;
        }
        self.text.formatted(
            &mut self.canvas,
            text,
            r,
            TextFormat {
                size: f.size,
                family: f.family,
                weight: if f.bold {
                    Weight::SEMIBOLD
                } else {
                    Weight::NORMAL
                },
                align: f.align,
                center_y: true,
                wrap: false,
                line_height: None,
            },
            bytes(color),
        );
    }
    /// Advance width of one unwrapped line, physical px.
    pub fn measure(&mut self, text: &str, f: Format) -> f64 {
        crate::linux::canvas::text::with_text(|system| {
            let mut buffer = Buffer::new(&mut system.fonts, Metrics::new(f.size, f.size * 1.35));
            buffer.set_wrap(Wrap::None);
            let installed = system
                .fonts
                .db()
                .faces()
                .any(|face| face.families.iter().any(|(name, _)| name == f.family));
            let family = if installed {
                Family::Name(f.family)
            } else {
                Family::SansSerif
            };
            let weight = if f.bold {
                Weight::SEMIBOLD
            } else {
                Weight::NORMAL
            };
            buffer.set_text(
                text,
                &Attrs::new().family(family).weight(weight),
                Shaping::Advanced,
                None,
            );
            buffer.shape_until_scroll(&mut system.fonts, false);
            buffer
                .layout_runs()
                .map(|run| run.line_w)
                .fold(0.0_f32, f32::max) as f64
        })
    }
    /// A rounded rectangle shaded from `from` to `to` across its width.
    pub fn shaded(&mut self, r: Rect, radius: f64, stops: &[(f32, Color)], from: f64, to: f64) {
        let Some(path) = crate::bar::paint::rounded_path(r, radius) else {
            return;
        };
        let stops = stops
            .iter()
            .map(|&(at, [r, g, b, a])| {
                let c = tiny_skia::Color::from_rgba(r, g, b, a);
                tiny_skia::GradientStop::new(at, c.unwrap_or(tiny_skia::Color::TRANSPARENT))
            })
            .collect();
        let Some(shader) = tiny_skia::LinearGradient::new(
            tiny_skia::Point::from_xy(from as f32, 0.0),
            tiny_skia::Point::from_xy(to as f32, 0.0),
            stops,
            tiny_skia::SpreadMode::Pad,
            tiny_skia::Transform::identity(),
        ) else {
            return;
        };
        let paint = tiny_skia::Paint {
            shader,
            anti_alias: true,
            ..Default::default()
        };
        self.canvas.pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }
    pub fn icon(&mut self, bitmap: &tiny_skia::Pixmap, r: Rect, opacity: f32) {
        let paint = tiny_skia::PixmapPaint {
            opacity,
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        };
        self.canvas.pixmap.draw_pixmap(
            0,
            0,
            bitmap.as_ref(),
            &paint,
            tiny_skia::Transform::from_row(
                r.w as f32 / bitmap.width() as f32,
                0.0,
                0.0,
                r.h as f32 / bitmap.height() as f32,
                r.x as f32,
                r.y as f32,
            ),
            None,
        );
    }
    pub fn circle(&mut self, x: f64, y: f64, radius: f64, c: Color) {
        if let Some(path) = tiny_skia::PathBuilder::from_circle(x as f32, y as f32, radius as f32) {
            let [r, g, b, a] = bytes(c);
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8(r, g, b, a);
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

/// favorites::Icon is already premultiplied BGRA. Only swap channels; applying
/// alpha again would darken the edges of the iPhone's rounded app icons.
pub(super) fn icon_pixmap(icon: &favorites::Icon) -> Option<tiny_skia::Pixmap> {
    let size = tiny_skia::IntSize::from_wh(icon.width, icon.height)?;
    let len = (icon.width as usize)
        .checked_mul(icon.height as usize)?
        .checked_mul(4)?;
    if icon.bgra.len() != len {
        return None;
    }
    let mut rgba = icon.bgra.clone();
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    tiny_skia::Pixmap::from_vec(rgba, size)
}

/// Match a Windows layered window: every fully transparent pixel lets clicks
/// through. Coalesce equal horizontal runs vertically to keep Shape requests small.
pub(super) fn input_region(pix: &tiny_skia::Pixmap) -> Vec<platform::Rect> {
    let mut rects: Vec<platform::Rect> = Vec::new();
    let mut previous: Vec<usize> = Vec::new();
    let width = pix.width() as usize;
    for (y, row) in pix.data().chunks_exact(width * 4).enumerate() {
        let mut current = Vec::new();
        let mut x = 0;
        while x < width {
            if row[x * 4 + 3] == 0 {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && row[x * 4 + 3] != 0 {
                x += 1;
            }
            let r = platform::Rect {
                left: start as i32,
                top: y as i32,
                right: x as i32,
                bottom: y as i32 + 1,
            };
            if let Some(&i) = previous
                .iter()
                .find(|&&i| rects[i].left == r.left && rects[i].right == r.right)
            {
                rects[i].bottom = r.bottom;
                current.push(i);
            } else {
                current.push(rects.len());
                rects.push(r);
            }
        }
        previous = current;
    }
    rects
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icons_swap_channels_without_multiplying_alpha_again() {
        let icon = favorites::Icon {
            width: 1,
            height: 1,
            bgra: vec![20, 40, 80, 128],
        };
        assert_eq!(icon_pixmap(&icon).unwrap().data(), &[80, 40, 20, 128]);
        assert!(
            icon_pixmap(&favorites::Icon {
                width: 2,
                height: 1,
                bgra: vec![0; 4]
            })
            .is_none()
        );
    }
    #[test]
    fn alpha_regions_cover_only_drawn_pixels_and_merge_rows() {
        let mut canvas = Canvas::new(40, 30).unwrap();
        canvas.rect(
            Rect {
                x: 2.0,
                y: 3.0,
                w: 10.0,
                h: 20.0,
            },
            4.0,
            [20, 30, 40, 255],
        );
        canvas.rect(
            Rect {
                x: 25.0,
                y: 0.0,
                w: 5.0,
                h: 30.0,
            },
            0.0,
            [0, 0, 0, 1],
        );
        let rects = input_region(&canvas.pixmap);
        assert!(rects.len() < 15);
        for y in 0..30 {
            for x in 0..40 {
                let covered = rects
                    .iter()
                    .any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom);
                assert_eq!(
                    covered,
                    canvas.pixmap.data()[(y as usize * 40 + x as usize) * 4 + 3] != 0
                );
            }
        }
        canvas.clear();
        assert!(input_region(&canvas.pixmap).is_empty());
    }
    #[test]
    #[ignore = "requires installed system fonts; does not require X11"]
    fn system_fonts_keep_values_right_aligned_and_labels_on_one_line() {
        let mut painter = Painter::new(Canvas::new(300, 120).unwrap());
        let r = Rect {
            x: 20.0,
            y: 20.0,
            w: 260.0,
            h: 60.0,
        };
        for align in [Align::Left, Align::Center, Align::Right] {
            painter.canvas.clear();
            painter.text(
                "123",
                Format {
                    size: 20.0,
                    bold: false,
                    align,
                    family: "Segoe UI Variable Text",
                },
                r,
                white(1.0),
            );
            let regions = input_region(&painter.canvas.pixmap);
            assert!(!regions.is_empty(), "system fonts must render glyphs");
            let left = regions.iter().map(|r| r.left).min().unwrap();
            let right = regions.iter().map(|r| r.right).max().unwrap();
            assert!(regions.iter().all(|p| p.top >= 20 && p.bottom <= 80));
            match align {
                Align::Left => assert!((20..26).contains(&left)),
                Align::Center => assert!(((left + right) / 2 - 150).abs() < 6),
                Align::Right => assert!((274..=280).contains(&right)),
                _ => unreachable!(),
            }
        }
        painter.canvas.clear();
        painter.text(
            "A very long iPhone application name to clip",
            Format {
                size: 20.0,
                bold: false,
                align: Align::Left,
                family: "Segoe UI Variable Text",
            },
            Rect { w: 50.0, ..r },
            white(1.0),
        );
        assert!(
            input_region(&painter.canvas.pixmap)
                .iter()
                .all(|p| p.left >= 20 && p.right <= 70 && p.top >= 20 && p.bottom <= 80)
        );
    }
}
