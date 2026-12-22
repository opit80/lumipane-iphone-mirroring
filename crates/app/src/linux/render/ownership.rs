//! Compatibility path for EXCLUSIVE FFmpeg images. CONCURRENT images need none
//! of this. Paired release/acquire submissions use a binary semaphore, then a
//! frame timeline signal. This uncommon path waits for completion before freeing
//! its temporary command pools; it still never transfers video bytes to the CPU.
use crate::gpu::Context;
use anyhow::{Context as _, Result, ensure};
use ash::vk;
use video::decoder::vulkan::ImageState;
use wgpu_hal::vulkan as hal;

struct Resources {
    device: ash::Device,
    pools: Vec<vk::CommandPool>,
    semaphore: vk::Semaphore,
    fence: vk::Fence,
}
impl Drop for Resources {
    fn drop(&mut self) {
        // Caller ensures both submissions completed (or the device was lost).
        unsafe {
            for pool in &self.pools {
                self.device.destroy_command_pool(*pool, None);
            }
            if self.semaphore != vk::Semaphore::null() {
                self.device.destroy_semaphore(self.semaphore, None);
            }
            if self.fence != vk::Fence::null() {
                self.device.destroy_fence(self.fence, None);
            }
        }
    }
}
fn on_queue<T>(
    c: &Context,
    graphics_family: u32,
    graphics_index: u32,
    family: u32,
    operation: impl FnOnce(vk::Queue) -> T,
) -> Result<T> {
    let raw = unsafe { c.device.as_hal::<hal::Api>() }.context("Vulkan ownership device")?;
    if family == graphics_family {
        // Only the present worker submits to wgpu's reserved queue. Other
        // FFmpeg threads use index 0, serialized by with_queue_lock below.
        Ok(operation(unsafe {
            raw.raw_device().get_device_queue(family, graphics_index)
        }))
    } else {
        let shared = c
            .decode
            .0
            .as_ref()
            .context("shared FFmpeg device missing")?;
        shared.device.with_queue_lock(family, 0, || {
            operation(unsafe { raw.raw_device().get_device_queue(family, 0) })
        })
    }
}

pub(super) fn transfer(
    c: &Context,
    state: ImageState,
    target_family: u32,
    target_layout: vk::ImageLayout,
    target_access: vk::AccessFlags2,
) -> Result<ImageState> {
    let raw = unsafe { c.device.as_hal::<hal::Api>() }.context("Vulkan ownership device")?;
    let graphics = raw.queue_family_index();
    let graphics_index = raw.queue_index();
    ensure!(
        state.queue_family != vk::QUEUE_FAMILY_IGNORED && state.queue_family != target_family,
        "ownership transfer requires two distinct exclusive families"
    );
    ensure!(state.value < u64::MAX, "frame timeline exhausted");
    static LOG: std::sync::Once = std::sync::Once::new();
    LOG.call_once(|| tracing::info!("Vulkan EXCLUSIVE image: paired queue-family release/acquire; serialized compatibility path"));
    // Validate both lock/queue descriptions before submitting the release.
    on_queue(c, graphics, graphics_index, state.queue_family, |_| ())?;
    on_queue(c, graphics, graphics_index, target_family, |_| ())?;
    let device = raw.raw_device();
    let mut resources = Resources {
        device: device.clone(),
        pools: vec![],
        semaphore: vk::Semaphore::null(),
        fence: vk::Fence::null(),
    };
    unsafe {
        resources.semaphore = device.create_semaphore(&Default::default(), None)?;
        resources.fence = device.create_fence(&Default::default(), None)?;
        let mut commands = Vec::new();
        for (family, release) in [(state.queue_family, true), (target_family, false)] {
            let pool = device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )?;
            resources.pools.push(pool);
            let cmd = device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            device.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let barriers = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(if release {
                    vk::PipelineStageFlags2::ALL_COMMANDS
                } else {
                    vk::PipelineStageFlags2::NONE
                })
                .src_access_mask(if release {
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE
                } else {
                    vk::AccessFlags2::NONE
                })
                .dst_stage_mask(if release {
                    vk::PipelineStageFlags2::NONE
                } else {
                    vk::PipelineStageFlags2::ALL_COMMANDS
                })
                .dst_access_mask(if release {
                    vk::AccessFlags2::NONE
                } else {
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE
                })
                .src_queue_family_index(state.queue_family)
                .dst_queue_family_index(target_family)
                .old_layout(state.layout)
                .new_layout(target_layout)
                .image(state.image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )];
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            );
            device.end_command_buffer(cmd)?;
            commands.push(cmd);
        }
        let before = [vk::SemaphoreSubmitInfo::default()
            .semaphore(state.semaphore)
            .value(state.value)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let between = [vk::SemaphoreSubmitInfo::default()
            .semaphore(resources.semaphore)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let after = [vk::SemaphoreSubmitInfo::default()
            .semaphore(state.semaphore)
            .value(state.value + 1)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let release = [vk::CommandBufferSubmitInfo::default().command_buffer(commands[0])];
        let acquire = [vk::CommandBufferSubmitInfo::default().command_buffer(commands[1])];
        on_queue(c, graphics, graphics_index, state.queue_family, |q| {
            device.queue_submit2(
                q,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&before)
                    .command_buffer_infos(&release)
                    .signal_semaphore_infos(&between)],
                vk::Fence::null(),
            )
        })??;
        let result = on_queue(c, graphics, graphics_index, target_family, |q| {
            device.queue_submit2(
                q,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&between)
                    .command_buffer_infos(&acquire)
                    .signal_semaphore_infos(&after)],
                resources.fence,
            )
        })?;
        if let Err(error) = result {
            // A failed acquire leaves the release pending. Drain that queue
            // under FFmpeg's lock before freeing its command pool/semaphore.
            let _ = on_queue(c, graphics, graphics_index, state.queue_family, |q| {
                device.queue_wait_idle(q)
            });
            return Err(error.into());
        }
        // Waiting for acquire also completes the release through the binary
        // semaphore dependency; no command pool is freed while still pending.
        let waited = device.wait_for_fences(&[resources.fence], true, 5_000_000_000);
        if let Err(error) = waited {
            let _ = on_queue(c, graphics, graphics_index, target_family, |q| {
                device.queue_wait_idle(q)
            });
            return Err(error.into());
        }
    }
    Ok(ImageState {
        queue_family: target_family,
        layout: target_layout,
        access: target_access,
        value: state.value + 1,
        ..state
    })
}
