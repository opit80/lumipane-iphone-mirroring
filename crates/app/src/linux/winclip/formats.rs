//! Local file URI formats and bounded bitmap conversion.
use super::{MAX_IMAGE_BYTES, MAX_TEXT_BYTES};
use anyhow::{Result, ensure};
use std::{
    ffi::OsString,
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

pub fn is_secret(bytes: &[u8]) -> bool {
    bytes
        .strip_suffix(&[0])
        .unwrap_or(bytes)
        .eq_ignore_ascii_case(b"secret")
}

pub fn file_uris(files: &[PathBuf]) -> Result<Vec<u8>> {
    ensure!(!files.is_empty(), "nothing to copy");
    let mut out = Vec::new();
    for file in files {
        ensure!(file.is_absolute(), "clipboard file path must be absolute");
        let length = file.as_os_str().as_bytes().iter().try_fold(9usize, |n, b| {
            n.checked_add(if b.is_ascii_alphanumeric() || b"/-._~".contains(b) { 1 } else { 3 })
        }); // file:// + CRLF
        ensure!(length.and_then(|n| out.len().checked_add(n)).is_some_and(|n| n <= MAX_TEXT_BYTES),
            "file URI list too large");
        out.extend_from_slice(b"file://");
        for &b in file.as_os_str().as_bytes() {
            ensure!(b != 0, "NUL in file path");
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                out.push(b);
            } else {
                out.extend_from_slice(format!("%{b:02X}").as_bytes());
            }
        }
        out.extend_from_slice(b"\r\n");
        ensure!(out.len() <= MAX_TEXT_BYTES, "file URI list too large");
    }
    Ok(out)
}

pub fn parse_files(bytes: &[u8], gnome: bool) -> Option<Vec<PathBuf>> {
    if bytes.len() > MAX_TEXT_BYTES {
        return None;
    }
    let mut lines = bytes
        .split(|b| *b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
    if gnome && !matches!(lines.next(), Some(b"copy" | b"cut")) {
        return None;
    }
    let files: Vec<_> = lines
        .filter(|l| !l.is_empty() && !l.starts_with(b"#"))
        .filter_map(parse_uri)
        .collect();
    (!files.is_empty()).then_some(files)
}

/// GNOME uses LF separators; text/uri-list uses RFC 2483 CRLF separators.
pub fn gnome_files(uris: &[u8]) -> Vec<u8> {
    let mut data = b"copy\n".to_vec();
    data.extend(uris.iter().copied().filter(|b| *b != b'\r'));
    data
}

pub(super) fn parse_uri(line: &[u8]) -> Option<PathBuf> {
    if line.len() > MAX_TEXT_BYTES {
        return None;
    }
    let rest = line.strip_prefix(b"file://")?;
    let path = if rest.starts_with(b"/") {
        rest
    } else if rest.starts_with(b"localhost/") {
        &rest[b"localhost".len()..]
    } else {
        return None;
    };
    let mut decoded = Vec::with_capacity(path.len());
    let mut i = 0;
    while i < path.len() {
        let b = if path[i] == b'%' {
            let a = (path.get(i + 1).copied()? as char).to_digit(16)?;
            let b = (path.get(i + 2).copied()? as char).to_digit(16)?;
            i += 3;
            (a * 16 + b) as u8
        } else {
            let b = path[i];
            if b == b'?' || b == b'#' || b.is_ascii_control() {
                return None;
            }
            i += 1;
            b
        };
        if b == 0 {
            return None;
        }
        decoded.push(b);
    }
    let path = PathBuf::from(OsString::from_vec(decoded));
    path.is_absolute().then_some(path)
}

pub fn image_png(path: &Path) -> Option<Vec<u8>> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "heic" | "gif" | "webp" | "tiff"
    ) {
        return None;
    }
    if ext == "png" {
        let mut data = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take((MAX_IMAGE_BYTES + 1) as u64)
            .read_to_end(&mut data)
            .ok()?;
        return (data.len() <= MAX_IMAGE_BYTES && data.starts_with(b"\x89PNG\r\n\x1a\n"))
            .then_some(data);
    }
    // The installed FFmpeg executable supplies the WIC-equivalent formats and
    // EXIF autorotation. A missing codec/tool only removes the image flavour;
    // the original file URI is always published.
    ffmpeg_png(path)
}

fn ffmpeg_png(path: &Path) -> Option<Vec<u8>> {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-threads",
            "1",
            "-max_pixels",
            "67108864",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take((MAX_IMAGE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() <= MAX_IMAGE_BYTES).then_some(bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let bytes = reader.join().ok().flatten()?;
    (success && bytes.starts_with(b"\x89PNG\r\n\x1a\n")).then_some(bytes)
}

/// Windows DIB compatibility, including row padding and all-zero alpha.
pub fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |o: usize| {
        dib.get(o..o + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")))
    };
    let header = u32_at(0)? as usize;
    let width = u32_at(4)? as i32;
    let height = u32_at(8)? as i32;
    let bpp = u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?);
    let compression = u32_at(16)?;
    if header < 40
        || header > dib.len()
        || width <= 0
        || height == 0
        || !matches!(bpp, 24 | 32)
        || !matches!(compression, 0 | 3)
    {
        return None;
    }
    if compression == 3
        && (u32_at(40)?, u32_at(44)?, u32_at(48)?) != (0x00ff_0000, 0x0000_ff00, 0x0000_00ff)
    {
        return None;
    }
    let masks = if compression == 3 && header == 40 {
        12
    } else {
        0
    };
    let (w, h) = (width as usize, height.unsigned_abs() as usize);
    let size = w.checked_mul(h)?.checked_mul(4)?;
    if size > 256 << 20 {
        return None;
    }
    let stride = w
        .checked_mul(bpp as usize / 8)?
        .div_ceil(4)
        .checked_mul(4)?;
    let pixels = dib.get(header.checked_add(masks)?..)?;
    if pixels.len() < stride.checked_mul(h)? {
        return None;
    }
    let mut rgba = Vec::with_capacity(size);
    for row in 0..h {
        let src = if height > 0 { h - 1 - row } else { row };
        let line = &pixels[src * stride..src * stride + stride];
        for p in line.chunks_exact(bpp as usize / 8).take(w) {
            rgba.extend_from_slice(&[p[2], p[1], p[0], if bpp == 32 { p[3] } else { 255 }]);
        }
    }
    if bpp == 32 && rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        for p in rgba.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().ok()?.write_image_data(&rgba).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uri_round_trip_handles_reserved_unicode_and_non_utf8() {
        let files = vec![
            PathBuf::from("/tmp/a #?%\né.png"),
            PathBuf::from(OsString::from_vec(b"/tmp/\xff".to_vec())),
        ];
        let uris = file_uris(&files).unwrap();
        assert_eq!(parse_files(&uris, false).unwrap(), files);
        assert!(uris.windows(3).any(|w| w == b"%FF"));
        let gnome = gnome_files(&uris);
        assert!(!gnome.contains(&b'\r'));
        assert_eq!(parse_files(&gnome, true).unwrap(), files);
    }
    #[test]
    fn uri_parser_rejects_remote_malformed_and_nul() {
        assert!(
            parse_files(
                b"file://server/tmp/x\nhttps://example/x\nfile:///tmp/%00\nfile:///tmp/%XY",
                false
            )
            .is_none()
        );
        assert_eq!(
            parse_files(b"#comment\r\nfile://localhost/tmp/a%20b\r\n", false).unwrap(),
            [PathBuf::from("/tmp/a b")]
        );
        assert!(parse_files(b"move\nfile:///tmp/a", true).is_none());
        assert!(file_uris(&[PathBuf::from("relative")]).is_err());
        assert_eq!(
            parse_files(b"cut\nfile:///tmp/a", true).unwrap(),
            [PathBuf::from("/tmp/a")]
        );
    }
    #[test]
    fn secret_hint_is_exact_and_tolerates_terminator() {
        assert!(is_secret(b"secret"));
        assert!(is_secret(b"secret\0"));
        assert!(!is_secret(b"not-secret"));
    }
    #[test]
    fn dib_padding_orientation_and_alpha() {
        let mut dib = vec![0; 40];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&2i32.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        dib.extend([255, 0, 0, 0, 0, 0, 255, 0]);
        let encoded = dib_to_png(&dib).unwrap();
        let mut r = png::Decoder::new(std::io::Cursor::new(encoded))
            .read_info()
            .unwrap();
        let mut buffer = vec![0; r.output_buffer_size()];
        let frame = r.next_frame(&mut buffer).unwrap();
        assert_eq!(
            &buffer[..frame.buffer_size()],
            &[255, 0, 0, 255, 0, 0, 255, 255]
        );
        dib[8..12].copy_from_slice(&i32::MIN.to_le_bytes());
        assert!(dib_to_png(&dib).is_none());
        assert!(dib_to_png(&[0; 39]).is_none());
    }
}

#[cfg(test)]
mod codec_tests {
    use super::*;

    #[test]
    #[ignore = "requires the installed FFmpeg executable"]
    fn ffmpeg_image_flavour_preserves_pixels() {
        let path =
            std::env::temp_dir().join(format!("lumipane-clipboard-{}.png", std::process::id()));
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[255, 0, 0, 255, 0, 0, 255, 128])
                .unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
        let result = ffmpeg_png(&path);
        let _ = std::fs::remove_file(&path);
        let bytes = result.expect("FFmpeg image conversion failed");
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (1, 2));
        assert_eq!(
            &pixels[..info.buffer_size()],
            &[255, 0, 0, 255, 0, 0, 255, 128]
        );
    }
}
