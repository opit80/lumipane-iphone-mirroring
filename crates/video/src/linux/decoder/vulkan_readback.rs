//! Test-only ash staging copy, including exclusive queue-family round trips.
use super::*;

struct Resources {
    raw: ash::Device,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    pools: Vec<vk::CommandPool>,
}
impl Drop for Resources {
    fn drop(&mut self) {
        unsafe {
            // Also covers a partially submitted cross-family round trip on error.
            let _ = self.raw.device_wait_idle();
            for pool in &self.pools {
                self.raw.destroy_command_pool(*pool, None);
            }
            self.raw.destroy_buffer(self.buffer, None);
            self.raw.free_memory(self.memory, None);
        }
    }
}
struct QueueGuard<'a> {
    device: &'a VulkanDevice,
    family: u32,
}
impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let ctx = (*self.device.0.0).data.cast::<ff::AVHWDeviceContext>();
            if let Some(unlock) = self.device.hw().unlock_queue {
                unlock(ctx, self.family, 0);
            }
        }
    }
}
impl Resources {
    unsafe fn command(&mut self, family: u32) -> Result<vk::CommandBuffer> {
        unsafe {
            let pool = self.raw.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )?;
            self.pools.push(pool);
            let command = self.raw.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            self.raw.begin_command_buffer(
                command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            Ok(command)
        }
    }
    unsafe fn submit(
        &self,
        device: &VulkanDevice,
        family: u32,
        command: vk::CommandBuffer,
        state: &mut ImageState,
    ) -> Result<()> {
        unsafe {
            self.raw.end_command_buffer(command)?;
            let next = state
                .value
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("timeline overflow"))?;
            let wait = [vk::SemaphoreSubmitInfo::default()
                .semaphore(state.semaphore)
                .value(state.value)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let signal = [vk::SemaphoreSubmitInfo::default()
                .semaphore(state.semaphore)
                .value(next)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
            let info = [vk::SubmitInfo2::default()
                .wait_semaphore_infos(&wait)
                .signal_semaphore_infos(&signal)
                .command_buffer_infos(&commands)];
            let ctx = (*device.0.0).data.cast::<ff::AVHWDeviceContext>();
            if let Some(lock) = device.hw().lock_queue {
                lock(ctx, family, 0);
            }
            let _queue_guard = QueueGuard { device, family };
            let queue = self.raw.get_device_queue2(
                &vk::DeviceQueueInfo2::default()
                    .queue_family_index(family)
                    .queue_index(0)
                    .flags(vk::DeviceQueueCreateFlags::from_raw(
                        device.hw().queue_flags,
                    )),
            );
            self.raw.queue_submit2(queue, &info, vk::Fence::null())?;
            state.value = next;
            Ok(())
        }
    }
    unsafe fn barrier(&self, command: vk::CommandBuffer, image: vk::Image, transition: Transition) {
        let Transition {
            old,
            new,
            src_access,
            dst_access,
            src_family,
            dst_family,
            release,
            acquire,
        } = transition;
        let barriers = [vk::ImageMemoryBarrier2::default()
            .image(image)
            .src_stage_mask(if acquire {
                vk::PipelineStageFlags2::NONE
            } else {
                vk::PipelineStageFlags2::ALL_COMMANDS
            })
            .dst_stage_mask(if release {
                vk::PipelineStageFlags2::NONE
            } else {
                vk::PipelineStageFlags2::ALL_COMMANDS
            })
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .old_layout(old)
            .new_layout(new)
            .src_queue_family_index(src_family)
            .dst_queue_family_index(dst_family)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            )];
        unsafe {
            self.raw.cmd_pipeline_barrier2(
                command,
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            )
        };
    }
}
struct Transition {
    old: vk::ImageLayout,
    new: vk::ImageLayout,
    src_access: vk::AccessFlags2,
    dst_access: vk::AccessFlags2,
    src_family: u32,
    dst_family: u32,
    release: bool,
    acquire: bool,
}
impl Default for Transition {
    fn default() -> Self {
        Self {
            old: vk::ImageLayout::UNDEFINED,
            new: vk::ImageLayout::UNDEFINED,
            src_access: vk::AccessFlags2::NONE,
            dst_access: vk::AccessFlags2::NONE,
            src_family: vk::QUEUE_FAMILY_IGNORED,
            dst_family: vk::QUEUE_FAMILY_IGNORED,
            release: false,
            acquire: false,
        }
    }
}

pub(super) fn readback(device: &VulkanDevice, frame: &GpuFrame) -> Result<(Vec<u8>, Vec<u8>)> {
    let entry = unsafe { ash::Entry::load()? };
    let instance = unsafe { ash::Instance::load(entry.static_fn(), device.instance()) };
    let raw = unsafe { ash::Device::load(instance.fp_v1_0(), device.device()) };
    let mut resources = Resources {
        raw,
        buffer: vk::Buffer::null(),
        memory: vk::DeviceMemory::null(),
        pools: Vec::new(),
    };
    let y_size = u64::from(frame.width) * u64::from(frame.height);
    let uv_offset = y_size.next_multiple_of(4);
    let uv_size = u64::from(frame.width.div_ceil(2)) * u64::from(frame.height.div_ceil(2)) * 2;
    let families = device.queue_families();
    let can_copy = |q: &QueueFamily| {
        q.flags.intersects(
            vk::QueueFlags::TRANSFER | vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
        )
    };
    let transfer = families
        .iter()
        .find(|q| can_copy(q))
        .ok_or_else(|| anyhow::anyhow!("no transfer-capable queue"))?
        .index;
    // Plane images may be owned by different families. A concurrent staging
    // buffer avoids an unrelated buffer ownership transfer between those copies.
    let mut buffer_families: Vec<_> = families.iter().map(|q| q.index).collect();
    buffer_families.sort_unstable();
    buffer_families.dedup();
    unsafe {
        resources.buffer = resources.raw.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(uv_offset + uv_size)
                .usage(vk::BufferUsageFlags::TRANSFER_DST)
                .sharing_mode(if buffer_families.len() > 1 {
                    vk::SharingMode::CONCURRENT
                } else {
                    vk::SharingMode::EXCLUSIVE
                })
                .queue_family_indices(&buffer_families),
            None,
        )?;
        let requirements = resources
            .raw
            .get_buffer_memory_requirements(resources.buffer);
        let properties = instance.get_physical_device_memory_properties(device.physical_device());
        let memory_type_index = (0..properties.memory_type_count)
            .find(|&i| {
                requirements.memory_type_bits & (1 << i) != 0
                    && properties.memory_types[i as usize].property_flags.contains(
                        vk::MemoryPropertyFlags::HOST_VISIBLE
                            | vk::MemoryPropertyFlags::HOST_COHERENT,
                    )
            })
            .ok_or_else(|| anyhow::anyhow!("no coherent host-visible staging memory"))?;
        resources.memory = resources.raw.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type_index),
            None,
        )?;
        resources
            .raw
            .bind_buffer_memory(resources.buffer, resources.memory, 0)?;
        let mut guard = frame.lock();
        let mut images = guard.images();
        ensure!(!images.is_empty(), "frame contains no images");
        for (i, state) in images.iter_mut().enumerate() {
            let original = *state;
            let concurrent = original.queue_family == vk::QUEUE_FAMILY_IGNORED;
            let owner = if concurrent {
                transfer
            } else {
                original.queue_family
            };
            let owner_can_copy = families.iter().any(|q| q.index == owner && can_copy(q));
            let copy_family = if owner_can_copy { owner } else { transfer };
            let cross = copy_family != owner;
            let transfer_layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
            if cross {
                let command = resources.command(owner)?;
                resources.barrier(
                    command,
                    state.image,
                    Transition {
                        old: original.layout,
                        new: transfer_layout,
                        src_access: original.access,
                        src_family: owner,
                        dst_family: copy_family,
                        release: true,
                        ..Default::default()
                    },
                );
                resources.submit(device, owner, command, state)?;
            }
            let command = resources.command(copy_family)?;
            resources.barrier(
                command,
                state.image,
                Transition {
                    old: original.layout,
                    new: transfer_layout,
                    src_access: if cross || concurrent {
                        vk::AccessFlags2::NONE
                    } else {
                        original.access
                    },
                    dst_access: vk::AccessFlags2::TRANSFER_READ,
                    src_family: if cross {
                        owner
                    } else {
                        vk::QUEUE_FAMILY_IGNORED
                    },
                    dst_family: if cross {
                        copy_family
                    } else {
                        vk::QUEUE_FAMILY_IGNORED
                    },
                    acquire: cross,
                    ..Default::default()
                },
            );
            for (plane, hint) in frame
                .planes
                .iter()
                .enumerate()
                .filter(|(_, hint)| hint.image_index == i)
            {
                let region = [vk::BufferImageCopy::default()
                    .buffer_offset(if plane == 0 { 0 } else { uv_offset })
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(hint.aspect)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: if plane == 0 {
                            frame.width
                        } else {
                            frame.width.div_ceil(2)
                        },
                        height: if plane == 0 {
                            frame.height
                        } else {
                            frame.height.div_ceil(2)
                        },
                        depth: 1,
                    })];
                resources.raw.cmd_copy_image_to_buffer(
                    command,
                    state.image,
                    transfer_layout,
                    resources.buffer,
                    &region,
                );
            }
            resources.barrier(
                command,
                state.image,
                Transition {
                    old: transfer_layout,
                    new: original.layout,
                    src_access: vk::AccessFlags2::TRANSFER_READ,
                    dst_access: if cross || concurrent {
                        vk::AccessFlags2::NONE
                    } else {
                        original.access
                    },
                    src_family: if cross {
                        copy_family
                    } else {
                        vk::QUEUE_FAMILY_IGNORED
                    },
                    dst_family: if cross {
                        owner
                    } else {
                        vk::QUEUE_FAMILY_IGNORED
                    },
                    release: cross,
                    ..Default::default()
                },
            );
            resources.submit(device, copy_family, command, state)?;
            if concurrent {
                state.access = vk::AccessFlags2::NONE;
            }
            if cross {
                let command = resources.command(owner)?;
                resources.barrier(
                    command,
                    state.image,
                    Transition {
                        old: transfer_layout,
                        new: original.layout,
                        dst_access: original.access,
                        src_family: copy_family,
                        dst_family: owner,
                        acquire: true,
                        ..Default::default()
                    },
                );
                resources.submit(device, owner, command, state)?;
            }
        }
        guard.commit(&images)?;
        drop(guard); // Never hold FFmpeg's frame mutex across GPU/host waits.
        let semaphores: Vec<_> = images.iter().map(|s| s.semaphore).collect();
        let values: Vec<_> = images.iter().map(|s| s.value).collect();
        resources.raw.wait_semaphores(
            &vk::SemaphoreWaitInfo::default()
                .semaphores(&semaphores)
                .values(&values),
            u64::MAX,
        )?;
        let mapped = resources
            .raw
            .map_memory(
                resources.memory,
                0,
                requirements.size,
                vk::MemoryMapFlags::empty(),
            )?
            .cast::<u8>();
        let y = std::slice::from_raw_parts(mapped, y_size as usize).to_vec();
        let uv =
            std::slice::from_raw_parts(mapped.add(uv_offset as usize), uv_size as usize).to_vec();
        resources.raw.unmap_memory(resources.memory);
        Ok((y, uv))
    }
}
