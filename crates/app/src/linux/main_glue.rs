use crate::*;

pub(crate) fn epoch() -> Epoch {
    Epoch {
        instant: Instant::now(),
    }
}

pub(crate) fn qpc_to_us(ticks: i64) -> u64 {
    // Linux timestamps supplied through this API are monotonic app microseconds.
    ticks.max(0) as u64
}

pub(crate) fn is_from_iphone(path: &std::path::Path) -> bool {
    let inbox = device::clipboard::inbox();
    match (path.canonicalize(), inbox.canonicalize()) {
        (Ok(path), Ok(inbox)) => path.starts_with(inbox),
        _ => path.starts_with(inbox),
    }
}

pub(crate) fn window_attributes() -> winit::window::WindowAttributes {
    linux::platform::window_attributes(
        Window::default_attributes()
            .with_title("Lumipane")
            .with_decorations(false)
            .with_resizable(false)
            .with_inner_size(PhysicalSize::new(400u32, 866u32)),
    )
}
pub(crate) fn window_handle(window: &Window) -> Result<isize> {
    match window.window_handle()?.as_raw() {
        RawWindowHandle::Xlib(h) => Ok(h.window as isize),
        RawWindowHandle::Xcb(h) => Ok(h.window.get() as isize),
        _ => anyhow::bail!("unsupported window handle"),
    }
}

pub(crate) fn listen_clipboard(hwnd: isize, proxy: EventLoopProxy<UserEvent>) {
    if let Err(e) = winclip::listen(hwnd, move |seq| {
        let _ = proxy.send_event(UserEvent::LinuxClipboard(seq));
    }) {
        tracing::warn!("cannot watch the X11 clipboard: {e}");
    }
}

pub(crate) fn capture_size(
    screen: (u32, u32),
    picture: &video::decoder::DecodedFrame,
) -> (u32, u32) {
    let (width, height, _, _) = picture.dimensions();
    (screen.0.min(width) & !1, screen.1.min(height) & !1)
}

pub(crate) fn event_loop() -> Result<EventLoop<UserEvent>> {
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    winit::platform::x11::EventLoopBuilderExtX11::with_x11(&mut builder);
    let event_loop = builder.build().context("event loop")?;
    shutdown::install(event_loop.create_proxy()).context("shutdown signal handlers")?;
    Ok(event_loop)
}

// Keep the Windows RECT spelling in shared geometry signatures.
#[allow(non_snake_case, clippy::upper_case_acronyms)]
pub(crate) mod windows {
    pub(crate) mod Win32 {
        pub(crate) mod Foundation {
            pub(crate) use crate::linux::platform::Rect as RECT;
        }
    }
}

impl App {
    pub(crate) fn apply_shape(&self) {}

    pub(crate) fn read_back(
        &self,
        pic: &video::decoder::DecodedFrame,
        w: u32,
        h: u32,
    ) -> Result<record::Nv12> {
        match pic {
            video::decoder::DecodedFrame::Cpu(cpu) => linux::platform::read_back(cpu, w, h),
            video::decoder::DecodedFrame::Vulkan(gpu) => {
                linux::platform::read_back(&gpu.download()?, w, h)
            }
        }
    }

    pub(crate) fn quit(&mut self, el: &ActiveEventLoop) {
        self.release_all();
        self.shutdown_linux();
        el.exit();
    }

    pub(crate) fn release_shelf_pointer(&mut self) -> bool {
        if let Some(bar) = self.bar.as_ref()
            && let Err(e) = bar.release_pointer()
        {
            tracing::warn!("cannot release the shelf pointer grab: {e:#}");
            self.toast("Couldn't start the drag", 3.0);
            return false;
        }
        true
    }

    pub(crate) fn drag_from_bar(&self) {
        if let Some(bar) = &self.bar
            && let Err(e) = bar.release_pointer()
        {
            tracing::warn!("cannot release the bar pointer grab: {e:#}");
            return;
        }
        drag_window(self.hwnd);
    }

    pub(crate) fn linux_clipboard(&mut self, el: &ActiveEventLoop, seq: u32) {
        if seq == winclip::sequence() {
            self.user_event(el, UserEvent::WinClipboard);
        }
    }
}

pub(crate) mod winit_types {
    pub(crate) use winit::{
        application::ApplicationHandler,
        dpi::PhysicalSize,
        event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
        event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
        keyboard::{KeyCode, PhysicalKey},
        raw_window_handle::{HasWindowHandle, RawWindowHandle},
        window::{Window, WindowId},
    };
}
pub(crate) fn doctor(requested: bool) {
    if requested {
        std::process::exit(linux::doctor::run());
    }
}
pub(crate) fn run_app(
    event_loop: &mut EventLoop<UserEvent>,
    app: &mut App,
) -> Result<(), winit::error::EventLoopError> {
    winit::platform::run_on_demand::EventLoopExtRunOnDemand::run_app_on_demand(event_loop, app)
}

pub(crate) fn log_clipboard_files(what: &str) {
    tracing::info!("sending {what} copied in the file manager to the iPhone");
}
impl App {
    pub(crate) fn unsupported_display(&mut self) {
        self.toast("iPad second display is not supported on Linux", 4.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iphone_drop_filter_uses_inbox_directory_boundaries() {
        let inbox = device::clipboard::inbox();
        assert!(is_from_iphone(&inbox.join("Lumipane-integration-test.png")));
        assert!(is_from_iphone(
            &inbox.join("photos/Lumipane-integration-test.png")
        ));
        assert!(!is_from_iphone(
            &inbox.with_file_name("clipboard-other").join("photo.png")
        ));
    }
}
