//! Local patch: the information panel. A small handle beside the phone's
//! right edge (shown with the hover bar); clicking it slides a card out from
//! behind the phone with live numbers, the USB / Wi-Fi switch, screen dimming
//! and the sound and auto-rotate switches. Ctrl+F10 does the same.
//!
//! Like the bar it is a layered window of its own (owned by the mirror
//! window, activated only for app search), preferably next to the mirror window: the
//! mirror window keeps its size and its swapchain, touches map as before and
//! with room beside it, nothing covers the video, preserving direct flips. Closed,
//! the panel costs nothing; open, it redraws four times a second (and every
//! tick while it moves). Where there is no room on the right it opens to the
//! left instead. If neither side fits, it overlaps the mirror to stay on screen.

use std::{
    cell::Cell,
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use device::{
    Transport,
    session::panel::{Brightness, BrightnessCommand, Snapshot},
};
use input::geom::{Rect, Rotation};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS, D2D1_RENDER_TARGET_PROPERTIES,
                D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1CreateFactory,
                ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1Bitmap,
                D2D1_BITMAP_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
                DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
                DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
                IDWriteTextFormat, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_WRAP,
                DWRITE_LINE_SPACING_METHOD_UNIFORM,
            },
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::{
                AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
                CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, SetFocus, GetKeyState, VK_CONTROL, VK_F10},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, GetWindowRect, HTCLIENT,
                IDC_ARROW, IsIconic, IsWindowVisible, LoadCursorW, MA_NOACTIVATE, RegisterClassW, SPI_GETCLIENTAREAANIMATION, SW_HIDE,
                SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
                SetCursor, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, ULW_ALPHA,
                UpdateLayeredWindow, WINDOWPOS, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_SETCURSOR,
                WM_CHAR, WM_CLOSE, WM_KEYDOWN, WM_MOUSEWHEEL, GWL_EXSTYLE, SetForegroundWindow, MA_ACTIVATE,
                WM_WINDOWPOSCHANGED, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{BOOL, HSTRING, PCWSTR, w},
};

use crate::{
    favorites,
    guide::{self, Mark},
    models::Spec,
    state::StatusSnapshot,
    theme::Theme,
};

/// Sent after TrackMouseEvent(TME_LEAVE) when the pointer leaves (WinUser.h).
const WM_MOUSELEAVE: u32 = 0x02A3;
const FOLLOW_ID: usize = 0x4D50_4E4C; // "MPNL"

include!("panel/common.rs");

fn placement(client: RECT, work: RECT, scale: f64, handle: HandleAt) -> (Layout, (i32, i32), (i32, i32)) {
    let bounds = |r: RECT| PanelBounds { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
    placement_core(bounds(client), bounds(work), scale, handle)
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

/// `c` at `a` of its opacity.
fn faded(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * a, ..c }
}

fn rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x as f32, top: r.y as f32, right: (r.x + r.w) as f32, bottom: (r.y + r.h) as f32 }
}

fn rounded(r: Rect, radius: f64) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: rect(r), radiusX: radius as f32, radiusY: radius as f32 }
}

fn grow(r: Rect, d: f64) -> Rect {
    Rect { x: r.x - d, y: r.y - d, w: r.w + 2.0 * d, h: r.h + 2.0 * d }
}

/// The handle is drawn as a tab out of the phone's frame with a chevron,
/// logical px: how far it stands out, its length and its outer corners. It
/// sits inside the handle's reach (`Layout::handle_hit`), centred on the
/// handle's place.
const TAB_W: f64 = 15.0;
const TAB_H: f64 = 60.0;
const TAB_R: f64 = 7.5;
/// Until the panel has been opened once (on this PC), the tab nudges out
/// the first few times it shows in a session: the card comes from there.
const NUDGES: u8 = 3;
const NUDGE: Duration = Duration::from_millis(700);
const NUDGE_PX: f64 = 5.0;
/// Marker in the data folder: the panel has been opened, stop nudging.
const OPENED_MARKER: &str = "panel-opened";

/// The nudge's outward offset at `t` seconds, 0..1: a bump, then a smaller
/// one, then still.
fn nudge_at(t: f64) -> f64 {
    let half = NUDGE.as_secs_f64() / 2.0;
    if !(0.0..2.0 * half).contains(&t) {
        0.0
    } else if t < half {
        (std::f64::consts::PI * t / half).sin()
    } else {
        0.5 * (std::f64::consts::PI * (t - half) / half).sin()
    }
}

/// Windows' "Animation effects" setting (off: no sliding).
fn animations_on() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut on as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    on.as_bool()
}

struct Proc {
    on_input: Box<dyn Fn(PanelInput)>,
    tracking: bool,
    editing: bool,
    surrogate: Option<u16>,
}

/// Shared with the mirror window's subclass: the panel, and where it sits
/// relative to the mirror window's top-left.
struct Follow {
    panel: HWND,
    offset: Cell<(i32, i32)>,
}

/// Runs inside the mirror window's procedure: move along while it is
/// dragged (the system's move loop holds back the app's own events).
unsafe extern "system" fn follow_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize) -> LRESULT {
    unsafe {
        if msg == WM_WINDOWPOSCHANGED && data != 0 {
            let pos = &*(lp.0 as *const WINDOWPOS);
            if (pos.flags & SWP_NOMOVE).0 == 0 {
                let f = &*(data as *const Follow);
                let (dx, dy) = f.offset.get();
                let _ = SetWindowPos(f.panel, None, pos.x + dx, pos.y + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Proc;
        let xy = || ((lp.0 & 0xFFFF) as i16 as f64, ((lp.0 >> 16) & 0xFFFF) as i16 as f64);
        match msg {
            WM_CLOSE if !p.is_null() => {
                ((*p).on_input)(PanelInput::Toggle);
                return LRESULT(0);
            }
            // Clicking the panel must not take the keyboard from the mirror.
            WM_MOUSEACTIVATE => return LRESULT(if !p.is_null() && (*p).editing { MA_ACTIVATE } else { MA_NOACTIVATE } as isize),
            WM_MOUSEWHEEL if !p.is_null() && (*p).editing => {
                let delta = ((wp.0 >> 16) as u16) as i16;
                ((*p).on_input)(PanelInput::Scroll(if delta > 0 { -3 } else { 3 }));
                return LRESULT(0);
            }
            WM_CHAR if !p.is_null() && (*p).editing => {
                let unit = wp.0 as u16;
                if (0xD800..=0xDBFF).contains(&unit) { (*p).surrogate = Some(unit); }
                else {
                    let units = if let Some(high) = (*p).surrogate.take() { vec![high, unit] } else { vec![unit] };
                    for c in char::decode_utf16(units).flatten() { ((*p).on_input)(PanelInput::Character(c)); }
                }
                return LRESULT(0);
            }
            WM_KEYDOWN if !p.is_null() && (*p).editing && wp.0 == VK_F10.0 as usize && GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                ((*p).on_input)(PanelInput::Toggle);
                return LRESULT(0);
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                return LRESULT(1);
            }
            WM_MOUSEMOVE if !p.is_null() => {
                if !(*p).tracking {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    (*p).tracking = TrackMouseEvent(&mut t).is_ok();
                }
                let (x, y) = xy();
                ((*p).on_input)(PanelInput::Move(x, y));
                return LRESULT(0);
            }
            WM_MOUSELEAVE if !p.is_null() => {
                (*p).tracking = false;
                ((*p).on_input)(PanelInput::Leave);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN if !p.is_null() => {
                let (x, y) = xy();
                ((*p).on_input)(PanelInput::Down(x, y));
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

struct Fonts {
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    value: IDWriteTextFormat,
    small: IDWriteTextFormat,
    label: IDWriteTextFormat,
    center: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    /// The favorites' stars.
    star: IDWriteTextFormat,
    /// A tile's value, the unit after it, and its caption.
    big: IDWriteTextFormat,
    unit: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    /// The guide: a step's title and tag, wrapped text, commands.
    step: IDWriteTextFormat,
    tag: IDWriteTextFormat,
    pill: IDWriteTextFormat,
    wrap: IDWriteTextFormat,
    mono: IDWriteTextFormat,
    /// For measuring wrapped text.
    dw: IDWriteFactory,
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

impl Fonts {
    fn new(scale: f64) -> Result<Self> {
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let icon_family = if has_family(&dw, "Segoe Fluent Icons") { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
            let scale = scale as f32;
            let fmt = |family: PCWSTR, weight: DWRITE_FONT_WEIGHT, size: f32, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * scale, w!("en-us"))?;
                f.SetTextAlignment(align)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                f.SetTrimming(&trim, &dw.CreateEllipsisTrimmingSign(&f)?)?;
                Ok(f)
            };
            let text = w!("Segoe UI Variable Text");
            let wrapped = |family: PCWSTR, weight: DWRITE_FONT_WEIGHT, size: f32| -> Result<IDWriteTextFormat> {
                let f = fmt(family, weight, size, DWRITE_TEXT_ALIGNMENT_LEADING)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
                // A little tighter than the font's own: the guide is dense.
                f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, size * 1.24 * scale, size * 0.98 * scale)?;
                Ok(f)
            };
            Ok(Self {
                step: fmt(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.5, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                tag: fmt(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.0, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                pill: fmt(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.5, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                wrap: wrapped(text, DWRITE_FONT_WEIGHT_NORMAL, 11.0)?,
                mono: wrapped(w!("Consolas"), DWRITE_FONT_WEIGHT_NORMAL, 11.0)?,
                dw: dw.clone(),
                title: fmt(w!("Segoe UI Variable Display"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 15.0, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                body: fmt(text, DWRITE_FONT_WEIGHT_NORMAL, 12.0, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                value: fmt(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                small: fmt(text, DWRITE_FONT_WEIGHT_NORMAL, 11.0, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                label: fmt(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.5, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                center: fmt(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                icon: fmt(icon_family, DWRITE_FONT_WEIGHT_NORMAL, 11.0, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                star: fmt(icon_family, DWRITE_FONT_WEIGHT_NORMAL, 14.0, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                big: fmt(w!("Segoe UI Variable Display"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 15.0, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                unit: fmt(text, DWRITE_FONT_WEIGHT_NORMAL, 10.5, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                caption: fmt(text, DWRITE_FONT_WEIGHT_NORMAL, 10.5, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            })
        }
    }
}

/// What the bitmap shows: content (only while the card is out), the setup
/// guide in its place, hover, card position, handle opacity, open, the
/// tab's nudge, how far a page change has come, light mode.
type Drawn = (Option<Info>, Option<guide::View>, Option<Item>, f64, f64, bool, f64, f64, bool);

/// The card's "AI agents" button, logical px from the card's top left:
/// left of the close button.
const AGENTS_BUTTON: (f64, f64, f64, f64) = (CARD_W - INSET - 24.0 - 8.0 - 70.0, 14.0, 70.0, 24.0);

/// What the card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Card,
    Picker,
    Guide,
}

/// Going from one page to another: the card takes the new page's height
/// while the new content fades in and settles from a little lower down.
const PAGE: Duration = Duration::from_millis(260);
const PAGE_RISE: f64 = 10.0;

/// Ease-out cubic: quick at first, gentle at the end.
fn ease_out(p: f64) -> f64 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3)
}

/// Where the guide's flowing parts ended up, logical px from the card's
/// top: the "Try it" rows (top, height), the footer, the whole height.
#[derive(Debug, Clone, Copy, PartialEq)]
struct GuideGeom {
    rows: [(f64, f64); 2],
    footer: f64,
    height: f64,
}

impl Default for GuideGeom {
    fn default() -> Self {
        Self { rows: [(CARD_H - 120.0, 40.0), (CARD_H - 76.0, 30.0)], footer: CARD_H - 36.0, height: CARD_H }
    }
}

/// The guide's "Check now" link, logical px wide.
const CHECK_W: f64 = 72.0;
/// The height of a text button ("Edit", "Done", "Check now"), logical px.
const LINK_BUTTON_H: f64 = 24.0;

/// The guide's clickable things on a card drawn at `card`: Done, each
/// "Try it" row (copies it), "Check now".
fn guide_items(card: Rect, s: f64, g: &GuideGeom) -> Vec<(Item, Rect)> {
    let at = |x: f64, y: f64, w: f64, h: f64| Rect { x: card.x + x * s, y: card.y + y * s, w: w * s, h: h * s };
    let inner = CARD_W - 2.0 * INSET;
    let mut items = vec![(Item::Guide(GuideItem::Done), at(CARD_W - INSET - 48.0, 10.0, 48.0, 28.0))];
    for (i, (y, h)) in g.rows.into_iter().enumerate() {
        items.push((Item::Guide(GuideItem::Copy(i)), at(INSET, y, inner, h)));
    }
    items.push((Item::Guide(GuideItem::Check), at(CARD_W - INSET - CHECK_W, g.footer - 1.0, CHECK_W, LINK_BUTTON_H)));
    items
}

/// A settings path that wraps only between its steps.
fn breadcrumb(path: &str) -> String {
    path.split(" › ").map(|p| p.replace(' ', "\u{a0}").replace('-', "\u{2011}")).collect::<Vec<_>>().join("\u{a0}› ")
}

fn agents_button(card: Rect, s: f64) -> Rect {
    let (x, y, w, h) = AGENTS_BUTTON;
    Rect { x: card.x + x * s, y: card.y + y * s, w: w * s, h: h * s }
}

pub struct Panel {
    hwnd: HWND,
    owner: HWND,
    follow: Box<Follow>,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    size: (i32, i32),
    rt: ID2D1DCRenderTarget,
    fonts: Fonts,
    brush: Option<ID2D1SolidColorBrush>,
    theme: &'static Theme,
    layout: Layout,
    /// Top-left of the window, screen px.
    at: (i32, i32),
    open: bool,
    /// Card position 0 hidden .. 1 open, and its velocity (per second).
    shown: f64,
    velocity: f64,
    /// The handle's opacity (with the hover bar), and where it is heading.
    handle: f64,
    handle_on: bool,
    /// When the tab's nudge starts, its offset now (0..1), and how many
    /// more this session (0 once the panel has ever been opened).
    nudge: Option<Instant>,
    nudge_dx: f64,
    nudges: u8,
    last_tick: Instant,
    drawn: Option<Drawn>,
    /// Where the window was last put on screen (None: hidden).
    pushed: Option<(i32, i32)>,
    info: Option<Info>,
    /// The setup guide, shown instead of the card.
    guide: Option<guide::View>,
    /// The guide's layout (measured whenever it changes), and whether it
    /// had to drop the tips' explanations to fit the card.
    guide_geom: GuideGeom,
    guide_compact: bool,
    /// Measuring only: nothing is drawn.
    dry: bool,
    /// The page shown, the card's height (logical px) when the last change
    /// began, when it began and how far it has come (1: done), and the
    /// height last drawn.
    page: Page,
    page_from: f64,
    page_at: Option<Instant>,
    page_p: f64,
    card_h: f64,
    hover: Option<Item>,
    icons: HashMap<String, (Arc<favorites::Icon>, ID2D1Bitmap)>,
}

impl Panel {
    pub fn new(owner: isize, scale: f64, on_input: impl Fn(PanelInput) + 'static) -> Result<Self> {
        unsafe {
            // Everything that can fail comes before the window and the
            // owner's subclass, so a failure leaves nothing behind.
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                ..Default::default()
            };
            let rt = factory.CreateDCRenderTarget(&props)?;
            let fonts = Fonts::new(scale)?;
            let instance = GetModuleHandleW(None)?;
            let class = w!("LumipanePanel");
            let wc = WNDCLASSW { lpfnWndProc: Some(panel_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("Lumipane panel"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(HWND(owner as _)),
                None,
                Some(instance.into()),
                None,
            )?;
            let proc = Box::into_raw(Box::new(Proc { on_input: Box::new(on_input), tracking: false, editing: false, surrogate: None }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, proc as isize);
            let owner = HWND(owner as _);
            let follow = Box::new(Follow { panel: hwnd, offset: Cell::new((0, 0)) });
            let _ = SetWindowSubclass(owner, Some(follow_proc), FOLLOW_ID, &*follow as *const Follow as usize);
            Ok(Self {
                hwnd,
                owner,
                follow,
                dc: CreateCompatibleDC(None),
                bitmap: HBITMAP::default(),
                old: HGDIOBJ::default(),
                size: (0, 0),
                rt,
                fonts,
                brush: None,
                theme: Default::default(),
                layout: Layout::new(scale, Side::Right, 1.0, HANDLE_AT),
                at: (0, 0),
                open: false,
                shown: 0.0,
                velocity: 0.0,
                handle: 0.0,
                handle_on: false,
                nudge: None,
                nudge_dx: 0.0,
                nudges: if device::paths::data_dir_read_only().join(OPENED_MARKER).exists() { 0 } else { NUDGES },
                last_tick: Instant::now(),
                drawn: None,
                pushed: None,
                info: None,
                guide: None,
                guide_geom: GuideGeom::default(),
                guide_compact: false,
                dry: false,
                page: Page::Card,
                page_from: CARD_H,
                page_at: None,
                page_p: 1.0,
                card_h: CARD_H,
                hover: None,
                icons: HashMap::new(),
            })
        }
    }

    /// Beside the mirror window whose client area is `client` (screen px),
    /// Prefer the right, then the left; overlap the mirror if neither side fits.
    pub fn place(&mut self, client: RECT, work: RECT, scale: f64, handle: HandleAt) {
        let (layout, size, at) = placement(client, work, scale, handle);
        if (layout.scale - self.layout.scale).abs() > 1e-6
            && let Ok(f) = Fonts::new(layout.scale)
        {
            self.fonts = f;
        }
        self.at = at;
        if layout != self.layout || size != self.size {
            self.layout = layout;
            if size != self.size {
                self.resize(size.0, size.1);
            }
            self.drawn = None;
            self.measure_guide();
        }
        self.render();
    }

    fn resize(&mut self, w: i32, h: i32) {
        unsafe {
            if !self.bitmap.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                self.bitmap = HBITMAP::default();
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w.max(1),
                    biHeight: -h.max(1),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            if let Ok(b) = CreateDIBSection(Some(self.dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                self.bitmap = b;
                self.old = SelectObject(self.dc, b.into());
            }
            self.size = (w, h);
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The card is (at least partly) out: its numbers are worth keeping fresh.
    pub fn card_visible(&self) -> bool {
        self.open || self.shown > 0.0
    }

    /// Gone at once, no animation (full screen, the iPad display, minimise):
    /// the window is about to move or vanish under it.
    pub fn hide_now(&mut self) {
        self.focus_editor(false);
        self.open = false;
        self.handle_on = false;
        (self.shown, self.velocity, self.handle) = (0.0, 0.0, 0.0);
        (self.nudge, self.nudge_dx) = (None, 0.0);
        self.render();
    }

    /// Anything on screen (the handle, or the card on its way).
    pub fn is_visible(&self) -> bool {
        self.open || self.shown > 0.0 || self.handle > 0.0 || self.handle_on
    }

    pub fn set_open(&mut self, open: bool) {
        if self.open == open {
            return;
        }
        self.open = open;
        if !open { self.focus_editor(false); }
        // Found: no more nudging, now or in later sessions.
        if open && self.nudges > 0 {
            self.nudges = 0;
            let dir = device::paths::data_dir();
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join(OPENED_MARKER), b"1");
        }
        if open {
            (self.nudge, self.nudge_dx) = (None, 0.0);
        }
        if !animations_on() {
            self.shown = if open { 1.0 } else { 0.0 };
            self.velocity = 0.0;
        }
        self.last_tick = Instant::now();
        self.render();
    }

    /// The handle shows with the hover bar.
    pub fn show_handle(&mut self, on: bool) {
        if self.handle_on == on {
            return;
        }
        self.handle_on = on;
        let animate = animations_on();
        if !animate {
            self.handle = if on { 1.0 } else { 0.0 };
        }
        // Once faded in, the tab nudges out (until the panel is found).
        if on && animate && !self.open && self.nudges > 0 && self.nudge.is_none() {
            self.nudges -= 1;
            self.nudge = Some(Instant::now() + FADE);
        }
        self.last_tick = Instant::now();
        self.render();
    }

    /// Advance the animations; true while one is running.
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().min(0.05);
        self.last_tick = now;
        let target = if self.open { 1.0 } else { 0.0 };
        let mut moving = false;
        if self.shown != target || self.velocity != 0.0 {
            let (x, v) = spring(self.shown, self.velocity, target, dt);
            (self.shown, self.velocity) = (x, v);
            if (x - target).abs() < 1e-3 && v.abs() < 1e-2 {
                (self.shown, self.velocity) = (target, 0.0);
            }
            moving = true;
        }
        let h = if self.handle_on { 1.0 } else { 0.0 };
        if self.handle != h {
            let step = dt / FADE.as_secs_f64();
            self.handle = if h > self.handle { (self.handle + step).min(1.0) } else { (self.handle - step).max(0.0) };
            moving = true;
        }
        if let Some(start) = self.nudge {
            if now >= start + NUDGE {
                (self.nudge, self.nudge_dx) = (None, 0.0);
            } else {
                self.nudge_dx = nudge_at(now.saturating_duration_since(start).as_secs_f64());
            }
            moving = true;
        }
        if let Some(start) = self.page_at {
            let p = now.saturating_duration_since(start).as_secs_f64() / PAGE.as_secs_f64();
            if p >= 1.0 {
                (self.page_at, self.page_p) = (None, 1.0);
            } else {
                self.page_p = p;
            }
            moving = true;
        }
        if moving {
            self.render();
        }
        self.shown != target || self.handle != h || self.nudge.is_some() || self.page_at.is_some()
    }

    /// What the card shows now.
    fn current_page(&self) -> Page {
        if self.guide.is_some() {
            Page::Guide
        } else if self.info.as_ref().is_some_and(|i| i.apps.editing) {
            Page::Picker
        } else {
            Page::Card
        }
    }

    /// The card's height for the page shown, logical px.
    fn page_height(&self) -> f64 {
        match self.page {
            Page::Guide => self.guide_geom.height.min(CARD_H),
            Page::Picker => CARD_H,
            Page::Card => self.info.as_ref().map_or(CARD_H, card_height),
        }
    }

    /// A new page while the card is out: animate to it.
    fn track_page(&mut self) {
        let page = self.current_page();
        if page == self.page {
            return;
        }
        self.page = page;
        if self.shown >= 0.5 && animations_on() {
            (self.page_from, self.page_at, self.page_p) = (self.card_h, Some(Instant::now()), 0.0);
        } else {
            (self.page_at, self.page_p) = (None, 1.0);
        }
    }

    /// Lay the guide out without drawing it: its height and where its
    /// buttons are. Without room for everything, the tips lose their
    /// explanations.
    fn measure_guide(&mut self) {
        let Some(g) = self.guide.clone() else { return };
        let f = self.fonts.clone_formats();
        let card = self.layout.card;
        self.dry = true;
        self.guide_compact = false;
        let mut geom = self.draw_guide(&g, card, &f);
        if geom.as_ref().is_ok_and(|g| g.height > CARD_H) {
            self.guide_compact = true;
            geom = self.draw_guide(&g, card, &f);
        }
        self.dry = false;
        match geom {
            Ok(geom) => self.guide_geom = geom,
            Err(e) => tracing::warn!("panel guide: {e}"),
        }
    }

    pub fn enabled(&self, item: Item) -> bool {
        clickable(self.info.as_ref(), item)
    }

    /// What is under (x, y) in the panel's client pixels.
    pub fn hit(&self, x: f64, y: f64) -> Option<Item> {
        if !self.is_visible() {
            return None;
        }
        let card = self.layout.card_at(self.shown);
        let s = self.layout.scale;
        if self.guide.is_some() && self.shown >= 0.9 {
            if self.layout.hit(x, y, self.shown) == Some(Item::Handle) { return Some(Item::Handle); }
            guide_items(card, s, &self.guide_geom).into_iter().find(|(_, r)| inside(*r, x, y)).map(|(i, _)| i)
        } else if self.info.as_ref().is_some_and(|i| i.apps.editing) && self.shown >= 0.9 {
            if self.layout.hit(x, y, self.shown) == Some(Item::Handle) { return Some(Item::Handle); }
            self.layout.picker_items(card).into_iter().find(|(_, r)| inside(*r, x, y)).map(|(i, _)| i)
        } else if self.shown >= 0.9 && self.info.is_some() && inside(agents_button(card, s), x, y) {
            Some(Item::Guide(GuideItem::Open))
        } else { self.layout.hit(x, y, self.shown) }
    }

    /// The setup guide in place of the card (None: the card).
    pub fn set_guide(&mut self, guide: Option<guide::View>) {
        if self.guide != guide {
            self.guide = guide;
            self.measure_guide();
            self.render();
        }
    }

    /// New content: redraw if it changed.
    pub fn sync(&mut self, info: Info) {
        let editing = info.apps.editing && self.open;
        self.focus_editor(editing);
        self.icons.retain(|id, _| info.apps.tiles.iter().chain(&info.apps.rows).any(|t| &t.id == id && t.icon.is_some()));
        self.info = Some(info);
        self.render();
    }

    fn focus_editor(&mut self, editing: bool) {
        unsafe {
            let p = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut Proc;
            if p.is_null() || (*p).editing == editing { return; }
            (*p).editing = editing;
            (*p).surrogate = None;
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, if editing { style & !(WS_EX_NOACTIVATE.0 as isize) } else { style | WS_EX_NOACTIVATE.0 as isize });
            let target = if editing { self.hwnd } else { self.owner };
            let _ = SetForegroundWindow(target);
            let _ = SetFocus(Some(target));
        }
    }

    /// Windows' light or dark mode, as the bar and the pages.
    pub fn set_theme(&mut self, theme: &'static Theme) {
        if self.theme.light != theme.light {
            self.theme = theme;
            self.render();
        }
    }

    /// The control under the pointer.
    pub fn set_hover(&mut self, hover: Option<Item>) {
        if self.hover != hover {
            self.hover = hover;
            self.render();
        }
    }

    /// Redraw and move the window only when something changed; hidden while
    /// there is nothing to show or the mirror window is minimised or hidden.
    fn render(&mut self) {
        let owner_shown = unsafe { IsWindowVisible(self.owner).as_bool() && !IsIconic(self.owner).as_bool() };
        if !self.is_visible() || !owner_shown {
            self.drawn = None;
            if self.pushed.take().is_some() {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            return;
        }
        self.track_page();
        let card = self.shown > 0.0;
        let key = (
            self.info.clone().filter(|_| card),
            self.guide.clone().filter(|_| card),
            self.hover,
            self.shown,
            self.handle,
            self.open,
            self.nudge_dx,
            self.page_p,
            self.theme.light,
        );
        let redraw = self.drawn.as_ref() != Some(&key);
        if redraw {
            if let Err(e) = self.draw(key.0.as_ref()) {
                tracing::warn!("panel: {e}");
                return;
            }
            self.drawn = Some(key);
        }
        if redraw || self.pushed != Some(self.at) {
            self.update();
        }
    }

    /// Push the bitmap and position to the window.
    fn update(&mut self) {
        unsafe {
            if self.bitmap.is_invalid() {
                return;
            }
            self.pushed = Some(self.at);
            let dst = POINT { x: self.at.0, y: self.at.1 };
            let mut owner = RECT::default();
            if GetWindowRect(self.owner, &mut owner).is_ok() {
                self.follow.offset.set((dst.x - owner.left, dst.y - owner.top));
            }
            let size = SIZE { cx: self.size.0, cy: self.size.1 };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(self.hwnd, None, Some(&dst), Some(&size), Some(self.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    fn color(&mut self, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        unsafe {
            if self.brush.is_none() {
                self.brush = Some(self.rt.CreateSolidColorBrush(&c, None)?);
            }
            let b = self.brush.clone().unwrap();
            b.SetColor(&c);
            Ok(b)
        }
    }

    fn fill(&mut self, r: Rect, radius: f64, c: D2D1_COLOR_F) -> Result<()> {
        if self.dry {
            return Ok(());
        }
        let b = self.color(c)?;
        unsafe { self.rt.FillRoundedRectangle(&rounded(r, radius), &b) };
        Ok(())
    }

    fn text(&mut self, s: &str, f: &IDWriteTextFormat, r: Rect, c: D2D1_COLOR_F) -> Result<()> {
        if self.dry {
            return Ok(());
        }
        let wide: Vec<u16> = s.encode_utf16().collect();
        let brush = self.color(c)?;
        unsafe { self.rt.DrawText(&wide, f, &rect(r), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL) };
        Ok(())
    }

    /// One line of text's width, px.
    fn width(&self, s: &str, f: &IDWriteTextFormat, dw: &IDWriteFactory) -> Result<f64> {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe { dw.CreateTextLayout(&wide, f, 10_000.0, 1_000.0)?.GetMetrics(&mut m)? };
        Ok(m.widthIncludingTrailingWhitespace as f64)
    }

    /// A text button on a soft tint: drawn exactly where it answers, its
    /// right edge in line with the rest of the card.
    fn link(&mut self, s: &str, r: Rect, hover: bool, f: &Fonts) -> Result<()> {
        let t = &self.theme.panel;
        self.fill(r, 7.0 * self.layout.scale, if hover { t.accent_tint_hover } else { t.accent_tint })?;
        self.text(s, &f.center, r, if hover { t.text } else { t.accent_text })
    }

    fn app_icon(&mut self, tile: &favorites::Tile, r: Rect, opacity: f32, f: &Fonts) -> Result<()> {
        if let Some(icon) = &tile.icon {
            if self.icons.get(&tile.id).is_none_or(|(old, _)| !Arc::ptr_eq(old, icon)) {
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0, dpiY: 96.0,
                };
                if let Ok(bitmap) = unsafe { self.rt.CreateBitmap(D2D_SIZE_U { width: icon.width, height: icon.height },
                    Some(icon.bgra.as_ptr().cast()), icon.width * 4, &props) } {
                    self.icons.insert(tile.id.clone(), (icon.clone(), bitmap));
                }
            }
            if let Some((_, bitmap)) = self.icons.get(&tile.id) {
                unsafe { self.rt.DrawBitmap(bitmap, Some(&rect(r)), opacity, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None); }
                return Ok(());
            }
        }
        let t = &self.theme.panel;
        self.fill(r, 6.0 * self.layout.scale, faded(t.button, opacity))?;
        self.text(&tile.name.chars().next().unwrap_or('?').to_uppercase().to_string(), &f.center, r, faded(t.text, opacity))
    }

    fn draw_picker(&mut self, info: &Info, card: Rect, f: &Fonts) -> Result<()> {
        let s = self.layout.scale;
        let at = |x: f64, y: f64, w: f64, h: f64| Rect { x: card.x + x*s, y: card.y + y*s, w: w*s, h: h*s };
        let inner = CARD_W - INSET * 2.0;
        let t = &self.theme.panel;
        self.text("Favorite apps", &f.title, at(INSET, 12.0, inner - 54.0, 24.0), t.text)?;
        self.link("Done", at(CARD_W - INSET - 48.0, 10.0, 48.0, 28.0), self.hover == Some(Item::DoneApps), f)?;
        // The search field: a hint until something is typed, then the words
        // with a caret after them.
        let field = at(INSET, 48.0, inner, 30.0);
        self.fill(field, 8.0*s, t.button)?;
        self.text("\u{E721}", &f.icon, at(INSET + 4.0, 48.0, 24.0, 30.0), t.text_faint)?;
        let words = at(INSET + 30.0, 48.0, inner - 40.0, 30.0);
        let typed = !info.apps.query.is_empty();
        if typed {
            self.text(&info.apps.query, &f.body, words, t.text)?;
        } else {
            self.text("Search apps", &f.body, Rect { x: words.x + 3.0*s, ..words }, t.text_faint)?;
        }
        let end = if typed { self.width(&info.apps.query, &f.body, &f.dw)?.min(words.w) + 1.0*s } else { 0.0 };
        self.fill(Rect { x: words.x + end, y: field.y + 8.0*s, w: (1.2*s).max(1.0), h: field.h - 16.0*s }, 0.0, t.accent_text)?;
        let items = self.layout.picker_items(card);
        for (i, tile) in info.apps.rows.iter().enumerate() {
            let item = Item::AppRow(i);
            let r = items.iter().find(|(id, _)| *id == item).unwrap().1;
            let on = info.enabled(item);
            if self.hover == Some(item) && on { self.fill(r, 8.0*s, t.hover)?; }
            self.app_icon(tile, Rect { x: r.x + 4.0*s, y: r.y + 4.0*s, w: 28.0*s, h: 28.0*s }, if on { 1.0 } else { 0.35 }, f)?;
            self.text(&tile.name, &f.body, Rect { x: r.x + 42.0*s, w: r.w - 74.0*s, ..r }, if on { t.text } else { t.disabled })?;
            // Segoe Fluent Icons FavoriteStarFill / FavoriteStar.
            let c = if !on { t.disabled } else if tile.starred { t.accent_text } else { t.text_faint };
            self.text(if tile.starred { "\u{E735}" } else { "\u{E734}" }, &f.star, Rect { x: r.x + r.w - 30.0*s, w: 26.0*s, ..r }, c)?;
        }
        if !info.apps.note.is_empty() {
            self.text(&info.apps.note, &f.small, at(INSET, 80.0, inner, 16.0), t.text_soft)?;
        }
        let range = if info.apps.total == 0 { "0 apps".into() }
            else { format!("{}–{} of {}", info.apps.offset + 1, info.apps.offset + info.apps.rows.len(), info.apps.total) };
        self.text(&format!("{} of 8 favorites · {range}", info.apps.count), &f.small, at(INSET, 568.0, inner, 20.0), t.text_soft)?;
        self.text("Scroll for more apps · Esc closes", &f.small, at(INSET, 590.0, inner, 20.0), t.text_faint)?;
        Ok(())
    }

    fn draw(&mut self, info: Option<&Info>) -> Result<()> {
        let l = self.layout;
        let f = self.fonts.clone_formats();
        unsafe {
            let bounds = RECT { left: 0, top: 0, right: self.size.0, bottom: self.size.1 };
            self.rt.BindDC(self.dc, &bounds)?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
        }
        let guide = self.guide.clone().filter(|_| self.shown > 0.0);
        let info = info.filter(|_| self.shown > 0.0);
        if guide.is_some() || info.is_some() {
            // Mid-change, the card grows or shrinks to the new page while
            // its content fades in, rising into place.
            let target = self.page_height();
            let e = ease_out(self.page_p);
            let h = if self.page_p >= 1.0 { target } else { self.page_from + (target - self.page_from) * e };
            self.card_h = h;
            let card = Rect { h: h * l.scale, ..l.card_at(self.shown) };
            self.card_back(card)?;
            let changing = self.page_p < 1.0;
            if changing {
                self.push_page(card, e)?;
            }
            let drawn = match (&guide, info) {
                (Some(g), _) => self.draw_guide(g, card, &f).map(|geom| self.guide_geom = geom),
                (None, Some(info)) => self.draw_card(info, card, &f),
                (None, None) => Ok(()),
            };
            if changing {
                unsafe {
                    self.rt.SetTransform(&windows_numerics::Matrix3x2::identity());
                    self.rt.PopLayer();
                }
            }
            drawn?;
        }
        // The handle, on top of the card passing under it.
        let alpha = if self.open || self.shown > 0.0 { 1.0 } else { self.handle as f32 };
        if alpha > 0.0 {
            self.draw_handle(alpha)?;
        }
        unsafe { self.rt.EndDraw(None, None)? };
        Ok(())
    }

    /// A tab standing out of the phone's frame, with a chevron toward where
    /// the card goes (back toward the phone while it is out). Its inner
    /// corners reach past the window's edge, so only the outer ones show.
    fn draw_handle(&mut self, alpha: f32) -> Result<()> {
        let l = self.layout;
        let s = l.scale;
        let h = l.handle;
        // Too faint to see, but the layered window takes clicks wherever
        // alpha isn't 0: the handle's whole reach.
        self.fill(l.handle_hit(), 0.0, rgba(0.0, 0.0, 0.0, 1.0 / 255.0))?;
        let (w, r, dx) = (TAB_W * s, TAB_R * s, self.nudge_dx * NUDGE_PX * s);
        // Tucked deep enough that a nudge doesn't round its inner corners.
        let tuck = 2.0 * r;
        let y = h.y + h.h / 2.0 - TAB_H * s / 2.0;
        let tab = match l.side {
            Side::Right => Rect { x: dx - tuck, y, w: w + tuck, h: TAB_H * s },
            Side::Left => Rect { x: l.size.0 - w - dx, y, w: w + tuck, h: TAB_H * s },
        };
        // Its own face, without the part tucked past the frame.
        let face = match l.side {
            Side::Right => Rect { x: tab.x + tuck, w, ..tab },
            Side::Left => Rect { w, ..tab },
        };
        let hover = self.hover == Some(Item::Handle);
        for i in 1..=3 {
            let d = i as f64 * 1.5 * s;
            self.fill(Rect { y: tab.y + 1.5 * s, ..grow(tab, d) }, r + d, rgba(0.0, 0.0, 0.0, 0.09 * alpha))?;
        }
        // One flat face with a hairline, its own colour under the pointer.
        let t = &self.theme.panel;
        let (edge, base, mark) = if hover { (t.tab_edge_hover, t.tab_hover, t.tab_mark_hover) } else { (t.tab_edge, t.tab, t.tab_mark) };
        self.fill(grow(tab, 1.0), r + 1.0, faded(edge, alpha))?;
        self.fill(tab, r, faded(base, alpha))?;
        // Outward closed, back toward the phone open (Segoe Fluent Icons
        // ChevronRight / ChevronLeft).
        let out = !(self.open || self.shown > 0.5);
        let glyph = if out == (l.side == Side::Right) { "\u{E76C}" } else { "\u{E76B}" };
        let f = self.fonts.clone_formats();
        self.text(glyph, &f.icon, face, faded(mark, alpha))
    }

    /// A soft shadow, then a hairline edge, then the card.
    fn card_back(&mut self, card: Rect) -> Result<()> {
        let s = self.layout.scale;
        let radius = 14.0 * s;
        for i in 1..=4 {
            let d = i as f64 * 2.5 * s;
            self.fill(Rect { y: card.y + 2.0 * s, ..grow(card, d) }, radius + d, rgba(0.0, 0.0, 0.0, 0.05))?;
        }
        // Solid under the edge: the shadow must not show through it.
        let t = &self.theme.panel;
        self.fill(grow(card, 1.0), radius + 1.0, t.body)?;
        self.fill(grow(card, 1.0), radius + 1.0, t.edge)?;
        self.fill(card, radius, t.body)
    }

    /// The new page's content, faded and lowered by how far the change has
    /// come (`e`), kept inside the card.
    fn push_page(&mut self, card: Rect, e: f64) -> Result<()> {
        unsafe {
            let layer = self.rt.CreateLayer(None)?;
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: rect(card),
                geometricMask: std::mem::ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity: e as f32,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            self.rt.PushLayer(&params, &layer);
            let rise = (1.0 - e) * PAGE_RISE * self.layout.scale;
            self.rt.SetTransform(&windows_numerics::Matrix3x2::translation(0.0, rise as f32));
        }
        Ok(())
    }

    /// The card's content; `card` is the card as drawn (its back is).
    fn draw_card(&mut self, info: &Info, card: Rect, f: &Fonts) -> Result<()> {
        let s = self.layout.scale;
        let at = |x: f64, y: f64, w: f64, h: f64| Rect { x: card.x + x * s, y: card.y + y * s, w: w * s, h: h * s };
        let inner = CARD_W - 2.0 * INSET;

        if info.apps.editing { return self.draw_picker(info, card, f); }

        let t = &self.theme.panel;
        let agents = agents_button(card, s);
        self.text(&info.title, &f.title, at(INSET, 14.0, AGENTS_BUTTON.0 - INSET - 6.0, 20.0), t.text)?;
        self.text(&info.subtitle, &f.small, at(INSET, 36.0, inner, 16.0), t.text_soft)?;
        let hover = self.hover == Some(Item::Guide(GuideItem::Open));
        self.fill(agents, agents.h / 2.0, if hover { t.accent_tint_hover } else { t.accent_tint })?;
        self.text("AI agents", &f.center, agents, if hover { t.text } else { t.accent_text })?;
        let items = self.layout.items(card);
        let get = |i: Item| items.iter().find(|x| x.0 == i).unwrap().1;
        let close = get(Item::Close);
        let hover = self.hover == Some(Item::Close);
        self.fill(close, close.w / 2.0, if hover { t.button_hover } else { t.button })?;
        self.text("\u{E711}", &f.icon, close, if hover { t.text } else { t.text_soft })?;

        // USB / Wi-Fi: the one in use raised, the one being switched to
        // tinted with the accent.
        let track = at(INSET, LINK_Y, inner, LINK_H);
        self.fill(track, 9.0 * s, t.button)?;
        for (item, link) in [(Item::Usb, Transport::Usb), (Item::Wifi, Transport::Wifi)] {
            let r = get(item);
            let seg = grow(r, -2.0 * s);
            let pending = info.switching == Some(link);
            let enabled = info.enabled(item);
            let hover = enabled && self.hover == Some(item);
            if pending {
                self.fill(seg, 7.0 * s, t.accent_tint_hover)?;
            } else if info.link == Some(link) {
                self.fill(Rect { y: seg.y + 1.0 * s, ..seg }, 7.0 * s, rgba(0.0, 0.0, 0.0, 0.10))?;
                self.fill(seg, 7.0 * s, t.chosen)?;
            } else if hover {
                self.fill(seg, 7.0 * s, t.hover)?;
            }
            let name = transport_name(link);
            let (name, c) = if pending {
                (format!("{name}…"), t.text)
            } else if info.link == Some(link) {
                (name.to_string(), t.text)
            } else {
                (name.to_string(), if enabled { t.text_soft } else { t.disabled })
            };
            self.text(&name, &f.center, r, c)?;
        }

        // The key numbers, large, each with its unit small beside it.
        let tw = (inner - 2.0 * TILE_GAP) / 3.0;
        for (i, (label, caption)) in KEY_STATS.into_iter().enumerate() {
            let r = at(INSET + i as f64 * (tw + TILE_GAP), TILES_Y, tw, TILE_H);
            self.fill(r, 10.0 * s, t.group)?;
            let (number, unit) = split_value(info.value(label));
            let nw = self.width(number, &f.big, &f.dw)?;
            let uw = if unit.is_empty() { 0.0 } else { self.width(unit, &f.unit, &f.dw)? + 3.0 * s };
            let x = r.x + (r.w - nw - uw) / 2.0;
            let c = if number == "—" { t.text_faint } else { t.text };
            self.text(number, &f.big, Rect { x, y: r.y + 7.0 * s, w: nw + 1.0, h: 26.0 * s }, c)?;
            self.text(unit, &f.unit, Rect { x: x + nw + 3.0 * s, y: r.y + 9.0 * s, w: uw + 1.0, h: 26.0 * s }, t.text_soft)?;
            self.text(caption, &f.caption, Rect { y: r.y + 33.0 * s, h: 14.0 * s, ..r }, t.text_soft)?;
        }

        // Phone controls, one group. Dimming is a button, not a switch: the
        // phone can't be asked how bright it is.
        self.text("PHONE", &f.label, at(INSET, PHONE_Y, inner, 14.0), t.text_faint)?;
        let group = at(INSET, PHONE_Y + LABEL, inner, 3.0 * ROW_H);
        self.fill(group, 10.0 * s, t.group)?;
        let enabled = info.enabled(Item::Brightness);
        let r = get(Item::Brightness);
        let hover = enabled && self.hover == Some(Item::Brightness);
        if hover {
            self.fill(grow(r, -2.0 * s), 8.0 * s, t.hover)?;
        }
        let action = match info.brightness.toggle_command() {
            Some(BrightnessCommand::Restore) => "Restore",
            None if info.brightness == Brightness::Busy => "Wait…",
            _ => "Dim",
        };
        let bw = 62.0 * s;
        let button = Rect { x: r.x + r.w - 12.0 * s - bw, y: r.y + (r.h - 24.0 * s) / 2.0, w: bw, h: 24.0 * s };
        self.fill(button, button.h / 2.0, if !enabled { t.group } else if hover { t.button_hover } else { t.button })?;
        self.text(action, &f.center, button, if enabled { t.text } else { t.disabled })?;
        let label = Rect { x: r.x + 12.0 * s, w: button.x - r.x - 20.0 * s, ..r };
        self.text("Screen brightness", &f.body, label, if enabled { t.text } else { t.disabled })?;
        for (item, label, on, enabled) in [
            (Item::Sound, "Sound on this PC", info.sound == Some(true), info.sound.is_some()),
            (Item::AutoRotate, "Auto-rotate", info.auto_rotate, true),
        ] {
            let r = get(item);
            if enabled && self.hover == Some(item) {
                self.fill(grow(r, -2.0 * s), 8.0 * s, t.hover)?;
            }
            self.text(label, &f.body, Rect { x: r.x + 12.0 * s, w: r.w - 68.0 * s, ..r }, if enabled { t.text } else { t.disabled })?;
            let sw = Rect { x: r.x + r.w - 50.0 * s, y: r.y + (r.h - 22.0 * s) / 2.0, w: 38.0 * s, h: 22.0 * s };
            let color = match (enabled, on) {
                (false, _) => t.switch_disabled,
                (true, true) => t.switch_on,
                (true, false) => t.switch_off,
            };
            self.fill(sw, sw.h / 2.0, color)?;
            let k = 9.0 * s;
            let cx = if on { sw.x + sw.w - sw.h / 2.0 } else { sw.x + sw.h / 2.0 };
            let knob = D2D1_ELLIPSE {
                point: windows_numerics::Vector2 { X: cx as f32, Y: (sw.y + sw.h / 2.0) as f32 },
                radiusX: k as f32,
                radiusY: k as f32,
            };
            let b = self.color(if enabled { t.knob } else { t.knob_disabled })?;
            unsafe { self.rt.FillEllipse(&knob, &b) };
        }
        for i in 1..3 {
            let y = (group.y + i as f64 * ROW_H * s).round();
            self.fill(Rect { x: group.x + 12.0 * s, y, w: group.w - 24.0 * s, h: 1.0 }, 0.0, t.line)?;
        }

        // The label is level with its button.
        self.text("APPS", &f.label, at(INSET, APPS_Y - EDIT_UP + (EDIT_H - 14.0) / 2.0, inner - 54.0, 14.0), t.text_faint)?;
        self.link("Edit", get(Item::EditApps), self.hover == Some(Item::EditApps), f)?;
        for (i, tile) in info.apps.tiles.iter().enumerate() {
            let item = Item::Favorite(i);
            let r = get(item);
            let on = info.enabled(item);
            if self.hover == Some(item) && on { self.fill(r, 8.0*s, t.hover)?; }
            self.app_icon(tile, Rect { x: r.x + (r.w - 34.0*s)/2.0, y: r.y + 2.0*s, w: 34.0*s, h: 34.0*s }, if on { 1.0 } else { 0.35 }, f)?;
            self.text(&tile.name, &f.caption, Rect { y: r.y + 37.0*s, h: 15.0*s, ..r }, if on { t.text_soft } else { t.disabled })?;
        }
        if info.apps.tiles.is_empty() {
            let note = if info.apps.note.is_empty() { "No favorites yet. Edit to choose some." } else { &info.apps.note };
            let r = at(INSET, FAV_Y, inner, FAV_STEP - 4.0);
            self.fill(r, 10.0 * s, t.group)?;
            self.text(note, &f.caption, r, t.text_soft)?;
        }

        // Everything else, in a quiet list.
        let y = details_y(info);
        let rows: Vec<_> = info.details().cloned().collect();
        self.text("DETAILS", &f.label, at(INSET, y, inner, 14.0), t.text_faint)?;
        let group = at(INSET, y + LABEL, inner, rows.len() as f64 * DETAIL_H);
        self.fill(group, 10.0 * s, t.group)?;
        for (i, (label, value)) in rows.iter().enumerate() {
            let r = at(INSET + 12.0, y + LABEL + i as f64 * DETAIL_H, inner - 24.0, DETAIL_H);
            self.text(label, &f.body, r, t.text_soft)?;
            self.text(value, &f.value, r, if value == "—" { t.text_faint } else { t.text })?;
            if i > 0 {
                self.fill(Rect { y: r.y.round(), h: 1.0, ..r }, 0.0, t.line)?;
            }
        }
        Ok(())
    }
}

impl Panel {
    /// Wrapped text at (x, y), `w` wide; its height, px.
    fn para(&mut self, s: &str, format: &IDWriteTextFormat, dw: &IDWriteFactory, (x, y): (f64, f64), w: f64, c: D2D1_COLOR_F) -> Result<f64> {
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let layout = dw.CreateTextLayout(&wide, format, w.max(1.0) as f32, 10_000.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            if !self.dry {
                let brush = self.color(c)?;
                let origin = windows_numerics::Vector2 { X: x as f32, Y: y as f32 };
                self.rt.DrawTextLayout(origin, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            Ok(m.height as f64)
        }
    }

    /// Wrapped text's height, px, without drawing it.
    fn measure(&mut self, s: &str, format: &IDWriteTextFormat, dw: &IDWriteFactory, w: f64) -> Result<f64> {
        let dry = std::mem::replace(&mut self.dry, true);
        let h = self.para(s, format, dw, (0.0, 0.0), w, rgba(0.0, 0.0, 0.0, 0.0));
        self.dry = dry;
        h
    }

    /// A round step mark: filled, or a ring.
    fn circle(&mut self, r: Rect, c: D2D1_COLOR_F, ring: bool) -> Result<()> {
        if self.dry {
            return Ok(());
        }
        let e = D2D1_ELLIPSE {
            point: windows_numerics::Vector2 { X: (r.x + r.w / 2.0) as f32, Y: (r.y + r.h / 2.0) as f32 },
            radiusX: (r.w / 2.0) as f32,
            radiusY: (r.h / 2.0) as f32,
        };
        let b = self.color(c)?;
        unsafe {
            if ring {
                self.rt.DrawEllipse(&e, &b, (1.2 * self.layout.scale) as f32, None);
            } else {
                self.rt.FillEllipse(&e, &b);
            }
        }
        Ok(())
    }

    /// "Let AI agents use your iPhone": how far setup has come, the steps
    /// (done ones fold to their title), tips, commands to try and the
    /// footer. Measured with `dry`: it returns where things went.
    fn draw_guide(&mut self, g: &guide::View, card: Rect, f: &Fonts) -> Result<GuideGeom> {
        let s = self.layout.scale;
        let at = |x: f64, y: f64, w: f64, h: f64| Rect { x: card.x + x * s, y: card.y + y * s, w: w * s, h: h * s };
        let inner = CARD_W - 2.0 * INSET;
        let t = &self.theme.panel;
        let (done_fill, done_mark) = (self.theme.done, self.theme.on_done);
        let hover = |p: &Self, i: GuideItem| p.hover == Some(Item::Guide(i));
        let x = card.x + INSET * s;
        let full_w = inner * s;

        self.text("AI agents", &f.title, at(INSET, 14.0, inner - 54.0, 20.0), t.text)?;
        let done = at(CARD_W - INSET - 48.0, 10.0, 48.0, 28.0);
        self.link("Done", done, hover(self, GuideItem::Done), f)?;
        let mut y = card.y + 40.0 * s;
        y += self.para("Let an AI agent on this PC use your iPhone.", &f.wrap, &f.dw, (x, y), full_w, t.text_soft)?;
        y += 10.0 * s;

        // Ready, or how many required steps are left.
        let (done_n, total) = guide::progress(&g.steps);
        if done_n == total {
            let b = Rect { x, y, w: full_w, h: 46.0 * s };
            self.fill(b, 10.0 * s, t.good_tint)?;
            let c = Rect { x: x + 10.0 * s, y: y + 10.0 * s, w: 26.0 * s, h: 26.0 * s };
            self.circle(c, done_fill, false)?;
            self.text("\u{E73E}", &f.icon, c, done_mark)?;
            let tx = x + 46.0 * s;
            let tw = full_w - 52.0 * s;
            self.text("Ready for agents", &f.step, Rect { x: tx, y: y + 6.0 * s, w: tw, h: 18.0 * s }, t.text)?;
            self.text("Everything needed is on.", &f.small, Rect { x: tx, y: y + 24.0 * s, w: tw, h: 16.0 * s }, t.text_soft)?;
            y += 58.0 * s;
        } else {
            let line = Rect { x, y, w: full_w, h: 14.0 * s };
            self.text("Setup", &f.label, line, t.text)?;
            self.text(&guide::left(done_n, total), &f.tag, line, t.accent_text)?;
            y += 19.0 * s;
            let bar = Rect { x, y, w: full_w, h: 4.0 * s };
            self.fill(bar, 2.0 * s, t.button)?;
            if done_n > 0 {
                self.fill(Rect { w: bar.w * done_n as f64 / total.max(1) as f64, ..bar }, 2.0 * s, t.accent)?;
            }
            y += 16.0 * s;
        }

        // The steps: done ones are just their title.
        let mark_d = 18.0 * s;
        let text_x = x + 26.0 * s;
        let text_w = full_w - 26.0 * s;
        for (i, step) in g.steps.iter().filter(|st| st.mark != Mark::Tip).enumerate() {
            let c = Rect { x, y: y + 0.5 * s, w: mark_d, h: mark_d };
            match step.mark {
                Mark::Done => {
                    self.circle(c, done_fill, false)?;
                    self.text("\u{E73E}", &f.icon, c, done_mark)?;
                }
                Mark::Needed => {
                    self.circle(c, t.accent, false)?;
                    self.text(&(i + 1).to_string(), &f.center, c, t.on_accent)?;
                }
                Mark::Unknown | Mark::Optional | Mark::Tip => {
                    self.circle(c, self.theme.outline, true)?;
                    self.text(&(i + 1).to_string(), &f.center, c, t.text_soft)?;
                }
            }
            let folded = step.mark == Mark::Done;
            let title = Rect { x: text_x, y, w: text_w - 56.0 * s, h: 19.0 * s };
            self.text(step.title, &f.step, title, if folded { t.text_soft } else { t.text })?;
            match step.mark {
                Mark::Needed => {
                    let pill = Rect { x: text_x + text_w - 42.0 * s, y: y + 1.5 * s, w: 42.0 * s, h: 16.0 * s };
                    self.fill(pill, 8.0 * s, t.accent_tint)?;
                    self.text("To do", &f.pill, pill, t.accent_text)?;
                }
                Mark::Optional => self.text("Optional", &f.tag, Rect { x: text_x, y, w: text_w, h: 19.0 * s }, t.text_faint)?,
                _ => {}
            }
            y += 19.0 * s;
            if !folded {
                y += 1.0 * s + self.para(step.why, &f.wrap, &f.dw, (text_x, y + 1.0 * s), text_w, t.text_soft)?;
                if let Some(p) = step.path {
                    y += 5.0 * s + self.path_box(p, (text_x, y + 5.0 * s), text_w, f)?;
                }
                if let Some(n) = step.note {
                    let c = if step.mark == Mark::Needed { t.warn_text } else { t.text_soft };
                    y += 5.0 * s + self.para(n, &f.wrap, &f.dw, (text_x, y + 5.0 * s), text_w, c)?;
                }
            }
            y += 11.0 * s;
        }

        // Good to know: no state, an icon each (Segoe Fluent Icons Paste,
        // Lock, Lightbulb). Short of room, only their titles and paths.
        let tips: Vec<_> = g.steps.iter().filter(|st| st.mark == Mark::Tip).collect();
        if !tips.is_empty() {
            y += 2.0 * s;
            self.text("GOOD TO KNOW", &f.label, Rect { x, y, w: full_w, h: 14.0 * s }, t.text_faint)?;
            y += 20.0 * s;
            for tip in tips {
                let glyph = match tip.id {
                    "allowPaste" => "\u{E77F}",
                    "unlocked" => "\u{E72E}",
                    _ => "\u{EA80}",
                };
                self.text(glyph, &f.icon, Rect { x, y, w: mark_d, h: mark_d }, t.text_faint)?;
                self.text(tip.title, &f.step, Rect { x: text_x, y, w: text_w, h: 19.0 * s }, t.text)?;
                y += 19.0 * s;
                if !self.guide_compact {
                    y += 1.0 * s + self.para(tip.why, &f.wrap, &f.dw, (text_x, y + 1.0 * s), text_w, t.text_soft)?;
                }
                if let Some(p) = tip.path {
                    y += 5.0 * s + self.path_box(p, (text_x, y + 5.0 * s), text_w, f)?;
                }
                y += 9.0 * s;
            }
        }

        // Commands to try; a click on a row copies it.
        y += 4.0 * s;
        self.text("TRY IT IN A TERMINAL", &f.label, Rect { x, y, w: full_w, h: 14.0 * s }, t.text_faint)?;
        y += 20.0 * s;
        let mut rows = [(0.0, 0.0); 2];
        let copy_w = 26.0 * s;
        let text_room = full_w - 10.0 * s - copy_w - 12.0 * s;
        for (i, command) in guide::TRY.into_iter().enumerate() {
            let h = (self.measure(command, &f.mono, &f.dw, text_room)? + 14.0 * s).max(32.0 * s);
            let row = Rect { x, y, w: full_w, h };
            let on = hover(self, GuideItem::Copy(i));
            self.fill(row, 8.0 * s, if on { t.button } else { t.group })?;
            self.para(command, &f.mono, &f.dw, (row.x + 10.0 * s, row.y + 7.0 * s), text_room, t.text)?;
            let copy = Rect { x: row.x + row.w - copy_w - 4.0 * s, y: row.y + (row.h - 24.0 * s) / 2.0, w: copy_w, h: 24.0 * s };
            if on {
                self.fill(copy, 6.0 * s, t.button)?;
            }
            // Segoe Fluent Icons Copy.
            self.text("\u{E8C8}", &f.icon, copy, t.accent_text)?;
            if let Some(r) = rows.get_mut(i) {
                *r = ((y - card.y) / s, h / s);
            }
            y += h + 4.0 * s;
        }

        // How the guide keeps itself current, and Check now.
        y += 4.0 * s;
        let footer = (y - card.y) / s;
        let dot_c = if g.status == guide::status(true, false) {
            t.good
        } else if g.status == guide::status(true, true) {
            t.accent
        } else {
            t.text_faint
        };
        self.circle(Rect { x, y: y + 8.0 * s, w: 6.0 * s, h: 6.0 * s }, dot_c, false)?;
        let status = Rect { x: x + 12.0 * s, y, w: full_w - 12.0 * s - CHECK_W * s, h: 22.0 * s };
        self.text(g.status, &f.small, status, t.text_soft)?;
        let check = at(CARD_W - INSET - CHECK_W, footer - 1.0, CHECK_W, LINK_BUTTON_H);
        self.link("Check now", check, hover(self, GuideItem::Check), f)?;
        y += 22.0 * s + 12.0 * s;
        Ok(GuideGeom { rows, footer, height: (y - card.y) / s })
    }

    /// A settings path in a tinted box, wrapping only between its steps;
    /// the box's height, px.
    fn path_box(&mut self, path: &str, (x, y): (f64, f64), w: f64, f: &Fonts) -> Result<f64> {
        let s = self.layout.scale;
        let text = breadcrumb(path);
        let pad = (7.0 * s, 4.0 * s);
        let h = self.measure(&text, &f.wrap, &f.dw, w - 2.0 * pad.0)? + 2.0 * pad.1;
        self.fill(Rect { x, y, w, h }, 6.0 * s, self.theme.panel.accent_tint)?;
        self.para(&text, &f.wrap, &f.dw, (x + pad.0, y + pad.1), w - 2.0 * pad.0, self.theme.panel.accent_text)?;
        Ok(h)
    }
}

impl Fonts {
    /// Cheap COM clones, so drawing can borrow the panel mutably.
    fn clone_formats(&self) -> Self {
        Self {
            title: self.title.clone(),
            body: self.body.clone(),
            value: self.value.clone(),
            small: self.small.clone(),
            label: self.label.clone(),
            center: self.center.clone(),
            icon: self.icon.clone(),
            star: self.star.clone(),
            big: self.big.clone(),
            unit: self.unit.clone(),
            caption: self.caption.clone(),
            step: self.step.clone(),
            tag: self.tag.clone(),
            pill: self.pill.clone(),
            wrap: self.wrap.clone(),
            mono: self.mono.clone(),
            dw: self.dw.clone(),
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            let _ = RemoveWindowSubclass(self.owner, Some(follow_proc), FOLLOW_ID);
            let p = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut Proc;
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            if !p.is_null() {
                drop(Box::from_raw(p));
            }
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
    include!("panel/tests.rs");

    #[test]
    fn native_card_and_picker_draw_with_cached_icon_at_common_dpi() {
        for scale in [1.0, 1.5, 2.0] {
            let mut p = Panel::new(0, scale, |_| {}).unwrap();
            p.layout = Layout::new(scale, Side::Right, 800.0 * scale, HANDLE_AT);
            p.resize(p.layout.size.0.ceil() as i32, p.layout.size.1.ceil() as i32);
            p.shown = 1.0;
            let mut info = info(&snapshot(Transport::Usb), None, true, (0, 0, 0), Some(true), true);
            let tile = favorites::Tile { id: "com.apple.camera".into(), name: "Camera".into(), starred: true,
                icon: Some(Arc::new(favorites::Icon { width: 1, height: 1, bgra: vec![200, 120, 40, 255] })) };
            info.apps.tiles.push(tile.clone());
            info.apps.rows.push(tile);
            info.apps.total = 1;
            p.draw(Some(&info)).unwrap();
            assert_eq!(p.icons.len(), 1);
            info.apps.editing = true;
            p.draw(Some(&info)).unwrap();
            p.info = Some(info);
            for (item, r) in p.layout.picker_items(p.layout.card) {
                assert_eq!(p.hit(r.x + r.w/2.0, r.y + r.h/2.0), Some(item));
            }
        }
    }

    #[test]
    fn settings_paths_wrap_only_between_steps() {
        assert_eq!(
            breadcrumb("Settings › Display & Brightness › Auto-Lock"),
            "Settings\u{a0}› Display\u{a0}&\u{a0}Brightness\u{a0}› Auto\u{2011}Lock"
        );
        assert_eq!(breadcrumb("Settings"), "Settings");
    }

    #[test]
    fn a_page_change_eases_out() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(2.0), 1.0);
        assert!(ease_out(0.5) > 0.8, "most of the way by half time");
        assert!((0..100).all(|i| ease_out(i as f64 / 100.0) < ease_out((i + 1) as f64 / 100.0)));
    }

    #[test]
    fn a_page_change_draws_every_page_part_way() {
        let mut p = Panel::new(0, 1.5, |_| {}).unwrap();
        p.layout = Layout::new(1.5, Side::Right, 1200.0, HANDLE_AT);
        p.resize(p.layout.size.0.ceil() as i32, p.layout.size.1.ceil() as i32);
        p.shown = 1.0;
        p.info = Some(info(&snapshot(Transport::Usb), None, true, (0, 0, 0), Some(true), true));
        let card_h = card_height(p.info.as_ref().unwrap());
        p.set_guide(Some(guide::View { steps: guide::steps(true, guide::Web::Off, false), status: guide::status(true, false) }));
        (p.page, p.page_from) = (Page::Guide, card_h);
        for t in [0.0, 0.3, 0.7, 1.0] {
            p.page_p = t;
            let info = p.info.clone();
            p.draw(info.as_ref()).unwrap();
            let want = card_h + (p.guide_geom.height - card_h) * ease_out(t);
            assert!((p.card_h - want).abs() < 1e-9, "{} at {t}", p.card_h);
        }
        p.set_guide(None);
        (p.page, p.page_p) = (Page::Card, 0.5);
        let info = p.info.clone();
        p.draw(info.as_ref()).unwrap();
    }

    #[test]
    fn the_tab_nudges_out_and_settles() {
        let end = NUDGE.as_secs_f64();
        assert_eq!(nudge_at(0.0), 0.0);
        assert!((nudge_at(end / 4.0) - 1.0).abs() < 1e-9, "the first bump reaches all the way");
        assert!((nudge_at(end * 3.0 / 4.0) - 0.5).abs() < 1e-9, "the second is smaller");
        assert!((0..=100).all(|i| (0.0..=1.0).contains(&nudge_at(end * i as f64 / 100.0))), "never inward");
        assert_eq!(nudge_at(end), 0.0);
        assert_eq!(nudge_at(-0.1), 0.0, "not before it starts");
    }

    #[test]
    fn the_tab_draws_on_either_side_while_nudging() {
        for side in [Side::Right, Side::Left] {
            let mut p = Panel::new(0, 1.5, |_| {}).unwrap();
            p.layout = Layout::new(1.5, side, 1200.0, HANDLE_AT);
            p.resize(p.layout.size.0.ceil() as i32, p.layout.size.1.ceil() as i32);
            p.handle = 1.0;
            for (dx, hover) in [(0.0, None), (1.0, Some(Item::Handle))] {
                (p.nudge_dx, p.hover) = (dx, hover);
                p.draw(None).unwrap();
            }
        }
    }

    #[test]
    fn guide_fits_its_card_and_its_buttons_answer() {
        use device::webinspector::{Inspection, rpc::Automation};
        let webs = [
            guide::Web::Unknown,
            guide::Web::Off,
            guide::Web::On(Inspection { safari: false, automation: Automation::NotAvailable }),
            guide::Web::On(Inspection { safari: true, automation: Automation::Available }),
        ];
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut p = Panel::new(0, scale, |_| {}).unwrap();
            p.layout = Layout::new(scale, Side::Right, 800.0 * scale, HANDLE_AT);
            p.resize(p.layout.size.0.ceil() as i32, p.layout.size.1.ceil() as i32);
            p.shown = 1.0;
            let card = p.layout.card;
            for connected in [true, false] {
                for web in webs {
                    let view = guide::View { steps: guide::steps(connected, web, false), status: guide::status(connected, false) };
                    p.set_guide(Some(view));
                    let measured = p.guide_geom;
                    p.draw(None).unwrap();
                    assert_eq!(p.guide_geom, measured, "measuring lays it out as drawing does");
                    let h = measured.height;
                    assert!(h > 250.0 && h <= CARD_H, "{h} at {scale}x ({connected}, {web:?})");
                    assert!(!p.guide_compact || !connected, "connected, everything fits at {scale}x");
                    let items = guide_items(card, scale, &p.guide_geom);
                    for (i, (item, r)) in items.iter().enumerate() {
                        assert!(r.y + r.h <= card.y + h * scale + 1e-6 && inside(card, r.x, r.y), "{item:?}");
                        assert_eq!(p.hit(r.x + r.w / 2.0, r.y + r.h / 2.0), Some(*item));
                        for (other, o) in &items[i + 1..] {
                            let overlap = r.x < o.x + o.w && o.x < r.x + r.w && r.y < o.y + o.h && o.y < r.y + r.h;
                            assert!(!overlap, "{item:?} / {other:?}");
                        }
                    }
                }
            }
            // On the card, the button sits in the header, clear of the rest.
            p.guide = None;
            p.info = Some(info(&snapshot(Transport::Wifi), None, true, (0, 0, 0), Some(true), true));
            let b = agents_button(card, scale);
            assert_eq!(p.hit(b.x + b.w / 2.0, b.y + b.h / 2.0), Some(Item::Guide(GuideItem::Open)));
            for (item, r) in p.layout.items(card) {
                let overlap = b.x < r.x + r.w && r.x < b.x + b.w && b.y < r.y + r.h && r.y < b.y + b.h;
                assert!(!overlap, "{item:?}");
            }
        }
    }

    #[test]
    fn native_picker_input_decodes_unicode_scrolls_and_preserves_window_on_close() {
        let (tx, rx) = std::sync::mpsc::channel();
        let p = Panel::new(0, 1.0, move |input| { tx.send(input).unwrap(); }).unwrap();
        unsafe {
            let proc = GetWindowLongPtrW(p.hwnd, GWLP_USERDATA) as *mut Proc;
            (*proc).editing = true;
            for unit in "A😀\u{8}".encode_utf16() {
                panel_proc(p.hwnd, WM_CHAR, WPARAM(unit as usize), LPARAM(0));
            }
            panel_proc(p.hwnd, WM_MOUSEWHEEL, WPARAM(120 << 16), LPARAM(0));
            panel_proc(p.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            assert_ne!(GetWindowLongPtrW(p.hwnd, GWLP_USERDATA), 0);
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [PanelInput::Character('A'), PanelInput::Character('😀'),
            PanelInput::Character('\u{8}'), PanelInput::Scroll(-3), PanelInput::Toggle]);
    }
}
