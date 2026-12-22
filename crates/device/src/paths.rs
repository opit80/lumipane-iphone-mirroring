//! Where Lumipane keeps its files: `%LOCALAPPDATA%\Lumipane`.

use std::path::{Path, PathBuf};

pub const APP_DIR: &str = "Lumipane";
/// Mirrorly, which Lumipane grew out of. Its pairings and choices are copied
/// once, so a phone paired there needn't be paired again.
const MIRRORLY_DIR: &str = "Mirrorly";
/// What is copied: pairings and choices, never logs, copied files or caches.
const IMPORTED: &[&str] = &["pairing", "wifi", "favorites.json", "documents-app", "onboarded"];

fn base() -> PathBuf {
    #[cfg(not(target_os = "linux"))]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    #[cfg(target_os = "linux")]
    let base = crate::usb_linux::data_home();
    base
}

pub fn data_dir() -> PathBuf {
    static IMPORT: std::sync::Once = std::sync::Once::new();
    let base = base();
    let dir = base.join(APP_DIR);
    IMPORT.call_once(|| {
        let old = base.join(MIRRORLY_DIR);
        if !dir.exists() && old.is_dir() && let Err(e) = import(&old, &dir) {
            tracing::warn!("couldn't bring over Mirrorly's pairings: {e}");
        }
    });
    dir
}

/// Copy [`IMPORTED`] from `old` to a new `dir`, which appears complete or not
/// at all. `old` is left as it is: Mirrorly may still be in use.
fn import(old: &Path, dir: &Path) -> std::io::Result<()> {
    let part = dir.with_extension(format!("import-{}", std::process::id()));
    let copied = (|| {
        private_dir(&part)?;
        for name in IMPORTED {
            let from = old.join(name);
            let Ok(meta) = std::fs::symlink_metadata(&from) else { continue };
            if meta.is_file() {
                std::fs::copy(&from, part.join(name))?;
            } else if meta.is_dir() {
                private_dir(&part.join(name))?;
                for entry in std::fs::read_dir(&from)? {
                    let entry = entry?;
                    if entry.file_type()?.is_file() {
                        std::fs::copy(entry.path(), part.join(name).join(entry.file_name()))?;
                    }
                }
            }
        }
        std::fs::rename(&part, dir)
    })();
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(&part);
    }
    copied
}

/// A folder only this user can open (Windows' profile folders already are).
fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Resolve the application path without creating or migrating files.
pub fn data_dir_read_only() -> PathBuf {
    base().join(APP_DIR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairings_come_over_from_mirrorly_and_stay_there() {
        let root = std::env::temp_dir().join(format!("lumipane-import-{}", std::process::id()));
        let (old, new) = (root.join("Mirrorly"), root.join("Lumipane"));
        std::fs::create_dir_all(old.join("wifi")).unwrap();
        std::fs::create_dir_all(old.join("logs")).unwrap();
        std::fs::write(old.join("wifi/a.rppairing"), b"key").unwrap();
        std::fs::write(old.join("documents-app"), b"app").unwrap();
        std::fs::write(old.join("logs/Mirrorly.log"), b"log").unwrap();
        import(&old, &new).unwrap();
        assert_eq!(std::fs::read(new.join("wifi/a.rppairing")).unwrap(), b"key");
        assert_eq!(std::fs::read(new.join("documents-app")).unwrap(), b"app");
        assert!(!new.join("logs").exists(), "logs stay behind");
        assert!(old.join("wifi/a.rppairing").exists(), "Mirrorly keeps its own");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2, "nothing half-copied is left");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
