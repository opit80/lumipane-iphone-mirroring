//! Windows tray's Linux counterpart; currently a stub.
#![allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    StopDisplay,
    Quit,
}
pub struct Tray;
impl Tray {
    pub fn new(_: isize, _: &str, _: impl Fn(TrayAction) + 'static) -> anyhow::Result<Self> {
        crate::linux::stub("tray");
        Ok(Self)
    }
    pub fn notify(&self, _: &str, _: &str) {}
}
