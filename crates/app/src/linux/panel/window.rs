//! Native presentation boundary, also used by headless panel lifecycle tests.
use super::*;

pub(crate) trait PanelWindow {
    fn owner_shown(&self, owner: isize) -> bool;
    fn set_rect(&self, x: i32, y: i32, w: u32, h: u32) -> Result<()>;
    fn set_input_region(&self, region: Option<&[RECT]>) -> Result<()>;
    fn present(&self, pixmap: &tiny_skia::Pixmap) -> Result<()>;
    fn show(&self) -> Result<()>;
    fn hide(&self) -> Result<()>;
    fn is_shown(&self) -> bool;
    fn set_focusable(&self, on: bool) -> Result<()>;
}

impl PanelWindow for Layered {
    fn owner_shown(&self, owner: isize) -> bool {
        let query = || -> Result<bool> {
            let (c, _) = platform::x11()?;
            Ok(c.get_window_attributes(owner as u32)?.reply()?.map_state == MapState::VIEWABLE)
        };
        query().unwrap_or(false)
    }
    fn set_rect(&self, x: i32, y: i32, w: u32, h: u32) -> Result<()> {
        Layered::set_rect(self, x, y, w, h)
    }
    fn set_input_region(&self, region: Option<&[RECT]>) -> Result<()> {
        Layered::set_input_region(self, region)
    }
    fn present(&self, pixmap: &tiny_skia::Pixmap) -> Result<()> {
        Layered::present(self, pixmap)
    }
    fn show(&self) -> Result<()> {
        Layered::show(self)
    }
    fn hide(&self) -> Result<()> {
        Layered::hide(self)
    }
    fn is_shown(&self) -> bool {
        Layered::is_shown(self)
    }
    fn set_focusable(&self, on: bool) -> Result<()> {
        Layered::set_focusable(self, on)
    }
}
