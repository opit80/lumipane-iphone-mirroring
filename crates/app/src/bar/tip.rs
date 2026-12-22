//! Local patch: the name of the bar icon the pointer rests on, with its
//! keyboard shortcut, in a small layered window of its own beside the bar.
//! It waits half a second for the pointer to rest (a timer of its own
//! window, so the app's loop doesn't have to wake for it); moving on to the
//! next icon shows that one's name at once.

use anyhow::Result;
use input::geom::Rect;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::{
            Direct2D::{
                Common::D2D1_COLOR_F, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ROUNDED_RECT, ID2D1DCRenderTarget,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
                DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
                IDWriteFactory, IDWriteTextFormat,
            },
            Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, CreateCompatibleDC, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, HTTRANSPARENT, IsWindowVisible, KillTimer, RegisterClassW, SW_HIDE,
            SW_SHOWNOACTIVATE, SetTimer, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_NCHITTEST, WM_TIMER, WNDCLASSW,
            WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
        },
    },
    core::{PCWSTR, w},
};

use super::{BarState, rect};
use crate::{layout::Control, theme::Theme};

/// How long the pointer rests on an icon before its name shows.
const REST_MS: u32 = 500;
const TIMER: usize = 1;
/// Space between the bar and the tip, and the tip's height, logical px.
const GAP: f64 = 6.0;
const HEIGHT: f64 = 28.0;

/// What an icon does, and the key that does the same (main.rs).
pub fn name(c: Control, st: &BarState) -> Option<(&'static str, &'static str)> {
    Some(match c {
        Control::Close => ("Close", ""),
        Control::Minimize => ("Minimise", ""),
        Control::Zoom => ("Change size", ""),
        Control::Home => ("Home", "Ctrl+1"),
        Control::AppSwitcher => ("App switcher", "Ctrl+2"),
        Control::Rotate => ("Rotate", "F12"),
        Control::Power if st.disconnected => ("Connect", ""),
        Control::Power => ("Disconnect", ""),
        Control::Sound if st.muted == Some(true) => ("Unmute on this PC", "F8"),
        Control::Sound => ("Mute on this PC", "F8"),
        Control::Screenshot => ("Screenshot", "F6"),
        Control::Record if st.recording => ("Stop recording", "F7"),
        Control::Record => ("Record the screen", "F7"),
        Control::Display => ("Use iPad as a display", ""),
        Control::Settings => ("Settings", ""),
        Control::Shelf => ("Drag out to save", ""),
        Control::Connect | Control::Phone(_) | Control::Forget(_) | Control::StopDisplay => return None,
    })
}

unsafe extern "system" fn tip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // The pointer has rested: the picture and place are already set.
            WM_TIMER if wp.0 == TIMER => {
                let _ = KillTimer(Some(hwnd), TIMER);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                LRESULT(0)
            }
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Take a tip away, or stop it from coming.
pub fn hide(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Where the tip goes, screen px.
pub struct Anchor {
    /// The bar's window (left, top, right) and its bottom without the overlap.
    pub bar: RECT,
    /// The middle of the icon.
    pub x: i32,
    /// The top of the monitor's work area.
    pub top: i32,
}

impl Anchor {
    /// Above the bar, or below it where there is no room above; within the
    /// bar's sides.
    fn place(&self, size: (i32, i32), gap: i32) -> (i32, i32) {
        let x = (self.x - size.0 / 2).min(self.bar.right - size.0).max(self.bar.left);
        let above = self.bar.top - gap - size.1;
        (x, if above >= self.top { above } else { self.bar.bottom + gap })
    }
}

pub struct Tip {
    pub hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    rt: ID2D1DCRenderTarget,
    dw: IDWriteFactory,
    /// The control named, and its name then.
    showing: Option<(Control, &'static str)>,
}

impl Tip {
    pub fn new(owner: HWND, rt: ID2D1DCRenderTarget) -> Result<Self> {
        unsafe {
            let dw = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let instance = GetModuleHandleW(None)?;
            let class = w!("LumipaneTip");
            let wc = WNDCLASSW { lpfnWndProc: Some(tip_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                class,
                w!("Lumipane tip"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                Some(instance.into()),
                None,
            )?;
            Ok(Self { hwnd, dc: CreateCompatibleDC(None), bitmap: HBITMAP::default(), old: HGDIOBJ::default(), rt, dw, showing: None })
        }
    }

    /// The icon under the pointer, or its name, changed (None: no icon).
    pub fn point_at(&mut self, c: Option<Control>, st: &BarState, scale: f64, anchor: impl FnOnce(Control) -> Option<Anchor>) {
        let named = c.and_then(|c| Some((c, name(c, st)?)));
        let showing = named.map(|(c, n)| (c, n.0));
        if self.showing == showing {
            return;
        }
        let shown = unsafe { IsWindowVisible(self.hwnd).as_bool() };
        hide(self.hwnd);
        self.showing = showing;
        let Some((c, name)) = named else { return };
        let Some(anchor) = anchor(c) else { return };
        let size = match self.draw(name, scale, crate::theme::of(st.light)) {
            Ok(size) => size,
            Err(e) => {
                tracing::warn!("tip: {e}");
                return;
            }
        };
        let (x, y) = anchor.place(size, (GAP * scale).round() as i32);
        unsafe {
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE { cx: size.0, cy: size.1 }),
                Some(self.dc),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if shown {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            } else {
                SetTimer(Some(self.hwnd), TIMER, REST_MS, None);
            }
        }
    }

    /// Draw the name and its key; the picture's size, px.
    fn draw(&mut self, (name, key): (&str, &str), scale: f64, theme: &Theme) -> Result<(i32, i32)> {
        let s = scale;
        unsafe {
            let fmt = |weight: DWRITE_FONT_WEIGHT, size: f64| -> Result<IDWriteTextFormat> {
                let family: PCWSTR = w!("Segoe UI Variable Text");
                let f = self.dw.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    (size * s) as f32,
                    w!("en-us"),
                )?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                Ok(f)
            };
            let (body, small) = (fmt(DWRITE_FONT_WEIGHT_NORMAL, 12.0)?, fmt(DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.5)?);
            let width = |text: &str, f: &IDWriteTextFormat| -> Result<f64> {
                let wide: Vec<u16> = text.encode_utf16().collect();
                let mut m = DWRITE_TEXT_METRICS::default();
                self.dw.CreateTextLayout(&wide, f, 10_000.0, 1_000.0)?.GetMetrics(&mut m)?;
                Ok((m.width as f64).ceil())
            };
            let (pad, name_w) = (10.0 * s, width(name, &body)?);
            // The key sits in a small cap after the name.
            let cap_w = if key.is_empty() { 0.0 } else { width(key, &small)? + 12.0 * s };
            let w = pad + name_w + if cap_w > 0.0 { 8.0 * s + cap_w + 5.0 * s } else { pad };
            let size = (w.ceil() as i32, (HEIGHT * s).round() as i32);

            if !self.bitmap.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                self.bitmap = HBITMAP::default();
            }
            self.bitmap = super::dib(self.dc, size)?;
            self.old = SelectObject(self.dc, self.bitmap.into());

            self.rt.BindDC(self.dc, &RECT { left: 0, top: 0, right: size.0, bottom: size.1 })?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F::default()));
            let brush = self.rt.CreateSolidColorBrush(&theme.tip, None)?;
            let all = Rect { x: 0.5, y: 0.5, w: size.0 as f64 - 1.0, h: size.1 as f64 - 1.0 };
            let round = |r: Rect, radius: f64| D2D1_ROUNDED_RECT { rect: rect(r), radiusX: (radius * s) as f32, radiusY: (radius * s) as f32 };
            self.rt.FillRoundedRectangle(&round(all, 7.0), &brush);
            brush.SetColor(&theme.tip_edge);
            self.rt.DrawRoundedRectangle(&round(all, 7.0), &brush, 1.0, None);
            let text = |t: &str, f: &IDWriteTextFormat, r: Rect, c: &D2D1_COLOR_F| {
                let wide: Vec<u16> = t.encode_utf16().collect();
                brush.SetColor(c);
                self.rt.DrawText(&wide, f, &rect(r), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            };
            text(name, &body, Rect { x: pad, w: name_w + 1.0, y: -0.5 * s, h: all.h }, &theme.text);
            if cap_w > 0.0 {
                let cap = Rect { x: pad + name_w + 8.0 * s, y: 5.0 * s, w: cap_w, h: size.1 as f64 - 10.0 * s };
                brush.SetColor(&theme.bar_hover);
                self.rt.FillRoundedRectangle(&round(cap, 4.0), &brush);
                text(key, &small, Rect { x: cap.x + 6.0 * s, w: cap.w, ..cap }, &theme.text);
            }
            self.rt.EndDraw(None, None)?;
            Ok(size)
        }
    }
}

impl Drop for Tip {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if !self.bitmap.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_beside_the_bar_and_on_screen() {
        let bar = |top: i32| RECT { left: 100, top, right: 440, bottom: top + 36 };
        let size = (120, 28);
        // Above the bar, over the icon.
        assert_eq!(Anchor { bar: bar(200), x: 300, top: 0 }.place(size, 6), (240, 166));
        // Kept within the bar's sides.
        assert_eq!(Anchor { bar: bar(200), x: 430, top: 0 }.place(size, 6).0, 320);
        assert_eq!(Anchor { bar: bar(200), x: 110, top: 0 }.place(size, 6).0, 100);
        // No room above: under the bar.
        assert_eq!(Anchor { bar: bar(10), x: 300, top: 0 }.place(size, 6).1, 52);
    }
}
