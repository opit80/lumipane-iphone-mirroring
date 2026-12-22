//! Device-free checks through the production recorder loop and screenshot writer.
use super::*;
use serde_json::Value;
use std::{io::Cursor, process::Command};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "lumipane-capture-{}-{stamp}-{serial}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn have_ffprobe() -> bool {
    match Command::new("ffprobe").arg("-version").output() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("SKIP: ffprobe is not installed; MP4 end-to-end validation unavailable");
            false
        }
        result => {
            assert!(result.unwrap().status.success(), "ffprobe must be runnable");
            true
        }
    }
}

fn probe(path: &Path) -> Value {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
            "-count_frames",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "ffprobe failed or could not decode the recording: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn number(value: &Value) -> f64 {
    value.as_str().unwrap().parse().unwrap()
}

fn near(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {expected} ± {tolerance}, got {actual}"
    );
}

/// The fixture has AUDs, no B-frames, and an IDR followed by three P pictures.
/// Repeat whole GOPs to extend it without needing an HEVC encoder at test time.
fn access_units() -> Vec<(Vec<u8>, bool)> {
    let mut units = Vec::new();
    let mut bytes = Vec::new();
    let mut key = false;
    for nal in video::mp4::nal_units(include_bytes!(
        "../../../../video/src/linux/test-data/pattern.hevc"
    )) {
        let kind = (nal[0] >> 1) & 63;
        if kind == 35 && !bytes.is_empty() {
            units.push((std::mem::take(&mut bytes), key));
            key = false;
        }
        key |= (16..=21).contains(&kind);
        bytes.extend_from_slice(&[0, 0, 0, 1]);
        bytes.extend_from_slice(nal);
    }
    units.push((bytes, key));
    assert_eq!(units.len(), 4);
    assert!(units[0].1 && units[1..].iter().all(|(_, key)| !key));
    units
}

#[test]
fn recording_hevc_and_eld_to_mp4_matches_rtp_timeline() {
    if !have_ffprobe() {
        return;
    }
    let dir = TempDir::new();
    let units = access_units();
    let epoch = 1_000_000;
    // Cover measured phone rate and conventional RTP, with and without audio.
    for (rate, with_audio) in [(24_000u32, true), (90_000, true), (24_000, false)] {
        let path = dir.0.join(format!("clip-{rate}-{with_audio}.mp4"));
        let mut writer = video::mp4::Mp4Writer::create(&path, 320, 240, 0).unwrap();
        let (tx, rx) = mpsc::channel();
        let (audio_tx, audio_rx) = mpsc::channel();
        // A P picture before the first IDR must not appear in the MP4.
        tx.send(Msg::Au(units[1].0.clone(), 0, epoch - 20_000, false))
            .unwrap();
        for frame in 0..120u32 {
            let (bytes, key) = &units[frame as usize % units.len()];
            // Deliberately wrap RTP, and jitter arrivals except at both endpoints.
            let rtp = (u32::MAX - 100).wrapping_add(frame * (rate / 60));
            let jitter = if frame == 0 || frame == 119 {
                0
            } else {
                (frame % 3) * 2000
            };
            let at = epoch + frame as u64 * 1_000_000 / 60 + jitter as u64;
            tx.send(Msg::Au(bytes.clone(), rtp, at, *key)).unwrap();
        }
        if with_audio {
            // Valid silent ELD CPEs, not malformed input that invokes loss concealment.
            // Its 480-sample stereo decode is checked in video::audio::recording tests.
            // Start 20 ms before the IDR; after that RTP, not arrival jitter, sets time.
            for index in 0..202u32 {
                audio_tx
                    .send(video::audio::AudioPacket {
                        seq: (u16::MAX - 1).wrapping_add(index as u16),
                        rtp_ts: (u32::MAX - 479).wrapping_add(index * 480),
                        arrival_us: epoch - 20_000
                            + index as u64 * 10_000
                            + if index > 0 { 4000 } else { 0 },
                        data: vec![0; 4],
                    })
                    .unwrap();
            }
        }
        tx.send(Msg::Stop).unwrap();
        write_recording(&mut writer, &rx, with_audio.then_some(&audio_rx)).unwrap();
        let seconds = writer.finish().unwrap();
        near(seconds, 2.0, 0.001);
        let metadata = probe(&path);
        let streams = metadata["streams"].as_array().unwrap();
        assert_eq!(streams.len(), if with_audio { 2 } else { 1 });
        let video = streams.iter().find(|s| s["codec_type"] == "video").unwrap();
        assert_eq!(video["codec_name"], "hevc");
        assert_eq!(video["codec_tag_string"], "hvc1");
        assert_eq!(
            (video["width"].as_u64(), video["height"].as_u64()),
            (Some(320), Some(240))
        );
        assert_eq!(video["nb_frames"], "120");
        assert_eq!(video["nb_read_frames"], "120", "all HEVC frames decode");
        assert_eq!(video["time_base"], "1/90000");
        near(number(&video["duration"]), 2.0, 0.001);
        near(number(&video["start_time"]), 0.0, 0.001);
        let rational: Vec<f64> = video["avg_frame_rate"]
            .as_str()
            .unwrap()
            .split('/')
            .map(|n| n.parse().unwrap())
            .collect();
        near(rational[0] / rational[1], 60.0, 0.02);
        near(number(&metadata["format"]["duration"]), 2.0, 0.002);
        if with_audio {
            let audio = streams.iter().find(|s| s["codec_type"] == "audio").unwrap();
            assert_eq!(audio["codec_name"], "aac");
            assert_eq!(audio["codec_tag_string"], "mp4a");
            assert_eq!(audio["profile"], "LC");
            assert_eq!(audio["sample_rate"], "48000");
            assert_eq!(audio["channels"], 2);
            assert_eq!(audio["channel_layout"], "stereo");
            assert!(
                number(&audio["nb_read_frames"]) > 90.0,
                "AAC flush emitted the tail"
            );
            near(number(&audio["duration"]), 2.0, 0.002);
            near(
                number(&audio["start_time"]) - number(&video["start_time"]),
                0.0,
                0.022,
            );
        }
    }
}

#[test]
fn screenshot_nv12_to_png_preserves_colours_and_all_rotations() {
    let dir = TempDir::new();
    // Full-range BT.709: 2x2 red, green, blue and white blocks in an 8x2 image.
    // Independent expected RGB values catch UV swaps, range and matrix mistakes.
    let mut data = vec![54, 54, 182, 182, 18, 18, 255, 255];
    data.extend_from_within(..);
    data.extend_from_slice(&[99, 255, 30, 12, 255, 116, 128, 128]);
    let picture = Nv12 {
        data,
        width: 8,
        height: 2,
    };
    let expected = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
    let files = ScreenshotFiles::default();
    for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        let (rgb, width, height) = to_rgb(&picture, rotation);
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, width, height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&rgb)
                .unwrap();
        }
        let path = dir.0.join("screenshot.png");
        files.update(&path, &png).unwrap();
        assert!(!path.with_extension("png.tmp").exists());
        let bytes = std::fs::read(&path).unwrap();
        let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        let turned = matches!(rotation, Rotation::R90 | Rotation::R270);
        assert_eq!(
            (info.width, info.height),
            if turned { (2, 8) } else { (8, 2) }
        );
        assert_eq!(info.color_type, png::ColorType::Rgb);
        for y in 0..2usize {
            for x in 0..8usize {
                let (ox, oy) = match rotation {
                    Rotation::R0 => (x, y),
                    Rotation::R90 => (1 - y, x),
                    Rotation::R180 => (7 - x, 1 - y),
                    Rotation::R270 => (y, 7 - x),
                };
                let offset = (oy * info.width as usize + ox) * 3;
                for channel in 0..3 {
                    assert!(
                        pixels[offset + channel].abs_diff(expected[x / 2][channel]) <= 2,
                        "{rotation:?}: pixel ({ox}, {oy}), RGB channel {channel}"
                    );
                }
            }
        }
    }
}

#[test]
fn captures_use_xdg_media_directories_and_windows_name_format() {
    const CHILD_ROOT: &str = "LUMIPANE_CAPTURE_TEST_ROOT";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(root);
        let files = ScreenshotFiles::default();
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 1, 1);
            encoder.set_color(png::ColorType::Rgb);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[255, 0, 0])
                .unwrap();
        }
        let shot = files.save(&png).unwrap();
        assert_eq!(shot.parent().unwrap(), root.join("Resimler/Lumipane"));
        assert_eq!(std::fs::read(&shot).unwrap(), png);
        let (done_tx, done_rx) = mpsc::channel();
        let mut recording = start(320, 240, Rotation::R0, None, move |result| {
            done_tx.send(result).unwrap();
        })
        .unwrap();
        assert_eq!(
            recording.path.parent().unwrap(),
            root.join("Videolar/Lumipane")
        );
        for (frame, (bytes, key)) in access_units().into_iter().enumerate() {
            recording
                .tx
                .send(Msg::Au(
                    bytes,
                    frame as u32 * 800,
                    1_000_000 + frame as u64 * 1_000_000 / 30,
                    key,
                ))
                .unwrap();
        }
        recording.tx.send(Msg::Stop).unwrap();
        recording.thread.take().unwrap().join().unwrap();
        let (clip, seconds) = done_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(clip, recording.path);
        near(seconds, 4.0 / 30.0, 0.001);
        assert!(clip.metadata().unwrap().len() > 1000);
        for (path, ext) in [(shot, ".png"), (clip, ".mp4")] {
            let name = path.file_name().unwrap().to_str().unwrap();
            let timestamp = name
                .strip_prefix("Lumipane ")
                .unwrap()
                .strip_suffix(ext)
                .unwrap();
            chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H.%M.%S").unwrap();
        }
        return;
    }
    // A child process isolates XDG configuration from other parallel Rust tests.
    // Only configured paths under TempDir are written; the real home is untouched.
    let dir = TempDir::new();
    let config = dir.0.join("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("user-dirs.dirs"),
        format!(
            "XDG_PICTURES_DIR=\"{}/Resimler\"\nXDG_VIDEOS_DIR=\"{}/Videolar\"\n",
            dir.0.display(),
            dir.0.display()
        ),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "record::capture_tests::captures_use_xdg_media_directories_and_windows_name_format",
            "--nocapture",
        ])
        .env(CHILD_ROOT, &dir.0)
        .env("XDG_CONFIG_HOME", config)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "XDG capture child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(dir.0.join("Resimler/Lumipane").is_dir());
    assert!(dir.0.join("Videolar/Lumipane").is_dir());
}
