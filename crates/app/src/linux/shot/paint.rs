//! Preview and full-resolution export share the same tiny-skia stroke renderer.
use super::model::{Area, Edit, Point, Stroke, Tool, arrow_head};
use anyhow::{Result, bail, ensure};
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke as SkStroke,
    Transform,
};

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Image {
    pub fn decode(png: &[u8]) -> Result<Self> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info()?;
        let (w, h) = (reader.info().width, reader.info().height);
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 {
            bail!("invalid screenshot size");
        }
        let mut data = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut data)?;
        let mut bgra = Vec::with_capacity(w as usize * h as usize * 4);
        let channels = info.color_type.samples();
        for px in data[..info.buffer_size()].chunks_exact(channels) {
            let (r, g, b, a) = match info.color_type {
                png::ColorType::Rgb => (px[0], px[1], px[2], 255),
                png::ColorType::Rgba => (px[0], px[1], px[2], px[3]),
                png::ColorType::Grayscale => (px[0], px[0], px[0], 255),
                png::ColorType::GrayscaleAlpha => (px[0], px[0], px[0], px[1]),
                _ => bail!("unsupported screenshot pixels"),
            };
            // Screenshots are opaque; flatten any alpha onto the canvas.
            let flatten =
                |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
            bgra.extend_from_slice(&[flatten(b), flatten(g), flatten(r), 255]);
        }
        Ok(Self {
            width: w,
            height: h,
            bgra,
        })
    }

    pub fn png(&self) -> Result<Vec<u8>> {
        let mut rgba = self.bgra.clone();
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            encoder.write_header()?.write_image_data(&rgba)?;
        }
        Ok(png)
    }
}

/// Screenshots are opaque, so BGRA -> RGBA needs no alpha conversion.
pub fn bitmap(image: &Image) -> Result<Pixmap> {
    ensure!(
        image.width > 0
            && image.height > 0
            && u64::from(image.width) * u64::from(image.height) <= 32_000_000,
        "invalid screenshot size"
    );
    let mut out = Pixmap::new(image.width, image.height)
        .ok_or_else(|| anyhow::anyhow!("allocate screenshot bitmap"))?;
    ensure!(
        out.data().len() == image.bgra.len(),
        "invalid screenshot pixels"
    );
    for (dst, src) in out
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(image.bgra.as_chunks::<4>().0.iter())
    {
        dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
    }
    Ok(out)
}

pub fn fill(out: &mut Pixmap, area: Area, rgb: [u8; 3], alpha: f32, transform: Transform) {
    // Zero-area strips (a crop touching the image edge) have nothing to fill.
    let Some(rect) =
        tiny_skia::NonZeroRect::from_ltrb(area.left, area.top, area.right, area.bottom)
    else {
        return;
    };
    let rect = rect.to_rect();
    let mut paint = Paint::default();
    paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], (alpha * 255.0).round() as u8);
    out.fill_rect(rect, &paint, transform, None);
}

pub fn outline(out: &mut Pixmap, area: Area, rgb: [u8; 3], width: f32, transform: Transform) {
    let Some(rect) = tiny_skia::Rect::from_ltrb(area.left, area.top, area.right, area.bottom)
    else {
        return;
    };
    let path = PathBuilder::from_rect(rect);
    let mut paint = Paint::default();
    paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
    out.stroke_path(
        &path,
        &paint,
        &SkStroke {
            width,
            ..Default::default()
        },
        transform,
        None,
    );
}

pub fn strokes(out: &mut Pixmap, edits: &[Stroke], transform: Transform) {
    for s in edits {
        let Some(&a) = s.points.first() else {
            continue;
        };
        let b = *s.points.last().unwrap();
        let width = if s.tool == Tool::Highlight {
            s.width * 6.0
        } else {
            s.width
        };
        let mut paint = Paint::default();
        paint.set_color_rgba8(
            s.color[0],
            s.color[1],
            s.color[2],
            if s.tool == Tool::Highlight { 82 } else { 255 },
        );
        let style = SkStroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        let mut path = PathBuilder::new();
        match s.tool {
            Tool::Crop => continue,
            Tool::Box => {
                path.move_to(a.x.min(b.x), a.y.min(b.y));
                path.line_to(a.x.max(b.x), a.y.min(b.y));
                path.line_to(a.x.max(b.x), a.y.max(b.y));
                path.line_to(a.x.min(b.x), a.y.max(b.y));
                path.close();
            }
            Tool::Line | Tool::Arrow => {
                // Separate paths retain the round caps and compositing of D2D DrawLine.
                draw_line(out, a, b, &paint, &style, transform);
                if s.tool == Tool::Arrow
                    && let Some([l, r]) = arrow_head(a, b, width)
                {
                    draw_line(out, l, b, &paint, &style, transform);
                    draw_line(out, r, b, &paint, &style, transform);
                }
                continue;
            }
            Tool::Pen | Tool::Highlight => {
                if s.points.iter().all(|&p| p == a) {
                    if let Some(circle) = PathBuilder::from_circle(a.x, a.y, width / 2.0) {
                        out.fill_path(&circle, &paint, FillRule::Winding, transform, None);
                    }
                    continue;
                }
                path.move_to(a.x, a.y);
                for p in &s.points[1..] {
                    path.line_to(p.x, p.y);
                }
            }
        }
        if let Some(path) = path.finish() {
            out.stroke_path(&path, &paint, &style, transform, None);
        }
    }
}

fn draw_line(
    out: &mut Pixmap,
    a: Point,
    b: Point,
    paint: &Paint<'_>,
    style: &SkStroke,
    transform: Transform,
) {
    let mut path = PathBuilder::new();
    path.move_to(a.x, a.y);
    path.line_to(b.x, b.y);
    if let Some(path) = path.finish() {
        out.stroke_path(&path, paint, style, transform, None);
    }
}

pub fn preview(out: &mut Pixmap, base: &Pixmap, edits: &[Stroke], transform: Transform) {
    out.draw_pixmap(
        0,
        0,
        base.as_ref(),
        &PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        },
        transform,
        None,
    );
    strokes(out, edits, transform);
}

pub fn export(image: &Image, edit: &Edit) -> Result<Image> {
    let mut out = bitmap(image)?;
    strokes(&mut out, &edit.strokes, Transform::identity());
    let c = edit.crop;
    ensure!(
        c.left >= 0.0
            && c.top >= 0.0
            && c.right <= image.width as f32
            && c.bottom <= image.height as f32
            && c.right > c.left
            && c.bottom > c.top,
        "invalid screenshot crop"
    );
    let (width, height) = ((c.right - c.left) as u32, (c.bottom - c.top) as u32);
    ensure!(width > 0 && height > 0, "empty screenshot crop");
    let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
    for y in c.top as u32..c.top as u32 + height {
        let offset = (y as usize * image.width as usize + c.left as usize) * 4;
        for p in out.data()[offset..offset + width as usize * 4]
            .as_chunks::<4>()
            .0
        {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    Ok(Image {
        width,
        height,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_round_trip_keeps_channels_and_dimensions() {
        let image = Image {
            width: 1,
            height: 2,
            bgra: vec![20, 40, 200, 255, 90, 50, 10, 255],
        };
        let decoded = Image::decode(&image.png().unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (1, 2));
        assert_eq!(decoded.bgra, image.bgra);
    }
    #[test]
    fn export_crops_translucent_highlight_at_full_resolution() {
        let image = Image {
            width: 100,
            height: 100,
            bgra: vec![255; 100 * 100 * 4],
        };
        let edit = Edit {
            crop: Area {
                left: 20.0,
                top: 30.0,
                right: 80.0,
                bottom: 70.0,
            },
            strokes: vec![Stroke {
                tool: Tool::Highlight,
                points: vec![Point { x: 25.0, y: 50.0 }, Point { x: 75.0, y: 50.0 }],
                color: [255, 0, 0],
                width: 4.0,
            }],
        };
        let out = export(&image, &edit).unwrap();
        assert_eq!((out.width, out.height), (60, 40));
        let center = (20 * 60 + 30) * 4;
        assert!((165..=180).contains(&out.bgra[center]));
        assert_eq!(&out.bgra[center + 2..center + 4], &[255, 255]);
        assert_eq!(&out.bgra[..4], &[255; 4]);
    }
    #[test]
    fn all_tools_match_preview_and_export_and_keep_alpha() {
        let image = Image {
            width: 64,
            height: 64,
            bgra: vec![255; 64 * 64 * 4],
        };
        for tool in [
            Tool::Pen,
            Tool::Line,
            Tool::Arrow,
            Tool::Box,
            Tool::Highlight,
        ] {
            for points in [
                vec![Point { x: 15.0, y: 15.0 }, Point { x: 45.0, y: 45.0 }],
                vec![Point { x: 25.0, y: 25.0 }],
            ] {
                let edit = Edit {
                    crop: Area::full(64, 64),
                    strokes: vec![Stroke {
                        tool,
                        color: [255, 0, 0],
                        width: 4.0,
                        points,
                    }],
                };
                let out = export(&image, &edit).unwrap();
                if !matches!(tool, Tool::Line | Tool::Arrow | Tool::Box)
                    || edit.strokes[0].points.len() > 1
                {
                    assert!(
                        out.bgra.as_chunks::<4>().0.iter().any(|p| p[0] < 250),
                        "{tool:?}"
                    );
                }
                assert!(out.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
                let base = bitmap(&image).unwrap();
                let mut screen = Pixmap::new(64, 64).unwrap();
                preview(&mut screen, &base, &edit.strokes, Transform::identity());
                assert_eq!(screen.data(), bitmap(&out).unwrap().data());
            }
        }
    }
    #[test]
    fn transparent_png_flattens_on_white() {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[200, 100, 0, 0])
                .unwrap();
        }
        assert_eq!(Image::decode(&bytes).unwrap().bgra, vec![255; 4]);
    }
}
