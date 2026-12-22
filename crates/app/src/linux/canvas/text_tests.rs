// Pre-O8 painters retained only as independent pixel/lock-time references.
use super::*;
use crate::bar::text::Format;
use cosmic_text::{Color, Wrap};

#[allow(clippy::too_many_arguments)]
pub(crate) fn legacy_formatted(
    system: &mut text::TextSystem,
    canvas: &mut Canvas,
    text: &str,
    rect: Rect,
    format: Format,
    color: [u8; 4],
) {
    let text::TextSystem { fonts, cache, .. } = system;
    let mut line_height = format.line_height.unwrap_or(format.size * 1.35);
    let mut buffer = Buffer::new(fonts, Metrics::new(format.size, line_height));
    buffer.set_wrap(if format.wrap {
        Wrap::WordOrGlyph
    } else {
        Wrap::None
    });
    buffer.set_size(Some(rect.w as f32), None);
    let family = if fonts
        .db()
        .faces()
        .any(|face| face.families.iter().any(|(name, _)| name == format.family))
    {
        Family::Name(format.family)
    } else if format.family == "Consolas" {
        Family::Monospace
    } else {
        Family::SansSerif
    };
    buffer.set_text(
        text,
        &Attrs::new().family(family).weight(format.weight),
        Shaping::Advanced,
        Some(format.align),
    );
    buffer.shape_until_scroll(fonts, false);
    if format.line_height.is_none() {
        // Natural line spacing comes from the selected font's em metrics,
        // not a point-to-pixel conversion or a fixed 1.35 multiplier.
        let glyphs: Vec<_> = buffer
            .layout_runs()
            .flat_map(|run| run.glyphs.iter().map(|g| (g.font_id, g.font_weight)))
            .collect();
        let natural = glyphs
            .into_iter()
            .filter_map(|(id, weight)| fonts.get_font(id, weight))
            .map(|font| {
                let m = font.metrics();
                (m.ascent - m.descent + m.leading) * format.size / m.units_per_em.max(1) as f32
            })
            .fold(0.0_f32, f32::max);
        if natural > 0.0 {
            line_height = natural;
            buffer.set_metrics(Metrics::new(format.size, line_height));
            buffer.shape_until_scroll(fonts, false);
        }
    }
    let height = buffer.layout_runs().count() as f64 * line_height as f64;
    let origin_y = rect.y
        + if format.center_y {
            (rect.h - height) / 2.0
        } else {
            0.0
        };
    let pixmap = &mut canvas.pixmap;
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            // Keep fractional origins in Swash's subpixel cache key rather
            // than truncating each 1.75-scale text rectangle to an integer.
            let physical = glyph.physical((rect.x as f32, origin_y as f32 + run.line_y), 1.0);
            cache.with_pixels(
                fonts,
                physical.cache_key,
                Color::rgba(color[0], color[1], color[2], color[3]),
                |x, y, color| {
                    let px = physical.x + x;
                    let py = physical.y + y;
                    if px < rect.x.max(0.0).ceil() as i32
                        || py < rect.y.max(0.0).ceil() as i32
                        || px >= (rect.x + rect.w).min(pixmap.width() as f64).floor() as i32
                        || py >= (rect.y + rect.h).min(pixmap.height() as f64).floor() as i32
                    {
                        return;
                    }
                    let offset = (py as usize * pixmap.width() as usize + px as usize) * 4;
                    let alpha = color.a() as u32;
                    for (dst, src) in pixmap.data_mut()[offset..offset + 4].iter_mut().zip([
                        color.r(),
                        color.g(),
                        color.b(),
                        255,
                    ]) {
                        *dst =
                            ((src as u32 * alpha + *dst as u32 * (255 - alpha) + 127) / 255) as u8;
                    }
                },
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn legacy_canvas(
    system: &mut text::TextSystem,
    canvas: &mut Canvas,
    text: &str,
    r: Rect,
    size: f32,
    rgba: [u8; 4],
    bold: bool,
    center: bool,
) {
    let text::TextSystem { fonts, cache, .. } = system;
    let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.35));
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
    let pix = &mut canvas.pixmap;
    buffer.draw(
        fonts,
        cache,
        Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3]),
        |x, y, w, h, color| {
            for dy in 0..h {
                for dx in 0..w {
                    let (x, y) = (r.x as i32 + x + dx as i32, r.y as i32 + y + dy as i32);
                    if x < r.x.max(0.0) as i32
                        || y < r.y.max(0.0) as i32
                        || x >= (r.x + r.w).min(pix.width() as f64) as i32
                        || y >= (r.y + r.h).min(pix.height() as f64) as i32
                    {
                        continue;
                    }
                    let a = color.a() as u32;
                    let inv = 255 - a;
                    let offset = (y as usize * pix.width() as usize + x as usize) * 4;
                    let dst = &mut pix.data_mut()[offset..offset + 4];
                    for (d, s) in dst.iter_mut().zip([color.r(), color.g(), color.b(), 255]) {
                        *d = ((s as u32 * a + *d as u32 * inv + 127) / 255) as u8;
                    }
                }
            }
        },
    );
}

fn format(size: f32) -> Format {
    Format {
        size,
        family: "Consolas",
        weight: Weight::SEMIBOLD,
        align: Align::Left,
        center_y: false,
        wrap: true,
        line_height: None,
    }
}

#[test]
fn prepared_canvas_matches_legacy_with_clipping_and_recolouring() {
    let mut reference = text::TextSystem::new();
    let mut old = Canvas::new(201, 123).unwrap();
    let mut new = Canvas::new(201, 123).unwrap();
    for scale in [1.0, 1.75, 2.0] {
        for (x, y) in [(0.0, 0.0), (3.75, 2.5), (-9.25, -4.5), (195.25, 115.5)] {
            for center in [false, true] {
                let r = Rect {
                    x,
                    y,
                    w: 160.5,
                    h: 110.25,
                };
                for color in [[255; 4], [89, 210, 120, 91], [190, 110, 70, 0]] {
                    old.pixmap
                        .fill(tiny_skia::Color::from_rgba8(19, 31, 47, 180));
                    new.pixmap = old.pixmap.clone();
                    let value = "office A\u{301}\u{327} — İstanbul\n日本語 العربية 📱";
                    legacy_canvas(
                        &mut reference,
                        &mut old,
                        value,
                        r,
                        12.5 * scale,
                        color,
                        true,
                        center,
                    );
                    new.text(value, r, 12.5 * scale, color, true, center);
                    assert_eq!(
                        old.pixmap.data(),
                        new.pixmap.data(),
                        "scale={scale}, origin={x},{y}, center={center}, color={color:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn prepared_formatted_matches_legacy_with_subpixels_and_cache_hits() {
    use crate::bar::text::Text;
    let mut old_text = Text::legacy();
    let mut new_text = Text::new();
    let mut old = Canvas::new(240, 160).unwrap();
    let mut new = Canvas::new(240, 160).unwrap();
    for scale in [1.0, 1.75, 2.0] {
        for (x, y) in [(0.0, 0.0), (3.75, 2.5), (-9.25, -4.5), (230.25, 150.5)] {
            for wrap in [false, true] {
                for center in [false, true] {
                    let r = Rect {
                        x,
                        y,
                        w: 199.5,
                        h: 110.25,
                    };
                    let format = Format {
                        wrap,
                        align: if center { Align::Center } else { Align::Left },
                        center_y: center,
                        line_height: center.then_some(19.25 * scale),
                        family: if center { "Segoe UI" } else { "Consolas" },
                        ..format(12.5 * scale)
                    };
                    for color in [[255; 4], [89, 210, 120, 91]] {
                        old.pixmap
                            .fill(tiny_skia::Color::from_rgba8(19, 31, 47, 180));
                        new.pixmap = old.pixmap.clone();
                        let value = "office A\u{301}\u{327} — İstanbul\n日本語 العربية 📱";
                        old_text.formatted(&mut old, value, r, format, color);
                        new_text.formatted(&mut new, value, r, format, color);
                        assert_eq!(
                            old.pixmap.data(),
                            new.pixmap.data(),
                            "scale={scale}, origin={x},{y}, wrap={wrap}, center={center}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn prepared_layout_hits_skip_shared_lock_and_reclip_after_resize() {
    use crate::bar::text::Text;
    let mut canvas = Canvas::new(240, 160).unwrap();
    let mut text = Text::new();
    let r = Rect {
        x: 5.75,
        y: 2.5,
        w: 210.0,
        h: 100.0,
    };
    canvas.text("İstanbul 📱", r, 16.0, [255; 4], false, false);
    text.formatted(&mut canvas, "60 fps · 8.2 ms", r, format(16.0), [255; 4]);
    canvas.resize(40, 30).unwrap();
    let (_, held) = text::timing::capture(|| {
        canvas.text("İstanbul 📱", r, 16.0, [100, 200, 130, 100], false, false);
        text.formatted(&mut canvas, "60 fps · 8.2 ms", r, format(16.0), [200; 4]);
    });
    assert!(
        held.is_empty(),
        "prepared hits must not acquire shared fonts"
    );
    let mut reference = Canvas::new(40, 30).unwrap();
    let mut system = text::TextSystem::new();
    legacy_canvas(
        &mut system,
        &mut reference,
        "İstanbul 📱",
        r,
        16.0,
        [100, 200, 130, 100],
        false,
        false,
    );
    legacy_formatted(
        &mut system,
        &mut reference,
        "60 fps · 8.2 ms",
        r,
        format(16.0),
        [200; 4],
    );
    assert_eq!(canvas.pixmap.data(), reference.pixmap.data());
}

#[test]
#[ignore = "CPU font-lock microbenchmark: 1000 draws, installed fonts; no X11/GPU/device"]
fn benchmark_font_lock_hold_time() {
    use crate::bar::text::Text;
    use std::{hint::black_box, time::Duration};
    fn measure(name: &str, mut draw: impl FnMut(usize)) {
        for i in 0..32 {
            draw(10_000 + i);
        }
        let mut acquisitions = 0;
        let mut durations: Vec<_> = (0..1000)
            .map(|i| {
                let (_, held) = text::timing::capture(|| draw(i));
                acquisitions += held.len();
                held.into_iter().sum::<Duration>().as_nanos()
            })
            .collect();
        durations.sort_unstable();
        eprintln!(
            "O8 {name}: 1000 draws, shared-lock acquisitions={acquisitions}, hold p50={:.3} us p99={:.3} us (wait excluded)",
            durations[500] as f64 / 1000.0,
            durations[990] as f64 / 1000.0
        );
    }
    let mut canvas = Canvas::new(900, 240).unwrap();
    let r = Rect {
        x: 10.5,
        y: 4.25,
        w: 850.0,
        h: 200.0,
    };
    let format = format(21.875);
    let value = "60 fps · 1290×2796 · 8.2 ms\nDecode 1.2 / 2.3 ms — İstanbul";
    measure("formatted before (shape+raster+blend)", |_| {
        text::with_text(|system| legacy_formatted(system, &mut canvas, value, r, format, [255; 4]));
        black_box(&canvas.pixmap);
    });
    let mut shared = Text::new();
    measure("formatted after (prepared hit)", |_| {
        shared.formatted(&mut canvas, value, r, format, [255; 4]);
        black_box(&canvas.pixmap);
    });
    // Two changing-label renderers see exactly the same strings. The working
    // set exceeds the 64-layout budget, so every measured draw must shape.
    measure("formatted before (changing labels)", |i| {
        let value = std::format!("Frame {i}: USB · Wi-Fi — İstanbul 60 fps\nDecode 1.2 / 2.3 ms");
        text::with_text(|system| {
            legacy_formatted(system, &mut canvas, &value, r, format, [255; 4])
        });
    });
    measure("formatted after (changing labels)", |i| {
        let value = std::format!("Frame {i}: USB · Wi-Fi — İstanbul 60 fps\nDecode 1.2 / 2.3 ms");
        shared.formatted(&mut canvas, &value, r, format, [255; 4]);
    });
    measure("canvas before (shape+raster+blend)", |_| {
        text::with_text(|system| {
            legacy_canvas(
                system,
                &mut canvas,
                value,
                r,
                format.size,
                [255; 4],
                false,
                false,
            )
        });
    });
    measure("canvas after (prepared hit)", |_| {
        canvas.text(value, r, format.size, [255; 4], false, false);
    });
    let mut stats = Text::independent();
    measure("present stats after (changing counters)", |i| {
        let value = std::format!("{i} fps · 1290×2796 · 8.2 ms\nDecode 1.2 / 2.3 ms");
        stats.formatted(&mut canvas, &value, r, format, [255; 4]);
    });
}
