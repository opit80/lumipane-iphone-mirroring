//! Persist pairing keys without truncating the last usable record.
use std::{fs::{File, OpenOptions}, io::{self, Write}, path::{Path, PathBuf}};

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}

pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, |file| file.write_all(bytes))
}

fn replace_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| io::Error::other("pairing path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let temporary = Temporary(parent.join(format!(".{}.tmp", uuid::Uuid::new_v4())));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
    let mut file = options.open(&temporary.0)?;
    write(&mut file)?;
    file.sync_all()?;
    drop(file);
    // Same-directory rename is atomic. Rust uses MoveFileExW with
    // MOVEFILE_REPLACE_EXISTING on Windows, also when the target exists.
    std::fs::rename(&temporary.0, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::remote_pairing::RpPairingFile;

    #[test]
    fn replacement_is_complete_and_failed_write_preserves_old_record() {
        let dir = std::env::temp_dir().join(format!("lumipane-store-{}", uuid::Uuid::new_v4()));
        let path = dir.join("phone.rppairing");
        let old = RpPairingFile::generate("old").to_bytes();
        let new = RpPairingFile::generate("new").to_bytes();
        replace(&path, &old).unwrap();
        let result = replace_with(&path, |file| {
            file.write_all(&new[..20])?;
            Err(io::Error::other("injected partial write"))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), old);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        replace(&path, &new).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), new);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn failed_windows_replacement_preserves_old_record_and_cleans_temporary() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("lumipane-store-{}", uuid::Uuid::new_v4()));
        let path = dir.join("phone.rppairing");
        replace(&path, b"old").unwrap();
        let held = OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(replace(&path, b"new").is_err());
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
