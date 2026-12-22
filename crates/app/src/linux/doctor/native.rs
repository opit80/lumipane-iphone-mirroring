//! Native probes enabled by the integration patch's app dependencies.
use super::{Finding, Level};
use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait};
use ffmpeg_sys_next as ff;
use std::{ffi::CStr, ptr};

pub(super) fn ffmpeg() -> Result<Vec<Finding>> {
    // SAFETY: FFmpeg owns this static, NUL-terminated version string.
    let version = unsafe { CStr::from_ptr(ff::av_version_info()) }.to_string_lossy();
    Ok(vec![Finding::new(
        Level::Ok,
        "FFmpeg library",
        version.into_owned(),
        "None",
    )])
}

pub(super) fn hevc() -> Result<Vec<Finding>> {
    // SAFETY: lookup returns an immutable, library-owned codec descriptor.
    let codec = unsafe { ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_HEVC) };
    Ok(vec![if codec.is_null() {
        Finding::new(
            Level::Error,
            "HEVC decoder",
            "No HEVC decoder in linked FFmpeg",
            "Install FFmpeg with HEVC decoding enabled",
        )
    } else {
        // SAFETY: a successful lookup returns a codec with a static C name.
        let name = unsafe { CStr::from_ptr((*codec).name) }.to_string_lossy();
        Finding::new(
            Level::Ok,
            "HEVC decoder",
            name.into_owned(),
            "None (availability only, no phone stream was decoded)",
        )
    }])
}

fn hardware(kind: ff::AVHWDeviceType, name: &str) -> Result<Vec<Finding>> {
    let mut context = ptr::null_mut();
    // SAFETY: context is a writable AVBufferRef pointer. Default device/options
    // are represented by NULL. Every returned reference is immediately released,
    // on success or failure; no stream, codec or frame is created.
    let status =
        unsafe { ff::av_hwdevice_ctx_create(&mut context, kind, ptr::null(), ptr::null_mut(), 0) };
    let created = !context.is_null();
    unsafe {
        ff::av_buffer_unref(&mut context);
    }
    let detail = if status >= 0 && created {
        "Hardware device created and released. This does not prove HEVC hardware decoding or renderer interop".to_owned()
    } else {
        let mut message = [0i8; 256];
        // SAFETY: message is a writable buffer of the given length. Only read it
        // as a C string after av_strerror confirms successful NUL termination.
        let text = unsafe {
            if ff::av_strerror(status, message.as_mut_ptr(), message.len()) == 0 {
                CStr::from_ptr(message.as_ptr())
                    .to_string_lossy()
                    .into_owned()
            } else {
                "Unknown FFmpeg error".into()
            }
        };
        format!(
            "av_hwdevice_ctx_create failed ({status}): {text}. Software decode remains available"
        )
    };
    Ok(vec![Finding::new(
        if status >= 0 && created {
            Level::Ok
        } else {
            Level::Warning
        },
        &format!("FFmpeg {name}"),
        detail,
        if status >= 0 && created {
            "None, device creation alone does not select this backend in Lumipane"
        } else {
            "Check the driver and GPU permissions. Use MIRROR_DECODE=sw to troubleshoot playback"
        },
    )])
}

pub(super) fn cuda() -> Result<Vec<Finding>> {
    hardware(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, "CUDA")
}

pub(super) fn vaapi() -> Result<Vec<Finding>> {
    hardware(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, "VAAPI")
}

pub(super) fn vulkan() -> Result<Vec<Finding>> {
    hardware(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN, "Vulkan")
}

pub(super) fn audio() -> Result<Vec<Finding>> {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        return Ok(vec![Finding::new(
            Level::Warning,
            "CPAL output",
            "No default output device",
            "Select an output device in the desktop audio settings",
        )]);
    };
    let name = device
        .description()
        .context("query CPAL output description")?
        .name()
        .to_owned();
    let mut rows = vec![Finding::new(
        Level::Ok,
        "CPAL output",
        name,
        "None (no audio stream was opened)",
    )];
    match device.supported_output_configs() {
        Ok(configs) => {
            let mut formats: Vec<_> = configs
                .filter(|config| {
                    config.channels() == 2
                        && config.min_sample_rate() <= 48_000
                        && config.max_sample_rate() >= 48_000
                })
                .map(|config| config.sample_format().to_string())
                .collect();
            formats.sort();
            formats.dedup();
            rows.push(Finding::new(if formats.is_empty() { Level::Warning } else { Level::Ok }, "CPAL 48000 Hz stereo",
                if formats.is_empty() { "Not advertised by the default output".into() } else { format!("Supported sample formats: {}", formats.join(", ")) },
                if formats.is_empty() { "Select an output device supporting 48000 Hz stereo. Desktop resampling may still work" } else { "None (configuration enumeration does not verify audible playback)" }));
        }
        Err(error) => rows.push(Finding::new(
            Level::Warning,
            "CPAL 48000 Hz stereo",
            error.to_string(),
            "Check the audio server and default output device",
        )),
    }
    Ok(rows)
}
