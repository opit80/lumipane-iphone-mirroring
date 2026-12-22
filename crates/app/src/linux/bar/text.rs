//! Single-line DirectWrite counterpart: semibold, character clipping, no wrap.
//! Prefer the Windows families when installed; otherwise cosmic-text supplies
//! a system sans fallback. Bar icons are always paint.rs vector silhouettes,
//! so they look the same with or without Segoe icon fonts.

use std::collections::HashMap;

use cosmic_text::{Align, Attrs, Buffer, Family, Metrics, Shaping, Weight, Wrap};
use input::geom::Rect;

use super::Canvas;
use crate::linux::canvas::text::{LayoutCache, PreparedText, TextSystem, with_text};

/// The status line's family and its fallback, like `label`.
pub(super) const STATUS_FAMILY: &str = "Segoe UI Variable Text";

#[derive(Default)]
pub(crate) struct Text {
    system: Option<TextSystem>,
    layouts: LayoutCache<TextKey>,
    widths: HashMap<(String, u32, u16), f64>,
    icon_family: Option<Option<&'static str>>,
    #[cfg(test)]
    legacy: Option<TextSystem>,
}

fn icon_family(fonts: &cosmic_text::FontSystem) -> Option<&'static str> {
    ["Segoe Fluent Icons", "Segoe MDL2 Assets"]
        .into_iter()
        .find(|name| {
            fonts
                .db()
                .faces()
                .any(|face| face.families.iter().any(|(family, _)| family == name))
        })
}

/// DirectWrite em sizes map to physical cosmic-text px at a 96-DPI target.
/// Weight 600 is semibold; it must not be rounded up to bold (700).
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Format {
    pub size: f32,
    pub family: &'static str,
    pub weight: Weight,
    pub align: Align,
    pub center_y: bool,
    pub wrap: bool,
    pub line_height: Option<f32>,
}

#[derive(PartialEq)]
struct TextKey {
    text: String,
    rect: [u64; 4],
    format: Format,
}

impl Text {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn independent() -> Self {
        Self {
            system: Some(TextSystem::independent()),
            ..Self::default()
        }
    }

    fn with_system<T>(&mut self, draw: impl FnOnce(&mut TextSystem) -> T) -> T {
        if let Some(system) = self.system.as_mut() {
            system.bound_cache();
            return draw(system);
        }
        #[cfg(test)]
        if let Some(system) = self.legacy.as_mut() {
            return draw(system);
        }
        with_text(draw)
    }

    #[cfg(test)]
    pub(crate) fn legacy() -> Self {
        Self {
            legacy: Some(TextSystem::new()),
            ..Self::default()
        }
    }

    fn icons(&mut self) -> Option<&'static str> {
        if let Some(family) = self.icon_family {
            return family;
        }
        let family = self.with_system(|system| icon_family(&system.fonts));
        self.icon_family = Some(family);
        family
    }

    pub fn label(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        rect: Rect,
        size: f64,
        color: [u8; 4],
        center: bool,
    ) {
        let family = if center {
            "Segoe UI"
        } else {
            "Segoe UI Variable Text"
        };
        self.draw(
            canvas,
            text,
            rect,
            size,
            color,
            family,
            Weight::SEMIBOLD,
            center,
        );
    }

    #[allow(clippy::too_many_arguments)] // DirectWrite format plus its draw rectangle.
    fn draw(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        rect: Rect,
        size: f64,
        color: [u8; 4],
        family: &'static str,
        weight: Weight,
        center: bool,
    ) {
        self.formatted(
            canvas,
            text,
            rect,
            Format {
                size: size as f32,
                family,
                weight,
                align: if center { Align::Center } else { Align::Left },
                center_y: true,
                wrap: false,
                line_height: None,
            },
            color,
        );
    }

    pub(crate) fn symbol(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        rect: Rect,
        size: f32,
        color: [u8; 4],
    ) -> bool {
        let Some(family) = self.icons() else {
            return false;
        };
        self.formatted(
            canvas,
            text,
            rect,
            Format {
                size,
                family,
                weight: Weight::NORMAL,
                align: Align::Center,
                center_y: true,
                wrap: false,
                line_height: None,
            },
            color,
        );
        true
    }

    /// Advance width of one unwrapped line, in physical px.
    pub(super) fn measure(&mut self, text: &str, size: f64, weight: Weight) -> f64 {
        let key = (text.to_owned(), (size as f32).to_bits(), weight.0);
        if let Some(&width) = self.widths.get(&key) {
            return width;
        }
        let width = self.with_system(|system| {
            let size = size as f32;
            let mut buffer = Buffer::new(&mut system.fonts, Metrics::new(size, size * 1.35));
            buffer.set_wrap(Wrap::None);
            let family = family_of(system, STATUS_FAMILY);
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
        });
        if self.widths.len() >= 256 {
            self.widths.clear();
        }
        self.widths.insert(key, width);
        width
    }

    /// The longest prefix ending in an ellipsis that fits `max`, or the whole
    /// text. None when not even one character and the ellipsis fit.
    pub(super) fn elide(
        &mut self,
        text: &str,
        size: f64,
        weight: Weight,
        max: f64,
    ) -> Option<(String, f64)> {
        let width = self.measure(text, size, weight);
        if width <= max {
            return Some((text.to_owned(), width));
        }
        let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).skip(1).collect();
        let candidate = |end: usize| format!("{}…", text[..end].trim_end());
        // Widths grow with the prefix, so the longest fitting one is found by
        // bisection over character boundaries.
        let (mut lo, mut hi) = (0, ends.len());
        let mut best = None;
        while lo < hi {
            let mid = (lo + hi) / 2;
            let elided = candidate(ends[mid]);
            let width = self.measure(&elided, size, weight);
            if width <= max {
                best = Some((elided, width));
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        best
    }

    pub(crate) fn formatted(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        rect: Rect,
        format: Format,
        color: [u8; 4],
    ) {
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        #[cfg(test)]
        if let Some(system) = self.legacy.as_mut() {
            crate::linux::canvas::text_tests::legacy_formatted(
                system, canvas, text, rect, format, color,
            );
            return;
        }
        let key = TextKey {
            text: text.to_owned(),
            rect: [
                rect.x.to_bits(),
                rect.y.to_bits(),
                rect.w.to_bits(),
                rect.h.to_bits(),
            ],
            format,
        };
        let prepared = if let Some(prepared) = self.layouts.get(&key) {
            prepared
        } else {
            let prepared = self.with_system(|system| {
                let mut line_height = format.line_height.unwrap_or(format.size * 1.35);
                let mut buffer =
                    Buffer::new(&mut system.fonts, Metrics::new(format.size, line_height));
                buffer.set_wrap(if format.wrap {
                    Wrap::WordOrGlyph
                } else {
                    Wrap::None
                });
                buffer.set_size(Some(rect.w as f32), None);
                let family = family_of(system, format.family);
                buffer.set_text(
                    text,
                    &Attrs::new().family(family).weight(format.weight),
                    Shaping::Advanced,
                    Some(format.align),
                );
                buffer.shape_until_scroll(&mut system.fonts, false);
                if format.line_height.is_none() {
                    // Natural line spacing comes from the selected font's em metrics,
                    // not a point-to-pixel conversion or a fixed 1.35 multiplier.
                    let glyphs: Vec<_> = buffer
                        .layout_runs()
                        .flat_map(|run| run.glyphs.iter().map(|g| (g.font_id, g.font_weight)))
                        .collect();
                    let natural = glyphs
                        .into_iter()
                        .filter_map(|(id, weight)| system.fonts.get_font(id, weight))
                        .map(|font| {
                            let m = font.metrics();
                            (m.ascent - m.descent + m.leading) * format.size
                                / m.units_per_em.max(1) as f32
                        })
                        .fold(0.0_f32, f32::max);
                    if natural > 0.0 {
                        line_height = natural;
                        buffer.set_metrics(Metrics::new(format.size, line_height));
                        buffer.shape_until_scroll(&mut system.fonts, false);
                    }
                }
                let height = buffer.layout_runs().count() as f64 * line_height as f64;
                let origin_y = rect.y
                    + if format.center_y {
                        (rect.h - height) / 2.0
                    } else {
                        0.0
                    };
                let mut prepared = PreparedText::default();
                for run in buffer.layout_runs() {
                    for glyph in run.glyphs {
                        let physical =
                            glyph.physical((rect.x as f32, origin_y as f32 + run.line_y), 1.0);
                        prepared.push(system, physical);
                    }
                }
                prepared
            });
            self.layouts.insert(key, prepared, text.len())
        };
        let pixmap = &mut canvas.pixmap;
        prepared.draw(
            pixmap,
            [
                rect.x.max(0.0).ceil() as i32,
                rect.y.max(0.0).ceil() as i32,
                (rect.x + rect.w).min(pixmap.width() as f64).floor() as i32,
                (rect.y + rect.h).min(pixmap.height() as f64).floor() as i32,
            ],
            (0, 0),
            color,
        );
    }
}

fn family_of(system: &TextSystem, family: &'static str) -> Family<'static> {
    if system
        .fonts
        .db()
        .faces()
        .any(|face| face.families.iter().any(|(name, _)| name == family))
    {
        Family::Name(family)
    } else if family == "Consolas" {
        Family::Monospace
    } else {
        Family::SansSerif
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elision_fits_the_limit_and_keeps_short_text_whole() {
        let mut text = Text::new();
        let size = 13.0;
        let whole = text.measure("iPhone", size, Weight::SEMIBOLD);
        assert!(whole > 0.0);
        let kept = text.elide("iPhone", size, Weight::SEMIBOLD, whole + 1.0).unwrap();
        assert_eq!(kept.0, "iPhone");
        let long = "Someone's very long iPhone name";
        let (elided, width) = text.elide(long, size, Weight::SEMIBOLD, 70.0).unwrap();
        assert!(elided.ends_with('…') && elided.len() < long.len());
        assert!(width <= 70.0);
        assert!(text.elide(long, size, Weight::SEMIBOLD, 2.0).is_none());
    }

    #[test]
    fn a_long_file_label_keeps_one_unwrapped_line() {
        let mut canvas = Canvas::new(100, 120).unwrap();
        let rect = Rect {
            x: 10.0,
            y: 10.0,
            w: 65.0,
            h: 100.0,
        };
        Text::new().formatted(
            &mut canvas,
            "file with a very long name 日本語.png",
            rect,
            Format {
                size: 12.0,
                family: "Segoe UI Variable Text",
                weight: Weight::SEMIBOLD,
                align: Align::Left,
                center_y: true,
                wrap: false,
                line_height: None,
            },
            [255; 4],
        );
        let ink: Vec<_> = canvas
            .pixmap
            .pixels()
            .iter()
            .enumerate()
            .filter(|(_, p)| p.alpha() > 0)
            .map(|(i, _)| (i % 100, i / 100))
            .collect();
        assert!(!ink.is_empty());
        assert!(
            ink.iter()
                .all(|&(x, y)| (10..75).contains(&x) && (10..110).contains(&y)),
            "text must clip to the label rectangle"
        );
        let top = ink.iter().map(|p| p.1).min().unwrap();
        let bottom = ink.iter().map(|p| p.1).max().unwrap();
        assert!(
            bottom - top < 20,
            "a long label must remain a single centered line"
        );
    }
}
