//! Linux integration contract. main.rs selects the swap modules with cfg_attr;
//! platform, canvas, layered and display below are shared helpers, not swap modules.
//! shutdown forwards termination signals to App::quit; a second signal forces exit.
//!
//! # Coordinates and ownership
//!
//! Coordinates, canvas sizes and hit-test rectangles are physical pixels. Use
//! Window::scale_factor only for logical dimensions; never rescale pointer input.
//! Share Shared.view.mapper(), present::{margin,sync_bezel} and models::place for
//! phone geometry and rotation. Each worker owns its Canvas; CPU painters share the font system and raster cache; present stats use an independent shaper and bounded raster/layout caches.
//!
//! | Helper | Contract |
//! |---|---|
//! | `install_gpu / gpu_context() -> Result<gpu::Context>` | Gpu::new registers a Weak<GpuDevice>; lookup upgrades it while an owner lives. Reserved for auxiliary Vulkan windows; CPU Bar/Panel do not use it. Each Vulkan window owns its surface/config/textures. Gpu.device is a DecodeDevice token; use context.device for wgpu. |
//! | `platform::{x11,atom}` | Process-wide thread-safe RustConnection and screen index, separate from winit's event connection; EWMH atom lookup. |
//! | `platform::{client_screen_rect,work_area,drag_window,set_shape}` | hwnd is an X11 XID; Rect has RECT-compatible fields. Screen coordinates, RandR/EWMH work area, window move and bounding shape. |
//! | `platform::{window_attributes,already_running,read_back}` | ARGB attributes, process-lifetime instance lock, CPU NV12 crop for record::Nv12. |
//! | `canvas::Canvas::{new,resize,clear,rect,text}` | pixmap.data() is premultiplied RGBA8. text(text, Rect, physical_font_px, rgba, bold, center) wraps and clips. |
//! | `layered::Layered` | Managed ARGB utility window, transient for the mirror XID. new(isize, FnMut(LayeredEvent) + Send + 'static), set_rect, present(&Pixmap), show/hide/is_shown, raise_above_owner, set_focusable, set_input_region, release_pointer and xid. release_pointer hands the implicit grab to XDND before drag_files. present takes premultiplied RGBA; input platform::Rect values are local (None = full, Some(&[]) = click-through). |
//! | `layered::LayeredEvent` | Callback runs on the window's own X11 event thread: Move/Enter/Leave/Button/Scroll/Key, Focus, Expose and CloseRequested. Key text is basic keysym translation, without XKB/IME composition. Scroll units: +dx right, +dy up. Drop wakes and joins the thread; callbacks should forward events without blocking. |
//! | `ui::Ui::{new,set_scale,release_target,draw}` | UiFrame is the Windows counterpart; upload canvas with Renderer::upload_ui when revision changes. |
//! | `render::{Renderer,Scene,Body}` | NV12 R8/Rg8 + RGBA UI to UNORM output; Body uses upright phone mm. draw returns Result<()>; retry_needed requests a redraw after transient surface states. |
//! | `present::{SendRenderer,PresentOpts,spawn}` | Owns the surface on the present thread; consumes the newest FrameSlot. Keep vsync, dot_radius, dpi_scale, csv, qpc_to_us fields. |
//!
//! # Platform entry points to preserve
//!
//! Keep the Windows module/type/method names; platform types map to XID, Rect and
//! gpu::Context. New shot submodules belong in linux/shot/ with explicit paths.
//!
//! | Module | Public entry points |
//! |---|---|
//! | `bar` | Bar, BarInput, BarState, OVERLAP, state_of; new, height, toolbar, place, show, is_shown, tick, sync; Linux release_pointer before drag_files. |
//! | `panel` | Panel, PanelInput, Item, Layout, Side, HandleAt, Info, Baseline, REFRESH; new, place, is_open, card_visible, hide_now, is_visible, set_open, show_handle, tick, enabled, hit, sync, set_hover; pure layout/info helpers. |
//! | `winclip` | WinClip, limits, sequence, screenshot_sequence, listen, read, dib_to_png, write_text, write_screenshot, write_files. |
//! | `drag / tray` | drag_files; TrayAction, Tray::{new,notify}. |
//! | `shot` | Capture::{Phone,Video}, Editors::{default,start,shutdown}. |
//! | `record` | Msg, Recording, start, Nv12, to_rgb, ScreenshotFiles::{cancelled,update,save,cancel}. |
//! | `video::audio` | AudioOut, AudioPacket, RecordingTap, spawn, mute/tap methods, latency/counter types and functions; Recorder keeps the shared MP4 conversion API. |
//!
//! App::start wires these modules. Keep place_bar/sync_bar/sync_panel, bar_input,
//! panel_input and control in main.rs; screenshot/open_screenshot call Editors,
//! toggle_recording calls record::start, send_windows_clipboard calls winclip and
//! drag_shelf calls drag. CPU chrome uses Canvas + Layered::present without a
//! Vulkan surface. Auxiliary Vulkan windows use gpu_context()?.instance, never
//! another Gpu::new. Only tray and iPad second display remain unavailable;
//! tray logs through stub(), once per module, and display returns an error.
pub mod canvas;
pub mod display;
pub mod doctor;
pub mod layered;
pub mod platform;
pub(crate) mod main_glue;

#[cfg(test)]
mod preview_tests;

/// Log each unavailable subsystem once, even if called repeatedly.
pub fn stub(name: &'static str) {
    static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap();
    if !seen.contains(&name) {
        tracing::info!("{name}: Linux'ta henüz yok");
        seen.push(name);
    }
}

static GPU: std::sync::OnceLock<std::sync::Weak<crate::gpu::GpuDevice>> = std::sync::OnceLock::new();

/// Reserved for auxiliary Vulkan windows; CPU Bar/Panel use Canvas + Layered.
#[allow(dead_code)] // gpu::Gpu::new still installs this context; no auxiliary Vulkan callers yet.
pub fn gpu_context() -> anyhow::Result<crate::gpu::Context> {
    GPU.get()
        .and_then(std::sync::Weak::upgrade)
        .ok_or_else(|| anyhow::anyhow!("Vulkan device not initialized"))
}
pub(crate) fn install_gpu(context: crate::gpu::Context) -> anyhow::Result<()> {
    GPU.set(std::sync::Arc::downgrade(&context))
        .map_err(|_| anyhow::anyhow!("Vulkan device already initialized"))
}
