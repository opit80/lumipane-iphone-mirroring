//! An independent Win32 message loop, with no video device or context lock.

use std::{cell::{Cell, RefCell}, collections::VecDeque, path::PathBuf, sync::{Arc, atomic::Ordering}};
use anyhow::Result;
use windows::{core::{HSTRING, w}, Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::{Direct2D::{Common::*, *}, DirectWrite::*, Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
        Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT}},
    System::{Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree}, LibraryLoader::GetModuleHandleW},
    UI::{Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL},
        Shell::{Common::COMDLG_FILTERSPEC, FileSaveDialog, IFileSaveDialog, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, SIGDN_FILESYSPATH},
        WindowsAndMessaging::*},
}};
use windows_numerics::Matrix3x2;
use super::{Session, model::*, paint::{self, Image}};
use crate::winclip;

const TOP: f32 = 108.0;
const FOOT: f32 = 34.0;
const BG: [u8; 3] = [29, 30, 35];
const TEXT: [u8; 3] = [233, 234, 241];
const ACCENT: [u8; 3] = [100, 119, 250];
pub(super) const WM_SHUTDOWN: u32 = WM_APP + 42;

struct Drag { before: Edit, start: Point, anchor: Option<(Point, bool, bool)>, stroke: Option<Stroke> }

enum Event { Paint, Size(u32, u32), Dpi(f32, RECT), Down(Point), Motion(Point, bool), Up(Point), Finish, Key(usize), Close }
struct Proc { events: RefCell<VecDeque<Event>>, scale: Cell<f32> }

struct Window { hwnd: HWND, state: Box<Proc>, session: Arc<Session> }
impl Drop for Window {
    fn drop(&mut self) {
        self.session.hwnd.store(0, Ordering::Release);
        // Keep the callback queue alive until the window is detached, including
        // early returns from the message loop or renderer initialization.
        unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0); let _ = DestroyWindow(self.hwnd); }
    }
}

struct Editor {
    hwnd: HWND,
    factory: ID2D1Factory,
    rt: Option<ID2D1HwndRenderTarget>,
    base: Option<ID2D1Bitmap>,
    font: IDWriteTextFormat,
    image: Image,
    history: History,
    drag: Option<Drag>,
    tool: Tool,
    color: usize,
    thickness: usize,
    scale: f32,
    size: (u32, u32),
    hover: Option<usize>,
    path: Option<PathBuf>,
    status: String,
    closing: bool,
    session: Arc<Session>,
}

impl Editor {
    fn view(&self) -> View {
        View::fit(self.image.width, self.image.height, Area { left: 18.0 * self.scale, top: (TOP + 12.0) * self.scale,
            right: self.size.0 as f32 - 18.0 * self.scale, bottom: self.size.1 as f32 - (FOOT + 12.0) * self.scale })
    }

    fn buttons(&self) -> Vec<(usize, Area, String, bool, bool)> {
        let mut buttons = Vec::new();
        let s = self.scale;
        // Six columns fit the smallest useful editor width.
        let cell = ((self.size.0 as f32 / s - 24.0) / 6.0).min(108.0);
        for (i, (tool, label)) in TOOLS.iter().enumerate() {
            buttons.push((i, Area { left: (12.0 + i as f32 * cell) * s, top: 10.0 * s,
                right: (8.0 + (i + 1) as f32 * cell) * s, bottom: 42.0 * s }, label.to_string(), self.tool == *tool, true));
        }
        for i in 0..6 {
            buttons.push((6 + i, Area { left: (12.0 + i as f32 * 30.0) * s, top: 60.0 * s,
                right: (36.0 + i as f32 * 30.0) * s, bottom: 84.0 * s }, String::new(), self.color == i, true));
        }
        let labels = [format!("{} px", WIDTHS[self.thickness]), "Undo".into(), "Redo".into(), "Copy".into(), "Save as".into(), "Done".into()];
        let action_width = ((self.size.0 as f32 / s - 212.0) / 6.0).min(88.0);
        for (i, label) in labels.into_iter().enumerate() {
            buttons.push((12 + i, Area { left: (200.0 + i as f32 * action_width) * s, top: 55.0 * s,
                right: (196.0 + (i + 1) as f32 * action_width) * s, bottom: 90.0 * s }, label, false,
                match i { 1 => self.history.can_undo(), 2 => self.history.can_redo(), _ => true }));
        }
        buttons
    }

    fn invalidate(&self) { unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); } }

    fn paint(&mut self) -> Result<()> {
        unsafe {
            if self.rt.is_none() {
                let rt = self.factory.CreateHwndRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES { dpiX: 96.0, dpiY: 96.0, ..Default::default() },
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd: self.hwnd, pixelSize: D2D_SIZE_U { width: self.size.0.max(1), height: self.size.1.max(1) }, ..Default::default() })?;
                self.base = Some(paint::bitmap(&rt, &self.image)?); self.rt = Some(rt);
            }
            self.draw(self.rt.as_ref().unwrap(), self.base.as_ref().unwrap())
        }
    }

    fn draw(&self, rt: &ID2D1RenderTarget, base: &ID2D1Bitmap) -> Result<()> {
        unsafe {
            rt.BeginDraw();
            let result = self.draw_contents(rt, base);
            rt.EndDraw(None, None)?;
            result
        }
    }

    fn draw_contents(&self, rt: &ID2D1RenderTarget, base: &ID2D1Bitmap) -> Result<()> {
        unsafe {
            rt.SetTransform(&Matrix3x2::identity());
            rt.Clear(Some(&paint::color(BG, 1.0)));
            let v = self.view();
            rt.SetTransform(&Matrix3x2 { M11: v.scale, M12: 0.0, M21: 0.0, M22: v.scale, M31: v.x, M32: v.y });
            rt.DrawBitmap(base, None, 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            paint::strokes(rt, &self.factory, &self.history.current.strokes)?;
            if let Some(stroke) = self.drag.as_ref().and_then(|d| d.stroke.as_ref()) {
                paint::strokes(rt, &self.factory, std::slice::from_ref(stroke))?;
            }
            let c = self.history.current.crop;
            let dim = rt.CreateSolidColorBrush(&paint::color(BG, 0.72), None)?;
            let (w, h) = (self.image.width as f32, self.image.height as f32);
            for r in [Area { left: 0.0, top: 0.0, right: w, bottom: c.top }, Area { left: 0.0, top: c.bottom, right: w, bottom: h },
                Area { left: 0.0, top: c.top, right: c.left, bottom: c.bottom }, Area { left: c.right, top: c.top, right: w, bottom: c.bottom }] {
                rt.FillRectangle(&paint::rect(r), &dim);
            }
            let border = rt.CreateSolidColorBrush(&paint::color(ACCENT, 1.0), None)?;
            rt.DrawRectangle(&paint::rect(c), &border, 1.5 * self.scale / v.scale, None);
            let handle = 3.5 * self.scale / v.scale;
            for (x, y) in [(c.left, c.top), ((c.left + c.right) / 2.0, c.top), (c.right, c.top), (c.left, (c.top + c.bottom) / 2.0),
                (c.right, (c.top + c.bottom) / 2.0), (c.left, c.bottom), ((c.left + c.right) / 2.0, c.bottom), (c.right, c.bottom)] {
                rt.FillRectangle(&paint::rect(Area { left: x - handle, top: y - handle, right: x + handle, bottom: y + handle }), &border);
            }
            rt.SetTransform(&Matrix3x2::identity());
            let surface = rt.CreateSolidColorBrush(&paint::color([39, 40, 47], 1.0), None)?;
            rt.FillRectangle(&paint::rect(Area { left: 0.0, top: 0.0, right: self.size.0 as f32, bottom: TOP * self.scale }), &surface);
            for (id, area, label, selected, enabled) in self.buttons() {
                let fill = if (6..12).contains(&id) { COLORS[id - 6] } else if selected { [66, 76, 143] }
                    else if self.hover == Some(id) && enabled { [63, 65, 78] } else { [47, 48, 57] };
                let brush = rt.CreateSolidColorBrush(&paint::color(fill, if enabled { 1.0 } else { 0.45 }), None)?;
                let rounded = D2D1_ROUNDED_RECT { rect: paint::rect(area), radiusX: 5.0 * self.scale, radiusY: 5.0 * self.scale };
                rt.FillRoundedRectangle(&rounded, &brush);
                if selected { rt.DrawRoundedRectangle(&rounded, &border, 2.0 * self.scale, None); }
                self.text(rt, &label, area, if enabled { TEXT } else { [125, 127, 141] })?;
            }
            let hint = self.hover.map(|id| match id {
                0 => "Crop: drag a new area or resize its edges", 1 => "Freehand pen", 2 => "Straight line", 3 => "Arrow", 4 => "Rectangle",
                5 => "Translucent highlighter", 6..=11 => "Drawing colour", 12 => "Cycle thickness (image pixels), or press [ / ]",
                13 => "Undo (Ctrl+Z)", 14 => "Redo (Ctrl+Y)", 15 => "Copy (Ctrl+C)", 16 => "Save as PNG (Ctrl+S)", _ => "Copy and close (Enter)",
            });
            let message = hint.unwrap_or(&self.status);
            self.text(rt, &format!("{} × {}   ·   {}", (c.right - c.left) as u32, (c.bottom - c.top) as u32, message),
                Area { left: 12.0 * self.scale, top: self.size.1 as f32 - FOOT * self.scale, right: self.size.0 as f32 - 12.0 * self.scale, bottom: self.size.1 as f32 }, TEXT)?;
        }
        Ok(())
    }

    fn text(&self, rt: &ID2D1RenderTarget, text: &str, area: Area, color: [u8; 3]) -> Result<()> {
        unsafe {
            let brush = rt.CreateSolidColorBrush(&paint::color(color, 1.0), None)?;
            rt.DrawText(&text.encode_utf16().collect::<Vec<_>>(), &self.font, &paint::rect(area), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        } Ok(())
    }

    fn down(&mut self, p: Point) {
        if let Some((id, _, _, _, enabled)) = self.buttons().into_iter().find(|(_, r, _, _, _)| r.contains(p)) {
            if enabled { self.action(id); } return;
        }
        let v = self.view();
        let end = v.screen(Point { x: self.image.width as f32, y: self.image.height as f32 });
        let screen = Area { left: v.x, top: v.y, right: end.x, bottom: end.y };
        if !screen.contains(p) { return; }
        let p = v.image(p, self.image.width, self.image.height);
        let crop = self.history.current.crop;
        if self.tool != Tool::Crop && !crop.contains(p) { return; }
        self.drag = Some(Drag { before: self.history.current.clone(), start: p,
            anchor: (self.tool == Tool::Crop).then(|| crop_anchor(crop, p, 7.0 * self.scale / v.scale)).flatten(),
            stroke: (self.tool != Tool::Crop).then(|| Stroke { tool: self.tool, points: vec![p], color: COLORS[self.color], width: WIDTHS[self.thickness] }) });
        unsafe { SetCapture(self.hwnd); }
        self.invalidate();
    }

    fn motion(&mut self, p: Point) {
        let hover = self.buttons().into_iter().find(|(_, r, _, _, _)| r.contains(p)).map(|b| b.0);
        if hover != self.hover { self.hover = hover; self.invalidate(); }
        let p = self.view().image(p, self.image.width, self.image.height);
        let Some(drag) = &mut self.drag else { return; };
        if let Some(stroke) = &mut drag.stroke {
            let c = drag.before.crop;
            let p = Point { x: p.x.clamp(c.left, c.right), y: p.y.clamp(c.top, c.bottom) };
            if matches!(stroke.tool, Tool::Pen | Tool::Highlight) {
                if stroke.points.last().is_none_or(|q| (q.x - p.x).hypot(q.y - p.y) >= 0.5) { stroke.points.push(p); }
            } else { stroke.points.truncate(1); stroke.points.push(p); }
        } else {
            let c = drag.before.crop;
            let (a, p) = if let Some((anchor, x, y)) = drag.anchor {
                (anchor, Point { x: if x { p.x } else { c.right }, y: if y { p.y } else { c.bottom } })
            } else { (drag.start, p) };
            self.history.current.crop = Area::between(a, p, self.image.width, self.image.height);
        }
        self.invalidate();
    }

    fn finish(&mut self) {
        let Some(drag) = self.drag.take() else { return; };
        let mut edit = self.history.current.clone();
        if let Some(stroke) = drag.stroke { edit.strokes.push(stroke); }
        self.history.current = drag.before;
        unsafe { let _ = ReleaseCapture(); }
        if self.history.commit(edit) { self.publish(); }
        self.invalidate();
    }

    fn publish(&mut self) -> bool {
        let result = (|| -> Result<(bool, bool)> {
            let image = paint::export(&self.factory, &self.image, &self.history.current)?;
            let png = image.png()?;
            anyhow::ensure!(!self.session.files.cancelled(), "screenshot export stopped");
            let copied = winclip::write_screenshot(self.hwnd.0 as isize, &png, image.width, image.height, &image.bgra).is_some();
            let saved = match &self.path {
                Some(p) => self.session.files.update(p, &png).is_ok(),
                None => match self.session.files.save(&png) { Ok(p) => { self.path = Some(p); true }, Err(_) => false },
            };
            tracing::info!(copied, saved, width = image.width, height = image.height, "screenshot edit published; clipboard bridge suppressed");
            Ok((copied, saved))
        })();
        let (message, success) = match result {
            Ok((true, true)) => ("Copied and saved · Enter: done · Esc: close", true),
            Ok((false, true)) => ("Saved, clipboard busy. Ctrl+C to retry", false),
            Ok((true, false)) => ("Copied, save failed. Ctrl+S to save elsewhere", true),
            Ok((false, false)) => ("Copy and save failed. Ctrl+C to retry", false),
            Err(e) => { tracing::warn!("screenshot export: {e:#}"); ("Couldn't render screenshot. Ctrl+C to retry", false) },
        };
        self.status = message.into(); self.invalidate(); success
    }

    fn save_as(&mut self) -> Result<()> {
        unsafe {
            if self.session.stopping() { return Ok(()); }
            let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("PNG image"), pszSpec: w!("*.png") }])?;
            dialog.SetDefaultExtension(w!("png"))?;
            let name = self.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or("Screenshot.png".into());
            dialog.SetFileName(&HSTRING::from(name))?;
            if let Err(e) = dialog.Show(Some(self.hwnd)) {
                if e.code().0 as u32 == 0x800704C7 { return Ok(()); } return Err(e.into());
            }
            if self.session.stopping() { return Ok(()); }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string(); CoTaskMemFree(Some(name.0.cast()));
            let path = PathBuf::from(path?);
            let image = paint::export(&self.factory, &self.image, &self.history.current)?;
            self.session.files.update(&path, &image.png()?)?;
            self.status = "Saved a separate PNG · Original keeps updating".into(); self.invalidate();
        } Ok(())
    }

    fn action(&mut self, id: usize) {
        self.finish();
        if self.session.stopping() { return; }
        match id {
            0..=5 => self.tool = TOOLS[id].0,
            6..=11 => self.color = id - 6,
            12 => self.thickness = (self.thickness + 1) % WIDTHS.len(),
            13 => { if self.history.undo() { self.publish(); } },
            14 => { if self.history.redo() { self.publish(); } },
            15 => { self.publish(); },
            16 => if let Err(e) = self.save_as() { tracing::warn!("screenshot save as: {e:#}"); self.status = "Couldn't save PNG. Ctrl+S to retry".into(); },
            17 if self.publish() => self.close(),
            _ => {},
        }
        self.invalidate();
    }

    fn key(&mut self, key: usize) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        match (ctrl, key) {
            (true, 0x5A) => self.action(13), (true, 0x59) => self.action(14),
            (true, 0x43) => self.action(15), (true, 0x53) => self.action(16),
            (_, 0x0D) => self.action(17), (_, 0x1B) => { self.finish(); self.close(); },
            (false, 0x31..=0x36) => self.action(key - 0x31),
            (false, 0xDB) => { self.thickness = (self.thickness + WIDTHS.len() - 1) % WIDTHS.len(); },
            (false, 0xDD) => self.action(12), _ => {},
        } self.invalidate();
    }

    fn close(&mut self) { self.closing = true; }

    fn event(&mut self, event: Event) {
        match event {
            Event::Paint => if let Err(e) = self.paint() { tracing::warn!("screenshot editor paint: {e:#}"); self.rt = None; self.base = None; },
            Event::Size(w, h) => {
                self.size = (w, h);
                if let Some(rt) = &self.rt && unsafe { rt.Resize(&D2D_SIZE_U { width: w.max(1), height: h.max(1) }) }.is_err() {
                    self.rt = None; self.base = None;
                }
                self.invalidate();
            },
            Event::Dpi(scale, r) => {
                self.finish(); self.scale = scale; self.font = font(scale).unwrap_or_else(|_| self.font.clone());
                unsafe { let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE); }
                self.invalidate();
            },
            Event::Down(p) => { unsafe { let _ = SetFocus(Some(self.hwnd)); } self.down(p); },
            Event::Motion(p, held) => { if self.drag.is_some() && !held { self.finish(); } self.motion(p); },
            Event::Up(p) => { self.motion(p); self.finish(); },
            Event::Finish => self.finish(), Event::Key(key) => self.key(key),
            Event::Close => { self.finish(); self.close(); },
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Proc;
        let p = Point { x: (lp.0 & 0xFFFF) as i16 as f32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as f32 };
        // Window APIs and native dialogs can reenter this procedure. Only
        // enqueue here; Editor is borrowed after DispatchMessage returns.
        if !ptr.is_null() {
            if msg == WM_SHUTDOWN {
                // A modal save dialog pumps messages while Editor is borrowed.
                let popup = GetLastActivePopup(hwnd);
                if popup != hwnd && !popup.is_invalid() {
                    let _ = PostMessageW(Some(popup), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            let state = &*ptr;
            let event = match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default(); let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps); Some(Event::Paint)
                },
                WM_ERASEBKGND => return LRESULT(1),
                WM_SIZE => Some(Event::Size((lp.0 & 0xFFFF) as u32, ((lp.0 >> 16) & 0xFFFF) as u32)),
                WM_DPICHANGED => {
                    let scale = (wp.0 & 0xFFFF) as f32 / 96.0; state.scale.set(scale);
                    Some(Event::Dpi(scale, *(lp.0 as *const RECT)))
                },
                WM_GETMINMAXINFO => {
                    let info = &mut *(lp.0 as *mut MINMAXINFO); info.ptMinTrackSize.x = (660.0 * state.scale.get()) as i32;
                    info.ptMinTrackSize.y = (360.0 * state.scale.get()) as i32; return LRESULT(0);
                },
                WM_LBUTTONDOWN => Some(Event::Down(p)),
                WM_MOUSEMOVE => Some(Event::Motion(p, wp.0 & 1 != 0)),
                WM_LBUTTONUP => Some(Event::Up(p)),
                WM_KILLFOCUS | WM_CANCELMODE | WM_CAPTURECHANGED => Some(Event::Finish),
                WM_KEYDOWN => Some(Event::Key(wp.0)), WM_CLOSE => Some(Event::Close),
                _ => None,
            };
            if let Some(event) = event {
                state.events.borrow_mut().push_back(event); return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn font(scale: f32) -> Result<IDWriteTextFormat> {
    unsafe {
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let f = dw.CreateTextFormat(w!("Segoe UI"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12.0 * scale, w!("en-us"))?;
        f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?; f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?; Ok(f)
    }
}

pub(super) fn run(image: Image, path: Option<PathBuf>, scale: f32, work: RECT, status: String, session: Arc<Session>) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("LumipaneScreenshotEditor");
        let _ = RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_CROSS)?, ..Default::default() });
        let width = (960.0 * scale).min((work.right - work.left) as f32 * 0.94).max(400.0) as i32;
        let height = (900.0 * scale).min((work.bottom - work.top) as f32 * 0.92).max(300.0) as i32;
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE::default(), class, w!("Lumipane · Screenshot"), WS_OVERLAPPEDWINDOW,
            work.left + (work.right - work.left - width) / 2, work.top + (work.bottom - work.top - height) / 2,
            width, height, None, None, Some(instance.into()), None)?;
        let window = Window { hwnd, state: Box::new(Proc { events: RefCell::new(VecDeque::new()), scale: Cell::new(scale) }), session: session.clone() };
        session.hwnd.store(hwnd.0 as isize, Ordering::Release);
        let dark = 1i32; let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
        let mut client = RECT::default(); GetClientRect(hwnd, &mut client)?;
        let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let history = History::new(image.width, image.height);
        let mut editor = Box::new(Editor { hwnd, factory, rt: None, base: None, font: font(scale)?, image, history, drag: None,
            tool: Tool::Crop, color: 0, thickness: 1, scale, size: (client.right as u32, client.bottom as u32), hover: None, path,
            status, closing: false, session: session.clone() });
        let state = &window.state;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&**state as *const Proc) as isize);
        if session.stopping() { return Ok(()); }
        let _ = ShowWindow(hwnd, SW_SHOW); let _ = SetForegroundWindow(hwnd);
        tracing::info!("screenshot editor opened");
        let mut msg = MSG::default();
        loop {
            let result = GetMessageW(&mut msg, None, 0, 0).0;
            if result < 0 { return Err(windows::core::Error::from_thread().into()); }
            if result == 0 { break; }
            let _ = TranslateMessage(&msg); DispatchMessageW(&msg);
            if session.stopping() { editor.finish(); editor.close(); break; }
            loop {
                if session.stopping() { editor.finish(); editor.close(); break; }
                let event = state.events.borrow_mut().pop_front();
                let Some(event) = event else { break; };
                editor.event(event);
                if editor.closing { break; }
            }
            if editor.closing { break; }
        }
        // The userdata must be detached before the queue is dropped.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        tracing::info!("screenshot editor closed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{Graphics::Imaging::{CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapCacheOnLoad},
        System::Com::{COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize}};

    #[test]
    fn shutdown_closes_and_joins_a_native_editor() {
        use super::super::{Editors, Worker};
        use std::time::{Duration, Instant};

        let session = Arc::new(Session::default());
        let worker = session.clone();
        let thread = std::thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let result = run(Image { width: 2, height: 2, bgra: vec![255; 16] }, None, 1.0,
                RECT { left: 0, top: 0, right: 1200, bottom: 1000 }, "Shutdown test".into(), worker);
            CoUninitialize();
            result.unwrap();
        });
        let mut editors = Editors { workers: vec![Worker { thread, session: session.clone() }], stopping: false };
        let deadline = Instant::now() + Duration::from_secs(5);
        let hwnd = loop {
            let hwnd = HWND(session.hwnd.load(Ordering::Acquire) as _);
            if !hwnd.is_invalid() && unsafe { IsWindowVisible(hwnd) }.as_bool() { break hwnd; }
            assert!(Instant::now() < deadline, "native editor did not open");
            std::thread::sleep(Duration::from_millis(5));
        };
        editors.shutdown();
        assert!(editors.workers.is_empty());
        assert!(!session.files.cancelled(), "editor must exit during its grace period");
        assert_eq!(session.hwnd.load(Ordering::Acquire), 0);
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    }

    #[test]
    fn native_editor_draws_and_toolbar_fits_at_common_dpi() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            {
                let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
                let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
                for (scale, size) in [(1.0, (660, 600)), (1.5, (1100, 900)), (2.0, (1320, 1000))] {
                    let mut bgra = vec![0; 1179 * 2556 * 4];
                    for (i, p) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let row = i / 1179;
                        *p = if row % 300 < 100 { [225, 217, 204, 255] } else { [245, 244, 241, 255] };
                    }
                    let mut history = History::new(1179, 2556);
                    history.current.crop = Area { left: 90.0, top: 200.0, right: 1090.0, bottom: 2350.0 };
                    history.current.strokes.push(Stroke { tool: Tool::Arrow, points: vec![Point { x: 220.0, y: 1250.0 }, Point { x: 930.0, y: 700.0 }],
                        color: COLORS[0], width: 14.0 });
                    let editor = Editor { hwnd: HWND::default(), factory: factory.clone(), rt: None, base: None, font: font(scale).unwrap(),
                        image: Image { width: 1179, height: 2556, bgra }, history, drag: None, tool: Tool::Arrow, color: 0, thickness: 3,
                        scale, size, hover: None, path: None, status: "Copied and saved · Enter: done · Esc: close".into(), closing: false,
                        session: Arc::new(Session::default()) };
                    let buttons = editor.buttons();
                    assert_eq!(buttons.len(), 18);
                    for (i, (_, a, _, _, _)) in buttons.iter().enumerate() {
                        assert!(a.left >= 0.0 && a.right <= size.0 as f32 && a.top >= 0.0 && a.bottom <= TOP * scale);
                        for (_, b, _, _, _) in &buttons[i + 1..] {
                            assert!(a.right <= b.left || a.left >= b.right || a.bottom <= b.top || a.top >= b.bottom, "toolbar hit areas overlap");
                        }
                    }
                    let output = wic.CreateBitmap(size.0, size.1, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).unwrap();
                    let rt = factory.CreateWicBitmapRenderTarget(&output, &D2D1_RENDER_TARGET_PROPERTIES {
                        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, dpiX: 96.0, dpiY: 96.0, ..Default::default() }).unwrap();
                    let base = paint::bitmap(&rt, &editor.image).unwrap();
                    editor.draw(&rt, &base).unwrap();
                    let mut px = vec![0; size.0 as usize * size.1 as usize * 4];
                    output.CopyPixels(std::ptr::null(), size.0 * 4, &mut px).unwrap();
                    assert_eq!(&px[..4], &[47, 40, 39, 255], "native toolbar rendered");
                    assert!(px.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "opaque window output");
                    if scale == 1.5 && let Some(path) = std::env::var_os("LUMIPANE_TEST_SHOT_PREVIEW") {
                        std::fs::write(path, Image { width: size.0, height: size.1, bgra: px }.png().unwrap()).unwrap();
                    }
                }
            }
            CoUninitialize();
        }
    }
}
