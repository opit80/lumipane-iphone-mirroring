//! FFmpeg hardware HEVC decode with retained CPU planes, then software fallback.
use crate::D3dLock;
use anyhow::{Result, bail, ensure};
use ffmpeg_sys_next as ff;
use std::{ptr, sync::Arc};

#[path = "decoder/planes.rs"]
mod planes;
#[path = "decoder/vulkan.rs"]
pub mod vulkan;
pub use planes::CpuPlane;
use planes::{ChromaPool, CpuFrame, DownloadPool};
use vulkan::{GpuFrame, VulkanDevice};
/// Shared decode worker adapter: retain Vulkan frames without changing the CPU decoder API.
pub(crate) struct StreamingDecoder(Decoder);
impl StreamingDecoder {
    pub(crate) fn new(device: &DecodeDevice, lock: Arc<D3dLock>) -> Result<Self> {
        Decoder::new(device, lock).map(Self)
    }
    pub(crate) fn decode(&mut self, au: &[u8]) -> Result<Option<DecodedFrame>> {
        self.0.decode_frame(au)
    }
}

#[cfg(test)]
#[path = "decoder/bench.rs"]
mod bench;

/// Shared spawn token; only the opt-in Vulkan path carries a graphics device.
#[derive(Clone, Default)]
pub struct DecodeDevice(pub Option<Arc<VulkanDecode>>);

pub struct VulkanDecode {
    pub device: VulkanDevice,
    disabled: std::sync::atomic::AtomicBool,
}
impl VulkanDecode {
    pub fn new(device: VulkanDevice) -> Arc<Self> {
        Arc::new(Self {
            device,
            disabled: false.into(),
        })
    }
    pub fn disable(&self, reason: impl std::fmt::Display) {
        if !self
            .disabled
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            tracing::warn!(
                "Vulkan zero-copy disabled: {reason}; falling back to CUDA → VAAPI → software + CPU upload"
            );
        }
    }
    pub fn enabled(&self) -> bool {
        !self.disabled.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColourRange {
    #[default]
    Full,
    Limited,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColourMatrix {
    Bt601,
    #[default]
    Bt709,
    Bt2020,
    Bt2020Cl,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChromaLocation {
    #[default]
    Unspecified,
    Left,
    Center,
    TopLeft,
    Top,
    BottomLeft,
    Bottom,
}

/// Resolved frame metadata; unspecified range/matrix retain the original defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoColour {
    pub range: ColourRange,
    pub matrix: ColourMatrix,
    pub chroma: ChromaLocation,
}

impl VideoColour {
    fn from_av(
        range: ff::AVColorRange,
        matrix: ff::AVColorSpace,
        chroma: ff::AVChromaLocation,
    ) -> Self {
        use ff::{AVChromaLocation::*, AVColorRange::*, AVColorSpace::*};
        Self {
            range: match range {
                AVCOL_RANGE_MPEG => ColourRange::Limited,
                _ => ColourRange::Full,
            },
            matrix: match matrix {
                AVCOL_SPC_BT470BG | AVCOL_SPC_SMPTE170M => ColourMatrix::Bt601,
                AVCOL_SPC_BT2020_NCL => ColourMatrix::Bt2020,
                AVCOL_SPC_BT2020_CL => ColourMatrix::Bt2020Cl,
                _ => ColourMatrix::Bt709,
            },
            chroma: match chroma {
                AVCHROMA_LOC_LEFT => ChromaLocation::Left,
                AVCHROMA_LOC_CENTER => ChromaLocation::Center,
                AVCHROMA_LOC_TOPLEFT => ChromaLocation::TopLeft,
                AVCHROMA_LOC_TOP => ChromaLocation::Top,
                AVCHROMA_LOC_BOTTOMLEFT => ChromaLocation::BottomLeft,
                AVCHROMA_LOC_BOTTOM => ChromaLocation::Bottom,
                _ => ChromaLocation::Unspecified,
            },
        }
    }
}

/// Immutable CPU planes. Upload uses native strides; Deref provides packed
/// slices for the shared screenshot/recording interface.
pub struct DecodedPicture {
    pub y: CpuPlane,
    pub uv: CpuPlane,
    pub width: u32,
    pub height: u32,
    pub tex_width: u32,
    pub tex_height: u32,
    pub colour: VideoColour,
}

/// Opt-in output API; the existing DecodedPicture/decode API stays CPU-only.
pub enum DecodedFrame {
    Cpu(DecodedPicture),
    Vulkan(Arc<GpuFrame>),
}

impl DecodedFrame {
    pub fn dimensions(&self) -> (u32, u32, u32, u32) {
        match self {
            Self::Cpu(p) => (p.width, p.height, p.tex_width, p.tex_height),
            Self::Vulkan(p) => (p.width, p.height, p.tex_width, p.tex_height),
        }
    }
    pub fn colour(&self) -> VideoColour {
        match self {
            Self::Cpu(p) => p.colour,
            Self::Vulkan(p) => p.colour,
        }
    }
}

pub struct Decoder {
    vulkan: Option<VulkanDevice>,
    shared: Option<Arc<VulkanDecode>>,
    ctx: *mut ff::AVCodecContext,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    downloads: Arc<DownloadPool>,
    chroma: ChromaPool,
    #[cfg(test)]
    timings: bench::Timings,
    #[cfg(test)]
    bench_legacy: bool,
    hardware: bool,
    hw_failures: HwFailures,
    colour_logged: bool,
}
// SAFETY: the context and its frames are exclusively owned by the decode thread.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new(device: &DecodeDevice, _: Arc<D3dLock>) -> Result<Self> {
        let mode = std::env::var("MIRROR_DECODE").unwrap_or_default();
        if let Some(shared) = &device.0
            && shared.enabled()
        {
            match Self::new_vulkan(shared.device.clone()) {
                Ok(mut decoder) => {
                    decoder.shared = Some(shared.clone());
                    return Ok(decoder);
                }
                Err(e) => shared.disable(format_args!("decoder initialization: {e:#}")),
            }
        }
        Self::cpu(!mode.eq_ignore_ascii_case("sw"))
    }

    fn cpu(hardware: bool) -> Result<Self> {
        Self::open(hardware).or_else(|e| {
            tracing::warn!("hardware decoder open failed ({e:#}); using software");
            Self::open(false)
        })
    }

    /// Strict Vulkan Video mode: unsupported devices/streams return an error.
    /// Use decode_frame() to avoid CPU download; decode() remains CPU-compatible.
    pub fn new_vulkan(device: VulkanDevice) -> Result<Self> {
        Self::open_with_device(false, Some(device))
    }

    fn open(hardware: bool) -> Result<Self> {
        Self::open_with_device(hardware, None)
    }

    fn open_with_device(hardware: bool, vulkan: Option<VulkanDevice>) -> Result<Self> {
        unsafe {
            let codec = ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_HEVC);
            ensure!(!codec.is_null(), "FFmpeg has no HEVC decoder");
            let ctx = ff::avcodec_alloc_context3(codec);
            ensure!(!ctx.is_null(), "avcodec_alloc_context3 failed");
            let mut d = Self {
                vulkan,
                shared: None,
                ctx,
                pkt: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                downloads: Arc::default(),
                chroma: ChromaPool::default(),
                #[cfg(test)]
                timings: bench::Timings::default(),
                #[cfg(test)]
                bench_legacy: false,
                hardware: false,
                hw_failures: HwFailures::default(),
                colour_logged: false,
            };
            ensure!(
                !d.pkt.is_null() && !d.frame.is_null(),
                "FFmpeg allocation failed"
            );
            if let Some(device) = &d.vulkan {
                let mut index = 0;
                loop {
                    let config = ff::avcodec_get_hw_config(codec, index);
                    ensure!(
                        !config.is_null(),
                        "FFmpeg HEVC decoder has no Vulkan HW_DEVICE_CTX configuration"
                    );
                    if (*config).device_type == ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN
                        && (*config).pix_fmt == ff::AVPixelFormat::AV_PIX_FMT_VULKAN
                        && (*config).methods & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32
                            != 0
                    {
                        break;
                    }
                    index += 1;
                }
                // hw_decode.c: attach a device reference and select its format.
                // Leave hw_frames_ctx NULL: HEVC's hwaccel allocates and configures
                // the pool after parsing the SPS/profile and device capabilities.
                (*ctx).hw_device_ctx = device.reference()?;
                vulkan::diagnostic("HEVC: hw_device_ctx attached, hw_frames_ctx left to FFmpeg");
                tracing::info!("HEVC decode: Vulkan Video (strict, opt-in GPU frames)");
            }
            if hardware {
                for (kind, name) in [
                    (ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, "cuda"),
                    (ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, "vaapi"),
                ] {
                    // Only try device types supported by this FFmpeg HEVC decoder.
                    let mut i = 0;
                    let supported = loop {
                        let cfg = ff::avcodec_get_hw_config(codec, i);
                        if cfg.is_null() {
                            break false;
                        }
                        if (*cfg).device_type == kind
                            && (*cfg).methods & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32
                                != 0
                        {
                            break true;
                        }
                        i += 1;
                    };
                    if !supported {
                        continue;
                    }
                    let r = ff::av_hwdevice_ctx_create(
                        &mut (*ctx).hw_device_ctx,
                        kind,
                        ptr::null(),
                        ptr::null_mut(),
                        0,
                    );
                    if r >= 0 {
                        d.hardware = true;
                        tracing::info!("HEVC decode: {name}, CPU NV12 transfer");
                        break;
                    }
                    tracing::info!("HEVC {name} unavailable ({r}); trying next decoder");
                }
            }
            if !d.hardware && d.vulkan.is_none() {
                tracing::info!("HEVC decode: software");
            }
            (*ctx).get_format = Some(get_format);
            (*ctx).flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
            (*ctx).thread_count = 1;
            (*ctx).thread_type = 0;
            (*ctx).extra_hw_frames = 4;
            let r = ff::avcodec_open2(ctx, codec, ptr::null_mut());
            ensure!(r >= 0, "{}", vulkan::ffmpeg_error("avcodec_open2(HEVC)", r));
            if d.vulkan.is_some() {
                vulkan::diagnostic(
                    "HEVC: avcodec_open2 succeeded; hwaccel setup occurs on the first SPS",
                );
            }
            Ok(d)
        }
    }

    pub fn decode(&mut self, au: &[u8]) -> Result<Option<DecodedPicture>> {
        #[cfg(test)]
        {
            self.timings = bench::Timings::default();
        }
        match self.decode_inner(au, false)? {
            Some(DecodedFrame::Cpu(pic)) => Ok(Some(pic)),
            None => Ok(None),
            Some(DecodedFrame::Vulkan(_)) => unreachable!("CPU output requested"),
        }
    }

    /// Retains Vulkan AVFrames without download; CPU decoders return Cpu.
    pub fn decode_frame(&mut self, au: &[u8]) -> Result<Option<DecodedFrame>> {
        #[cfg(test)]
        {
            self.timings = bench::Timings::default();
        }
        self.decode_inner(au, true)
    }

    fn decode_inner(&mut self, au: &[u8], gpu: bool) -> Result<Option<DecodedFrame>> {
        if self.shared.as_ref().is_some_and(|s| !s.enabled()) {
            *self = Self::cpu(true)?;
            bail!("Vulkan render fallback: decoder reset; need next keyframe");
        }
        match self.receive(au, gpu) {
            Err(e) if self.shared.is_some() => {
                self.shared
                    .as_ref()
                    .unwrap()
                    .disable(format_args!("decode: {e:#}"));
                *self = Self::cpu(true)?;
                bail!("Vulkan decode failed: {e:#}; need next keyframe");
            }
            Err(e) if self.hardware => {
                let mut failures = std::mem::take(&mut self.hw_failures);
                let give_up = failures.record(std::time::Instant::now());
                #[cfg(test)]
                let legacy = self.bench_legacy;
                let reopened = if give_up {
                    None
                } else {
                    Self::open(true)
                        .inspect_err(|e| tracing::warn!("hardware decoder reopen failed: {e:#}"))
                        .ok()
                        .filter(|d| d.hardware)
                };
                *self = match reopened {
                    Some(d) => {
                        tracing::warn!("hardware decode failed ({e:#}); decoder reopened");
                        d
                    }
                    None => {
                        tracing::warn!("hardware decode failed ({e:#}); falling back to software");
                        Self::open(false)?
                    }
                };
                self.hw_failures = failures;
                #[cfg(test)]
                {
                    self.bench_legacy = legacy;
                }
                // A keyframe decodes at once on the fresh decoder. A delta has
                // no references there: the caller must wait for a keyframe.
                match self.receive(au, gpu)? {
                    Some(frame) => Ok(Some(frame)),
                    None => bail!("hardware decoder reset; need next keyframe"),
                }
            }
            result => result,
        }
    }

    fn receive(&mut self, au: &[u8], gpu: bool) -> Result<Option<DecodedFrame>> {
        ensure!(au.len() <= i32::MAX as usize, "access unit too large");
        unsafe {
            #[cfg(test)]
            let start = std::time::Instant::now();
            let r = ff::av_new_packet(self.pkt, au.len() as i32);
            ensure!(r >= 0, "av_new_packet = {r}");
            ptr::copy_nonoverlapping(au.as_ptr(), (*self.pkt).data, au.len());
            let r = ff::avcodec_send_packet(self.ctx, self.pkt);
            ff::av_packet_unref(self.pkt);
            ensure!(
                r >= 0,
                "{}; coded={}x{}, profile={}, level={}, Vulkan={}",
                vulkan::ffmpeg_error("avcodec_send_packet(HEVC)", r),
                (*self.ctx).coded_width,
                (*self.ctx).coded_height,
                (*self.ctx).profile,
                (*self.ctx).level,
                self.vulkan.is_some()
            );
            #[cfg(test)]
            {
                self.timings.decode += start.elapsed();
            }
            let mut newest = None;
            loop {
                #[cfg(test)]
                let start = std::time::Instant::now();
                let r = ff::avcodec_receive_frame(self.ctx, self.frame);
                #[cfg(test)]
                {
                    self.timings.decode += start.elapsed();
                }
                if r == -11 || r == ff::AVERROR_EOF {
                    break;
                }
                ensure!(
                    r >= 0,
                    "{}",
                    vulkan::ffmpeg_error("avcodec_receive_frame(HEVC)", r)
                );
                let result = if gpu && self.vulkan.is_some() {
                    #[cfg(test)]
                    let start = std::time::Instant::now();
                    let frame = GpuFrame::retain(self.frame).map(DecodedFrame::Vulkan);
                    #[cfg(test)]
                    {
                        self.timings.path = "vulkan";
                        self.timings.prepare += start.elapsed();
                    }
                    frame
                } else {
                    self.picture().map(DecodedFrame::Cpu)
                };
                ff::av_frame_unref(self.frame);
                newest = Some(result?);
            }
            Ok(newest)
        }
    }

    fn picture(&mut self) -> Result<DecodedPicture> {
        unsafe {
            #[cfg(test)]
            let start = std::time::Instant::now();
            let cpu = if !(*self.frame).hw_frames_ctx.is_null() {
                #[cfg(test)]
                let pool = if self.bench_legacy {
                    &Arc::default()
                } else {
                    &self.downloads
                };
                #[cfg(not(test))]
                let pool = &self.downloads;
                CpuFrame::download(self.frame, pool)?
            } else {
                CpuFrame::retain(self.frame)?
            };
            #[cfg(test)]
            {
                self.timings.transfer += start.elapsed();
                self.timings.path = match (*self.frame).format {
                    f if f == ff::AVPixelFormat::AV_PIX_FMT_CUDA as i32 => "cuda",
                    f if f == ff::AVPixelFormat::AV_PIX_FMT_VAAPI as i32 => "vaapi",
                    f if f == ff::AVPixelFormat::AV_PIX_FMT_VULKAN as i32 => "vulkan-download",
                    _ => "sw",
                };
            }
            #[cfg(test)]
            let start = std::time::Instant::now();
            let f = &*cpu.ptr();
            ensure!(f.width > 0 && f.height > 0, "invalid frame size");
            let (w, h) = (f.width as usize, f.height as usize);
            let (y, uv) = self.cpu_planes(cpu)?;
            #[cfg(test)]
            {
                self.timings.prepare += start.elapsed();
            }
            let meta = &*self.frame;
            let colour =
                VideoColour::from_av(meta.color_range, meta.colorspace, meta.chroma_location);
            if !self.colour_logged {
                tracing::info!(
                    "HEVC output: {}",
                    if (*self.frame).hw_frames_ctx.is_null() {
                        "software"
                    } else {
                        "hardware + CPU transfer"
                    }
                );
                tracing::info!("video colour: {colour:?}, {}x{}", w, h);
                self.colour_logged = true;
            }
            Ok(DecodedPicture {
                y,
                uv,
                width: w as u32,
                height: h as u32,
                tex_width: w as u32,
                tex_height: h as u32,
                colour,
            })
        }
    }
    fn cpu_planes(&mut self, cpu: Arc<CpuFrame>) -> Result<(CpuPlane, CpuPlane)> {
        let f = unsafe { &*cpu.ptr() };
        #[cfg(test)]
        if self.bench_legacy {
            return bench::legacy_planes(f);
        }
        let (w, h) = (f.width as usize, f.height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let y = CpuPlane::from_frame(cpu.clone(), 0, w, h)?;
        let uv = if f.format == ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32 {
            CpuPlane::from_frame(cpu.clone(), 1, cw * 2, ch)?
        } else if f.format == ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32
            || f.format == ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32
        {
            CpuPlane::interleave(&cpu, cw, ch, &mut self.chroma)?
        } else {
            bail!(
                "unsupported HEVC pixel format {} (expected 8-bit 4:2:0)",
                f.format
            );
        };
        Ok((y, uv))
    }
}

/// Hardware decode errors are usually one bad picture: the session keeps the
/// hardware decoder unless they repeat.
#[derive(Default)]
struct HwFailures(Vec<std::time::Instant>);

impl HwFailures {
    const LIMIT: usize = 3;
    const WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

    /// Record a failure; true once LIMIT of them fall within WINDOW.
    fn record(&mut self, now: std::time::Instant) -> bool {
        self.0.retain(|t| now.duration_since(*t) < Self::WINDOW);
        self.0.push(now);
        self.0.len() >= Self::LIMIT
    }
}

unsafe fn copy_plane(
    dst: &mut [u8],
    width: usize,
    height: usize,
    src: *const u8,
    stride: i32,
) -> Result<()> {
    ensure!(
        !src.is_null() && stride.unsigned_abs() as usize >= width,
        "invalid FFmpeg plane stride"
    );
    for row in 0..height {
        // SAFETY: FFmpeg owns height rows, including negative-stride frames.
        unsafe {
            ptr::copy_nonoverlapping(
                src.offset(row as isize * stride as isize),
                dst.as_mut_ptr().add(row * width),
                width,
            );
        }
    }
    Ok(())
}

unsafe extern "C" fn get_format(
    ctx: *mut ff::AVCodecContext,
    fmts: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    unsafe {
        if !(*ctx).hw_device_ctx.is_null() {
            let kind = (*((*(*ctx).hw_device_ctx).data as *const ff::AVHWDeviceContext)).type_;
            let target = match kind {
                ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA => ff::AVPixelFormat::AV_PIX_FMT_CUDA,
                ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN => ff::AVPixelFormat::AV_PIX_FMT_VULKAN,
                _ => ff::AVPixelFormat::AV_PIX_FMT_VAAPI,
            };
            if kind == ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN {
                vulkan::diagnostic(format_args!(
                    "get_format: requesting AV_PIX_FMT_VULKAN; coded={}x{}, profile={}, level={}",
                    (*ctx).coded_width,
                    (*ctx).coded_height,
                    (*ctx).profile,
                    (*ctx).level
                ));
            }
            let mut p = fmts;
            while *p != ff::AVPixelFormat::AV_PIX_FMT_NONE {
                if *p == target {
                    if kind == ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN {
                        vulkan::diagnostic("get_format: selected AV_PIX_FMT_VULKAN");
                    }
                    return *p;
                }
                p = p.add(1);
            }
            if kind == ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN {
                vulkan::diagnostic(
                    "get_format: AV_PIX_FMT_VULKAN absent (or FFmpeg retried after failed hwaccel initialization); refusing software fallback; inspect FFmpeg DEBUG capabilities/extent logs",
                );
                return ff::AVPixelFormat::AV_PIX_FMT_NONE;
            }
        }
        let mut p = fmts;
        while *p != ff::AVPixelFormat::AV_PIX_FMT_NONE {
            if matches!(
                *p,
                ff::AVPixelFormat::AV_PIX_FMT_NV12
                    | ff::AVPixelFormat::AV_PIX_FMT_YUV420P
                    | ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P
            ) {
                return *p;
            }
            p = p.add(1);
        }
        ff::AVPixelFormat::AV_PIX_FMT_NONE
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.pkt);
            ff::avcodec_free_context(&mut self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ff::{AVChromaLocation::*, AVColorRange::*, AVColorSpace::*};

    #[test]
    fn unspecified_colour_retains_full_709_and_unshifted_chroma() {
        assert_eq!(
            VideoColour::from_av(
                AVCOL_RANGE_UNSPECIFIED,
                AVCOL_SPC_UNSPECIFIED,
                AVCHROMA_LOC_UNSPECIFIED
            ),
            VideoColour::default()
        );
        assert_eq!(
            VideoColour::from_av(AVCOL_RANGE_JPEG, AVCOL_SPC_BT709, AVCHROMA_LOC_CENTER),
            VideoColour {
                chroma: ChromaLocation::Center,
                ..VideoColour::default()
            }
        );
    }

    #[test]
    fn hardware_falls_back_only_after_repeated_failures() {
        use std::time::{Duration, Instant};
        let t = Instant::now();
        let mut failures = HwFailures::default();
        assert!(!failures.record(t));
        assert!(!failures.record(t + Duration::from_secs(4)));
        // The first failure has aged out of the window.
        assert!(!failures.record(t + Duration::from_secs(12)));
        assert!(failures.record(t + Duration::from_secs(13)));
    }

    #[test]
    fn frame_colour_metadata_is_mapped_independently() {
        for (av, matrix) in [
            (AVCOL_SPC_BT470BG, ColourMatrix::Bt601),
            (AVCOL_SPC_SMPTE170M, ColourMatrix::Bt601),
            (AVCOL_SPC_BT709, ColourMatrix::Bt709),
            (AVCOL_SPC_BT2020_NCL, ColourMatrix::Bt2020),
            (AVCOL_SPC_BT2020_CL, ColourMatrix::Bt2020Cl),
        ] {
            for (av_chroma, chroma) in [
                (AVCHROMA_LOC_LEFT, ChromaLocation::Left),
                (AVCHROMA_LOC_CENTER, ChromaLocation::Center),
                (AVCHROMA_LOC_TOPLEFT, ChromaLocation::TopLeft),
                (AVCHROMA_LOC_TOP, ChromaLocation::Top),
                (AVCHROMA_LOC_BOTTOMLEFT, ChromaLocation::BottomLeft),
                (AVCHROMA_LOC_BOTTOM, ChromaLocation::Bottom),
            ] {
                assert_eq!(
                    VideoColour::from_av(AVCOL_RANGE_MPEG, av, av_chroma),
                    VideoColour {
                        range: ColourRange::Limited,
                        matrix,
                        chroma
                    }
                );
            }
        }
    }
}

#[cfg(test)]
mod nv12_tests {
    use super::*;
    #[test]
    fn planar_software_hevc_produces_owned_nv12_without_frame_delay() {
        let mut d = Decoder::open(false).unwrap();
        let pic = d
            .decode(include_bytes!("test-data/black.hevc"))
            .unwrap()
            .expect("one AU must produce a frame immediately");
        assert_eq!((pic.width, pic.height), (64, 64));
        assert_eq!(pic.y.len(), 64 * 64);
        assert_eq!(pic.uv.len(), 64 * 32);
        assert!(pic.y.iter().all(|v| (*v as i32 - 16).abs() <= 1));
        assert!(pic.uv.iter().all(|v| *v == 128));
        drop(d);
        assert_eq!(pic.y[0], 16, "picture outlives the decoder's frame pool");
    }
    #[test]
    fn padded_and_negative_plane_strides_are_copied_without_padding() {
        let src = [1, 2, 99, 3, 4, 99];
        let mut out = [0; 4];
        unsafe {
            copy_plane(&mut out, 2, 2, src.as_ptr(), 3).unwrap();
        }
        assert_eq!(out, [1, 2, 3, 4]);
        unsafe {
            copy_plane(&mut out, 2, 2, src.as_ptr().add(3), -3).unwrap();
        }
        assert_eq!(out, [3, 4, 1, 2]);
    }
}
