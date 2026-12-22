//! Screen recordings and screenshots of the iPhone.
//!
//! A recording is the phone's own HEVC stream written to MP4 as it arrives
//! (`video::mp4`), preserving video quality. A separate audio feed is
//! decoded and encoded as AAC-LC on the recorder thread, which also does
//! the file writing. Screenshots prefer the phone's own PNG; the decoded
//! picture is a fallback. Files go to Videos / Pictures > Lumipane.

use std::{
    collections::VecDeque,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    time::Duration,
};

use anyhow::{Context, Result};
use input::geom::Rotation;

/// To the recorder thread.
pub enum Msg {
    /// One access unit: Annex B data, RTP timestamp, when it arrived (µs),
    /// keyframe.
    Au(Vec<u8>, u32, u64, bool),
    Stop,
}

/// A recording in progress.
pub struct Recording {
    pub tx: mpsc::Sender<Msg>,
    pub path: PathBuf,
    /// The recorder thread (joined on quit, so the file gets finished).
    pub thread: Option<std::thread::JoinHandle<()>>,
}

impl Recording {
    /// Queue finalization; the worker keeps the writer until moov is committed.
    pub(crate) fn stop(self) -> Option<std::thread::JoinHandle<()>> {
        let _ = self.tx.send(Msg::Stop);
        self.thread
    }
}

/// Respect the desktop's XDG media directories, with conventional home fallbacks.
#[derive(Clone, Copy)]
enum MediaFolder {
    Pictures,
    Videos,
}

fn folder(kind: MediaFolder) -> Result<PathBuf> {
    let user = directories::UserDirs::new().context("find user home directory")?;
    let base = match kind {
        MediaFolder::Pictures => user
            .picture_dir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| user.home_dir().join("Pictures")),
        MediaFolder::Videos => user
            .video_dir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| user.home_dir().join("Videos")),
    };
    let dir = base.join("Lumipane");
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir)
}

fn available_name(dir: &Path, stamp: &str, ext: &str) -> PathBuf {
    let mut path = dir.join(format!("Lumipane {stamp}.{ext}"));
    let mut n = 2;
    while path.exists() || path.with_extension(format!("{ext}.tmp")).exists() {
        path = dir.join(format!("Lumipane {stamp} ({n}).{ext}"));
        n += 1;
    }
    path
}

fn new_file(kind: MediaFolder, ext: &str) -> Result<PathBuf> {
    let dir = folder(kind)?;
    let stamp = chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string();
    Ok(available_name(&dir, &stamp, ext))
}

// Serialize name selection and creation across independent capture workers.
static NEW_FILE: Mutex<()> = Mutex::new(());

/// Start recording a `width` x `height` stream shown at `rotation`. The
/// recorder thread calls `done` with the file and its length when stopped.
pub fn start(
    width: u32,
    height: u32,
    rotation: Rotation,
    audio: Option<&video::audio::AudioOut>,
    done: impl FnOnce(Result<(PathBuf, f64)>) + Send + 'static,
) -> Result<Recording> {
    let name_guard = NEW_FILE.lock().unwrap();
    let path = new_file(MediaFolder::Videos, "mp4")?;
    let writer = video::mp4::Mp4Writer::create(&path, width, height, rotation.degrees())?;
    drop(name_guard);
    record(writer, path, audio, done)
}

fn record(
    mut writer: video::mp4::Mp4Writer,
    path: PathBuf,
    audio: Option<&video::audio::AudioOut>,
    done: impl FnOnce(Result<(PathBuf, f64)>) + Send + 'static,
) -> Result<Recording> {
    let (tx, rx) = mpsc::channel::<Msg>();
    let tap = audio.map(|a| a.record());
    let audio = audio.cloned();
    let dropped = audio.as_ref().map_or(0, |a| a.recording_drops());
    let file = path.clone();
    let thread = std::thread::Builder::new()
        .name("recorder".into())
        .spawn(move || {
            let result = write_recording(&mut writer, &rx, tap.as_ref().map(|tap| &tap.rx));
            drop(tap);
            if let Some(audio) = audio {
                let dropped = audio.recording_drops().saturating_sub(dropped);
                if dropped > 0 {
                    tracing::warn!(
                        dropped,
                        "recording audio packets dropped; RTP gaps replaced with silence in AAC-LC"
                    );
                }
            }
            let r = result
                .and_then(|()| writer.finish())
                .map(|secs| (file.clone(), secs));
            if r.is_err() {
                let _ = std::fs::remove_file(&file);
            }
            done(r);
        })
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&path);
        })?;
    tracing::info!("recording to {}", path.display());
    Ok(Recording {
        tx,
        path,
        thread: Some(thread),
    })
}

/// The same packet loop is used by the worker and headless capture tests.
/// Input receivers allow testing the recording timeline without a playback device.
fn write_recording(
    writer: &mut video::mp4::Mp4Writer,
    rx: &mpsc::Receiver<Msg>,
    audio: Option<&mpsc::Receiver<video::audio::AudioPacket>>,
) -> Result<()> {
    let mut pending = VecDeque::new();
    let mut encoder = None;
    loop {
        let stop = match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(Msg::Au(data, rtp, at, key)) => {
                writer.write(&data, rtp, at, key)?;
                false
            }
            Ok(Msg::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => true,
            Err(mpsc::RecvTimeoutError::Timeout) => false,
        };
        if let Some(audio) = audio {
            for packet in audio.try_iter().take(256) {
                if pending.len() == 256 {
                    pending.pop_front();
                }
                pending.push_back(packet);
            }
        }
        if let Some(start) = writer.start_us() {
            if encoder.is_none() && !pending.is_empty() {
                encoder = Some(video::audio::Recorder::new(writer)?);
            }
            if let Some(encoder) = &mut encoder {
                for packet in pending.drain(..) {
                    encoder.push(packet, start, writer)?;
                }
            }
        }
        if stop {
            break;
        }
    }
    if let Some(encoder) = encoder {
        encoder.finish(writer)?;
    }
    Ok(())
}

/// An NV12 picture read back from the GPU (Y rows, then UV rows, tightly
/// packed), full-range BT.709 as the phone sends it.
pub struct Nv12 {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// RGB, turned the way the view is.
pub fn to_rgb(p: &Nv12, rotation: Rotation) -> (Vec<u8>, u32, u32) {
    let (w, h) = (p.width as usize, p.height as usize);
    let (y_plane, uv_plane) = p.data.split_at(w * h);
    let (ow, oh) = match rotation {
        Rotation::R90 | Rotation::R270 => (h, w),
        _ => (w, h),
    };
    let mut out = vec![0u8; ow * oh * 3];
    for y in 0..h {
        for x in 0..w {
            let luma = y_plane[y * w + x] as f32 / 255.0;
            let i = (y / 2) * w + (x / 2) * 2;
            // Neutral chroma is 128.
            let (u, v) = (
                (uv_plane[i] as f32 - 128.0) / 255.0,
                (uv_plane[i + 1] as f32 - 128.0) / 255.0,
            );
            let rgb = [
                luma + 1.5748 * v,
                luma - 0.1873 * u - 0.4681 * v,
                luma + 1.8556 * u,
            ];
            // Where this pixel lands in the turned picture (clockwise).
            let (ox, oy) = match rotation {
                Rotation::R0 => (x, y),
                Rotation::R90 => (h - 1 - y, x),
                Rotation::R180 => (w - 1 - x, h - 1 - y),
                Rotation::R270 => (y, w - 1 - x),
            };
            let o = (oy * ow + ox) * 3;
            for (k, c) in rgb.iter().enumerate() {
                out[o + k] = (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }
    (out, ow as u32, oh as u32)
}

#[derive(Default)]
struct ScreenshotWrites {
    cancelled: bool,
    temps: Vec<PathBuf>,
}

/// Tracks temporary files even while a worker is writing them at shutdown.
#[derive(Default)]
pub struct ScreenshotFiles(Mutex<ScreenshotWrites>);

struct ScreenshotTemp<'a> {
    file: Option<std::fs::File>,
    path: PathBuf,
    files: &'a ScreenshotFiles,
    committed: bool,
}

impl Drop for ScreenshotTemp<'_> {
    fn drop(&mut self) {
        let mut writes = self.files.0.lock().unwrap();
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
        self.file.take();
        writes.temps.retain(|p| p != &self.path);
    }
}

impl ScreenshotFiles {
    pub fn cancelled(&self) -> bool {
        self.0.lock().unwrap().cancelled
    }

    fn begin(&self, path: &Path) -> Result<ScreenshotTemp<'_>> {
        let mut writes = self.0.lock().unwrap();
        anyhow::ensure!(!writes.cancelled, "screenshot writes stopped");
        let path = path.with_extension("png.tmp");
        // POSIX unlink keeps an active writer's handle valid during shutdown.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .context("create screenshot temporary file")?;
        writes.temps.push(path.clone());
        Ok(ScreenshotTemp {
            file: Some(file),
            path,
            files: self,
            committed: false,
        })
    }

    /// Replace only after the complete PNG has been written.
    pub fn update(&self, path: &Path, png: &[u8]) -> Result<()> {
        let mut temp = self.begin(path)?;
        temp.file
            .as_mut()
            .unwrap()
            .write_all(png)
            .context("write screenshot")?;
        temp.file.take();
        {
            let writes = self.0.lock().unwrap();
            anyhow::ensure!(!writes.cancelled, "screenshot writes stopped");
            std::fs::rename(&temp.path, path).context("replace screenshot")?;
            temp.committed = true;
        }
        Ok(())
    }

    /// Save a screenshot on its worker thread.
    pub fn save(&self, png: &[u8]) -> Result<PathBuf> {
        let _name_guard = NEW_FILE.lock().unwrap();
        let path = new_file(MediaFolder::Pictures, "png")?;
        self.update(&path, png)?;
        tracing::info!("screenshot saved to Pictures > Lumipane");
        Ok(path)
    }

    /// Revoke late commits and remove partial files before the process exits.
    pub fn cancel(&self) {
        let mut writes = self.0.lock().unwrap();
        writes.cancelled = true;
        for path in &writes.temps {
            if let Err(e) = std::fs::remove_file(path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!("screenshot temporary cleanup: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_recorder_detaches_with_writer_until_finalization_can_finish() {
        let writer = std::sync::Arc::new(());
        let retained = std::sync::Arc::downgrade(&writer);
        let (tx, rx) = mpsc::channel();
        let (stopping, stopped) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (send, done) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            assert!(matches!(rx.recv().unwrap(), Msg::Stop));
            stopping.send(()).unwrap();
            wait.recv().unwrap(); // Stand in for a blocked MP4 write.
            drop(writer);
            send.send(()).unwrap();
        });
        let recording = Recording {
            tx,
            path: PathBuf::from("unused.mp4"),
            thread: Some(thread),
        };
        let mut threads = recording.stop().into_iter().collect();
        crate::shutdown::join_workers(&mut threads, Duration::from_millis(10));
        stopped.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(threads.is_empty());
        assert!(retained.upgrade().is_some());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(retained.upgrade().is_none());
    }

    struct ScreenshotDir(PathBuf);

    impl ScreenshotDir {
        fn new() -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("Lumipane-shot-{}-{stamp}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> PathBuf {
            self.0.join("shot.png")
        }
    }

    impl Drop for ScreenshotDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.path().with_extension("png.tmp"));
            let _ = std::fs::remove_file(self.path());
            let _ = std::fs::remove_dir(self.path());
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn screenshot_commit_replaces_original_and_removes_temp() {
        let dir = ScreenshotDir::new();
        let path = dir.path();
        let files = ScreenshotFiles::default();
        files.update(&path, b"original").unwrap();
        files.update(&path, b"last edit").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"last edit");
        assert!(!path.with_extension("png.tmp").exists());
    }

    #[test]
    fn screenshot_shutdown_deletes_open_partial_file_and_rejects_late_writes() {
        let dir = ScreenshotDir::new();
        let path = dir.path();
        std::fs::write(&path, b"original").unwrap();
        let files = ScreenshotFiles::default();
        let mut temp = files.begin(&path).unwrap();
        temp.file.as_mut().unwrap().write_all(b"partial").unwrap();
        files.cancel();
        // The open handle can finish, but its deleted name cannot be committed.
        temp.file
            .as_mut()
            .unwrap()
            .write_all(b" remainder")
            .unwrap();
        drop(temp);
        assert!(!path.with_extension("png.tmp").exists());
        assert!(files.update(&path, b"too late").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }

    #[test]
    fn screenshot_failed_replace_and_abandoned_write_clean_up() {
        let dir = ScreenshotDir::new();
        let path = dir.path();
        std::fs::create_dir(&path).unwrap();
        let files = ScreenshotFiles::default();
        assert!(files.update(&path, b"cannot replace a directory").is_err());
        assert!(!path.with_extension("png.tmp").exists());
        let temp = files.begin(&path).unwrap();
        drop(temp);
        assert!(!path.with_extension("png.tmp").exists());
    }

    #[test]
    fn names_keep_timestamp_and_skip_saved_or_pending_files() {
        let dir = ScreenshotDir::new();
        let stamp = "2026-10-29 12.34.56";
        let first = available_name(&dir.0, stamp, "png");
        assert_eq!(
            first.file_name().unwrap(),
            "Lumipane 2026-10-29 12.34.56.png"
        );
        std::fs::write(&first, b"saved").unwrap();
        let second = available_name(&dir.0, stamp, "png");
        assert_eq!(
            second.file_name().unwrap(),
            "Lumipane 2026-10-29 12.34.56 (2).png"
        );
        std::fs::write(second.with_extension("png.tmp"), b"pending").unwrap();
        assert_eq!(
            available_name(&dir.0, stamp, "png").file_name().unwrap(),
            "Lumipane 2026-10-29 12.34.56 (3).png"
        );
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(second.with_extension("png.tmp")).unwrap();
    }

    #[test]
    fn recorder_finishes_queued_access_units_and_deletes_empty_recording() {
        for stop in [true, false] {
            let dir = ScreenshotDir::new();
            let path = dir.0.join("clip.mp4");
            let writer = video::mp4::Mp4Writer::create(&path, 16, 16, 90).unwrap();
            let (send, receive) = mpsc::channel();
            let recording = record(writer, path.clone(), None, move |result| {
                send.send(result).unwrap();
            })
            .unwrap();
            // Synthetic parameter sets exercise the recorder/muxer boundary,
            // without requiring an HEVC encoder or a phone.
            if stop {
                let mut sps = vec![0x42, 1, 1];
                sps.extend_from_slice(&[0; 12]);
                sps.push(0x80);
                let mut key = Vec::new();
                for nal in [&[0x40, 1, 2][..], &sps, &[0x44, 1, 2], &[0x26, 1, 9]] {
                    key.extend_from_slice(&[0, 0, 1]);
                    key.extend_from_slice(nal);
                }
                recording.tx.send(Msg::Au(key, 0, 1_000_000, true)).unwrap();
                recording
                    .tx
                    .send(Msg::Au(vec![0, 0, 1, 0x02, 1, 9], 3000, 1_033_333, false))
                    .unwrap();
                recording.tx.send(Msg::Stop).unwrap();
            }
            let thread = if stop {
                recording.stop()
            } else {
                let Recording { tx, thread, .. } = recording;
                drop(tx); // A disconnected sender also finalizes the worker.
                thread
            };
            crate::shutdown::join_workers(
                &mut thread.into_iter().collect(),
                Duration::from_secs(1),
            );
            let result = receive.recv_timeout(Duration::from_secs(1)).unwrap();
            if stop {
                let (saved, seconds) = result.unwrap();
                assert_eq!(saved, path);
                assert!(seconds > 0.03);
                let bytes = std::fs::read(&path).unwrap();
                assert!(
                    bytes.windows(4).any(|b| b == b"moov"),
                    "MP4 finalized before callback"
                );
                assert!(
                    bytes.windows(4).any(|b| b == b"hvcC"),
                    "original HEVC stream retained"
                );
                std::fs::remove_file(&path).unwrap();
            } else {
                assert!(result.is_err());
                assert!(!path.exists(), "failed recording removed");
            }
        }
    }

    /// 2x2: white, black / grey, grey; neutral chroma.
    fn picture() -> Nv12 {
        Nv12 {
            data: vec![255, 0, 128, 128, 128, 128],
            width: 2,
            height: 2,
        }
    }

    #[test]
    fn colours_and_size() {
        let (rgb, w, h) = to_rgb(&picture(), Rotation::R0);
        assert_eq!((w, h), (2, 2));
        assert_eq!(&rgb[..6], &[255, 255, 255, 0, 0, 0]);
    }

    #[test]
    fn turned_clockwise() {
        // Top row white, black. Turned 90 clockwise, white is top-right.
        let (rgb, w, h) = to_rgb(
            &Nv12 {
                data: vec![255, 0, 0, 0, 128, 128],
                width: 2,
                height: 2,
            },
            Rotation::R90,
        );
        assert_eq!((w, h), (2, 2));
        assert_eq!(&rgb[3..6], &[255, 255, 255], "top-right");
        assert_eq!(&rgb[..3], &[0, 0, 0]);
    }
}

#[cfg(test)]
#[path = "record/capture_tests.rs"]
mod capture_tests;
