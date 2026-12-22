//! Direct phone screenshots; independent of the mirrored video stream.

use std::{io::Cursor, sync::{Arc, atomic::{AtomicBool, Ordering}}};

use anyhow::{Context, Result, bail};
use idevice::{
    IdeviceError, ReadWrite, RsdService,
    core_device::{ImageFormat, ScreenCaptureServiceClient},
};

/// Original PNG bytes and pixel dimensions, including the phone's rotation.
#[derive(Debug)]
pub struct Screenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

struct Capture(ScreenCaptureServiceClient<Box<dyn ReadWrite>>);

impl RsdService for Capture {
    fn rsd_service_name() -> std::borrow::Cow<'static, str> { "com.apple.coredevice.screencaptureservice".into() }
    async fn from_stream(stream: Box<dyn ReadWrite>) -> Result<Self, IdeviceError> {
        Ok(Self(ScreenCaptureServiceClient::from_stream(stream).await?))
    }
}

pub(crate) async fn capture(connection: &mut crate::services::Connection) -> Result<Screenshot> {
    let mut service = connection.connect_rsd::<Capture>().await.context("screenshot RSD service")?;
    let png = service.0.take_screenshot(None, ImageFormat::Png).await.context("capture phone screen")?;
    validate(png).await
}

pub(crate) async fn validate(png: Vec<u8>) -> Result<Screenshot> {
    // Decode away from the media runtime; retain only the original encoded image.
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel = CancelValidation(cancelled.clone());
    tokio::task::spawn_blocking(move || validate_png(png, &cancelled)).await.context("PNG validation task")?
}

struct CancelValidation(Arc<AtomicBool>);

impl Drop for CancelValidation {
    fn drop(&mut self) { self.0.store(true, Ordering::Relaxed); }
}

fn validate_png(png: Vec<u8>, cancelled: &AtomicBool) -> Result<Screenshot> {
    if cancelled.load(Ordering::Relaxed) { bail!("PNG validation cancelled"); }
    if png.len() > 64 * 1024 * 1024 { bail!("PNG exceeds 64 MiB"); }
    let mut reader = png::Decoder::new(Cursor::new(&png)).read_info().context("invalid PNG header")?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 32_000_000 {
        bail!("invalid or excessive PNG dimensions");
    }
    loop {
        if cancelled.load(Ordering::Relaxed) { bail!("PNG validation cancelled"); }
        if reader.next_row().context("invalid PNG pixels")?.is_none() { break; }
    }
    reader.finish().context("incomplete PNG")?;
    drop(reader);
    Ok(Screenshot { png, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.write_header().unwrap().write_image_data(&vec![80; (width * height * 3) as usize]).unwrap();
        bytes
    }

    #[test]
    fn preserves_png_and_portrait_or_landscape_dimensions() {
        for (width, height) in [(2, 3), (3, 2)] {
            let bytes = image(width, height);
            let result = validate_png(bytes.clone(), &AtomicBool::new(false)).unwrap();
            assert_eq!((result.width, result.height), (width, height));
            assert_eq!(result.png, bytes);
        }
    }

    #[test]
    fn rejects_non_png_and_truncated_images() {
        for bytes in [vec![], b"not a PNG".to_vec(), image(2, 3)[..24].to_vec()] {
            assert!(validate_png(bytes, &AtomicBool::new(false)).is_err());
        }
        let mut bytes = image(2, 3);
        bytes.truncate(bytes.len() - 12);
        assert!(validate_png(bytes, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn rejects_corrupt_pixels() {
        let mut bytes = image(2, 3);
        let idat = bytes.windows(4).position(|w| w == b"IDAT").unwrap();
        bytes[idat + 6] ^= 0xff;
        assert!(validate_png(bytes, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn dropped_validation_cancels_blocking_decode() {
        let cancelled = Arc::new(AtomicBool::new(false));
        drop(CancelValidation(cancelled.clone()));
        assert!(validate_png(image(2, 3), &cancelled).unwrap_err().to_string().contains("cancelled"));
    }
}
