//! NV12 + phone body + premultiplied UI, composited in one Vulkan pass.
use crate::gpu::{Context, Swapchain};
use anyhow::{Context as _, Result};
use input::geom::{Rect, Rotation};
use video::{
    decoder::DecodedFrame,
    decoder::{ChromaLocation, ColourMatrix, ColourRange, VideoColour},
};
#[cfg(test)]
#[path = "render/bench.rs"]
mod bench;
#[path = "render/edge.rs"]
mod edge;
#[path = "render/import.rs"]
mod import;
#[cfg(test)]
#[path = "render/interop_tests.rs"]
mod interop_tests;
#[path = "render/ownership.rs"]
mod ownership;

#[derive(Clone)]
pub struct Scene<'a> {
    pub picture: Option<&'a DecodedFrame>,
    /// Where the picture goes, in back-buffer pixels.
    pub view: Rect,
    /// Fraction of the texture that is real content (the rest is encoder
    /// padding and decoder alignment).
    pub uv_max: (f32, f32),
    /// How the picture is turned on screen.
    pub rotation: Rotation,
    /// Radius of the screen's rounded corners, pixels.
    pub corner_radius: f64,
    /// Dots to draw over the picture: centre and radius in back-buffer
    /// pixels, and RGBA (touch indicator, connection quality).
    pub dots: Vec<(f64, f64, f64, [f32; 4])>,
    /// Local patch: the iPhone body drawn around the screen.
    pub body: Option<Body>,
}

/// The phone's body around the screen, in phone space (mm, upright): the
/// `Body` constant buffer of `ps_body`.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Body {
    pub to_mm: [[f32; 4]; 2],
    pub body: [f32; 4],
    pub screen: [f32; 4],
    pub style: [f32; 4],
    pub tint: [f32; 4],
    pub light: [f32; 4],
    pub keys: [[f32; 4]; 6],
}

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    window: [f32; 4],
    view: [f32; 4],
    flags: [f32; 4],
    range: [f32; 4],
    matrix: [f32; 4],
    chroma: [f32; 4],
    bounds: [f32; 4],
    phone: Body,
    dots: [[f32; 4]; 2],
    colors: [[f32; 4]; 2],
}
struct Planes {
    y: wgpu::Texture,
    uv: wgpu::Texture,
}
#[derive(Clone, Copy, PartialEq)]
struct ShapeGeometry {
    body: Option<Body>,
    view: Rect,
    size: (u32, u32),
    corner_radius: f64,
}

pub struct Renderer {
    pub size: (u32, u32),
    pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    planes: Planes,
    overlay: wgpu::Texture,
    bindings: wgpu::BindGroup,
    shape: Option<ShapeGeometry>,
    shape_unavailable: bool,
    edge: Option<edge::Edge>,
    edge_attempted: bool,
    retry_needed: bool,
    legacy_scaler: bool,
    uploaded_picture: Option<u64>,
    #[cfg(test)]
    pub(crate) trace: Option<DrawTrace>,
    // Rust drops fields in declaration order: render resources, then the
    // surface (which retains its Window), then the device/instance owner.
    pub swapchain: Swapchain,
    pub context: Context,
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Join the rim's X11 workers before the owner's surface disappears.
        self.edge.take();
        // Complete submissions and retained AVFrame destruction callbacks while
        // the native window and shared decode device are still alive. The main
        // thread separately bounds the entire worker join in case a driver hangs.
        if let Err(error) = self.context.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_secs(2)),
        }) {
            tracing::warn!("renderer shutdown GPU wait: {error}");
        }
        tracing::debug!("renderer stopped; releasing surface before window/device");
    }
}

impl Renderer {
    pub fn new(
        _: video::decoder::DecodeDevice,
        context: Context,
        swapchain: Swapchain,
    ) -> Result<Self> {
        let legacy_scaler =
            std::env::var("MIRROR_SCALER").is_ok_and(|v| v.eq_ignore_ascii_case("bilinear"));
        let edges = std::env::var("MIRROR_LINUX_EDGES").unwrap_or_else(|_| "auto".into());
        let edge_attempted = match edges.to_ascii_lowercase().as_str() {
            "auto" | "layered" => false,
            "shape" => true,
            _ => anyhow::bail!("MIRROR_LINUX_EDGES must be auto, layered or shape"),
        };
        tracing::info!(
            "video scaler: {}",
            if legacy_scaler {
                "bilinear (legacy four-tap)"
            } else {
                "area"
            }
        );
        let d = &context.device;
        let (uniform, layout, pipeline, sampler) = pipeline(d, swapchain.config.format);
        let planes = Planes {
            y: texture(d, 2, 2, wgpu::TextureFormat::R8Unorm),
            uv: texture(d, 1, 1, wgpu::TextureFormat::Rg8Unorm),
        };
        let size = (swapchain.config.width, swapchain.config.height);
        let overlay = texture(d, size.0, size.1, wgpu::TextureFormat::Rgba8Unorm);
        let bindings = bind(d, &layout, &uniform, &planes, &overlay, &sampler);
        Ok(Self {
            context,
            swapchain,
            size,
            pipeline,
            uniform,
            layout,
            sampler,
            planes,
            overlay,
            bindings,
            shape: None,
            shape_unavailable: false,
            edge: None,
            edge_attempted,
            retry_needed: false,
            legacy_scaler,
            uploaded_picture: None,
            #[cfg(test)]
            trace: None,
        })
    }
    pub fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        if w == 0 || h == 0 {
            return Ok(());
        }
        self.size = (w, h);
        self.swapchain.config.width = w;
        self.swapchain.config.height = h;
        self.swapchain
            .surface
            .configure(&self.context.device, &self.swapchain.config);
        self.overlay = texture(&self.context.device, w, h, wgpu::TextureFormat::Rgba8Unorm);
        self.rebind();
        Ok(())
    }
    pub fn set_vsync(&mut self, vsync: bool) {
        let modes = self.swapchain.surface.get_capabilities(&self.context.adapter).present_modes;
        if let Err(error) = crate::gpu::configure_present(&mut self.swapchain.config, &modes, vsync) {
            tracing::warn!("presentation policy unchanged: {error:#}");
            return;
        }
        self.swapchain
            .surface
            .configure(&self.context.device, &self.swapchain.config);
    }
    pub fn forget_surfaces(&mut self) {
        self.uploaded_picture = None;
    }
    fn rebind(&mut self) {
        self.bindings = bind(
            &self.context.device,
            &self.layout,
            &self.uniform,
            &self.planes,
            &self.overlay,
            &self.sampler,
        );
    }
    pub fn upload_ui(&self, canvas: &crate::linux::canvas::Canvas) {
        upload(
            &self.context.queue,
            &self.overlay,
            canvas.pixmap.data(),
            self.size.0 * 4,
        );
    }
    /// The sequence avoids video uploads on UI-only redraws; retry_needed reports
    /// transient surface states without discarding the already uploaded picture.
    pub fn draw(&mut self, scene: &Scene, picture_seq: Option<u64>) -> Result<()> {
        if self.context.lost.load(std::sync::atomic::Ordering::Acquire) {
            self.recover_device()?;
            // The present worker invalidates its UI upload revision on retry.
            self.retry_needed = true;
            return Ok(());
        }
        match self.draw_frame(scene, picture_seq) {
            Ok(drawn) => self.retry_needed = !drawn,
            Err(e) if self.context.decode.0.is_some() => {
                self.context
                    .decode
                    .0
                    .as_ref()
                    .unwrap()
                    .disable(format_args!("render/import: {e:#}"));
                self.uploaded_picture = None;
                self.retry_needed = true;
                if self.context.lost.load(std::sync::atomic::Ordering::Acquire) {
                    self.recover_device()?;
                }
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
    fn recover_device(&mut self) -> Result<()> {
        if let Some(shared) = &self.context.decode.0 {
            shared.disable("render device recovery");
        }
        let (device, queue, adapter) = match pollster::block_on(
            self.context.adapter.request_device(&Default::default()),
        ) {
            Ok((device, queue)) => (device, queue, self.context.adapter.clone()),
            Err(error) => {
                tracing::warn!(
                    "render device recreation failed ({error}); trying a software adapter for CPU upload"
                );
                let adapter = pollster::block_on(self.context.instance.request_adapter(
                    &wgpu::RequestAdapterOptions {
                        compatible_surface: Some(&self.swapchain.surface),
                        force_fallback_adapter: true,
                        ..Default::default()
                    },
                ))
                .context("software render adapter after device loss")?;
                let (device, queue) =
                    pollster::block_on(adapter.request_device(&Default::default()))
                        .context("software render device after device loss")?;
                (device, queue, adapter)
            }
        };
        let caps = self.swapchain.surface.get_capabilities(&adapter);
        if !caps.formats.contains(&self.swapchain.config.format) {
            self.swapchain.config.format = caps
                .formats
                .iter()
                .copied()
                .find(|f| !f.is_srgb())
                .context("recovered renderer has no UNORM surface")?;
        }
        if !caps.alpha_modes.contains(&self.swapchain.config.alpha_mode) {
            self.swapchain.config.alpha_mode = *caps
                .alpha_modes
                .first()
                .context("recovered surface alpha modes")?;
        }
        let decode = self.context.decode.clone();
        let lost = crate::gpu::loss_callback(&device, &decode);
        self.context = std::sync::Arc::new(crate::gpu::GpuDevice {
            device,
            queue,
            decode,
            lost,
            adapter,
            instance: self.context.instance.clone(),
        });
        let d = &self.context.device;
        (self.uniform, self.layout, self.pipeline, self.sampler) =
            pipeline(d, self.swapchain.config.format);
        self.planes = Planes {
            y: texture(d, 2, 2, wgpu::TextureFormat::R8Unorm),
            uv: texture(d, 1, 1, wgpu::TextureFormat::Rg8Unorm),
        };
        self.overlay = texture(d, self.size.0, self.size.1, wgpu::TextureFormat::Rgba8Unorm);
        self.swapchain.surface.configure(d, &self.swapchain.config);
        self.rebind();
        self.uploaded_picture = None;
        tracing::warn!("render device recreated; CPU upload fallback active");
        Ok(())
    }
    pub fn retry_needed(&self) -> bool {
        self.retry_needed
    }
    fn draw_frame(&mut self, scene: &Scene, picture_seq: Option<u64>) -> Result<bool> {
        #[cfg(test)]
        let start = {
            self.trace = None;
            std::time::Instant::now()
        };
        // A failed Vulkan path stays disabled for this session. The decoder
        // requests a keyframe on its next AU; discard retained GPU frames until
        // CPU output arrives, including after a lost device was recreated.
        let mut filtered;
        let scene = if matches!(scene.picture, Some(DecodedFrame::Vulkan(_)))
            && self.context.decode.0.as_ref().is_some_and(|s| !s.enabled())
        {
            filtered = scene.clone();
            filtered.picture = None;
            &filtered
        } else {
            scene
        };
        if let Some(DecodedFrame::Cpu(pic)) = scene.picture {
            if (self.planes.y.width(), self.planes.y.height()) != (pic.tex_width, pic.tex_height) {
                self.planes = Planes {
                    y: texture(
                        &self.context.device,
                        pic.tex_width,
                        pic.tex_height,
                        wgpu::TextureFormat::R8Unorm,
                    ),
                    uv: texture(
                        &self.context.device,
                        pic.tex_width.div_ceil(2),
                        pic.tex_height.div_ceil(2),
                        wgpu::TextureFormat::Rg8Unorm,
                    ),
                };
                self.rebind();
                self.uploaded_picture = None;
            }
            if self.uploaded_picture.is_none() || self.uploaded_picture != picture_seq {
                let (y, y_stride) = pic.y.upload();
                let (uv, uv_stride) = pic.uv.upload();
                upload(&self.context.queue, &self.planes.y, y, y_stride);
                upload(&self.context.queue, &self.planes.uv, uv, uv_stride);
                self.uploaded_picture = picture_seq;
            }
        } else {
            self.uploaded_picture = None;
        }
        #[cfg(test)]
        let uploaded = std::time::Instant::now();
        self.update_shape(scene);
        let mut p = Params {
            window: [
                self.size.0 as f32,
                self.size.1 as f32,
                scene.rotation.degrees() as f32,
                f32::from(scene.picture.is_some()),
            ],
            view: [
                scene.view.x as f32,
                scene.view.y as f32,
                scene.view.w as f32,
                scene.view.h as f32,
            ],
            flags: [
                scene.corner_radius as f32,
                f32::from(scene.body.is_some()),
                f32::from(
                    self.swapchain.config.alpha_mode == wgpu::CompositeAlphaMode::PostMultiplied,
                ),
                0.0,
            ],
            phone: scene.body.unwrap_or_default(),
            ..Default::default()
        };
        colour_params(
            &mut p,
            scene.uv_max,
            scene.picture.map_or_default(|p| p.colour()),
        );
        p.bounds[2] = f32::from(self.legacy_scaler);
        for (i, &(x, y, r, color)) in scene.dots.iter().take(2).enumerate() {
            p.dots[i] = [x as f32, y as f32, r as f32, 0.0];
            p.colors[i] = color;
        }
        self.context
            .queue
            .write_buffer(&self.uniform, 0, bytemuck::bytes_of(&p));
        #[cfg(test)]
        let acquire_start = std::time::Instant::now();
        let (frame, reconfigure) = match self.swapchain.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) => (f, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(f) => (f, true),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.swapchain
                    .surface
                    .configure(&self.context.device, &self.swapchain.config);
                return Ok(false);
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.swapchain.surface = self
                    .context
                    .instance
                    .create_surface(self.swapchain.window.clone())
                    .context("recreate X11 surface")?;
                self.swapchain
                    .surface
                    .configure(&self.context.device, &self.swapchain.config);
                return Ok(false);
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(false);
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                anyhow::bail!("Vulkan surface validation failed")
            }
        };
        #[cfg(test)]
        let acquired = std::time::Instant::now();
        let imported = match scene.picture {
            Some(DecodedFrame::Vulkan(frame)) => {
                self.uploaded_picture = None;
                Some(import::Imported::new(&self.context, frame)?)
            }
            _ => None,
        };
        #[cfg(test)]
        let imported_at = std::time::Instant::now();
        let view = frame.texture.create_view(&Default::default());
        let scope = self
            .context
            .device
            .push_error_scope(wgpu::ErrorFilter::Validation);
        let imported_bindings = imported.as_ref().map(|i| {
            bind_views(
                &self.context.device,
                &self.layout,
                &self.uniform,
                [
                    &i.views[0],
                    &i.views[1],
                    &self.overlay.create_view(&Default::default()),
                ],
                &self.sampler,
            )
        });
        let mut encoder = self
            .context
            .device
            .create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Lumipane"),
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
            pass.set_bind_group(0, imported_bindings.as_ref().unwrap_or(&self.bindings), &[]);
            pass.draw(0..3, 0..1);
        }
        let command = encoder.finish();
        if let Some(error) = pollster::block_on(scope.pop()) {
            anyhow::bail!("NV12 render validation: {error}");
        }
        self.swapchain.window.pre_present_notify();
        #[cfg(test)]
        let submit_start = std::time::Instant::now();
        let index = if let Some(imported) = imported {
            imported.submit(&self.context, command)?
        } else {
            self.context.queue.submit([command])
        };
        #[cfg(not(test))]
        let _ = index;
        #[cfg(test)]
        let submitted = std::time::Instant::now();
        self.context.queue.present(frame);
        #[cfg(test)]
        {
            self.trace = Some(DrawTrace {
                start, uploaded, acquire_start, acquired, imported: imported_at,
                submit_start, submitted, presented: std::time::Instant::now(), index,
            });
        }
        if reconfigure {
            self.swapchain
                .surface
                .configure(&self.context.device, &self.swapchain.config);
        }
        Ok(true)
    }
    fn update_shape(&mut self, scene: &Scene) {
        if self.swapchain.config.alpha_mode != wgpu::CompositeAlphaMode::Opaque
            || self.shape_unavailable
        {
            return;
        }
        let geometry = ShapeGeometry {
            body: scene.body,
            view: scene.view,
            size: self.size,
            corner_radius: scene.corner_radius,
        };
        if self.shape == Some(geometry) {
            return;
        }
        self.shape = Some(geometry);
        if scene.body.is_some() && !self.edge_attempted {
            self.edge_attempted = true;
            match edge::Edge::new(self.swapchain.hwnd) {
                Ok(edge) => {
                    tracing::info!(
                        "opaque video + cached CPU ARGB rim/shadow; zero extra video copies/frame"
                    );
                    self.edge = Some(edge);
                }
                Err(e) => tracing::warn!("ARGB edge unavailable ({e:#}); using X Shape silhouette"),
            }
        }
        let rects = match (&self.edge, scene.body) {
            (Some(edge), Some(body)) => match edge.update(body, self.size) {
                Ok(core) => core,
                Err(e) => {
                    tracing::warn!("ARGB edge update failed ({e:#}); using X Shape silhouette");
                    self.edge = None;
                    silhouette(scene, self.size)
                }
            },
            _ => {
                if let Some(edge) = &self.edge {
                    let _ = edge.hide();
                }
                silhouette(scene, self.size)
            }
        };
        if let Err(e) = crate::linux::platform::set_shape(self.swapchain.hwnd, &rects) {
            tracing::warn!("X Shape unavailable ({e:#}); using opaque rectangular fallback");
            self.shape_unavailable = true;
            self.edge = None;
        }
    }
}

/// CPU checkpoints in the production draw path; absent from the app binary.
/// Its lifecycle bench was not finished; fields stay for that follow-up.
/// `submitted`/`presented` are API returns, never GPU/scanout timestamps.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) struct DrawTrace {
    pub start: std::time::Instant,
    pub uploaded: std::time::Instant,
    pub acquire_start: std::time::Instant,
    pub acquired: std::time::Instant,
    pub imported: std::time::Instant,
    pub submit_start: std::time::Instant,
    pub submitted: std::time::Instant,
    pub presented: std::time::Instant,
    pub index: wgpu::SubmissionIndex,
}
fn texture(d: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
    d.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}
fn upload(q: &wgpu::Queue, t: &wgpu::Texture, data: &[u8], stride: u32) {
    q.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: t,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(stride),
            rows_per_image: None,
        },
        t.size(),
    );
}
fn bind(
    d: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform: &wgpu::Buffer,
    planes: &Planes,
    overlay: &wgpu::Texture,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    let views = [&planes.y, &planes.uv, overlay].map(|t| t.create_view(&Default::default()));
    bind_views(
        d,
        layout,
        uniform,
        [&views[0], &views[1], &views[2]],
        sampler,
    )
}
fn bind_views(
    d: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform: &wgpu::Buffer,
    views: [&wgpu::TextureView; 3],
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    d.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(views[0]),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(views[1]),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(views[2]),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}
fn colour_params(p: &mut Params, uv_max: (f32, f32), colour: VideoColour) {
    let (kr, kb) = match colour.matrix {
        ColourMatrix::Bt601 => (0.299, 0.114),
        ColourMatrix::Bt709 => (0.2126, 0.0722),
        _ => (0.2627, 0.0593),
    };
    let kg = 1.0 - kr - kb;
    p.range = match colour.range {
        ColourRange::Full => [1.0, 0.0, 1.0, 128.0 / 255.0],
        ColourRange::Limited => [255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0, 128.0 / 255.0],
    };
    p.matrix = [
        2.0 * (1.0 - kr),
        2.0 * (1.0 - kb),
        -2.0 * kb * (1.0 - kb) / kg,
        -2.0 * kr * (1.0 - kr) / kg,
    ];
    let (cx, cy) = match colour.chroma {
        ChromaLocation::Left => (0.5, 0.0),
        ChromaLocation::TopLeft => (0.5, 0.5),
        ChromaLocation::Top => (0.0, 0.5),
        ChromaLocation::BottomLeft => (0.5, -0.5),
        ChromaLocation::Bottom => (0.0, -0.5),
        _ => (0.0, 0.0),
    };
    p.chroma = [
        cx,
        cy,
        f32::from(colour.matrix == ColourMatrix::Bt2020Cl),
        0.0,
    ];
    p.bounds = [uv_max.0, uv_max.1, 0.0, 0.0];
}
fn sd(q: (f64, f64), r: [f32; 4], radius: f64) -> f64 {
    let x = (q.0 - r[0] as f64 - r[2] as f64 / 2.0).abs() - (r[2] as f64 / 2.0 - radius);
    let y = (q.1 - r[1] as f64 - r[3] as f64 / 2.0).abs() - (r[3] as f64 / 2.0 - radius);
    x.max(0.0).hypot(y.max(0.0)) + x.max(y).min(0.0) - radius
}
fn silhouette(scene: &Scene, size: (u32, u32)) -> Vec<x11rb::protocol::xproto::Rectangle> {
    let mut out = Vec::new();
    for y in 0..size.1.min(i16::MAX as u32) {
        let mut first = None;
        let mut last = 0;
        for x in 0..size.0.min(i16::MAX as u32) {
            let hit = if let Some(b) = scene.body {
                let q = b.to_mm.map(|r| {
                    r[0] as f64 * (x as f64 + 0.5) + r[1] as f64 * (y as f64 + 0.5) + r[2] as f64
                });
                sd(
                    (q[0], q[1]),
                    [0.0, 0.0, b.body[0], b.body[1]],
                    b.body[2] as f64,
                ) <= 0.0
                    || b.keys.iter().filter(|k| k[0] != 0.0).any(|k| {
                        let r = [
                            if k[0] > 0.0 { b.body[0] - 1.0 } else { -k[3] },
                            k[1],
                            k[3] + 1.0,
                            k[2],
                        ];
                        sd((q[0], q[1]), r, (k[3] * 0.9).min(k[2] * 0.5) as f64) <= 0.0
                    })
            } else {
                sd(
                    (x as f64 + 0.5, y as f64 + 0.5),
                    [
                        scene.view.x as f32,
                        scene.view.y as f32,
                        scene.view.w as f32,
                        scene.view.h as f32,
                    ],
                    scene.corner_radius,
                ) <= 0.0
            };
            if hit {
                first.get_or_insert(x);
                last = x;
            }
        }
        if let Some(x) = first {
            out.push(x11rb::protocol::xproto::Rectangle {
                x: x as i16,
                y: y as i16,
                width: (last - x + 1) as u16,
                height: 1,
            });
        }
    }
    out
}

fn pipeline(
    d: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> (
    wgpu::Buffer,
    wgpu::BindGroupLayout,
    wgpu::RenderPipeline,
    wgpu::Sampler,
) {
    let uniform = d.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene"),
        size: std::mem::size_of::<Params>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut entries = vec![wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }];
    for binding in 1..=3 {
        entries.push(wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        });
    }
    entries.push(wgpu::BindGroupLayoutEntry {
        binding: 4,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    });
    let layout = d.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("NV12 + UI"),
        entries: &entries,
    });
    let pl = d.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let module = d.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("NV12 + ps_body"),
        source: wgpu::ShaderSource::Wgsl(include_str!("render.wgsl").into()),
    });
    let pipeline = d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Lumipane"),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let sampler = d.create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    (uniform, layout, pipeline, sampler)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colour_range_and_matrix_match_windows_defaults() {
        let mut p = Params::default();
        colour_params(&mut p, (1.0, 1.0), VideoColour::default());
        assert_eq!(p.range, [1.0, 0.0, 1.0, 128.0 / 255.0]);
        assert!((p.matrix[0] - 1.5748).abs() < 1e-5);
        colour_params(
            &mut p,
            (0.9, 0.8),
            VideoColour {
                range: ColourRange::Limited,
                matrix: ColourMatrix::Bt2020Cl,
                chroma: ChromaLocation::TopLeft,
            },
        );
        assert_eq!(p.chroma, [0.5, 0.5, 1.0, 0.0]);
        assert_eq!(p.bounds[..2], [0.9, 0.8]);
        assert!((p.range[0] * (235.0 / 255.0 - p.range[1]) - 1.0).abs() < 1e-5);
    }
    #[test]
    fn shape_rounds_the_screen_without_removing_its_center() {
        let scene = Scene {
            picture: None,
            view: Rect {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 40.0,
            },
            uv_max: (1.0, 1.0),
            rotation: Rotation::R0,
            corner_radius: 5.0,
            dots: Vec::new(),
            body: None,
        };
        let shape = silhouette(&scene, (20, 40));
        assert!(shape[0].x > 0 && shape[0].width < 20);
        assert_eq!(shape[20].width, 20);
    }
    #[test]
    #[ignore = "requires a Vulkan adapter; run explicitly on the target machine"]
    fn vulkan_composites_nv12_and_premultiplied_ui() {
        composites_nv12_and_premultiplied_ui(wgpu::Backends::VULKAN);
    }
    #[test]
    #[ignore = "requires an EGL/OpenGL adapter; checks the same NV12/body/UI shader as Vulkan"]
    fn gl_composites_nv12_and_premultiplied_ui() {
        composites_nv12_and_premultiplied_ui(wgpu::Backends::GL);
    }
    fn composites_nv12_and_premultiplied_ui(backends: wgpu::Backends) {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        let instance = wgpu::Instance::new(desc);
        let adapter = match pollster::block_on(instance.request_adapter(&Default::default())) {
            Ok(adapter) => adapter,
            Err(error) if backends == wgpu::Backends::GL => {
                eprintln!("SKIP: OpenGL/EGL adapter unavailable: {error}");
                return;
            }
            Err(error) => panic!("{backends:?} adapter: {error}"),
        };
        let (d, q) = match pollster::block_on(adapter.request_device(&Default::default())) {
            Ok(device) => device,
            Err(error) if backends == wgpu::Backends::GL => {
                eprintln!("SKIP: OpenGL/EGL device unavailable: {error}");
                return;
            }
            Err(error) => panic!("{backends:?} device: {error}"),
        };
        eprintln!(
            "offscreen {backends:?} adapter: {}",
            adapter.get_info().name
        );
        let (uniform, layout, pipeline, sampler) = pipeline(&d, wgpu::TextureFormat::Rgba8Unorm);
        let planes = Planes {
            y: texture(&d, 2, 2, wgpu::TextureFormat::R8Unorm),
            uv: texture(&d, 1, 1, wgpu::TextureFormat::Rg8Unorm),
        };
        // The decoder passes native strides, including non-visible row padding.
        upload(&q, &planes.y, &[235, 235, 0, 0, 235, 235], 4);
        upload(&q, &planes.uv, &[128, 128], 2);
        let overlay = texture(&d, 64, 64, wgpu::TextureFormat::Rgba8Unorm);
        let mut data = vec![0; 64 * 64 * 4];
        // 50% premultiplied red over white at the center.
        let center = (32 * 64 + 32) * 4;
        data[center..center + 4].copy_from_slice(&[128, 0, 0, 128]);
        upload(&q, &overlay, &data, 64 * 4);
        let bindings = bind(&d, &layout, &uniform, &planes, &overlay, &sampler);
        let mut p = Params {
            window: [64.0, 64.0, 0.0, 1.0],
            view: [0.0, 0.0, 64.0, 64.0],
            flags: [10.0, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        colour_params(
            &mut p,
            (1.0, 1.0),
            VideoColour {
                range: ColourRange::Limited,
                ..Default::default()
            },
        );
        q.write_buffer(&uniform, 0, bytemuck::bytes_of(&p));
        let target = d.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = d.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 64 * 256,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let draw_pixels = |p: &Params| {
            q.write_buffer(&uniform, 0, bytemuck::bytes_of(p));
            let view = target.create_view(&Default::default());
            let mut encoder = d.create_command_encoder(&Default::default());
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
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &bindings, &[]);
                pass.draw(0..3, 0..1);
            }
            encoder.copy_texture_to_buffer(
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
                        bytes_per_row: Some(256),
                        rows_per_image: None,
                    },
                },
                target.size(),
            );
            q.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                tx.send(r).unwrap();
            });
            d.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            rx.recv().unwrap().unwrap();
            let pixels = buffer.slice(..).get_mapped_range().unwrap().to_vec();
            buffer.unmap();
            pixels
        };
        let pixels = draw_pixels(&p);
        assert_eq!(pixels[3], 0, "rounded corner must be transparent");
        assert!(
            pixels[(32 * 64 + 16) * 4..(32 * 64 + 16) * 4 + 4]
                .iter()
                .all(|v| *v >= 254),
            "limited-range white"
        );
        assert!(
            (pixels[center] as i32 - 255).abs() <= 1
                && (pixels[center + 1] as i32 - 127).abs() <= 1,
            "premultiplied UI blend: {:?}",
            &pixels[center..center + 4]
        );
        // The phone body and protruding keys are outside the video viewport.
        p.flags = [3.0, 1.0, 0.0, 0.0];
        p.view = [25.0, 16.0, 14.0, 32.0];
        p.phone = Body {
            to_mm: [[1.0, 0.0, -22.0, 1.0], [0.0, 1.0, -12.0, 0.0]],
            body: [20.0, 40.0, 4.0, 1.0],
            screen: [3.0, 4.0, 14.0, 32.0],
            style: [3.0, 2.0, 1.0, 0.0],
            tint: [0.6, 0.5, 0.4, 1.0],
            light: [-0.33, -0.94, 0.0, 1.0],
            keys: [
                [1.0, 15.0, 10.0, 2.0],
                [0.0; 4],
                [0.0; 4],
                [0.0; 4],
                [0.0; 4],
                [0.0; 4],
            ],
        };
        let pixels = draw_pixels(&p);
        let rgba = |x: usize, y: usize| &pixels[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
        assert_eq!(rgba(0, 0)[3], 0, "outside body is transparent");
        assert_eq!(rgba(23, 32)[3], 255, "metal frame is opaque");
        assert!(rgba(23, 32)[0] > 0, "frame is lit");
        assert!(
            rgba(42, 32)[3] > 200,
            "side button protrudes beyond the frame"
        );
        // Compare the actual WGSL body against the CPU rim, including fractional
        // coverage, metal specular highlights and both side-button silhouettes.
        // Grain uses a GPU-dependent sin hash; use polished metal for parity.
        p.phone.to_mm[0][2] -= 0.25;
        p.phone.to_mm[1][2] -= 0.25;
        p.phone.style[1] = 1.0;
        let pixels = draw_pixels(&p);
        let (rim, core) = edge::rasterize(p.phone, (64, 64)).unwrap();
        for y in 0..64i16 {
            for x in 0..64i16 {
                if core
                    .iter()
                    .any(|r| r.y == y && x >= r.x && x < r.x + r.width as i16)
                {
                    continue;
                }
                let at = (y as usize * 64 + x as usize) * 4;
                for c in 0..4 {
                    assert!(
                        (pixels[at + c] as i32 - rim.data()[at + c] as i32).abs() <= 3,
                        "GPU/CPU rim mismatch at {x},{y} channel {c}: GPU {:?}, CPU {:?}",
                        &pixels[at..at + 4],
                        &rim.data()[at..at + 4]
                    );
                }
            }
        }
    }
}
