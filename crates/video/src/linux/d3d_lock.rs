//! Compatibility lock for the shared decode/present interface; no D3D on Linux.
#[derive(Default)]
pub struct D3dLock(std::sync::Mutex<()>);
pub type D3dGuard<'a> = std::sync::MutexGuard<'a, ()>;
impl D3dLock {
    pub fn lock(&self) -> D3dGuard<'_> {
        self.0.lock().unwrap()
    }
}
