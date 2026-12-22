// Included in panel::tests: exercise the real Panel::sync/set_open/tick path,
// substituting only X11 I/O. Rasterization uses the production CPU painter.
use std::cell::{Cell, RefCell};

#[derive(Default)]
struct MemoryWindow {
    owner_viewable: Cell<bool>,
    shown: Cell<bool>,
    size: Cell<(u32, u32)>,
    image: RefCell<Option<tiny_skia::Pixmap>>,
    events: RefCell<Vec<&'static str>>,
    fail_upload: Cell<bool>,
}
impl PanelWindow for MemoryWindow {
    fn owner_shown(&self, _: isize) -> bool {
        self.owner_viewable.get()
    }
    fn set_rect(&self, _: i32, _: i32, w: u32, h: u32) -> Result<()> {
        self.size.set((w, h));
        self.events.borrow_mut().push("place");
        Ok(())
    }
    fn set_input_region(&self, _: Option<&[RECT]>) -> Result<()> {
        self.events.borrow_mut().push("input");
        Ok(())
    }
    fn present(&self, pixmap: &tiny_skia::Pixmap) -> Result<()> {
        assert_eq!((pixmap.width(), pixmap.height()), self.size.get());
        if self.fail_upload.replace(false) {
            anyhow::bail!("injected upload failure");
        }
        self.image.replace(Some(pixmap.clone()));
        self.events.borrow_mut().push("present");
        Ok(())
    }
    fn show(&self) -> Result<()> {
        assert_eq!(
            self.events.borrow().last(),
            Some(&"present"),
            "first frame must be uploaded before mapping the window"
        );
        assert!(
            self.image
                .borrow()
                .as_ref()
                .unwrap()
                .pixels()
                .iter()
                .any(|p| p.alpha() > 0)
        );
        self.events.borrow_mut().push("show");
        self.shown.set(true);
        Ok(())
    }
    fn hide(&self) -> Result<()> {
        self.shown.set(false);
        self.events.borrow_mut().push("hide");
        Ok(())
    }
    fn is_shown(&self) -> bool {
        self.shown.get()
    }
    fn set_focusable(&self, _: bool) -> Result<()> {
        Ok(())
    }
}

fn memory_panel(scale: f64, owner_viewable: bool) -> Panel<MemoryWindow> {
    let mut panel = Panel::with_window(1, scale, MemoryWindow::default(), Arc::default()).unwrap();
    panel.animate = false;
    panel.window.owner_viewable.set(owner_viewable);
    panel.place(
        RECT {
            left: 100,
            top: 100,
            right: 700,
            bottom: 1000,
        },
        RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        },
        scale,
        HandleAt::fallback(),
    );
    panel
}

fn assert_full_frame(panel: &Panel<MemoryWindow>) {
    assert!(panel.window.is_shown() && panel.drawn.is_some());
    let image = panel.window.image.borrow();
    let image = image.as_ref().unwrap();
    assert_eq!(
        (image.width(), image.height()),
        (panel.size.0 as u32, panel.size.1 as u32)
    );
    // The body is opaque even if the test host lacks the label's fonts. A
    // handle-only/blank initial frame cannot satisfy this card-center check.
    let card = panel.drawing.layout.card;
    let x = (card.x + card.w / 2.0) as usize;
    let y = (card.y + 166.0 * panel.drawing.layout.scale) as usize;
    let offset = (y * image.width() as usize + x) * 4;
    assert_eq!(&image.data()[offset..offset + 4], &paint::bytes(BODY));
    assert_eq!(image.data(), panel.drawing.paint.canvas.pixmap.data());
}

#[test]
fn headless_sync_presents_first_frame_in_the_same_call_after_owner_maps() {
    for scale in [1.0, 1.5, 1.75, 2.0] {
        let mut panel = memory_panel(scale, false);
        panel.set_open(true);
        let info = info(
            &snapshot(Transport::Usb),
            None,
            true,
            (0, 0, 0),
            Some(true),
            true,
        );
        panel.sync(info.clone());
        assert!(!panel.window.is_shown() && panel.drawn.is_none());
        assert_eq!(panel.drawing.paint.canvas.pixmap.width(), 1);
        // Model KWin servicing the earlier MapRequest. sync must immediately
        // reconstruct/upload the dropped canvas, without a tick or extra sync.
        panel.window.owner_viewable.set(true);
        panel.sync(info);
        assert_full_frame(&panel);
        assert_eq!(
            *panel.window.events.borrow(),
            ["place", "input", "present", "show"]
        );
    }
}

#[test]
fn headless_tick_retries_deferred_frame_without_animation_or_new_info() {
    let mut panel = memory_panel(1.75, false);
    panel.set_open(true);
    panel.sync(info(
        &snapshot(Transport::Usb),
        None,
        true,
        (0, 0, 0),
        Some(true),
        true,
    ));
    assert!(
        !panel.tick(),
        "a hidden owner must not start a 120 Hz retry timer"
    );
    assert!(!panel.window.is_shown());
    panel.window.owner_viewable.set(true);
    assert!(
        !panel.tick(),
        "one successful retry needs no animation timer"
    );
    assert_full_frame(&panel);
}

#[test]
fn headless_reopen_after_buffer_release_presents_fresh_picker_in_one_call() {
    let mut panel = memory_panel(1.75, true);
    let mut info = info(
        &snapshot(Transport::Usb),
        None,
        true,
        (0, 0, 0),
        Some(true),
        true,
    );
    panel.sync(info.clone());
    panel.set_open(true);
    assert_full_frame(&panel);
    let old = panel
        .window
        .image
        .borrow()
        .as_ref()
        .unwrap()
        .data()
        .to_vec();
    panel.hide_now();
    assert!(!panel.window.is_shown());
    assert_eq!(panel.drawing.paint.canvas.pixmap.width(), 1);
    info.apps.editing = true;
    info.apps.query = "çağrı".into();
    panel.sync(info);
    assert_eq!(panel.drawing.paint.canvas.pixmap.width(), 1);
    panel.window.events.borrow_mut().clear();
    panel.set_open(true);
    assert_full_frame(&panel);
    assert_ne!(panel.window.image.borrow().as_ref().unwrap().data(), old);
    assert_eq!(
        *panel.window.events.borrow(),
        ["place", "input", "present", "show"]
    );
}

#[test]
fn headless_tick_retries_failed_first_upload_before_showing() {
    let mut panel = memory_panel(1.0, true);
    panel.sync(info(
        &snapshot(Transport::Usb),
        None,
        true,
        (0, 0, 0),
        Some(true),
        true,
    ));
    panel.window.fail_upload.set(true);
    panel.set_open(true);
    assert!(!panel.window.is_shown() && panel.drawn.is_none());
    assert!(!panel.tick());
    assert_full_frame(&panel);
}
