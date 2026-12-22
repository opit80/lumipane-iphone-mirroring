//! Window chrome drawn over the picture with Direct2D/DirectWrite: the status
//! page shown when there is no video (and the iPhone picker), the file drop
//! target, transfer messages and the stats overlay. The hover bar is a window
//! of its own (bar.rs). Same D3D11 device and lock
//! as the video draw; only drawn when something is visible.

use anyhow::Result;
use input::geom::Rect;
use windows::{
    Win32::Graphics::{
        Direct2D::{
            Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
            D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
            D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_OPTIONS,
            D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Bitmap1,
            ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush,
        },
        Direct3D11::ID3D11Device,
        DirectWrite::{
            DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
            DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
            IDWriteTextFormat, IDWriteTextLayout,
        },
        Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice, IDXGISurface, IDXGISwapChain2},
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, w},
};

use crate::{
    layout::Control,
    onboarding::{STEPS, StepState, Welcome},
    theme::Theme,
};

/// The logo and its mark, for [dark, light] pages.
const LOGO: [&[u8]; 2] = [include_bytes!("../assets/logo-dark.png"), include_bytes!("../assets/logo-light.png")];
const MARK: [&[u8]; 2] = [include_bytes!("../assets/mark-dark.png"), include_bytes!("../assets/mark-light.png")];

/// A PNG (8-bit RGBA) as a Direct2D bitmap.
fn picture(ctx: &ID2D1DeviceContext, png_bytes: &[u8]) -> Result<ID2D1Bitmap1> {
    let mut reader = png::Decoder::new(png_bytes).read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    anyhow::ensure!(info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight, "logo pictures are RGBA");
    // Direct2D wants premultiplied BGRA.
    for px in buf.as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
        (px[0], px[1], px[2]) = (pm(px[2]), pm(px[1]), pm(px[0]));
    }
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    };
    let size = D2D_SIZE_U { width: info.width, height: info.height };
    Ok(unsafe { ctx.CreateBitmap(size, Some(buf.as_ptr().cast()), info.line_size as u32, &props)? })
}

/// One frame's worth of chrome.
pub struct UiFrame<'a> {
    pub theme: &'static Theme,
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
        self.status.is_none() && self.stats.is_none() && !self.drop_hover && self.toast.is_none() && self.display.is_none()
    }
}

/// How small text on a page may get to fit a small window, step by step.
const SHRINK: [f64; 5] = [1.0, 0.94, 0.88, 0.82, 0.76];

/// Text laid out for a width: how big it came out, ready to draw.
struct Para {
    layout: IDWriteTextLayout,
    w: f64,
    h: f64,
    lines: u32,
}

/// How much of the welcome page shows, for the room there is: first the
/// other steps lose their explanations, then the logo goes, then the other
/// steps; the text shrinks in between.
#[derive(Clone, Copy)]
struct Fold {
    logo: bool,
    details: bool,
    /// The steps the user isn't on.
    others: bool,
    /// The text's size.
    k: f64,
}

/// What stands above a page's title.
#[derive(Clone, Copy)]
enum Head {
    /// Lumipane's mark.
    Mark,
    Icon(&'static str),
}

/// A piece of a centred page: text, its format and colour, and the space
/// above it (logical px).
type Line<'a> = (&'a str, &'a IDWriteTextFormat, D2D1_COLOR_F, f64);

pub struct Ui {
    dw: IDWriteFactory,
    ctx: ID2D1DeviceContext,
    mono: IDWriteTextFormat,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    icons: IDWriteTextFormat,
    big_icon: IDWriteTextFormat,
    heading: IDWriteTextFormat,
    step_title: IDWriteTextFormat,
    step_detail: IDWriteTextFormat,
    row_detail: IDWriteTextFormat,
    step_num: IDWriteTextFormat,
    step_icon: IDWriteTextFormat,
    chip: IDWriteTextFormat,
    toast: IDWriteTextFormat,
    brush: ID2D1SolidColorBrush,
    target: Option<ID2D1Bitmap1>,
    scale: f32,
    /// The logo and its mark, for [dark, light] pages.
    logo: [ID2D1Bitmap1; 2],
    mark: [ID2D1Bitmap1; 2],
    theme: &'static Theme,
}

// Segoe Fluent Icons / MDL2 code points.
const GLYPH_PHONE: &str = "\u{E8EA}";
const GLYPH_CHECK: &str = "\u{E73E}";
const GLYPH_PASTE: &str = "\u{E77F}";
const GLYPH_DISPLAY: &str = "\u{E7F4}";

fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

impl Ui {
    pub fn new(device: &ID3D11Device, scale: f32) -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&D2D1_FACTORY_OPTIONS::default()))?;
            let dxgi: IDXGIDevice = device.cast()?;
            let ctx = factory.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let icon_family = if has_family(&dw, "Segoe Fluent Icons") { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
            let fmt = |family: PCWSTR, weight: DWRITE_FONT_WEIGHT, size: f32| {
                dw.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * scale, w!("en-us"))
            };
            let mono = fmt(w!("Consolas"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.5)?;
            let title = fmt(w!("Segoe UI Variable Display"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 18.0)?;
            let body = fmt(w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_NORMAL, 13.0)?;
            let icons = fmt(icon_family, DWRITE_FONT_WEIGHT_NORMAL, 15.0)?;
            let big_icon = fmt(icon_family, DWRITE_FONT_WEIGHT_NORMAL, 44.0)?;
            let heading = fmt(w!("Segoe UI Variable Display"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 21.0)?;
            let step_title = fmt(w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.5)?;
            let step_detail = fmt(w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_NORMAL, 12.0)?;
            let row_detail = fmt(w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_NORMAL, 12.0)?;
            let step_num = fmt(w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.5)?;
            let step_icon = fmt(icon_family, DWRITE_FONT_WEIGHT_NORMAL, 11.0)?;
            let chip = fmt(w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0)?;
            let toast = fmt(w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_NORMAL, 12.5)?;
            // One line each, ending in "…" when there is no room.
            for f in [&chip, &row_detail] {
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                f.SetTrimming(&trim, &dw.CreateEllipsisTrimmingSign(f)?)?;
            }
            toast.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            toast.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            for f in [&title, &body, &icons, &big_icon, &heading, &step_num, &step_icon] {
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            for f in [&mono, &step_title, &step_detail] {
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            }
            body.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            let brush = ctx.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;
            let logo = [picture(&ctx, LOGO[0])?, picture(&ctx, LOGO[1])?];
            let mark = [picture(&ctx, MARK[0])?, picture(&ctx, MARK[1])?];
            Ok(Self {
                dw,
                ctx,
                mono,
                title,
                body,
                icons,
                big_icon,
                heading,
                step_title,
                step_detail,
                row_detail,
                step_num,
                step_icon,
                chip,
                toast,
                brush,
                target: None,
                scale,
                logo,
                mark,
                theme: Default::default(),
            })
        }
    }

    /// Must be called before the swapchain buffers are resized: the D2D
    /// target holds a reference to the back buffer.
    pub fn release_target(&mut self) {
        unsafe { self.ctx.SetTarget(None) };
        self.target = None;
    }

    pub fn draw(&mut self, sc: &IDXGISwapChain2, f: &UiFrame) -> Result<()> {
        unsafe {
            if self.target.is_none() {
                let surface: IDXGISurface = sc.GetBuffer(0)?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                };
                self.target = Some(self.ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))?);
            }
            if let Some(t) = &self.target {
                self.ctx.SetTarget(t);
            }
            self.theme = f.theme;
            self.ctx.BeginDraw();
            if f.status.is_some() || f.display.is_some() {
                self.page(f.view);
            }
            match (f.welcome, f.status) {
                _ if f.display.is_some() => self.display_page(f.view, f.display.unwrap_or_default(), f.hover == Some(Control::StopDisplay))?,
                (Some(w), Some((title, detail))) if !f.disconnected => self.welcome_page(f.view, w, title, detail)?,
                (_, Some(_)) if f.disconnected && !f.phones.is_empty() => self.picker_page(f.view, f.phones, f.hover)?,
                (_, Some((title, detail))) => {
                    self.status_page(f.view, title, detail, f.disconnected)?;
                    if f.disconnected {
                        self.connect_button(f.view, f.hover == Some(Control::Connect));
                    }
                }
                _ => {}
            }
            if f.drop_hover {
                self.drop_target(f.view)?;
            }
            if let Some(t) = f.toast {
                self.toast(f.view, t)?;
            }
            if let Some(text) = f.stats {
                self.stats(f.view, f.view.y, text);
            }
            self.ctx.EndDraw(None, None)?;
        }
        Ok(())
    }

    fn color(&self, c: D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) };
        &self.brush
    }

    fn text(&self, s: &str, format: &IDWriteTextFormat, r: Rect, c: D2D1_COLOR_F) {
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.ctx.DrawText(&wide, format, &rect(r), self.color(c), D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Lay `s` out in `w` px, its font at `k` of its size.
    fn para(&self, s: &str, format: &IDWriteTextFormat, w: f64, k: f64) -> Result<Para> {
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let layout = self.dw.CreateTextLayout(&wide, format, w.max(1.0) as f32, 10_000.0)?;
            layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            if k != 1.0 {
                layout.SetFontSize(format.GetFontSize() * k as f32, DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 })?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok(Para { layout, w: m.width as f64, h: m.height as f64, lines: m.lineCount })
        }
    }

    /// As [`Self::para`], smaller still if that keeps a title or an address
    /// on one line.
    fn one_line(&self, s: &str, format: &IDWriteTextFormat, w: f64, k: f64) -> Result<Para> {
        let p = self.para(s, format, w, k)?;
        if p.lines > 1 {
            for smaller in SHRINK.into_iter().filter(|x| *x < k) {
                let q = self.para(s, format, w, smaller)?;
                if q.lines == 1 {
                    return Ok(q);
                }
            }
        }
        Ok(p)
    }

    fn put(&self, p: &Para, x: f64, y: f64, c: D2D1_COLOR_F) {
        let origin = windows_numerics::Vector2 { X: x as f32, Y: y as f32 };
        unsafe { self.ctx.DrawTextLayout(origin, &p.layout, self.color(c), D2D1_DRAW_TEXT_OPTIONS_NONE) };
    }

    /// A centred page: `head`, then `lines` one under the other, their
    /// heights measured. The first line sits where every page's title does
    /// (42 % down) if all of it then ends above `bottom`; otherwise it moves
    /// up, loses the head, and in the end gets smaller.
    fn column(&self, view: Rect, head: Head, lines: &[Line], bottom: f64) -> Result<()> {
        let s = self.scale as f64;
        let w = view.w * 0.84;
        let x = view.x + (view.w - w) / 2.0;
        let top = view.y + (view.h * 0.05).max(14.0 * s);
        // The mark's picture is 1256 x 986.
        let (hw, hh) = match head {
            Head::Mark => (84.0 * s, 84.0 * s * 986.0 / 1256.0),
            Head::Icon(_) => (80.0 * s, 56.0 * s),
        };
        let head_h = hh + 20.0 * s;
        let mut fit = None;
        for k in SHRINK {
            let paras = lines
                .iter()
                .map(|l| if std::ptr::eq(l.1, &self.title) { self.one_line(l.0, l.1, w, k) } else { self.para(l.0, l.1, w, k) })
                .collect::<Result<Vec<_>>>()?;
            let h: f64 = paras.iter().zip(lines).map(|(p, l)| p.h + l.3 * s * k).sum();
            let room = bottom - top;
            let with_head = h + head_h <= room;
            let done = with_head || h <= room;
            fit = Some((paras, h, with_head, k));
            if done {
                break;
            }
        }
        let Some((paras, h, with_head, k)) = fit else { return Ok(()) };
        let above = if with_head { head_h } else { 0.0 };
        let mut y = (view.y + view.h * 0.42 - 6.0 * s).min(bottom - h).max(top + above);
        if with_head {
            let r = Rect { x: view.x + (view.w - hw) / 2.0, y: y - head_h, w: hw, h: hh };
            match head {
                Head::Mark => self.art(&self.mark, r),
                Head::Icon(glyph) => self.text(glyph, &self.big_icon, r, self.theme.accent_ink),
            }
        }
        for (p, l) in paras.iter().zip(lines) {
            y += l.3 * s * k;
            self.put(p, x, y, l.2);
            y += p.h;
        }
        Ok(())
    }

    /// Where a page's text ends: above its button, or near the view's end.
    fn text_bottom(&self, view: Rect, button: bool) -> f64 {
        let s = self.scale as f64;
        if button { crate::layout::connect_button(view, s).y - 14.0 * s } else { view.y + view.h - (view.h * 0.05).max(14.0 * s) }
    }

    /// The page behind everything shown instead of the phone's screen.
    fn page(&self, view: Rect) {
        let radius = crate::layout::corner_radius(view) as f32;
        unsafe {
            let rr = D2D1_ROUNDED_RECT { rect: rect(view), radiusX: radius, radiusY: radius };
            self.ctx.FillRoundedRectangle(&rr, self.color(self.theme.page));
        }
    }

    /// One of the logo's pictures, for the current theme.
    fn art(&self, pictures: &[ID2D1Bitmap1; 2], r: Rect) {
        let picture = &pictures[self.theme.light as usize];
        unsafe { self.ctx.DrawBitmap(picture, Some(&rect(r)), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None) };
    }

    /// Disconnected, with iPhones to choose from: one row each.
    fn picker_page(&self, view: Rect, phones: &[device::phones::Phone], hover: Option<Control>) -> Result<()> {
        let s = self.scale as f64;
        let t = self.theme;
        let top = crate::layout::picker_top(view, s);
        // Title and hint, small enough to end above the rows.
        let w = view.w - 36.0 * s;
        for k in SHRINK {
            let title = self.one_line("Choose an iPhone", &self.heading, w, k)?;
            let hint = self.para("Lumipane is disconnected. Click the iPhone to mirror.", &self.body, w, k)?;
            let h = title.h + 6.0 * s + hint.h;
            if h <= (crate::layout::PICKER_HEADER - 12.0) * s || k == SHRINK[SHRINK.len() - 1] {
                self.put(&title, view.x + 18.0 * s, top, t.text);
                self.put(&hint, view.x + 18.0 * s, top + title.h + 6.0 * s, t.text_soft);
                break;
            }
        }
        for (i, (row, forget)) in crate::layout::picker_rows(view, s, phones.len()).into_iter().enumerate() {
            let p = &phones[i];
            let over_row = hover == Some(Control::Phone(i));
            let over_forget = hover == Some(Control::Forget(i));
            unsafe {
                let rr = D2D1_ROUNDED_RECT { rect: rect(row), radiusX: (14.0 * s) as f32, radiusY: (14.0 * s) as f32 };
                self.ctx.FillRoundedRectangle(&rr, self.color(if over_row { t.row_hover } else { t.row }));
                if over_row {
                    self.ctx.DrawRoundedRectangle(&rr, self.color(t.accent_ink), (1.5 * s) as f32, None);
                }
            }
            // A narrow row keeps the name and how it is connected.
            let end = if p.remembered { forget.x } else { row.x + row.w - 8.0 * s };
            let narrow = end - row.x < 210.0 * s;
            let text_x = if narrow { row.x + 14.0 * s } else { row.x + 52.0 * s };
            if !narrow {
                self.text(GLYPH_PHONE, &self.icons, Rect { x: row.x + 10.0 * s, y: row.y, w: 34.0 * s, h: row.h }, t.accent_ink);
            }
            let text_w = end - text_x - 4.0 * s;
            self.text(&p.name, &self.chip, Rect { x: text_x, y: row.y + 9.0 * s, w: text_w, h: 22.0 * s }, t.text);
            let how = match (p.usb, narrow) {
                (true, _) => "Plugged in",
                (false, false) => "Wi-Fi, when nearby",
                (false, true) => "Wi-Fi",
            };
            let detail = if p.ios_version.is_empty() || narrow { how.to_string() } else { format!("iOS {} · {how}", p.ios_version) };
            let dot = Rect { x: text_x, y: row.y + 33.0 * s, w: 8.0 * s, h: 8.0 * s };
            if p.usb {
                let e = D2D1_ELLIPSE {
                    point: windows_numerics::Vector2 { X: (dot.x + dot.w / 2.0) as f32, Y: (dot.y + dot.h / 2.0) as f32 },
                    radiusX: (dot.w / 2.0) as f32,
                    radiusY: (dot.h / 2.0) as f32,
                };
                unsafe { self.ctx.FillEllipse(&e, self.color(rgba(0.20, 0.78, 0.35, 1.0))) };
            }
            let dx = if p.usb { 13.0 * s } else { 0.0 };
            self.text(&detail, &self.row_detail, Rect { x: text_x + dx, y: row.y + 28.0 * s, w: text_w - dx, h: 18.0 * s }, t.text_soft);
            if p.remembered {
                if over_forget {
                    unsafe {
                        let rr = D2D1_ROUNDED_RECT { rect: rect(forget), radiusX: (8.0 * s) as f32, radiusY: (8.0 * s) as f32 };
                        self.ctx.FillRoundedRectangle(&rr, self.color(rgba(0.90, 0.25, 0.25, 0.16)));
                    }
                }
                let c = if over_forget { rgba(0.85, 0.27, 0.25, 1.0) } else { t.text_soft };
                let word = self.one_line("Forget", &self.toast, forget.w, 1.0)?;
                self.put(&word, forget.x, forget.y + (forget.h - word.h) / 2.0, c);
            }
        }
        Ok(())
    }

    /// Connect again, on the disconnected page.
    fn connect_button(&self, view: Rect, hover: bool) {
        self.page_button(view, "Connect", self.theme.accent, self.theme.on_accent, hover);
    }

    /// The pill button under a page's text.
    fn page_button(&self, view: Rect, label: &str, fill: D2D1_COLOR_F, ink: D2D1_COLOR_F, hover: bool) {
        let rc = crate::layout::connect_button(view, self.scale as f64);
        unsafe {
            let rr = D2D1_ROUNDED_RECT { rect: rect(rc), radiusX: (rc.h / 2.0) as f32, radiusY: (rc.h / 2.0) as f32 };
            let c = D2D1_COLOR_F { a: if hover { 1.0 } else { 0.9 }, ..fill };
            self.ctx.FillRoundedRectangle(&rr, self.color(c));
        }
        self.text(label, &self.title, Rect { y: rc.y - 1.0, ..rc }, ink);
    }

    /// The iPad is a display: where to point its Safari, and Stop. (Once
    /// the iPad shows the screen this window is hidden.)
    fn display_page(&self, view: Rect, url: &str, hover: bool) -> Result<()> {
        let t = self.theme;
        let lines = [
            ("Your iPad is a display", &self.title, t.text, 0.0),
            ("On the iPad, open Safari and go to", &self.body, t.text_soft, 12.0),
            (url, &self.title, t.accent_ink, 4.0),
            (
                "then tap Start. Share › Add to Home Screen makes it one tap next time. This window steps aside once the iPad shows your screen.",
                &self.body,
                t.text_soft,
                8.0,
            ),
        ];
        self.column(view, Head::Icon(GLYPH_DISPLAY), &lines, self.text_bottom(view, true))?;
        self.page_button(view, "Stop", rgba(0.80, 0.25, 0.24, 1.0), rgba(1.0, 1.0, 1.0, 1.0), hover);
        Ok(())
    }

    /// Files from the PC are over the window: say what dropping does.
    fn drop_target(&self, view: Rect) -> Result<()> {
        let s = self.scale as f64;
        let t = self.theme;
        let radius = crate::layout::corner_radius(view) as f32;
        unsafe {
            let rr = D2D1_ROUNDED_RECT { rect: rect(view), radiusX: radius, radiusY: radius };
            self.ctx.FillRoundedRectangle(&rr, self.color(t.drop_scrim));
            self.ctx.DrawRoundedRectangle(&rr, self.color(t.accent_ink), (3.0 * s) as f32, None);
        }
        let lines = [
            ("Drop to paste on iPhone", &self.title, t.text, 0.0),
            ("It goes into the app that is open, as if you pressed ⌘V there: a chat, a note, a Files folder.", &self.body, t.text_soft, 10.0),
        ];
        self.column(view, Head::Icon(GLYPH_PASTE), &lines, self.text_bottom(view, false))
    }

    /// Transfer messages, in a pill near the bottom of the screen: as wide
    /// as the words, on two lines when they don't fit on one.
    fn toast(&self, view: Rect, text: &str) -> Result<()> {
        let s = self.scale as f64;
        let (pad_x, pad_y) = (16.0 * s, 8.0 * s);
        let most = (view.w * 0.88).min(360.0 * s) - 2.0 * pad_x;
        let mut p = self.para(text, &self.toast, most, 1.0)?;
        for k in &SHRINK[1..] {
            if p.lines <= 2 {
                break;
            }
            p = self.para(text, &self.toast, most, *k)?;
        }
        // Two lines of about the same length, not one word left over.
        let mut laid = most;
        if p.lines == 2 {
            for part in [0.52, 0.6, 0.68, 0.76, 0.84, 0.92] {
                let q = self.para(text, &self.toast, most * part, 1.0)?;
                if q.lines == 2 {
                    (p, laid) = (q, most * part);
                    break;
                }
            }
        }
        let (w, h) = (p.w.ceil() + 2.0 * pad_x, (p.h + 2.0 * pad_y).max(34.0 * s));
        let r = Rect { x: view.x + (view.w - w) / 2.0, y: view.y + view.h - h - 44.0 * s, w, h };
        let radius = 17.0 * s;
        unsafe {
            let rr = D2D1_ROUNDED_RECT { rect: rect(r), radiusX: radius as f32, radiusY: radius as f32 };
            self.ctx.FillRoundedRectangle(&rr, self.color(self.theme.toast));
        }
        // The words are centred in the width they were laid out in.
        self.put(&p, view.x + (view.w - laid) / 2.0, r.y + (h - p.h) / 2.0, self.theme.on_toast);
        Ok(())
    }

    fn status_page(&self, view: Rect, title: &str, detail: &str, button: bool) -> Result<()> {
        let t = self.theme;
        let lines = [(title, &self.title, t.text, 0.0), (detail, &self.body, t.text_soft, 8.0)];
        self.column(view, Head::Mark, &lines, self.text_bottom(view, button))
    }

    /// First run: what Lumipane is, and a live checklist of how to connect.
    /// The step the user is on says what is happening now. Short of room, it
    /// folds up: see [`Fold`].
    fn welcome_page(&self, view: Rect, w: &Welcome, now_title: &str, now_detail: &str) -> Result<()> {
        let s = self.scale as f64;
        // The last step has no title of its own for what goes on.
        let now = match (w.active, now_detail) {
            (3, "") => now_title.to_string(),
            (3, d) => format!("{now_title} {d}"),
            (_, d) => d.to_string(),
        };
        let edge = 14.0 * s;
        let bottom = view.y + view.h - (view.h * 0.04).max(edge);
        let room = bottom - view.y - edge;
        let full = Fold { logo: true, details: true, others: true, k: 1.0 };
        let no_details = Fold { details: false, ..full };
        let no_logo = Fold { logo: false, ..no_details };
        let mut tries = vec![full, no_details, Fold { k: 0.94, ..no_details }, Fold { k: 0.88, ..no_details }];
        tries.extend(SHRINK.map(|k| Fold { k, ..no_logo }));
        tries.extend(SHRINK.map(|k| Fold { k, others: false, ..no_logo }));
        let mut chosen = (full, 0.0);
        for fold in tries {
            chosen = (fold, self.welcome_steps(view, w, &now, 0.0, fold, false)?);
            if chosen.1 <= room {
                break;
            }
        }
        let y = (view.y + view.h * 0.09).min(bottom - chosen.1).max(view.y + edge);
        self.welcome_steps(view, w, &now, y, chosen.0, true)?;
        Ok(())
    }

    /// Lay the welcome page out from `y`; returns where it ends.
    fn welcome_steps(&self, view: Rect, w: &Welcome, now: &str, mut y: f64, fold: Fold, draw: bool) -> Result<f64> {
        let s = self.scale as f64;
        let t = self.theme;
        let k = fold.k;
        let pad = (26.0 * s).min(view.w * 0.075);
        let x = view.x + pad;
        let width = view.w - 2.0 * pad;
        if fold.logo {
            // The logo's picture is 2003 x 493.
            let lw = (230.0 * s).min(width * 0.82);
            let lh = lw * 493.0 / 2003.0;
            if draw {
                self.art(&self.logo, Rect { x: view.x + (view.w - lw) / 2.0, y, w: lw, h: lh });
            }
            y += lh + 20.0 * s;
        }
        for (text, format, c, gap) in [
            ("Welcome to Lumipane", &self.heading, t.text, 4.0),
            ("See and control your iPhone from this PC.", &self.body, t.text_soft, 24.0),
        ] {
            let p = if gap < 10.0 { self.one_line(text, format, width, k)? } else { self.para(text, format, width, k)? };
            if draw {
                self.put(&p, x, y, c);
            }
            y += p.h + gap * s * k;
        }

        let circle = 22.0 * s;
        let text_x = x + circle + 12.0 * s;
        let text_w = width - circle - 12.0 * s;
        for (i, (state, (title, detail))) in w.states().iter().zip(STEPS).enumerate() {
            if !fold.others && *state != StepState::Active {
                continue;
            }
            let title = self.para(title, &self.step_title, text_w, k)?;
            let detail = match state {
                StepState::Active if !now.is_empty() => now,
                _ => detail,
            };
            let detail = (fold.details || *state == StepState::Active).then(|| self.para(detail, &self.step_detail, text_w, k)).transpose()?;
            if draw {
                let c = Rect { x, y, w: circle, h: circle };
                let e = D2D1_ELLIPSE {
                    point: windows_numerics::Vector2 { X: (c.x + circle / 2.0) as f32, Y: (c.y + circle / 2.0) as f32 },
                    radiusX: (circle / 2.0) as f32,
                    radiusY: (circle / 2.0) as f32,
                };
                let (title_col, detail_col) = match state {
                    StepState::Done => {
                        unsafe { self.ctx.FillEllipse(&e, self.color(t.done)) };
                        self.text(GLYPH_CHECK, &self.step_icon, c, t.on_done);
                        (t.text_soft, t.text_faint)
                    }
                    StepState::Active => {
                        unsafe { self.ctx.FillEllipse(&e, self.color(t.accent)) };
                        self.text(&(i + 1).to_string(), &self.step_num, c, t.on_accent);
                        (t.text, t.text_soft)
                    }
                    StepState::Pending => {
                        unsafe { self.ctx.DrawEllipse(&e, self.color(t.outline), (1.5 * s) as f32, None) };
                        self.text(&(i + 1).to_string(), &self.step_num, c, t.text_faint);
                        (t.text_soft, t.text_faint)
                    }
                };
                self.put(&title, text_x, y + 1.0 * s, title_col);
                if let Some(d) = &detail {
                    self.put(d, text_x, y + title.h + 3.0 * s, detail_col);
                }
            }
            let h = title.h + detail.map_or(0.0, |d| d.h + 3.0 * s);
            y += h.max(circle) + if i + 1 < STEPS.len() { 16.0 * s * k } else { 0.0 };
        }
        Ok(y)
    }

    /// The latency overlay: always light on dark, over the picture.
    fn stats(&self, view: Rect, top: f64, text: &str) {
        let s = self.scale as f64;
        let lines = text.lines().count().max(1) as f64;
        let pad = 6.0 * s;
        let r = Rect { x: view.x, y: top, w: (380.0 * s).min(view.w), h: lines * 15.0 * s + 2.0 * pad };
        unsafe { self.ctx.FillRectangle(&rect(r), self.color(rgba(0.08, 0.09, 0.11, 0.78))) };
        let inner = Rect { x: r.x + pad, y: r.y + pad, w: r.w - 2.0 * pad, h: r.h - pad };
        self.text(text, &self.mono, inner, rgba(0.82, 0.93, 0.96, 1.0));
    }
}

fn rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x as f32, top: r.y as f32, right: (r.x + r.w) as f32, bottom: (r.y + r.h) as f32 }
}

fn has_family(dw: &IDWriteFactory, name: &str) -> bool {
    unsafe {
        let mut coll = None;
        if dw.GetSystemFontCollection(&mut coll, false).is_err() {
            return false;
        }
        let Some(coll) = coll else { return false };
        let (mut index, mut exists) = (0u32, BOOL(0));
        coll.FindFamilyName(&HSTRING::from(name), &mut index, &mut exists).is_ok() && exists.as_bool()
    }
}
