//! Real X11 diagnostics. Run each backend in a fresh test process; winit only
//! permits one event loop per process. Readback proves image alpha, NOT compositor
//! behaviour: inspect the translucent red window against the desktop as well.
use super::*;
use std::time::{Duration, Instant};
use winit::{
    dpi::PhysicalSize,
    event_loop::EventLoop,
    platform::x11::{EventLoopBuilderExtX11, WindowAttributesExtX11},
};

#[test]
#[ignore = "requires real X11/NVIDIA GPU and compositor; MIRROR_LINUX_RENDERER=vulkan|gl, MIRROR_LINUX_ALPHA=auto|inherit, MIRROR_PROBE_VSYNC=0|1"]
#[allow(deprecated)] // Standalone diagnostic intentionally creates no application event loop.
fn x11_surface_alpha_probe() -> Result<()> {
    use crate::linux::platform::tests::{WinitFlush, sync_winit, trace_window, window_destroyed};
    use x11rb::{
        connection::Connection,
        protocol::xproto::{ConnectionExt, ImageFormat},
    };
    let event_loop = EventLoop::<()>::builder()
        .with_x11()
        .with_any_thread(true)
        .build()?;
    let _flush_after_windows = WinitFlush(&event_loop);
    let mut attrs = crate::linux::platform::window_attributes(Window::default_attributes())
        .with_title("Lumipane alpha probe: translucent red")
        .with_inner_size(PhysicalSize::new(256, 128));
    if let Ok(visual) = std::env::var("MIRROR_PROBE_VISUAL") {
        let visual = u32::from_str_radix(visual.trim_start_matches("0x"), 16)?;
        attrs = attrs.with_x11_visual(visual);
    }
    let window = Arc::new(event_loop.create_window(attrs)?);
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let xid = match window.window_handle()?.as_raw() {
        RawWindowHandle::Xlib(h) => h.window as u32,
        RawWindowHandle::Xcb(h) => h.window.get(),
        other => anyhow::bail!("expected X11, got {other:?}"),
    };
    let (x, _) = crate::linux::platform::x11()?;
    trace_window(x, xid, "created winit alpha probe");
    let geometry = x.get_geometry(xid)?.reply()?;
    let visual = x.get_window_attributes(xid)?.reply()?.visual;
    eprintln!(
        "X11 visual={visual:#x}, depth={}, size={}x{}",
        geometry.depth, geometry.width, geometry.height
    );
    anyhow::ensure!(
        geometry.depth == 32,
        "with_transparent(true) did not get an ARGB32 visual"
    );
    let requested = backend(
        std::env::var("MIRROR_LINUX_RENDERER")
            .as_deref()
            .unwrap_or("auto"),
    )?;
    // Exercise the same GL -> Vulkan initialization fallback as the application.
    let (context, surface) =
        with_backend_fallback(requested, |b| create_context(window.clone(), b))?;
    let adapter = &context.adapter;
    let d = &context.device;
    let q = &context.queue;
    if requested == wgpu::Backends::GL && adapter.get_info().backend == wgpu::Backend::Vulkan {
        eprintln!("WARNING: requested OpenGL/EGL unavailable; using Vulkan fallback");
    }
    let info = adapter.get_info();
    eprintln!("adapter={} backend={:?}", info.name, info.backend);
    if let Ok(expected) = std::env::var("MIRROR_BENCH_ADAPTER") {
        anyhow::ensure!(
            info.name.to_lowercase().contains(&expected.to_lowercase()),
            "wrong adapter: {}",
            info.name
        );
    }
    let caps = surface.get_capabilities(adapter);
    eprintln!("surface capabilities: {caps:?}");
    let mut config = surface
        .get_default_config(adapter, 256, 128)
        .context("surface config")?;
    config.format = caps
        .formats
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm
            )
        })
        .context("UNORM RGBA/BGRA target")?;
    config.alpha_mode = requested_alpha(&caps.alpha_modes)?;
    config.desired_maximum_frame_latency = 1;
    config.present_mode = if std::env::var("MIRROR_PROBE_VSYNC").is_ok_and(|s| s == "1") {
        wgpu::PresentMode::AutoVsync
    } else {
        wgpu::PresentMode::AutoNoVsync
    };
    let direct = caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
    if direct {
        config.usage |= wgpu::TextureUsages::COPY_SRC;
    }
    eprintln!("configured: {config:?}; direct swapchain readback={direct}");
    surface.configure(d, &config);
    let readback = d.create_buffer(&wgpu::BufferDescriptor {
        label: Some("probe RGBA"),
        size: 256 * 128 * 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    // GL's surface only supports RENDER_ATTACHMENT. A separately cleared target
    // verifies source bytes there; XGetImage below still samples the real window.
    let reference = d.create_texture(&wgpu::TextureDescriptor {
        label: Some("readback reference when surface cannot COPY_SRC"),
        size: wgpu::Extent3d {
            width: 256,
            height: 128,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: config.format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut acquire = Vec::new();
    let mut submit = Vec::new();
    for n in 0..151 {
        let start = Instant::now();
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            state => anyhow::bail!("probe acquire: {state:?}"),
        };
        let acquired = start.elapsed();
        let mut enc = d.create_command_encoder(&Default::default());
        clear(&mut enc, &frame.texture);
        if n == 150 {
            let src = if direct {
                &frame.texture
            } else {
                clear(&mut enc, &reference);
                &reference
            };
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: src,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(1024),
                        rows_per_image: None,
                    },
                },
                src.size(),
            );
        }
        window.pre_present_notify();
        q.submit([enc.finish()]);
        q.present(frame);
        if (30..150).contains(&n) {
            acquire.push(acquired);
            submit.push(start.elapsed() - acquired);
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    d.poll(wgpu::PollType::wait_indefinitely())?;
    rx.recv_timeout(Duration::from_secs(10))??;
    let bytes = readback.slice(..).get_mapped_range()?;
    let pixel = &bytes[..4];
    eprintln!(
        "{} image first pixel={pixel:?} ({:?}); alpha=128 expected",
        if direct {
            "swapchain"
        } else {
            "offscreen reference"
        },
        config.format
    );
    anyhow::ensure!((pixel[3] as i32 - 128).abs() <= 1, "source alpha lost");
    let expected = if config.format == wgpu::TextureFormat::Bgra8Unorm {
        [0, 32, 64, 128]
    } else {
        [64, 32, 0, 128]
    };
    anyhow::ensure!(
        pixel
            .iter()
            .zip(expected)
            .all(|(&v, e)| (v as i32 - e).abs() <= 1),
        "source color mismatch"
    );
    drop(bytes);
    readback.unmap();
    x.flush()?;
    std::thread::sleep(Duration::from_millis(50));
    let native = x
        .get_image(ImageFormat::Z_PIXMAP, xid, 128, 64, 1, 1, u32::MAX)?
        .reply()?;
    eprintln!(
        "real X11 window pixel {:?}, depth={}; raw window alpha does not prove compositor blending",
        native.data, native.depth
    );
    report("acquire CPU", acquire);
    report("encode+submit+present CPU", submit);
    // Optional visual inspection: this is never included in timing samples.
    let hold = std::env::var("MIRROR_PROBE_HOLD_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
        .min(30_000);
    std::thread::sleep(Duration::from_millis(hold));
    // Surface retains an Arc<Window>; release GPU owners before Window::drop.
    // winit queues XCB DestroyWindow on its process-global X display. A flush
    // on platform::x11() cannot send that request from winit's other connection.
    drop(surface);
    drop(context);
    drop(window);
    sync_winit(&event_loop)?;
    window_destroyed(x, xid, "winit alpha probe")?;
    Ok(())
}
fn clear(enc: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) {
    let view = texture.create_view(&Default::default());
    let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    r: 0.25,
                    g: 0.125,
                    b: 0.0,
                    a: 0.5,
                }),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
}
fn report(name: &str, samples: Vec<Duration>) {
    let mut us: Vec<_> = samples.into_iter().map(|s| s.as_secs_f64() * 1e6).collect();
    us.sort_by(f64::total_cmp);
    eprintln!(
        "{name}: n={}, p50={:.2} p95={:.2} p99={:.2} us (clear-only, excludes readback; NOT scanout latency)",
        us.len(),
        us[us.len() / 2],
        us[us.len() * 95 / 100],
        us[us.len() * 99 / 100]
    );
}
