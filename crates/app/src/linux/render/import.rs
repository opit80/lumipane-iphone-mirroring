//! Import retained FFmpeg images, with GPU-side timeline waits and layout barriers.
use super::*;
use ash::vk;
use std::sync::Arc;
use video::decoder::vulkan::{GpuFrame, ImageState};
use wgpu_hal::vulkan as hal;

pub(super) struct Imported<'a> {
    // Every hal texture owns an AVFrame reference via its destruction callback.
    _textures: Vec<wgpu::Texture>,
    pub views: [wgpu::TextureView; 2],
    lease: Lease<'a>,
}

struct Lease<'a> {
    context: &'a Context,
    guard: video::decoder::vulkan::FrameGuard<'a>,
    states: Vec<ImageState>,
    original: Vec<ImageState>,
}
impl Lease<'_> {
    fn restore(&mut self) -> Result<Option<wgpu::SubmissionIndex>> {
        let mut returned = false;
        for n in 0..self.states.len() {
            let (state, original) = (self.states[n], self.original[n]);
            if original.queue_family != vk::QUEUE_FAMILY_IGNORED
                && original.queue_family != state.queue_family
            {
                self.states[n] = ownership::transfer(
                    self.context,
                    state,
                    original.queue_family,
                    original.layout,
                    original.access,
                )?;
                let value = self.states[n].value;
                for other in &mut self.states {
                    if other.semaphore == state.semaphore {
                        other.value = value;
                    }
                }
                returned = true;
            }
        }
        if returned {
            // Advance every image on commit, including concurrent planes.
            let empty = self
                .context
                .device
                .create_command_encoder(&Default::default())
                .finish();
            Ok(Some(submit(
                self.context,
                &mut self.guard,
                &mut self.states,
                empty,
            )?))
        } else {
            Ok(None)
        }
    }
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        // Also return ownership when import, binding validation or command
        // encoding fails before the final render submit. The frame stays locked
        // until this rollback finishes, so FFmpeg cannot observe half a handoff.
        if let Err(error) = self.restore() {
            if let Some(shared) = &self.context.decode.0 {
                shared.disable(format_args!("queue ownership rollback: {error:#}"));
            }
            tracing::error!("Vulkan queue ownership rollback failed: {error:#}");
        }
    }
}
impl<'a> Imported<'a> {
    pub fn new(context: &'a Context, frame: &'a Arc<GpuFrame>) -> Result<Self> {
        let raw = unsafe { context.device.as_hal::<hal::Api>() }
            .context("Vulkan import on non-Vulkan renderer")?;
        anyhow::ensure!(
            raw.raw_device().handle() == frame.device(),
            "decode/render VkDevice mismatch"
        );
        anyhow::ensure!(
            frame.usage.contains(vk::ImageUsageFlags::SAMPLED),
            "decode image lacks SAMPLED usage"
        );
        anyhow::ensure!(
            frame.tiling == vk::ImageTiling::OPTIMAL && frame.layers == 1,
            "unsupported decode tiling or array layers"
        );
        let guard = frame.lock();
        let mut states = guard.images();
        // Plane images can share a timeline while advertising different values.
        // Ownership submissions must also wait/signal the greatest value; a
        // signal below an already scheduled value would be invalid Vulkan.
        let mut values = std::collections::BTreeMap::new();
        for s in &states {
            values
                .entry(s.semaphore)
                .and_modify(|v: &mut u64| *v = (*v).max(s.value))
                .or_insert(s.value);
        }
        for s in &mut states {
            s.value = values[&s.semaphore];
        }
        anyhow::ensure!(!states.is_empty(), "no decode images");
        for state in &states {
            anyhow::ensure!(
                state.value < u64::MAX && state.semaphore != vk::Semaphore::null(),
                "invalid decode timeline semaphore/value"
            );
            anyhow::ensure!(
                state.format != vk::Format::G8_B8R8_2PLANE_420_UNORM
                    || frame
                        .image_flags
                        .contains(vk::ImageCreateFlags::MUTABLE_FORMAT),
                "NV12 decode image lacks MUTABLE_FORMAT for plane views"
            );
        }
        let original = states.clone();
        let mut lease = Lease {
            context,
            guard,
            states,
            original,
        };
        let states = &mut lease.states;
        // FFmpeg normally allocates CONCURRENT images over every advertised
        // family (including graphics). Exclusive surfaces use paired ownership
        // transfers, and are returned to their original family after rendering.
        let graphics = raw.queue_family_index();
        for n in 0..states.len() {
            let s = states[n];
            if s.queue_family != vk::QUEUE_FAMILY_IGNORED && s.queue_family != graphics {
                states[n] = ownership::transfer(context, s, graphics, s.layout, s.access)?;
                let value = states[n].value;
                for other in states.iter_mut() {
                    if other.semaphore == s.semaphore {
                        other.value = value;
                    }
                }
            }
        }
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let barriers: Vec<_> = states
            .iter()
            .map(|s| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::NONE)
                    .src_access_mask(vk::AccessFlags2::NONE)
                    .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(s.layout)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(s.image)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )
            })
            .collect();
        // SAFETY: the semaphore wait supplies the producer's memory dependency;
        // the barrier executes before the images are sampled. Queue family is
        // CONCURRENT/graphics, as checked above. No CPU/GPU data copies occur.
        unsafe {
            encoder.as_hal_mut::<hal::Api, _, _>(|e| {
                let e = e.expect("Vulkan device encoder");
                raw.raw_device().cmd_pipeline_barrier2(
                    e.raw_handle(),
                    &vk::DependencyInfo::default().image_memory_barriers(&barriers),
                );
            });
        }
        for s in states.iter_mut() {
            s.layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            s.access = vk::AccessFlags2::SHADER_SAMPLED_READ;
        }
        submit(context, &mut lease.guard, states, encoder.finish())?;
        // The layout transition is now queued on the same wgpu queue before any
        // use of these wrappers; import must skip UNINITIALIZED (which clears).
        let scope = context
            .device
            .push_error_scope(wgpu::ErrorFilter::Validation);
        let mut textures = Vec::new();
        for state in states.iter() {
            let (format, width, height) = match state.format {
                vk::Format::G8_B8R8_2PLANE_420_UNORM => {
                    anyhow::ensure!(
                        frame
                            .image_flags
                            .contains(vk::ImageCreateFlags::MUTABLE_FORMAT),
                        "NV12 decode image lacks MUTABLE_FORMAT for plane views"
                    );
                    (wgpu::TextureFormat::NV12, frame.tex_width, frame.tex_height)
                }
                vk::Format::R8_UNORM => (
                    wgpu::TextureFormat::R8Unorm,
                    frame.tex_width,
                    frame.tex_height,
                ),
                vk::Format::R8G8_UNORM => (
                    wgpu::TextureFormat::Rg8Unorm,
                    frame.tex_width.div_ceil(2),
                    frame.tex_height.div_ceil(2),
                ),
                f => anyhow::bail!("unsupported decode image format {f:?}"),
            };
            let desc = wgpu::TextureDescriptor {
                label: Some("FFmpeg retained VkImage"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            };
            let hd = wgpu_hal::TextureDescriptor {
                label: desc.label,
                size: desc.size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: desc.dimension,
                format,
                usage: wgpu::TextureUses::RESOURCE,
                memory_flags: wgpu_hal::MemoryFlags::empty(),
                view_formats: vec![],
            };
            let retained = frame.clone();
            // SAFETY: identical device/size/format; the callback owns the AVFrame
            // and FFmpeg owns the allocation. wgpu must never destroy VkImage.
            let texture = unsafe {
                let ht = raw.texture_from_raw(
                    state.image,
                    &hd,
                    Some(Box::new(move || drop(retained))),
                    hal::TextureMemory::External,
                );
                context.device.create_texture_from_hal::<hal::Api>(
                    ht,
                    &desc,
                    wgpu::TextureUses::RESOURCE,
                )
            };
            textures.push(texture);
        }
        let views = frame.planes.map(|p| {
            let aspect = if p.aspect == vk::ImageAspectFlags::PLANE_0 {
                wgpu::TextureAspect::Plane0
            } else if p.aspect == vk::ImageAspectFlags::PLANE_1 {
                wgpu::TextureAspect::Plane1
            } else {
                wgpu::TextureAspect::All
            };
            textures[p.image_index].create_view(&wgpu::TextureViewDescriptor {
                format: Some(if p.format == vk::Format::R8_UNORM {
                    wgpu::TextureFormat::R8Unorm
                } else {
                    wgpu::TextureFormat::Rg8Unorm
                }),
                aspect,
                ..Default::default()
            })
        });
        if let Some(e) = pollster::block_on(scope.pop()) {
            anyhow::bail!("Vulkan image import: {e}");
        }
        drop(raw);
        Ok(Self {
            _textures: textures,
            views,
            lease,
        })
    }
    pub fn submit(
        mut self,
        context: &Context,
        command: wgpu::CommandBuffer,
    ) -> Result<wgpu::SubmissionIndex> {
        // Hold the FFmpeg lock from layout preparation through the final submit.
        // Screenshot readback cannot change layout/timeline between those steps.
        let index = submit(
            context,
            &mut self.lease.guard,
            &mut self.lease.states,
            command,
        )?;
        Ok(self.lease.restore()?.unwrap_or(index))
    }
}
fn submit(
    context: &Context,
    guard: &mut video::decoder::vulkan::FrameGuard<'_>,
    states: &mut [ImageState],
    command: wgpu::CommandBuffer,
) -> Result<wgpu::SubmissionIndex> {
    let queue = unsafe { context.queue.as_hal::<hal::Api>() }.context("Vulkan timeline queue")?;
    // Keep one entry per semaphore; some implementations share one across planes.
    let mut semaphores = std::collections::BTreeMap::new();
    for s in states.iter() {
        anyhow::ensure!(s.value < u64::MAX, "frame timeline exhausted");
        semaphores
            .entry(s.semaphore)
            .and_modify(|v: &mut u64| *v = (*v).max(s.value))
            .or_insert(s.value);
    }
    for (&semaphore, &value) in &semaphores {
        queue.add_wait_semaphore(semaphore, Some(value), vk::PipelineStageFlags::TOP_OF_PIPE);
        queue.add_signal_semaphore(semaphore, Some(value + 1));
    }
    drop(queue);
    let scope = context
        .device
        .push_error_scope(wgpu::ErrorFilter::Validation);
    let index = context.queue.submit([command]);
    if let Some(error) = pollster::block_on(scope.pop()) {
        let queue =
            unsafe { context.queue.as_hal::<hal::Api>() }.context("Vulkan timeline queue")?;
        for &semaphore in semaphores.keys() {
            queue.remove_wait_semaphore(semaphore);
            queue.remove_signal_semaphore(semaphore);
        }
        anyhow::bail!("Vulkan timeline submit: {error}");
    }
    anyhow::ensure!(
        !context.lost.load(std::sync::atomic::Ordering::Acquire),
        "Vulkan device lost during submit"
    );
    for s in states.iter_mut() {
        s.value = semaphores[&s.semaphore] + 1;
    }
    // SAFETY: submit waited for all producer timelines, transitions on graphics,
    // and signals the incremented values after all image reads complete.
    unsafe { guard.commit(states) }?;
    Ok(index)
}
