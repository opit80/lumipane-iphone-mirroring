//! Reusable premultiplied RGBA canvas for status, bar, panel and editors.
use cosmic_text::{Align, Attrs, Buffer, Family, Metrics, Shaping, Weight};
use input::geom::Rect;

pub(crate) mod text;

pub struct Canvas {
    pub pixmap: tiny_skia::Pixmap,
    text_cache: text::LayoutCache<TextKey>,
}
#[derive(PartialEq)]
struct TextKey {
    text: String,
    width: u32,
    height: u32,
    size: u32,
    bold: bool,
    center: bool,
}
impl Canvas {
    pub fn new(w: u32, h: u32) -> anyhow::Result<Self> {
        let pixmap = tiny_skia::Pixmap::new(w, h)
            .ok_or_else(|| anyhow::anyhow!("invalid canvas size {w}x{h}"))?;
        Ok(Self {
            pixmap,
            text_cache: text::LayoutCache::default(),
        })
    }
    pub fn resize(&mut self, w: u32, h: u32) -> anyhow::Result<()> {
        if (self.pixmap.width(), self.pixmap.height()) != (w, h) {
            self.pixmap = tiny_skia::Pixmap::new(w, h)
                .ok_or_else(|| anyhow::anyhow!("invalid canvas size {w}x{h}"))?;
        }
        Ok(())
    }
    pub fn clear(&mut self) {
        self.pixmap.fill(tiny_skia::Color::TRANSPARENT);
    }
    pub fn rect(&mut self, r: Rect, radius: f64, rgba: [u8; 4]) {
        let mut path = tiny_skia::PathBuilder::new();
        let (x, y, w, h, rad) = (
            r.x as f32,
            r.y as f32,
            r.w as f32,
            r.h as f32,
            radius.min(r.w / 2.0).min(r.h / 2.0) as f32,
        );
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        path.move_to(x + rad, y);
        path.line_to(x + w - rad, y);
        path.quad_to(x + w, y, x + w, y + rad);
        path.line_to(x + w, y + h - rad);
        path.quad_to(x + w, y + h, x + w - rad, y + h);
        path.line_to(x + rad, y + h);
        path.quad_to(x, y + h, x, y + h - rad);
        path.line_to(x, y + rad);
        path.quad_to(x, y, x + rad, y);
        path.close();
        if let Some(path) = path.finish() {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
            self.pixmap.fill_path(
                &path,
                &paint,
                tiny_skia::FillRule::Winding,
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
    /// Sizes and rectangles are physical pixels. Text wraps and clips to r.
    pub fn text(
        &mut self,
        text: &str,
        r: Rect,
        size: f32,
        rgba: [u8; 4],
        bold: bool,
        center: bool,
    ) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let key = TextKey {
            text: text.to_owned(),
            width: (r.w as f32).to_bits(),
            height: (r.h as f32).to_bits(),
            size: size.to_bits(),
            bold,
            center,
        };
        let prepared = self.text_cache.get(&key).unwrap_or_else(|| {
            let prepared = text::with_text(|system| {
                let mut buffer = Buffer::new(&mut system.fonts, Metrics::new(size, size * 1.35));
                buffer.set_size(Some(r.w as f32), Some(r.h as f32));
                let attrs = Attrs::new().family(Family::SansSerif).weight(if bold {
                    Weight::BOLD
                } else {
                    Weight::NORMAL
                });
                buffer.set_text(
                    text,
                    &attrs,
                    Shaping::Advanced,
                    Some(if center { Align::Center } else { Align::Left }),
                );
                buffer.shape_until_scroll(&mut system.fonts, false);
                let mut prepared = text::PreparedText::default();
                for run in buffer.layout_runs() {
                    for glyph in run.glyphs {
                        prepared.push(system, glyph.physical((0.0, run.line_y), 1.0));
                    }
                }
                prepared
            });
            self.text_cache.insert(key, prepared, text.len())
        });
        let pixmap = &mut self.pixmap;
        prepared.draw(
            pixmap,
            [
                r.x.max(0.0) as i32,
                r.y.max(0.0) as i32,
                (r.x + r.w).min(pixmap.width() as f64) as i32,
                (r.y + r.h).min(pixmap.height() as f64) as i32,
            ],
            (r.x as i32, r.y as i32),
            rgba,
        );
    }
}

#[cfg(test)]
mod memory_tests;

#[cfg(test)]
pub(crate) mod text_tests;
