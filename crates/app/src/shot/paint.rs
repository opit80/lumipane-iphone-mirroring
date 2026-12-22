//! The preview and export use the same Direct2D strokes.

use anyhow::{Context, Result, bail};
use windows::{Win32::{Graphics::{
    Direct2D::{Common::*, *},
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Imaging::{CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapCacheOnLoad, WICRect},
}, System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance}}};
use windows_numerics::Vector2;
use super::model::{Area, Edit, Point, Stroke, Tool, arrow_head};

pub struct Image { pub width: u32, pub height: u32, pub bgra: Vec<u8> }

impl Image {
    pub fn decode(png: &[u8]) -> Result<Self> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info()?;
        let (w, h) = (reader.info().width, reader.info().height);
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 { bail!("invalid screenshot size"); }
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
            let flatten = |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
            bgra.extend_from_slice(&[flatten(b), flatten(g), flatten(r), 255]);
        }
        Ok(Self { width: w, height: h, bgra })
    }

    pub fn png(&self) -> Result<Vec<u8>> {
        let mut rgba = self.bgra.clone();
        for p in rgba.as_chunks_mut::<4>().0 { p.swap(0, 2); }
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

pub fn color(rgb: [u8; 3], a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: rgb[0] as f32 / 255.0, g: rgb[1] as f32 / 255.0, b: rgb[2] as f32 / 255.0, a }
}
pub fn rect(a: Area) -> D2D_RECT_F { D2D_RECT_F { left: a.left, top: a.top, right: a.right, bottom: a.bottom } }
fn point(p: Point) -> Vector2 { Vector2 { X: p.x, Y: p.y } }

pub fn bitmap(rt: &ID2D1RenderTarget, image: &Image) -> Result<ID2D1Bitmap> {
    Ok(unsafe { rt.CreateBitmap(D2D_SIZE_U { width: image.width, height: image.height }, Some(image.bgra.as_ptr().cast()), image.width * 4,
        &D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE }, dpiX: 96.0, dpiY: 96.0 })? })
}

pub fn strokes(rt: &ID2D1RenderTarget, factory: &ID2D1Factory, edits: &[Stroke]) -> Result<()> {
    unsafe {
        let style = factory.CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES { startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND, dashCap: D2D1_CAP_STYLE_ROUND, lineJoin: D2D1_LINE_JOIN_ROUND, ..Default::default() }, None)?;
        for s in edits {
            let Some(&a) = s.points.first() else { continue; };
            let b = *s.points.last().context("empty stroke")?;
            let brush = rt.CreateSolidColorBrush(&color(s.color, if s.tool == Tool::Highlight { 0.32 } else { 1.0 }), None)?;
            let width = if s.tool == Tool::Highlight { s.width * 6.0 } else { s.width };
            match s.tool {
                Tool::Crop => {},
                Tool::Box => rt.DrawRectangle(&rect(Area { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }), &brush, width, &style),
                Tool::Line | Tool::Arrow => {
                    rt.DrawLine(point(a), point(b), &brush, width, &style);
                    if s.tool == Tool::Arrow && let Some([l, r]) = arrow_head(a, b, width) {
                        rt.DrawLine(point(l), point(b), &brush, width, &style);
                        rt.DrawLine(point(r), point(b), &brush, width, &style);
                    }
                },
                Tool::Pen | Tool::Highlight => {
                    if s.points.len() == 1 || s.points.iter().all(|&p| p == a) {
                        rt.FillEllipse(&D2D1_ELLIPSE { point: point(a), radiusX: width / 2.0, radiusY: width / 2.0 }, &brush);
                    } else {
                        let path = factory.CreatePathGeometry()?;
                        let sink = path.Open()?;
                        sink.BeginFigure(point(a), D2D1_FIGURE_BEGIN_HOLLOW);
                        let points: Vec<_> = s.points[1..].iter().copied().map(point).collect();
                        sink.AddLines(&points);
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        sink.Close()?;
                        rt.DrawGeometry(&path, &brush, width, &style);
                    }
                },
            }
        }
    }
    Ok(())
}

pub fn export(factory: &ID2D1Factory, image: &Image, edit: &Edit) -> Result<Image> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let output = wic.CreateBitmap(image.width, image.height, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let rt = factory.CreateWicBitmapRenderTarget(&output, &D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0, dpiY: 96.0, ..Default::default()
        })?;
        let base = bitmap(&rt, image)?;
        rt.BeginDraw();
        rt.DrawBitmap(&base, None, 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
        let result = strokes(&rt, factory, &edit.strokes);
        rt.EndDraw(None, None)?;
        result?;
        let c = edit.crop;
        let (width, height) = ((c.right - c.left) as u32, (c.bottom - c.top) as u32);
        let area = WICRect { X: c.left as i32, Y: c.top as i32, Width: width as i32, Height: height as i32 };
        let mut bgra = vec![0; width as usize * height as usize * 4];
        output.CopyPixels(&area, width * 4, &mut bgra)?;
        Ok(Image { width, height, bgra })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_round_trip_keeps_channels_and_dimensions() {
        let image = Image { width: 1, height: 2, bgra: vec![20, 40, 200, 255, 90, 50, 10, 255] };
        let decoded = Image::decode(&image.png().unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (1, 2)); assert_eq!(decoded.bgra, image.bgra);
    }
    #[test]
    fn full_resolution_export_crops_and_composites_the_same_strokes() {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            {
                let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
                let image = Image { width: 100, height: 100, bgra: vec![255; 100 * 100 * 4] };
                let edit = Edit { crop: Area { left: 20.0, top: 30.0, right: 80.0, bottom: 70.0 },
                    strokes: vec![Stroke { tool: Tool::Highlight, points: vec![Point { x: 25.0, y: 50.0 }, Point { x: 75.0, y: 50.0 }], color: [255, 0, 0], width: 4.0 }] };
                let out = export(&factory, &image, &edit).unwrap();
                assert_eq!((out.width, out.height), (60, 40));
                let center = (20 * 60 + 30) * 4;
                assert!((165..=180).contains(&out.bgra[center]), "translucent highlight");
                assert_eq!(&out.bgra[center + 2..center + 4], &[255, 255]);
                assert_eq!(&out.bgra[..4], &[255; 4], "unmarked corner stays original");
            }
            CoUninitialize();
        }
    }

    #[test]
    fn all_drawing_tools_change_pixels_and_keep_export_opaque() {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            {
                let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
                let image = Image { width: 64, height: 64, bgra: vec![255; 64 * 64 * 4] };
                for tool in [Tool::Pen, Tool::Line, Tool::Arrow, Tool::Box, Tool::Highlight] {
                    let edit = Edit { crop: Area::full(64, 64), strokes: vec![Stroke { tool, color: [255, 0, 0], width: 4.0,
                        points: vec![Point { x: 15.0, y: 15.0 }, Point { x: 45.0, y: 45.0 }] }] };
                    let out = export(&factory, &image, &edit).unwrap();
                    assert!(out.bgra.as_chunks::<4>().0.iter().any(|p| p[0] < 250), "{tool:?} paints pixels");
                    assert!(out.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "{tool:?} preserves alpha");
                }
            }
            CoUninitialize();
        }
    }
}
