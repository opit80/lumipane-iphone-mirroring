//! Required FFmpeg/wgpu features, independent of which nodes hal happens to emit.
use anyhow::{Result, ensure};
use ash::vk;
use std::{ffi::c_void, ptr};
use wgpu_hal::vulkan as hal;

pub(super) const VIDEO_EXTENSIONS: [&std::ffi::CStr; 3] = [
    ash::khr::video_queue::NAME,
    ash::khr::video_decode_queue::NAME,
    ash::khr::video_decode_h265::NAME,
];
// These features are mandatory, but their extension names are optional once
// promoted to core (the shared device requires Vulkan >=1.3).
pub(super) const PROMOTED_EXTENSIONS: [&std::ffi::CStr; 3] = [
    ash::khr::sampler_ycbcr_conversion::NAME,
    ash::khr::timeline_semaphore::NAME,
    ash::khr::synchronization2::NAME,
];

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Required {
    pub ycbcr: bool,
    pub timeline: bool,
    pub sync2: bool,
}
impl Required {
    pub fn missing(&self) -> Vec<String> {
        [
            (self.ycbcr, "samplerYcbcrConversion"),
            (self.timeline, "timelineSemaphore"),
            (self.sync2, "synchronization2"),
        ]
        .into_iter()
        .filter(|(enabled, _)| !enabled)
        .map(|(_, name)| name.to_owned())
        .collect()
    }
}

/// SAFETY: instance and physical device belong together and support Vulkan 1.3.
pub(super) unsafe fn supported(instance: &ash::Instance, physical: vk::PhysicalDevice) -> Required {
    let mut sync = vk::PhysicalDeviceSynchronization2Features::default();
    let mut ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
    let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
    let mut features = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut sync)
        .push_next(&mut ycbcr)
        .push_next(&mut timeline);
    unsafe { instance.get_physical_device_features2(physical, &mut features) };
    Required {
        ycbcr: ycbcr.sampler_ycbcr_conversion != 0,
        timeline: timeline.timeline_semaphore != 0,
        sync2: sync.synchronization2 != 0,
    }
}

#[derive(Default)]
struct Nodes {
    ycbcr: Box<vk::PhysicalDeviceSamplerYcbcrConversionFeatures<'static>>,
    timeline: Box<vk::PhysicalDeviceTimelineSemaphoreFeatures<'static>>,
    sync2: Box<vk::PhysicalDeviceSynchronization2Features<'static>>,
}
impl Nodes {
    /// Inspect before editing: reject duplicate promoted/extension representations
    /// and cycles rather than passing an invalid chain to vkCreateDevice.
    /// SAFETY: chain consists of writable, live Vulkan feature structures.
    unsafe fn enable(&mut self, head: &mut *mut c_void) -> Result<()> {
        let mut found = Required::default();
        let mut nodes = Vec::new();
        let mut node = head.cast::<vk::BaseOutStructure<'_>>();
        while !node.is_null() {
            ensure!(
                nodes.len() < 64 && !nodes.contains(&node),
                "invalid or cyclic Vulkan feature chain"
            );
            nodes.push(node);
            let present = unsafe {
                match (*node).s_type {
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES
                    | vk::StructureType::PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES => {
                        Some(&mut found.ycbcr)
                    }
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES
                    | vk::StructureType::PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES => {
                        Some(&mut found.timeline)
                    }
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES
                    | vk::StructureType::PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES => {
                        Some(&mut found.sync2)
                    }
                    _ => None,
                }
            };
            if let Some(present) = present {
                ensure!(!*present, "duplicate Vulkan feature representation");
                *present = true;
            }
            node = unsafe { (*node).p_next };
        }
        for node in nodes {
            unsafe {
                match (*node).s_type {
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES => {
                        (*node.cast::<vk::PhysicalDeviceVulkan11Features<'_>>())
                            .sampler_ycbcr_conversion = vk::TRUE
                    }
                    vk::StructureType::PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES => {
                        (*node.cast::<vk::PhysicalDeviceSamplerYcbcrConversionFeatures<'_>>())
                            .sampler_ycbcr_conversion = vk::TRUE
                    }
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES => {
                        (*node.cast::<vk::PhysicalDeviceVulkan12Features<'_>>())
                            .timeline_semaphore = vk::TRUE
                    }
                    vk::StructureType::PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES => {
                        (*node.cast::<vk::PhysicalDeviceTimelineSemaphoreFeatures<'_>>())
                            .timeline_semaphore = vk::TRUE
                    }
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES => {
                        (*node.cast::<vk::PhysicalDeviceVulkan13Features<'_>>()).synchronization2 =
                            vk::TRUE
                    }
                    vk::StructureType::PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES => {
                        (*node.cast::<vk::PhysicalDeviceSynchronization2Features<'_>>())
                            .synchronization2 = vk::TRUE
                    }
                    _ => {}
                }
            }
        }
        // hal 30.0.1 omits YCbCr from add_to_device_create entirely. Keep our
        // own nodes for anything absent, including timeline/sync2 in future hal.
        if !found.ycbcr {
            self.ycbcr.sampler_ycbcr_conversion = vk::TRUE;
            self.ycbcr.p_next = *head;
            *head = ptr::from_mut(&mut *self.ycbcr).cast();
        }
        if !found.timeline {
            self.timeline.timeline_semaphore = vk::TRUE;
            self.timeline.p_next = *head;
            *head = ptr::from_mut(&mut *self.timeline).cast();
        }
        if !found.sync2 {
            self.sync2.synchronization2 = vk::TRUE;
            self.sync2.p_next = *head;
            *head = ptr::from_mut(&mut *self.sync2).cast();
        }
        Ok(())
    }
}

pub(super) struct Features {
    _hal: Box<hal::PhysicalDeviceFeatures>,
    _nodes: Nodes,
    pub enabled: vk::PhysicalDeviceFeatures2<'static>,
}
// SAFETY: pNext points into stable heap allocations; immutable after new().
unsafe impl Send for Features {}
unsafe impl Sync for Features {}
impl Features {
    pub fn new(hal: hal::PhysicalDeviceFeatures) -> Result<Self> {
        let mut hal = Box::new(hal);
        let core = hal.get_core();
        let mut head = hal
            .add_to_device_create(vk::DeviceCreateInfo::default())
            .p_next
            .cast_mut();
        let mut nodes = Nodes::default();
        // SAFETY: hal and Nodes own every writable node; all are heap allocated.
        unsafe { nodes.enable(&mut head) }?;
        Ok(Self {
            _hal: hal,
            _nodes: nodes,
            enabled: vk::PhysicalDeviceFeatures2 {
                features: core,
                p_next: head,
                ..Default::default()
            },
        })
    }
    pub fn apply<'a>(&'a self, mut info: vk::DeviceCreateInfo<'a>) -> vk::DeviceCreateInfo<'a> {
        // Exactly this graph is passed both to vkCreateDevice and to FFmpeg.
        info.p_next = self.enabled.p_next;
        info.enabled_features(&self.enabled.features)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Read back the actual creation chain, not the builder's requested flags.
    unsafe fn inspect(mut node: *const c_void) -> (Required, usize) {
        let mut enabled = Required::default();
        let mut count = 0;
        unsafe {
            while !node.is_null() {
                count += 1;
                assert!(count <= 64);
                let base = &*node.cast::<vk::BaseOutStructure<'_>>();
                match base.s_type {
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES => {
                        enabled.ycbcr = (*node.cast::<vk::PhysicalDeviceVulkan11Features<'_>>())
                            .sampler_ycbcr_conversion
                            != 0
                    }
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES => {
                        enabled.timeline = (*node.cast::<vk::PhysicalDeviceVulkan12Features<'_>>())
                            .timeline_semaphore
                            != 0
                    }
                    vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES => {
                        enabled.sync2 = (*node.cast::<vk::PhysicalDeviceVulkan13Features<'_>>())
                            .synchronization2
                            != 0
                    }
                    vk::StructureType::PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES => {
                        enabled.ycbcr = (*node
                            .cast::<vk::PhysicalDeviceSamplerYcbcrConversionFeatures<'_>>())
                        .sampler_ycbcr_conversion
                            != 0
                    }
                    vk::StructureType::PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES => {
                        enabled.timeline = (*node
                            .cast::<vk::PhysicalDeviceTimelineSemaphoreFeatures<'_>>())
                        .timeline_semaphore
                            != 0
                    }
                    vk::StructureType::PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES => {
                        enabled.sync2 = (*node
                            .cast::<vk::PhysicalDeviceSynchronization2Features<'_>>())
                        .synchronization2
                            != 0
                    }
                    _ => {}
                }
                node = base.p_next.cast();
            }
        }
        (enabled, count)
    }
    fn all() -> Required {
        Required {
            ycbcr: true,
            timeline: true,
            sync2: true,
        }
    }

    #[test]
    fn empty_hal_chain_gets_all_required_nodes_and_survives_owner_move() -> Result<()> {
        let features = Features::new(hal::PhysicalDeviceFeatures::default())?;
        let owner = std::sync::Arc::new(features);
        let info = owner.apply(vk::DeviceCreateInfo::default());
        assert_eq!(info.p_next, owner.enabled.p_next);
        assert_eq!(unsafe { inspect(info.p_next) }, (all(), 3));
        assert_eq!(
            unsafe { *info.p_enabled_features }.robust_buffer_access,
            owner.enabled.features.robust_buffer_access
        );
        Ok(())
    }
    #[test]
    fn omitted_ycbcr_is_inserted_and_existing_disabled_nodes_are_enabled_once() -> Result<()> {
        let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
        let mut sync = vk::PhysicalDeviceSynchronization2Features::default();
        let mut unrelated = vk::PhysicalDeviceMultiviewFeatures::default().multiview(true);
        let mut chain = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut timeline)
            .push_next(&mut sync)
            .push_next(&mut unrelated);
        let mut nodes = Nodes::default();
        unsafe { nodes.enable(&mut chain.p_next) }?;
        assert_eq!(unsafe { inspect(chain.p_next) }, (all(), 4));
        // Enabling a second time cannot append duplicate aliases.
        unsafe { nodes.enable(&mut chain.p_next) }?;
        assert_eq!(unsafe { inspect(chain.p_next) }, (all(), 4));
        assert_eq!(unrelated.multiview, vk::TRUE);
        Ok(())
    }
    #[test]
    fn core_version_nodes_are_enabled_without_adding_promoted_aliases() -> Result<()> {
        let mut v11 = vk::PhysicalDeviceVulkan11Features::default().multiview(true);
        let mut v12 = vk::PhysicalDeviceVulkan12Features::default().shader_int8(true);
        let mut v13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true);
        let mut chain = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut v11)
            .push_next(&mut v12)
            .push_next(&mut v13);
        let mut nodes = Nodes::default();
        unsafe { nodes.enable(&mut chain.p_next) }?;
        assert_eq!(unsafe { inspect(chain.p_next) }, (all(), 3));
        assert_eq!(
            (v11.multiview, v12.shader_int8, v13.dynamic_rendering),
            (vk::TRUE, vk::TRUE, vk::TRUE)
        );
        Ok(())
    }
    #[test]
    fn duplicate_aliases_and_cycles_are_rejected() {
        let mut v11 = vk::PhysicalDeviceVulkan11Features::default();
        let mut alias = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
        let mut chain = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut v11)
            .push_next(&mut alias);
        assert!(unsafe { Nodes::default().enable(&mut chain.p_next) }.is_err());
        let mut cycle = vk::PhysicalDeviceMultiviewFeatures::default();
        cycle.p_next = ptr::from_mut(&mut cycle).cast();
        let mut head = ptr::from_mut(&mut cycle).cast();
        assert!(unsafe { Nodes::default().enable(&mut head) }.is_err());
    }
    #[test]
    fn reports_all_missing_required_features() {
        assert_eq!(
            Required::default().missing(),
            [
                "samplerYcbcrConversion",
                "timelineSemaphore",
                "synchronization2"
            ]
        );
        assert!(all().missing().is_empty());
    }
}
