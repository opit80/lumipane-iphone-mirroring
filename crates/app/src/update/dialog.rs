//! The update question and the download's progress: Windows' own task
//! dialogs. They have no owner window (it lives on another thread, and would
//! be disabled); they open centred on it instead.

use std::sync::atomic::Ordering::Relaxed;

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, S_FALSE, S_OK, WPARAM},
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        UI::{
            Controls::{
                TASKDIALOG_BUTTON, TASKDIALOG_FLAGS, TASKDIALOG_NOTIFICATIONS, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0,
                TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_ENABLE_HYPERLINKS,
                TDF_SHOW_PROGRESS_BAR, TDF_SIZE_TO_CONTENT, TDM_CLICK_BUTTON, TDM_SET_PROGRESS_BAR_POS, TDN_CREATED,
                TDN_HYPERLINK_CLICKED, TDN_TIMER,
            },
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                GetWindowRect, IDCANCEL, IDYES, IsIconic, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_YESNO, MessageBoxW, SW_SHOWNORMAL,
                SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetWindowPos,
            },
        },
    },
    core::{BOOL, HRESULT, HSTRING, PCWSTR, s, w},
};

use super::Progress;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Update,
    Later,
    Skip,
}

const ID_UPDATE: i32 = 101;
const ID_LATER: i32 = 102;
const ID_SKIP: i32 = 103;

/// Open a page in the browser.
pub fn open(url: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

/// What the callback needs; lives as long as the dialog.
struct Context<'a> {
    over: HWND,
    link: Option<&'a str>,
    progress: Option<(&'a Progress, u64)>,
}

unsafe extern "system" fn callback(hwnd: HWND, msg: TASKDIALOG_NOTIFICATIONS, _wp: WPARAM, _lp: LPARAM, data: isize) -> HRESULT {
    let ctx = unsafe { &*(data as *const Context) };
    unsafe {
        match msg {
            TDN_CREATED => {
                centre(hwnd, ctx.over);
                let _ = SetForegroundWindow(hwnd);
            }
            // The page is ours: whatever the link says is not used.
            TDN_HYPERLINK_CLICKED => {
                if let Some(url) = ctx.link {
                    open(url);
                }
            }
            TDN_TIMER => {
                if let Some((p, size)) = ctx.progress {
                    let percent = p.done.load(Relaxed).min(size) * 100 / size.max(1);
                    SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_POS.0 as u32, Some(WPARAM(percent as usize)), Some(LPARAM(0)));
                    if p.finished.load(Relaxed) {
                        p.seen.store(true, Relaxed);
                        SendMessageW(hwnd, TDM_CLICK_BUTTON.0 as u32, Some(WPARAM(IDCANCEL.0 as usize)), Some(LPARAM(0)));
                    }
                }
            }
            _ => return S_OK,
        }
        if msg == TDN_TIMER { S_FALSE } else { S_OK }
    }
}

/// Put `hwnd` over the middle of `over`, unless that one is minimized.
unsafe fn centre(hwnd: HWND, over: HWND) {
    let (mut a, mut b) = (RECT::default(), RECT::default());
    unsafe {
        if IsIconic(over).as_bool() || GetWindowRect(over, &mut a).is_err() || GetWindowRect(hwnd, &mut b).is_err() {
            return;
        }
        let work = crate::work_area(over.0 as _);
        let x = (a.left + a.right - (b.right - b.left)) / 2;
        let y = (a.top + a.bottom - (b.bottom - b.top)) / 2;
        let x = x.min(work.right - (b.right - b.left)).max(work.left);
        let y = y.min(work.bottom - (b.bottom - b.top)).max(work.top);
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
    }
}

type TaskDialogIndirect =
    unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut BOOL) -> HRESULT;

/// Only version 6 of the common controls has task dialogs, and Windows gives
/// that one to programs whose manifest asks for it (build.rs). Looked up
/// here, so a program without the manifest (the tests) still starts.
fn task_dialog() -> Option<TaskDialogIndirect> {
    unsafe {
        let lib = LoadLibraryExW(w!("comctl32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .or_else(|_| LoadLibraryExW(w!("comctl32.dll"), None, Default::default()))
            .ok()?;
        GetProcAddress(lib, s!("TaskDialogIndirect")).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogIndirect>(f))
    }
}

struct Page<'a> {
    title: &'a str,
    text: &'a str,
    buttons: &'a [(i32, &'a str)],
    default: i32,
    flags: TASKDIALOG_FLAGS,
}

/// Show it; the pressed button, or `None` if it couldn't be shown.
fn show(page: &Page, ctx: &Context) -> Option<i32> {
    let run = task_dialog()?;
    let (title, text) = (HSTRING::from(page.title), HSTRING::from(page.text));
    let labels: Vec<HSTRING> = page.buttons.iter().map(|(_, l)| HSTRING::from(*l)).collect();
    let buttons: Vec<TASKDIALOG_BUTTON> = page
        .buttons
        .iter()
        .zip(&labels)
        .map(|((id, _), l)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: PCWSTR(l.as_ptr()) })
        .collect();
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hInstance: unsafe { GetModuleHandleW(None) }.ok().map(Into::into).unwrap_or_default(),
        dwFlags: page.flags | TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT,
        pszWindowTitle: w!("Lumipane"),
        // The app icon (resource 1, as for the window).
        Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: PCWSTR(1 as _) },
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: page.default,
        pfCallback: Some(callback),
        lpCallbackData: ctx as *const Context as isize,
        ..Default::default()
    };
    let mut pressed = 0;
    let shown = unsafe { run(&config, &mut pressed, std::ptr::null_mut(), std::ptr::null_mut()) };
    if shown.is_err() {
        tracing::warn!("task dialog: {shown:?}");
        return None;
    }
    Some(pressed)
}

/// "Lumipane 1.1.0 is available". Closing it, Esc and Enter mean Later, so a
/// key meant for the phone never starts an update.
pub fn ask(over: isize, version: &str, current: &str, page: &str, setup: bool) -> Choice {
    let title = format!("Lumipane {version} is available");
    let how = if setup {
        "Update now? Lumipane closes, updates and opens again."
    } else {
        "This copy wasn't installed with the setup, so download the new version and replace it yourself."
    };
    let text = format!("You have {current}. {how}\n\n<a href=\"notes\">What's new</a>");
    let ctx = Context { over: HWND(over as _), link: Some(page), progress: None };
    let buttons = [(ID_UPDATE, if setup { "Update" } else { "Open download page" }), (ID_LATER, "Later"), (ID_SKIP, "Skip this version")];
    let page = Page { title: &title, text: &text, buttons: &buttons, default: ID_LATER, flags: TDF_ENABLE_HYPERLINKS };
    match show(&page, &ctx) {
        Some(ID_UPDATE) => Choice::Update,
        Some(ID_SKIP) => Choice::Skip,
        Some(_) => Choice::Later,
        None => {
            let text = HSTRING::from(format!("{title}.\n\nYou have {current}. {how}"));
            let yes = unsafe { MessageBoxW(None, &text, w!("Lumipane"), MB_YESNO | MB_ICONINFORMATION | MB_DEFBUTTON2) };
            if yes == IDYES { Choice::Update } else { Choice::Later }
        }
    }
}

/// The download's progress, until it is finished or cancelled.
pub fn progress(over: isize, version: &str, size: u64, p: &Progress) {
    let title = format!("Downloading Lumipane {version}…");
    let text = format!("{:.0} MB. Lumipane closes and opens again when it's ready.", size as f64 / 1e6);
    let ctx = Context { over: HWND(over as _), link: None, progress: Some((p, size)) };
    let page = Page { title: &title, text: &text, buttons: &[(IDCANCEL.0, "Cancel")], default: IDCANCEL.0, flags: TDF_SHOW_PROGRESS_BAR | TDF_CALLBACK_TIMER };
    if show(&page, &ctx).is_none() {
        // No window for it: just wait.
        while !p.finished.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        p.seen.store(true, Relaxed);
    }
}
