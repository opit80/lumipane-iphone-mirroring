//! One logical device, separate queue indices: FFmpeg owns index 0, wgpu index 1.
//! The feature boxes keep the exact enabled pNext chain alive for libavutil.
use anyhow::{Context as _, Result, ensure};
use ash::vk;
use std::{ffi::CString, sync::Arc};
use video::decoder::{
    DecodeDevice, VulkanDecode,
    vulkan::{ExternalDevice, QueueFamily, VulkanDevice},
};
use wgpu_hal::vulkan as hal;

#[path = "vulkan_features.rs"]
mod features;
use features::{Features, PROMOTED_EXTENSIONS, VIDEO_EXTENSIONS};

struct Owner {
    _features: Features,
    _device: wgpu::Device,
    _instance: wgpu::Instance,
}

pub(crate) fn create(
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
) -> Result<(wgpu::Device, wgpu::Queue, DecodeDevice)> {
    let desc = wgpu::DeviceDescriptor {
        required_features: wgpu::Features::TEXTURE_FORMAT_NV12,
        ..Default::default()
    };
    let mut missing = Vec::new();
    if !adapter.features().contains(desc.required_features) {
        missing.push("wgpu TEXTURE_FORMAT_NV12".to_owned());
    }
    // SAFETY: handles are borrowed from the same adapter/instance throughout.
    unsafe {
        let a = adapter
            .as_hal::<hal::Api>()
            .context("renderer is not Vulkan")?;
        let i = instance
            .as_hal::<hal::Api>()
            .context("instance is not Vulkan")?;
        let i = i.shared_instance();
        let raw = i.raw_instance();
        let physical = a.raw_physical_device();
        ensure!(
            i.instance_api_version() >= vk::API_VERSION_1_3
                && raw.get_physical_device_properties(physical).api_version >= vk::API_VERSION_1_3,
            "Vulkan 1.3 required for Video interop"
        );
        let mut video_properties =
            vec![
                vk::QueueFamilyVideoPropertiesKHR::default();
                raw.get_physical_device_queue_family_properties2_len(physical)
            ];
        let mut properties: Vec<_> = video_properties
            .iter_mut()
            .map(|v| vk::QueueFamilyProperties2::default().push_next(v))
            .collect();
        raw.get_physical_device_queue_family_properties2(physical, &mut properties);
        if !properties.first().is_some_and(|p| {
            p.queue_family_properties
                .queue_flags
                .contains(vk::QueueFlags::GRAPHICS)
                && p.queue_family_properties.queue_count >= 2
        }) {
            missing.push("two graphics queues in family 0 (FFmpeg=0, wgpu=1)".to_owned());
        }
        let props: Vec<_> = properties
            .iter()
            .map(|p| p.queue_family_properties)
            .collect();
        drop(properties);
        let queues: Vec<_> = props
            .iter()
            .zip(&video_properties)
            .enumerate()
            .filter(|(_, (p, _))| {
                p.queue_count > 0
                    && p.queue_flags.intersects(
                        vk::QueueFlags::GRAPHICS
                            | vk::QueueFlags::COMPUTE
                            | vk::QueueFlags::TRANSFER
                            | vk::QueueFlags::VIDEO_DECODE_KHR,
                    )
            })
            .map(|(index, (p, v))| QueueFamily {
                index: index as u32,
                count: 1,
                flags: p.queue_flags,
                video_caps: v.video_codec_operations,
            })
            .collect();
        if !queues.iter().any(|q| {
            q.flags.contains(vk::QueueFlags::VIDEO_DECODE_KHR)
                && q.video_caps
                    .contains(vk::VideoCodecOperationFlagsKHR::DECODE_H265)
        }) {
            missing.push("VIDEO_DECODE_KHR queue with DECODE_H265 capability".to_owned());
        }
        if !queues
            .iter()
            .any(|q| q.flags.contains(vk::QueueFlags::COMPUTE))
        {
            missing.push("FFmpeg compute queue".to_owned());
        }
        let mut extensions = a.required_device_extensions(desc.required_features);
        for &name in &extensions {
            if !a.physical_device_capabilities().supports_extension(name) {
                missing.push(name.to_string_lossy().into_owned());
            }
        }
        for name in VIDEO_EXTENSIONS {
            if !a.physical_device_capabilities().supports_extension(name) {
                missing.push(name.to_string_lossy().into_owned());
            }
            if !extensions.contains(&name) {
                extensions.push(name);
            }
        }
        // Vulkan 1.3 above supplies all three promoted APIs. An absent alias
        // name must not reject core YCbCr (1.1), timeline (1.2) or sync2 (1.3).
        // Also advertise aliases to FFmpeg/hal when the driver exposes them.
        for name in PROMOTED_EXTENSIONS {
            if a.physical_device_capabilities().supports_extension(name)
                && !extensions.contains(&name)
            {
                extensions.push(name);
            }
        }
        missing.extend(features::supported(raw, physical).missing());
        missing.sort();
        missing.dedup();
        ensure!(
            missing.is_empty(),
            "Vulkan zero-copy requirements missing: {}",
            missing.join(", ")
        );
        let features =
            Features::new(a.physical_device_features(&extensions, desc.required_features))?;
        let priorities = [1.0, 1.0];
        let queue_infos: Vec<_> = queues
            .iter()
            .map(|q| {
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(q.index)
                    .queue_priorities(&priorities[..if q.index == 0 { 2 } else { 1 }])
            })
            .collect();
        let names: Vec<_> = extensions.iter().map(|s| s.as_ptr()).collect();
        let info = features.apply(
            vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_infos)
                .enabled_extension_names(&names),
        );
        let raw_device = raw
            .create_device(physical, &info, None)
            .context("shared vkCreateDevice")?;
        let raw_handle = raw_device.handle();
        tracing::info!(
            "Vulkan shared device requirements enabled: samplerYcbcrConversion, timelineSemaphore, synchronization2; extensions={extensions:?}; queues={queues:?}"
        );
        let opened = a.device_from_raw(
            raw_device.clone(),
            None,
            &extensions,
            desc.required_features,
            &desc.required_limits,
            &desc.memory_hints,
            0,
            1,
        );
        let opened = match opened {
            Ok(opened) => opened,
            Err(e) => {
                raw_device.destroy_device(None);
                return Err(e.into());
            }
        };
        let (device, queue) = adapter.create_device_from_hal::<hal::Api>(opened, &desc)?;
        let owner = Arc::new(Owner {
            _features: features,
            _device: device.clone(),
            _instance: instance.clone(),
        });
        let external = ExternalDevice {
            get_proc_addr: i.entry().static_fn().get_instance_proc_addr,
            instance: raw.handle(),
            physical_device: physical,
            device: raw_handle,
            features: owner._features.enabled,
            instance_extensions: i.extensions().iter().map(|s| CString::from(*s)).collect(),
            device_extensions: extensions.iter().map(|s| CString::from(*s)).collect(),
            queues,
            queue_flags: vk::DeviceQueueCreateFlags::empty(),
            lock_queue: None,
            unlock_queue: None,
        };
        let decode = VulkanDevice::from_raw(external, owner)?;
        tracing::info!(
            "Vulkan Video shared device: {}; FFmpeg queue 0, wgpu queue 1",
            adapter.get_info().name
        );
        Ok((device, queue, DecodeDevice(Some(VulkanDecode::new(decode)))))
    }
}
