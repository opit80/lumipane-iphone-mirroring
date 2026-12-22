//! Main-window GPU and X11 surface. Vulkan remains the default; GL is opt-in.
use anyhow::{Context as _, Result};
use std::sync::{Arc, Mutex};
use winit::window::Window;
#[path = "render/vulkan_device.rs"]
mod vulkan_device;
pub(crate) use vulkan_device::create as create_video_device;
#[cfg(test)]
#[path = "render/surface_probe.rs"]
mod surface_probe;

/// Clone this Arc for the bar, panel and editors. Queue::submit is thread-safe.
pub type Context = Arc<GpuDevice>;
pub struct GpuDevice {
    // Drop FFmpeg's external device owner and the queue before the final wgpu
    // device/instance references. Rust drops fields in declaration order.
    pub decode: video::decoder::DecodeDevice,
    pub lost: Arc<std::sync::atomic::AtomicBool>,
    pub queue: wgpu::Queue,
    pub device: wgpu::Device,
    pub adapter: wgpu::Adapter,
    pub instance: wgpu::Instance,
}
pub struct Gpu {
    // Also preserve this order on partial startup before spawn takes the surface.
    surface: Mutex<Option<wgpu::Surface<'static>>>,
    window: Arc<Window>,
    pub device: video::decoder::DecodeDevice,
    pub context: Context,
    pub adapter_name: String,
    pub tearing: bool,
}
impl Gpu {
    pub fn new(window: Arc<Window>) -> Result<Self> {
        let requested = backend(
            std::env::var("MIRROR_LINUX_RENDERER")
                .as_deref()
                .unwrap_or("auto"),
        )?;
        let (context, surface) = with_backend_fallback(requested, |backends| {
            create_context(window.clone(), backends)
        })?;
        let caps = surface.get_capabilities(&context.adapter);
        let tearing = caps.present_modes.contains(&wgpu::PresentMode::Immediate);
        let adapter_name = context.adapter.get_info().name;
        crate::linux::install_gpu(context.clone())?;
        Ok(Self {
            device: context.decode.clone(),
            context,
            adapter_name,
            tearing,
            window,
            surface: Mutex::new(Some(surface)),
        })
    }
    pub fn swapchain(&self, hwnd: isize) -> Result<Swapchain> {
        let surface = self
            .surface
            .lock()
            .unwrap()
            .take()
            .context("surface already taken")?;
        let size = self.window.inner_size();
        let mut config = surface
            .get_default_config(&self.context.adapter, size.width.max(1), size.height.max(1))
            .context("Vulkan surface configuration")?;
        let caps = surface.get_capabilities(&self.context.adapter);
        // NV12 is already gamma-encoded, matching the Windows UNORM target.
        config.format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(config.format);
        anyhow::ensure!(
            !config.format.is_srgb(),
            "surface has no UNORM target for encoded NV12 video"
        );
        config.alpha_mode = requested_alpha(&caps.alpha_modes)?;
        use x11rb::protocol::xproto::ConnectionExt;
        let (x, _) = crate::linux::platform::x11()?;
        let visual = x.get_window_attributes(hwnd as u32)?.reply()?.visual;
        let depth = x.get_geometry(hwnd as u32)?.reply()?.depth;
        anyhow::ensure!(
            config.alpha_mode == wgpu::CompositeAlphaMode::Opaque || depth == 32,
            "surface alpha needs an ARGB32 visual (actual depth {depth}, visual {visual:#x})"
        );
        configure_present(&mut config, &caps.present_modes, false)?;
        tracing::info!(
            "X11 {:?} surface: {:?}, alpha {:?} (supported {:?}), modes {:?}, visual {visual:#x}, depth {depth}; {}",
            self.context.adapter.get_info().backend,
            config.format,
            config.alpha_mode,
            caps.alpha_modes,
            caps.present_modes,
            if config.alpha_mode == wgpu::CompositeAlphaMode::Opaque {
                "X Shape + cached ARGB edge fallback (MIRROR_LINUX_EDGES=shape disables edges)"
            } else {
                "ARGB transparent window"
            }
        );
        surface.configure(&self.context.device, &config);
        Ok(Swapchain {
            surface,
            config,
            window: self.window.clone(),
            hwnd,
        })
    }
}

/// Keep the existing tearing preference by default. Explicit modes are opt-in
/// diagnostics: never silently substitute FIFO for an unsupported request.
pub(crate) fn configure_present(
    config: &mut wgpu::SurfaceConfiguration,
    modes: &[wgpu::PresentMode],
    vsync: bool,
) -> Result<()> {
    let mode = std::env::var("MIRROR_LINUX_PRESENT_MODE").unwrap_or_else(|_| "auto".into());
    let latency = std::env::var("MIRROR_LINUX_FRAME_LATENCY").unwrap_or_else(|_| "1".into());
    let latency = latency.parse::<u32>().context("MIRROR_LINUX_FRAME_LATENCY must be 1..=3")?;
    anyhow::ensure!((1..=3).contains(&latency), "MIRROR_LINUX_FRAME_LATENCY must be 1..=3");
    config.present_mode = present_mode(&mode, modes, vsync)?;
    config.desired_maximum_frame_latency = latency;
    tracing::info!(
        mode = ?config.present_mode, latency,
        "presentation policy (requested latency; driver clamps swapchain image count); --vsync takes precedence"
    );
    Ok(())
}

fn present_mode(value: &str, modes: &[wgpu::PresentMode], vsync: bool) -> Result<wgpu::PresentMode> {
    use wgpu::PresentMode::*;
    let requested = match value.to_ascii_lowercase().as_str() {
        "auto" => None,
        "immediate" => Some(Immediate),
        "mailbox" => Some(Mailbox),
        "fifo" => Some(Fifo),
        _ => anyhow::bail!("MIRROR_LINUX_PRESENT_MODE must be auto, immediate, mailbox or fifo"),
    };
    if vsync {
        return Ok(AutoVsync);
    }
    if let Some(mode) = requested {
        anyhow::ensure!(modes.contains(&mode), "requested present mode {mode:?} unavailable, supported {modes:?}");
        Ok(mode)
    } else {
        Ok(AutoNoVsync)
    }
}
/// Construct each attempt independently: an incompatible GL surface/device must
/// be dropped before Vulkan is initialized against the same native window.
fn create_context(
    window: Arc<Window>,
    backends: wgpu::Backends,
) -> Result<(Context, wgpu::Surface<'static>)> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    let instance = wgpu::Instance::new(desc);
    let surface = instance.create_surface(window).context("GPU X11 surface")?;
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
        ..Default::default()
    }))
    .context("main-window GPU adapter")?;
    let (device, queue, decode) = if std::env::var("MIRROR_DECODE")
        .is_ok_and(|v| v.eq_ignore_ascii_case("vulkan"))
    {
        match create_video_device(&instance, &adapter) {
            Ok(shared) => shared,
            Err(e) => {
                tracing::warn!(
                    "Vulkan zero-copy initialization failed: {e:#}; falling back to CUDA → VAAPI → software + CPU upload"
                );
                let (d, q) = pollster::block_on(adapter.request_device(&Default::default()))?;
                (d, q, Default::default())
            }
        }
    } else {
        let (d, q) = pollster::block_on(adapter.request_device(&Default::default()))?;
        (d, q, Default::default())
    };
    let lost = loss_callback(&device, &decode);
    let caps = surface.get_capabilities(&adapter);
    anyhow::ensure!(
        caps.formats.iter().any(|f| !f.is_srgb()),
        "surface has no UNORM target for encoded NV12 video"
    );
    Ok((
        Arc::new(GpuDevice {
            device,
            decode,
            lost,
            queue,
            adapter,
            instance,
        }),
        surface,
    ))
}

pub(crate) fn loss_callback(
    device: &wgpu::Device,
    decode: &video::decoder::DecodeDevice,
) -> Arc<std::sync::atomic::AtomicBool> {
    let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = lost.clone();
    // FFmpeg's external owner retains this wgpu Device. Capture a Weak here
    // to avoid Device → callback → FFmpeg owner → Device reference cycles.
    let decode = decode.0.as_ref().map(Arc::downgrade);
    let error_flag = lost.clone();
    let error_decode = decode.clone();
    device.on_uncaptured_error(Arc::new(move |error| {
        tracing::error!("render device error: {error}");
        error_flag.store(true, std::sync::atomic::Ordering::Release);
        if let Some(shared) = error_decode.as_ref().and_then(std::sync::Weak::upgrade) {
            shared.disable(format_args!("wgpu error: {error}"));
        }
    }));
    device.set_device_lost_callback(move |reason, message| {
        flag.store(true, std::sync::atomic::Ordering::Release);
        if let Some(shared) = decode.as_ref().and_then(std::sync::Weak::upgrade) {
            shared.disable(format_args!("device lost ({reason:?}): {message}"));
        }
        tracing::error!("render device lost ({reason:?}): {message}");
    });
    lost
}

fn with_backend_fallback<T>(
    requested: wgpu::Backends,
    mut initialize: impl FnMut(wgpu::Backends) -> Result<T>,
) -> Result<T> {
    match initialize(requested) {
        Err(gl_error) if requested == wgpu::Backends::GL => {
            tracing::warn!(
                "MIRROR_LINUX_RENDERER=gl: OpenGL/EGL initialization failed: {gl_error:#}; falling back to Vulkan"
            );
            initialize(wgpu::Backends::VULKAN).with_context(|| {
                format!(
                    "Vulkan fallback failed after OpenGL/EGL initialization error: {gl_error:#}"
                )
            })
        }
        result => result,
    }
}

pub struct Swapchain {
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
    pub window: Arc<Window>,
    pub hwnd: isize,
}
fn choose_alpha(modes: &[wgpu::CompositeAlphaMode]) -> wgpu::CompositeAlphaMode {
    [
        wgpu::CompositeAlphaMode::PreMultiplied,
        wgpu::CompositeAlphaMode::PostMultiplied,
        // X11 ARGB visuals define native premultiplied compositing. Inherit is
        // valid only when advertised; a 32-bit visual cannot override Opaque.
        wgpu::CompositeAlphaMode::Inherit,
        wgpu::CompositeAlphaMode::Opaque,
    ]
    .into_iter()
    .find(|m| modes.contains(m))
    .unwrap_or(wgpu::CompositeAlphaMode::Auto)
}
fn backend(value: &str) -> Result<wgpu::Backends> {
    match value.to_ascii_lowercase().as_str() {
        "auto" | "vulkan" => Ok(wgpu::Backends::VULKAN),
        "gl" | "egl" => Ok(wgpu::Backends::GL),
        _ => anyhow::bail!("MIRROR_LINUX_RENDERER must be auto, vulkan or gl"),
    }
}
fn requested_alpha(modes: &[wgpu::CompositeAlphaMode]) -> Result<wgpu::CompositeAlphaMode> {
    use wgpu::CompositeAlphaMode::*;
    let value = std::env::var("MIRROR_LINUX_ALPHA").unwrap_or_else(|_| "auto".into());
    let requested = match value.to_ascii_lowercase().as_str() {
        "auto" => return Ok(choose_alpha(modes)),
        "premultiplied" => PreMultiplied,
        "postmultiplied" => PostMultiplied,
        "inherit" => Inherit,
        "opaque" => Opaque,
        _ => anyhow::bail!(
            "MIRROR_LINUX_ALPHA must be auto, premultiplied, postmultiplied, inherit or opaque"
        ),
    };
    anyhow::ensure!(
        modes.contains(&requested),
        "requested alpha {requested:?} unavailable, supported {modes:?}"
    );
    Ok(requested)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn present_policy_preserves_tearing_and_honours_vsync_and_capabilities() {
        use wgpu::PresentMode::*;
        let modes = [Immediate, Mailbox, Fifo];
        assert_eq!(present_mode("auto", &modes, false).unwrap(), AutoNoVsync);
        assert_eq!(present_mode("mailbox", &modes, false).unwrap(), Mailbox);
        assert_eq!(present_mode("immediate", &modes, false).unwrap(), Immediate);
        assert_eq!(present_mode("fifo", &modes, false).unwrap(), Fifo);
        assert_eq!(present_mode("immediate", &[Fifo], true).unwrap(), AutoVsync);
        assert!(present_mode("mailbox", &[Fifo], false).is_err());
        assert!(present_mode("typo", &modes, true).is_err());
    }
    #[test]
    fn gl_initialization_failure_retries_vulkan_but_auto_never_tries_gl() {
        use wgpu::Backends;
        let mut attempts = Vec::new();
        let actual = with_backend_fallback(backend("gl").unwrap(), |b| {
            attempts.push(b);
            anyhow::ensure!(b != Backends::GL, "GL device lost or surface incompatible");
            Ok(b)
        })
        .unwrap();
        assert_eq!(attempts, [Backends::GL, Backends::VULKAN]);
        assert_eq!(actual, Backends::VULKAN);
        attempts.clear();
        let error = with_backend_fallback::<()>(backend("auto").unwrap(), |b| {
            attempts.push(b);
            anyhow::bail!("Vulkan unavailable")
        })
        .unwrap_err();
        assert_eq!(attempts, [Backends::VULKAN]);
        assert!(error.to_string().contains("Vulkan unavailable"));
        attempts.clear();
        let error = with_backend_fallback::<()>(Backends::GL, |b| {
            attempts.push(b);
            anyhow::bail!(
                "{} unavailable",
                if b == Backends::GL { "GL" } else { "Vulkan" }
            )
        })
        .unwrap_err();
        assert_eq!(attempts, [Backends::GL, Backends::VULKAN]);
        let message = format!("{error:#}");
        assert!(message.contains("GL unavailable"));
        assert!(message.contains("Vulkan unavailable"));
        assert_eq!(
            with_backend_fallback(Backends::GL, Ok).unwrap(),
            Backends::GL
        );
    }
    #[test]
    fn alpha_prefers_premultiplied_then_straight_then_shape() {
        use wgpu::CompositeAlphaMode::*;
        assert_eq!(
            choose_alpha(&[Opaque, PostMultiplied, PreMultiplied]),
            PreMultiplied
        );
        assert_eq!(choose_alpha(&[Opaque, PostMultiplied]), PostMultiplied);
        assert_eq!(choose_alpha(&[Opaque]), Opaque);
        assert_eq!(choose_alpha(&[Opaque, Inherit]), Inherit);
        assert_eq!(backend("auto").unwrap(), wgpu::Backends::VULKAN);
        assert_eq!(backend("gl").unwrap(), wgpu::Backends::GL);
        assert!(backend("unknown").is_err());
    }
}
