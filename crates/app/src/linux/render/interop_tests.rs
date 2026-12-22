//! Strict diagnostics: no SKIP or silent CPU substitution on the Vulkan side.
use super::*;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use video::decoder::{DecodeDevice, DecodedFrame, Decoder};

fn context(instance: wgpu::Instance, adapter: wgpu::Adapter) -> Result<Context> {
    let (device, queue, decode) = crate::gpu::create_video_device(&instance, &adapter)?;
    let lost = crate::gpu::loss_callback(&device, &decode);
    eprintln!("interop adapter: {}", adapter.get_info().name);
    if let Ok(expected) = std::env::var("MIRROR_BENCH_ADAPTER") {
        anyhow::ensure!(
            adapter
                .get_info()
                .name
                .to_lowercase()
                .contains(&expected.to_lowercase()),
            "wrong Vulkan adapter"
        );
    }
    Ok(Arc::new(crate::gpu::GpuDevice {
        device,
        queue,
        decode,
        lost,
        adapter,
        instance,
    }))
}
fn instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::VULKAN;
    wgpu::Instance::new(desc)
}
// Test/benchmark inputs deliberately require AUDs, no B frames and immediate
// output. The bundled four-frame x265 fixture and documented benchmark do this.
fn packets(bytes: &[u8]) -> Result<Vec<&[u8]>> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 5 < bytes.len() {
        let prefix = if bytes[i..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if bytes[i..].starts_with(&[0, 0, 1]) {
            3
        } else {
            i += 1;
            continue;
        };
        if (bytes[i + prefix] >> 1) & 63 == 35 {
            starts.push(i);
        }
        i += prefix + 2;
    }
    anyhow::ensure!(
        starts.first() == Some(&0),
        "Annex B HEVC with an AUD before every AU required"
    );
    starts.push(bytes.len());
    Ok(starts.windows(2).map(|s| &bytes[s[0]..s[1]]).collect())
}

struct Pass {
    uniform: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    planes: Planes,
    overlay: wgpu::Texture,
    size: (u32, u32),
}
impl Pass {
    fn new(c: &Context, size: (u32, u32), format: wgpu::TextureFormat) -> Self {
        let (uniform, layout, pipeline, sampler) = pipeline(&c.device, format);
        Self {
            uniform,
            layout,
            pipeline,
            sampler,
            size,
            planes: Planes {
                y: texture(&c.device, size.0, size.1, wgpu::TextureFormat::R8Unorm),
                uv: texture(
                    &c.device,
                    size.0.div_ceil(2),
                    size.1.div_ceil(2),
                    wgpu::TextureFormat::Rg8Unorm,
                ),
            },
            overlay: texture(&c.device, size.0, size.1, wgpu::TextureFormat::Rgba8Unorm),
        }
    }
    fn encode<'a>(
        &self,
        c: &'a Context,
        picture: &'a DecodedFrame,
        target: &wgpu::Texture,
    ) -> Result<(wgpu::CommandEncoder, Option<import::Imported<'a>>)> {
        let imported = match picture {
            DecodedFrame::Vulkan(f) => Some(import::Imported::new(c, f)?),
            DecodedFrame::Cpu(p) => {
                let (y, ys) = p.y.upload();
                let (uv, uvs) = p.uv.upload();
                upload(&c.queue, &self.planes.y, y, ys);
                upload(&c.queue, &self.planes.uv, uv, uvs);
                None
            }
        };
        let (w, h, tw, th) = picture.dimensions();
        let mut params = Params {
            window: [target.width() as f32, target.height() as f32, 0.0, 1.0],
            view: [0.0, 0.0, target.width() as f32, target.height() as f32],
            ..Default::default()
        };
        colour_params(
            &mut params,
            (w as f32 / tw as f32, h as f32 / th as f32),
            picture.colour(),
        );
        c.queue
            .write_buffer(&self.uniform, 0, bytemuck::bytes_of(&params));
        let bindings = if let Some(i) = &imported {
            bind_views(
                &c.device,
                &self.layout,
                &self.uniform,
                [
                    &i.views[0],
                    &i.views[1],
                    &self.overlay.create_view(&Default::default()),
                ],
                &self.sampler,
            )
        } else {
            bind(
                &c.device,
                &self.layout,
                &self.uniform,
                &self.planes,
                &self.overlay,
                &self.sampler,
            )
        };
        let mut encoder = c.device.create_command_encoder(&Default::default());
        let view = target.create_view(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bindings, &[]);
            pass.draw(0..3, 0..1);
        }
        Ok((encoder, imported))
    }
    fn readback(&self, c: &Context, picture: &DecodedFrame) -> Result<Vec<u8>> {
        let target = c.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Vulkan/CPU comparison"),
            size: wgpu::Extent3d {
                width: self.size.0,
                height: self.size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let stride = (self.size.0 * 4).next_multiple_of(256);
        let buffer = c.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride * self.size.1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let (mut enc, imported) = self.encode(c, picture, &target)?;
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        if let Some(i) = imported {
            i.submit(c, enc.finish())?;
        } else {
            c.queue.submit([enc.finish()]);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        c.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(10)),
        })?;
        rx.recv_timeout(Duration::from_secs(10))??;
        let data = buffer.slice(..).get_mapped_range()?;
        let packed = data
            .chunks_exact(stride as usize)
            .flat_map(|row| row[..self.size.0 as usize * 4].iter().copied())
            .collect();
        drop(data);
        buffer.unmap();
        Ok(packed)
    }
}

#[test]
#[ignore = "requires real Vulkan Video HEVC GPU; strict shared-device decode/import/shader/readback and runtime fallback"]
fn vulkan_decode_import_render_matches_cpu() -> Result<()> {
    let instance = instance();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let c = context(instance, adapter)?;
    let mut gpu = Decoder::new_vulkan(c.decode.0.as_ref().unwrap().device.clone())?;
    let mut cpu = Decoder::new(&DecodeDevice::default(), Arc::default())?;
    let pass = Pass::new(&c, (320, 240), wgpu::TextureFormat::Rgba8Unorm);
    let units = packets(include_bytes!(
        "../../../../video/src/linux/test-data/pattern.hevc"
    ))?;
    assert_eq!(units.len(), 4);
    for (n, au) in units.iter().enumerate() {
        let g = gpu.decode_frame(au)?.context("delayed GPU frame")?;
        anyhow::ensure!(
            matches!(g, DecodedFrame::Vulkan(_)),
            "Vulkan silently fell back"
        );
        let p = cpu.decode_frame(au)?.context("delayed CPU frame")?;
        let actual = pass.readback(&c, &g)?;
        let expected = pass.readback(&c, &p)?;
        let errors: Vec<_> = actual
            .iter()
            .zip(&expected)
            .map(|(a, b)| a.abs_diff(*b))
            .collect();
        let max = *errors.iter().max().unwrap();
        let mean = errors.iter().map(|v| f64::from(*v)).sum::<f64>() / errors.len() as f64;
        eprintln!("frame {n}: max={max}, mean={mean:.4} RGBA levels");
        anyhow::ensure!(max <= 4 && mean <= 0.5, "Vulkan/CPU images differ");
        // Exercise screenshot-induced layout changes and UI-only redraw of the
        // very same retained GPU frame, rather than only fresh imports.
        if let DecodedFrame::Vulkan(f) = &g {
            let downloaded = DecodedFrame::Cpu(f.download()?);
            let readback = pass.readback(&c, &downloaded)?;
            anyhow::ensure!(
                readback
                    .iter()
                    .zip(&expected)
                    .all(|(a, b)| a.abs_diff(*b) <= 4),
                "screenshot readback mismatch"
            );
            let redraw = pass.readback(&c, &g)?;
            assert_eq!(redraw, actual);
        }
    }
    let mut fallback = Decoder::new(&c.decode, Arc::default())?;
    let mut invalid = fallback
        .decode_frame(units[0])?
        .context("fallback test frame")?;
    let failure = match &mut invalid {
        DecodedFrame::Vulkan(frame) => {
            Arc::get_mut(frame)
                .context("unique import failure fixture")?
                .usage = ash::vk::ImageUsageFlags::empty();
            import::Imported::new(&c, frame)
                .err()
                .context("invalid image must fail import")?
        }
        DecodedFrame::Cpu(_) => anyhow::bail!("fallback fixture silently used CPU"),
    };
    c.decode
        .0
        .as_ref()
        .unwrap()
        .disable(format_args!("injected import failure: {failure:#}"));
    assert!(
        fallback.decode_frame(units[0]).is_err(),
        "must request a new keyframe"
    );
    assert!(
        matches!(fallback.decode_frame(units[0])?, Some(DecodedFrame::Cpu(_))),
        "runtime CPU fallback"
    );
    Ok(())
}

#[test]
#[ignore = "requires real X11 and Vulkan Video GPU; decode start → queue.present return, no scanout claim"]
#[allow(deprecated)]
fn benchmark_vulkan_decode_to_present() -> Result<()> {
    use winit::{dpi::PhysicalSize, event_loop::EventLoop, platform::x11::EventLoopBuilderExtX11};
    let event_loop = EventLoop::<()>::builder()
        .with_x11()
        .with_any_thread(true)
        .build()?;
    let window = Arc::new(
        event_loop.create_window(
            winit::window::Window::default_attributes()
                .with_title("Lumipane O6 Vulkan vs CPU")
                .with_inner_size(PhysicalSize::new(640, 480)),
        )?,
    );
    let bytes = if let Ok(path) = std::env::var("MIRROR_BENCH_HEVC") {
        std::fs::read(path)?
    } else {
        include_bytes!("../../../../video/src/linux/test-data/pattern.hevc").to_vec()
    };
    let units = packets(&bytes)?;
    let instance = instance();
    let surface = instance.create_surface(window.clone())?;
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: Some(&surface),
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))?;
    let c = context(instance, adapter)?;
    let mut config = surface
        .get_default_config(&c.adapter, 640, 480)
        .context("surface config")?;
    config.format = surface
        .get_capabilities(&c.adapter)
        .formats
        .into_iter()
        .find(|f| !f.is_srgb())
        .context("UNORM")?;
    config.present_mode = wgpu::PresentMode::AutoNoVsync;
    config.desired_maximum_frame_latency = 1;
    surface.configure(&c.device, &config);
    let mut gpu = Decoder::new_vulkan(c.decode.0.as_ref().unwrap().device.clone())?;
    let mut cpu = Decoder::new(&DecodeDevice::default(), Arc::default())?;
    let mut samples = [Vec::new(), Vec::new()];
    let mut completion = [Vec::new(), Vec::new()];
    // Alternate A/B order, warm both decoder contexts. Replaying a stream starts
    // at its IDR; immediate output is asserted for every AU, including repeats.
    let mut passes = None;
    let mut previous: [Option<DecodedFrame>; 2] = [None, None];
    for n in 0..210 {
        let au = units[n % units.len()];
        for path in if n % 2 == 0 { [0, 1] } else { [1, 0] } {
            let start = Instant::now();
            let pic = if path == 0 {
                gpu.decode_frame(au)?
            } else {
                cpu.decode_frame(au)?
            }
            .context("delayed benchmark AU; no B frames required")?;
            anyhow::ensure!(
                matches!(
                    (&pic, path),
                    (DecodedFrame::Vulkan(_), 0) | (DecodedFrame::Cpu(_), 1)
                ),
                "unexpected decoder path"
            );
            let (w, h, _, _) = pic.dimensions();
            if passes.is_none() {
                passes = Some([
                    Pass::new(&c, (w, h), config.format),
                    Pass::new(&c, (w, h), config.format),
                ]);
            }
            let pass = &passes.as_ref().unwrap()[path];
            let frame = match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f)
                | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                s => anyhow::bail!("benchmark surface: {s:?}"),
            };
            let index = {
                let (enc, imported) = pass.encode(&c, &pic, &frame.texture)?;
                window.pre_present_notify();
                match imported {
                    Some(i) => i.submit(&c, enc.finish())?,
                    None => c.queue.submit([enc.finish()]),
                }
            };
            c.queue.present(frame);
            let presented = start.elapsed();
            // Report both enqueue/present return and actual rendering completion;
            // CPU API time alone can hide deferred decode/render work.
            c.device.poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: Some(Duration::from_secs(10)),
            })?;
            if n >= 30 {
                samples[path].push(presented);
                completion[path].push(start.elapsed());
            }
            previous[path] = Some(pic);
        }
    }
    for (path, name) in ["Vulkan zero-copy", "CPU decode/download/upload"]
        .iter()
        .enumerate()
    {
        for (label, data) in [
            ("decode→present return", &samples[path]),
            ("decode→render complete (serialized)", &completion[path]),
        ] {
            let mut us: Vec<_> = data.iter().map(|d| d.as_secs_f64() * 1e6).collect();
            us.sort_by(f64::total_cmp);
            eprintln!(
                "{name} {label}: n={}, p50={:.2}, p95={:.2}, p99={:.2} us; scanout NOT measured",
                us.len(),
                us[us.len() / 2],
                us[us.len() * 95 / 100],
                us[us.len() * 99 / 100]
            );
        }
    }
    // After timings, exercise the actual renderer's device-loss recovery.
    // Stop FFmpeg Vulkan work before deliberately invalidating the wgpu device.
    drop(gpu);
    previous[0] = None;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let hwnd = match window.window_handle()?.as_raw() {
        RawWindowHandle::Xlib(h) => h.window as isize,
        RawWindowHandle::Xcb(h) => h.window.get() as isize,
        h => anyhow::bail!("expected X11 window, got {h:?}"),
    };
    let mut renderer = Renderer::new(
        c.decode.clone(),
        c.clone(),
        crate::gpu::Swapchain {
            surface,
            config,
            window,
            hwnd,
        },
    )?;
    let picture = previous[1].as_ref().context("CPU recovery frame")?;
    let (w, h, tw, th) = picture.dimensions();
    let scene = Scene {
        picture: Some(picture),
        view: Rect {
            x: 0.0,
            y: 0.0,
            w: 640.0,
            h: 480.0,
        },
        uv_max: (w as f32 / tw as f32, h as f32 / th as f32),
        rotation: Rotation::R0,
        corner_radius: 0.0,
        dots: vec![],
        body: None,
    };
    renderer.context.device.destroy();
    let _ = renderer.context.device.poll(wgpu::PollType::Poll);
    anyhow::ensure!(
        c.lost.load(std::sync::atomic::Ordering::Acquire),
        "device loss callback did not run"
    );
    renderer.draw(&scene, Some(1))?;
    anyhow::ensure!(
        renderer.retry_needed(),
        "recovery must invalidate the UI upload revision"
    );
    anyhow::ensure!(
        !Arc::ptr_eq(&renderer.context, &c),
        "renderer did not replace the lost device"
    );
    renderer.draw(&scene, Some(1))?;
    anyhow::ensure!(
        !renderer.retry_needed(),
        "CPU renderer did not present after device recovery"
    );
    renderer.context.device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(Duration::from_secs(10)),
    })?;
    eprintln!("device-loss recovery: CPU frame presented on recreated renderer");
    Ok(())
}
