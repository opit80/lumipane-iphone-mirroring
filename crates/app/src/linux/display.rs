//! Windows iPad display's Linux counterpart; deliberately disabled.
#![allow(dead_code)]
pub const PORT: u16 = 8765;
pub fn monitor_on() -> bool {
    false
}
pub fn monitor_off() -> anyhow::Result<()> {
    Ok(())
}
pub struct DisplaySession;
impl DisplaySession {
    pub fn start(_: Option<(u32, u32)>) -> anyhow::Result<Self> {
        anyhow::bail!("iPad second display is not supported on Linux")
    }
    pub fn viewers(&self) -> usize {
        0
    }
    pub fn urls() -> Vec<String> {
        Vec::new()
    }
}
/// An address with its secret replaced, for logs and messages (same as the
/// Windows display crate's).
pub fn redacted(url: &str) -> String {
    match url.rsplit_once('/') {
        Some((head, _)) if head.contains("://") => format!("{head}/…"),
        _ => url.to_string(),
    }
}
pub mod setup {
    pub fn needed() -> bool {
        false
    }
    pub fn run_elevated(_: (u32, u32)) -> anyhow::Result<bool> {
        anyhow::bail!("iPad second display is not supported on Linux")
    }
    pub fn perform(_: &str) -> anyhow::Result<()> {
        anyhow::bail!("iPad second display is not supported on Linux")
    }
}
