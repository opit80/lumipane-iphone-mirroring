//! Vulkan Video interop, using FFmpeg 9's generated hwcontext_vulkan.h bindings.
//! All synchronization metadata is accessed under FFmpeg's frame lock. A consumer
//! must retain the Arc<GpuFrame> until its GPU submission finishes, or signal the
//! incremented frame timeline and publish it with FrameGuard::commit().
use super::{VideoColour, ff};
use anyhow::{Result, ensure};
use ash::vk::{self, Handle};
use std::{
    ffi::{CStr, CString},
    marker::PhantomData,
    ptr,
    rc::Rc,
    sync::Arc,
};

pub(super) fn diagnostic(message: impl std::fmt::Display) {
    tracing::debug!("{message}");
    #[cfg(test)]
    eprintln!("[Lumipane Vulkan] {message}");
}

pub(super) fn ffmpeg_error(step: &str, code: i32) -> String {
    let mut buffer = [0; 128];
    unsafe { ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    let reason = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
    format!("{step} = {code} ({reason})")
}

#[derive(Default, Debug, PartialEq, Eq)]
struct EnabledFeatures {
    timeline_semaphore: bool,
    synchronization2: bool,
    sampler_ycbcr_conversion: bool,
}

// Read enabled features, not physical-device support. ExternalDevice's safety
// contract guarantees that every node has the layout indicated by sType.
unsafe fn enabled_features(features: &vk::PhysicalDeviceFeatures2<'_>) -> Result<EnabledFeatures> {
    ensure!(
        features.s_type == vk::StructureType::PHYSICAL_DEVICE_FEATURES_2,
        "device_features must be VkPhysicalDeviceFeatures2"
    );
    let mut enabled = EnabledFeatures::default();
    let mut node = features.p_next.cast::<vk::BaseOutStructure<'_>>();
    let mut count = 0;
    while !node.is_null() {
        count += 1;
        ensure!(count <= 64, "invalid or cyclic Vulkan feature chain");
        unsafe {
            match (*node).s_type {
                vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES => {
                    enabled.sampler_ycbcr_conversion |= (*node
                        .cast::<vk::PhysicalDeviceVulkan11Features<'_>>())
                    .sampler_ycbcr_conversion
                        != 0;
                }
                vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES => {
                    enabled.timeline_semaphore |=
                        (*node.cast::<vk::PhysicalDeviceVulkan12Features<'_>>()).timeline_semaphore
                            != 0;
                }
                vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES => {
                    enabled.synchronization2 |=
                        (*node.cast::<vk::PhysicalDeviceVulkan13Features<'_>>()).synchronization2
                            != 0;
                }
                vk::StructureType::PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES => {
                    enabled.timeline_semaphore |=
                        (*node.cast::<vk::PhysicalDeviceTimelineSemaphoreFeatures<'_>>())
                            .timeline_semaphore
                            != 0;
                }
                vk::StructureType::PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES => {
                    enabled.synchronization2 |= (*node
                        .cast::<vk::PhysicalDeviceSynchronization2Features<'_>>())
                    .synchronization2
                        != 0;
                }
                vk::StructureType::PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES => {
                    enabled.sampler_ycbcr_conversion |=
                        (*node.cast::<vk::PhysicalDeviceSamplerYcbcrConversionFeatures<'_>>())
                            .sampler_ycbcr_conversion
                            != 0;
                }
                _ => {}
            }
            node = (*node).p_next;
        }
    }
    Ok(enabled)
}

// A compile-time guard for the only ABI overlay, in release builds too.
const _: () = {
    assert!(
        std::mem::size_of::<vk::PhysicalDeviceFeatures2<'static>>()
            == std::mem::size_of::<ff::VkPhysicalDeviceFeatures2>()
    );
    assert!(
        std::mem::align_of::<vk::PhysicalDeviceFeatures2<'static>>()
            == std::mem::align_of::<ff::VkPhysicalDeviceFeatures2>()
    );
    assert!(
        std::mem::offset_of!(vk::PhysicalDeviceFeatures2<'static>, features)
            == std::mem::offset_of!(ff::VkPhysicalDeviceFeatures2, features)
    );
};

// bindgen emits AVVkFrameFlags as a Rust enum, but C uses it as a bitmask
// (including zero and OR combinations). Never form a reference to that enum.
// This is the FFmpeg 9 hwcontext_vulkan.h layout, with integer-compatible ash
// newtypes. All fields and offsets are checked against the generated C binding.
#[repr(C)]
struct VulkanFramesContext {
    tiling: vk::ImageTiling,
    usage: vk::ImageUsageFlags,
    create_pnext: *mut std::ffi::c_void,
    alloc_pnext: [*mut std::ffi::c_void; 8],
    flags: u32,
    img_flags: vk::ImageCreateFlags,
    format: [vk::Format; 8],
    nb_layers: i32,
    lock_frame: Option<FrameLock>,
    unlock_frame: Option<FrameLock>,
}
type FrameLock = unsafe extern "C" fn(*mut ff::AVHWFramesContext, *mut ff::AVVkFrame);
const _: () = {
    assert!(
        std::mem::size_of::<VulkanFramesContext>()
            == std::mem::size_of::<ff::AVVulkanFramesContext>()
    );
    assert!(
        std::mem::align_of::<VulkanFramesContext>()
            == std::mem::align_of::<ff::AVVulkanFramesContext>()
    );
};

pub type QueueLock = unsafe extern "C" fn(*mut ff::AVHWDeviceContext, u32, u32);

#[derive(Clone, Copy, Debug)]
pub struct QueueFamily {
    pub index: u32,
    /// FFmpeg uses queue indices 0..count in this family.
    pub count: u32,
    pub flags: vk::QueueFlags,
    pub video_caps: vk::VideoCodecOperationFlagsKHR,
}

/// Description of an already-created Vulkan >=1.3 device. Extensions must list
/// exactly what was enabled at creation, including Vulkan Video decode/HEVC.
/// Features must include the enabled pNext chain (Vulkan 1.1/1.2/1.3 or their
/// individual feature structs: samplerYcbcrConversion, timelineSemaphore,
/// synchronization2). Do not pass supported-but-disabled feature values.
/// The owner passed to from_raw must keep that chain and loader alive as well.
pub struct ExternalDevice {
    pub get_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    pub instance: vk::Instance,
    pub physical_device: vk::PhysicalDevice,
    pub device: vk::Device,
    pub features: vk::PhysicalDeviceFeatures2<'static>,
    pub instance_extensions: Vec<CString>,
    pub device_extensions: Vec<CString>,
    pub queues: Vec<QueueFamily>,
    pub queue_flags: vk::DeviceQueueCreateFlags,
    /// If any queue is shared, callbacks must serialize *all* users of it.
    /// None is valid only for dedicated queues or internally synchronized queues.
    pub lock_queue: Option<QueueLock>,
    pub unlock_queue: Option<QueueLock>,
}

struct ExternalStorage {
    _config: ExternalDevice,
    _owner: Arc<dyn Send + Sync>,
    instance_names: Vec<*const std::ffi::c_char>,
    device_names: Vec<*const std::ffi::c_char>,
}
// SAFETY: immutable after init; constructor contract keeps every pointer alive.
unsafe impl Send for ExternalStorage {}
unsafe impl Sync for ExternalStorage {}

unsafe extern "C" fn release_external(ctx: *mut ff::AVHWDeviceContext) {
    // FFmpeg calls this after destroying all children and its internal resources.
    unsafe { drop(Box::from_raw((*ctx).user_opaque.cast::<ExternalStorage>())) };
}

struct DeviceRef(*mut ff::AVBufferRef);
// SAFETY: AVBuffer refs are thread-safe and initialized device data is immutable.
unsafe impl Send for DeviceRef {}
unsafe impl Sync for DeviceRef {}
impl Drop for DeviceRef {
    fn drop(&mut self) {
        unsafe { ff::av_buffer_unref(&mut self.0) };
    }
}

#[derive(Clone)]
pub struct VulkanDevice(Arc<DeviceRef>);
impl VulkanDevice {
    /// FFmpeg creates and owns the instance/device. No display server needed.
    pub fn standalone() -> Result<Self> {
        check_version()?;
        diagnostic(
            "av_hwdevice_ctx_create(Vulkan, device=0): begin (FFmpeg chooses enabled features/extensions/queues)",
        );
        let mut device = DeviceRef(ptr::null_mut());
        let r = unsafe {
            ff::av_hwdevice_ctx_create(
                &mut device.0,
                ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN,
                c"0".as_ptr(),
                ptr::null_mut(),
                0,
            )
        };
        ensure!(
            r >= 0,
            "{}",
            ffmpeg_error("av_hwdevice_ctx_create(Vulkan, 0)", r)
        );
        let device = Self(Arc::new(device));
        device.log_configuration("FFmpeg-owned")?;
        Ok(device)
    }

    /// Wrap a shared device without transferring Vulkan handle ownership.
    ///
    /// # Safety
    /// Handles, loader, enabled features (including pNext), queue descriptions and
    /// extensions must accurately describe the same live device. `owner` must keep
    /// all of them alive until its last reference drops. Use default Vk allocation
    /// callbacks. Queue callbacks must be non-panicking and serialize FFmpeg with
    /// every other user of each shared VkQueue; alternatively dedicate queues to
    /// FFmpeg, or enable VK_KHR_internally_synchronized_queues at creation.
    pub unsafe fn from_raw(config: ExternalDevice, owner: Arc<dyn Send + Sync>) -> Result<Self> {
        check_version()?;
        ensure!(
            config.instance != vk::Instance::null()
                && config.physical_device != vk::PhysicalDevice::null()
                && config.device != vk::Device::null(),
            "null Vulkan device handle"
        );
        ensure!(
            !config.queues.is_empty() && config.queues.len() <= 64,
            "need 1..=64 queue families"
        );
        ensure!(
            config.lock_queue.is_some() == config.unlock_queue.is_some(),
            "queue callbacks must be paired"
        );
        for required in [
            c"VK_KHR_video_queue",
            c"VK_KHR_video_decode_queue",
            c"VK_KHR_video_decode_h265",
        ] {
            ensure!(
                config
                    .device_extensions
                    .iter()
                    .any(|name| name.as_c_str() == required),
                "missing enabled device extension {required:?}"
            );
        }
        let features = unsafe { enabled_features(&config.features) }?;
        diagnostic(format_args!(
            "external pre-init: enabled features {features:?}; queue_flags={:?}; queues={:?}; instance_extensions={:?}; device_extensions={:?}; custom queue locks={}",
            config.queue_flags,
            config.queues,
            config.instance_extensions,
            config.device_extensions,
            config.lock_queue.is_some()
        ));
        ensure!(
            features.timeline_semaphore
                && features.synchronization2
                && features.sampler_ycbcr_conversion,
            "Vulkan HEVC requires enabled timelineSemaphore, synchronization2 and samplerYcbcrConversion; got {features:?}"
        );
        ensure!(
            config.queues.iter().all(|q| q.count > 0
                && q.count <= i32::MAX as u32
                && q.index <= i32::MAX as u32
                && !q.flags.is_empty()),
            "invalid Vulkan queue family"
        );
        ensure!(
            config
                .queues
                .iter()
                .any(|q| q.flags.contains(vk::QueueFlags::VIDEO_DECODE_KHR)
                    && q.video_caps
                        .contains(vk::VideoCodecOperationFlagsKHR::DECODE_H265)),
            "no HEVC decode queue"
        );
        ensure!(
            config.instance_extensions.len() <= i32::MAX as usize
                && config.device_extensions.len() <= i32::MAX as usize,
            "too many extensions"
        );
        let mut storage = Box::new(ExternalStorage {
            instance_names: config
                .instance_extensions
                .iter()
                .map(|s| s.as_ptr())
                .collect(),
            device_names: config
                .device_extensions
                .iter()
                .map(|s| s.as_ptr())
                .collect(),
            _config: config,
            _owner: owner,
        });
        let device = DeviceRef(unsafe {
            ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN)
        });
        ensure!(!device.0.is_null(), "av_hwdevice_ctx_alloc(Vulkan) failed");
        unsafe {
            let ctx = &mut *((*device.0).data.cast::<ff::AVHWDeviceContext>());
            let hw = &mut *ctx.hwctx.cast::<ff::AVVulkanDeviceContext>();
            let config = &storage._config;
            // Bindgen's Vulkan SDK shim uses opaque handle pointers and a frozen
            // VkPhysicalDeviceFeatures2 layout. ABI equivalence is tested below.
            hw.get_proc_addr = Some(std::mem::transmute::<
                vk::PFN_vkGetInstanceProcAddr,
                unsafe extern "C" fn(
                    ff::VkInstance,
                    *const std::ffi::c_char,
                ) -> ff::PFN_vkVoidFunction,
            >(config.get_proc_addr));
            hw.inst = config.instance.as_raw() as ff::VkInstance;
            hw.phys_dev = config.physical_device.as_raw() as ff::VkPhysicalDevice;
            hw.act_dev = config.device.as_raw() as ff::VkDevice;
            hw.device_features =
                ptr::read(ptr::from_ref(&config.features).cast::<ff::VkPhysicalDeviceFeatures2>());
            hw.enabled_inst_extensions = if storage.instance_names.is_empty() {
                ptr::null()
            } else {
                storage.instance_names.as_ptr()
            };
            hw.nb_enabled_inst_extensions = storage.instance_names.len() as i32;
            hw.enabled_dev_extensions = if storage.device_names.is_empty() {
                ptr::null()
            } else {
                storage.device_names.as_ptr()
            };
            hw.nb_enabled_dev_extensions = storage.device_names.len() as i32;
            for (dst, src) in hw.qf.iter_mut().zip(&config.queues) {
                dst.idx = src.index as i32;
                dst.num = src.count as i32;
                dst.flags = src.flags.as_raw();
                dst.video_caps = src.video_caps.as_raw() as _;
            }
            hw.nb_qf = config.queues.len() as i32;
            hw.queue_flags = config.queue_flags.as_raw();
            hw.lock_queue = config.lock_queue;
            hw.unlock_queue = config.unlock_queue;
            ctx.free = Some(release_external);
            ctx.user_opaque = ptr::from_mut(&mut *storage).cast();
            // Move storage into FFmpeg before init, so partial-init failures also
            // release it after FFmpeg's own teardown, while handles remain live.
            let _ = Box::into_raw(storage);
            diagnostic("av_hwdevice_ctx_init(Vulkan, external): begin");
            let r = ff::av_hwdevice_ctx_init(device.0);
            ensure!(
                r >= 0,
                "{}",
                ffmpeg_error("av_hwdevice_ctx_init(Vulkan, external)", r)
            );
        }
        let device = Self(Arc::new(device));
        device.log_configuration("external")?;
        Ok(device)
    }
    fn log_configuration(&self, mode: &str) -> Result<()> {
        let hw = self.hw();
        let features = unsafe {
            &*ptr::from_ref(&hw.device_features).cast::<vk::PhysicalDeviceFeatures2<'_>>()
        };
        diagnostic(format_args!(
            "{mode}: init succeeded; enabled features {:?}; queue_flags={:#x}, lock_queue={}, unlock_queue={}",
            unsafe { enabled_features(features) }?,
            hw.queue_flags,
            hw.lock_queue.is_some(),
            hw.unlock_queue.is_some()
        ));
        for (kind, base, count) in [
            (
                "instance",
                hw.enabled_inst_extensions,
                hw.nb_enabled_inst_extensions,
            ),
            (
                "device",
                hw.enabled_dev_extensions,
                hw.nb_enabled_dev_extensions,
            ),
        ] {
            for i in 0..count as usize {
                let name = unsafe { CStr::from_ptr(*base.add(i)) };
                diagnostic(format_args!(
                    "enabled {kind} extension: {}",
                    name.to_string_lossy()
                ));
            }
        }
        for queue in self.queue_families() {
            diagnostic(format_args!("qf: {queue:?}"));
        }
        Ok(())
    }
    pub(super) fn reference(&self) -> Result<*mut ff::AVBufferRef> {
        let r = unsafe { ff::av_buffer_ref(self.0.0) };
        ensure!(!r.is_null(), "av_buffer_ref(Vulkan) failed");
        Ok(r)
    }
    fn hw(&self) -> &ff::AVVulkanDeviceContext {
        unsafe {
            &*(*(*self.0.0).data.cast::<ff::AVHWDeviceContext>())
                .hwctx
                .cast()
        }
    }
    pub fn instance(&self) -> vk::Instance {
        vk::Instance::from_raw(self.hw().inst as u64)
    }
    pub fn physical_device(&self) -> vk::PhysicalDevice {
        vk::PhysicalDevice::from_raw(self.hw().phys_dev as u64)
    }
    pub fn device(&self) -> vk::Device {
        vk::Device::from_raw(self.hw().act_dev as u64)
    }
    /// Serialize a short raw queue operation with FFmpeg's own submissions.
    /// The shared renderer reserves queue index 1; FFmpeg uses index 0.
    pub fn with_queue_lock<T>(
        &self,
        family: u32,
        index: u32,
        operation: impl FnOnce() -> T,
    ) -> Result<T> {
        ensure!(
            self.queue_families()
                .iter()
                .any(|q| q.index == family && index < q.count),
            "queue family/index not owned by FFmpeg"
        );
        let hw = self.hw();
        let lock = hw
            .lock_queue
            .ok_or_else(|| anyhow::anyhow!("FFmpeg queue lock unavailable"))?;
        let unlock = hw
            .unlock_queue
            .ok_or_else(|| anyhow::anyhow!("FFmpeg queue unlock unavailable"))?;
        let ctx = unsafe { (*self.0.0).data.cast::<ff::AVHWDeviceContext>() };
        struct Unlock {
            ctx: *mut ff::AVHWDeviceContext,
            family: u32,
            index: u32,
            unlock: QueueLock,
        }
        impl Drop for Unlock {
            fn drop(&mut self) {
                unsafe { (self.unlock)(self.ctx, self.family, self.index) };
            }
        }
        unsafe { lock(ctx, family, index) };
        let _unlock = Unlock {
            ctx,
            family,
            index,
            unlock,
        };
        Ok(operation())
    }
    pub fn queue_families(&self) -> Vec<QueueFamily> {
        self.hw().qf[..self.hw().nb_qf as usize]
            .iter()
            .map(|q| QueueFamily {
                index: q.idx as u32,
                count: q.num as u32,
                flags: vk::QueueFlags::from_raw(q.flags),
                video_caps: vk::VideoCodecOperationFlagsKHR::from_raw(q.video_caps as u32),
            })
            .collect()
    }
}
fn check_version() -> Result<()> {
    // AVVkFrame is explicitly not a stable ABI. Fail before casting on mismatch.
    let major = unsafe { ff::avutil_version() } >> 16;
    ensure!(
        major == 61 && ff::LIBAVUTIL_VERSION_MAJOR == 61,
        "Vulkan interop requires FFmpeg 9 / libavutil 61, found {major}"
    );
    Ok(())
}

/// Immutable image/view hints; synchronization state is only available via lock().
#[derive(Clone, Copy, Debug)]
pub struct PlaneView {
    pub image_index: usize,
    pub aspect: vk::ImageAspectFlags,
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageState {
    pub image: vk::Image,
    pub format: vk::Format,
    pub layout: vk::ImageLayout,
    pub access: vk::AccessFlags2,
    pub queue_family: u32,
    pub semaphore: vk::Semaphore,
    pub value: u64,
}

pub struct GpuFrame {
    frame: *mut ff::AVFrame,
    pub width: u32,
    pub height: u32,
    pub tex_width: u32,
    pub tex_height: u32,
    pub colour: VideoColour,
    pub planes: [PlaneView; 2],
    pub tiling: vk::ImageTiling,
    pub image_flags: vk::ImageCreateFlags,
    pub usage: vk::ImageUsageFlags,
    pub layers: u32,
}
// SAFETY: retained AVFrame is immutable; shared AVVkFrame metadata uses FFmpeg's
// lock callbacks, including across decoder and consumer threads.
unsafe impl Send for GpuFrame {}
unsafe impl Sync for GpuFrame {}
impl Drop for GpuFrame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.frame) };
    }
}
impl GpuFrame {
    /// Explicit readback for screenshots/recording only; rendering never calls it.
    pub fn download(&self) -> Result<super::DecodedPicture> {
        let cpu = unsafe { super::CpuFrame::download(self.frame, &Arc::default()) }?;
        let (w, h) = (self.width as usize, self.height as usize);
        let y = super::CpuPlane::from_frame(cpu.clone(), 0, w, h)?;
        let format = unsafe { (*cpu.ptr()).format };
        let uv = if format == ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32 {
            super::CpuPlane::from_frame(cpu, 1, w.div_ceil(2) * 2, h.div_ceil(2))?
        } else {
            ensure!(
                format == ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32
                    || format == ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32,
                "unsupported Vulkan readback format {format}"
            );
            super::CpuPlane::interleave(
                &cpu,
                w.div_ceil(2),
                h.div_ceil(2),
                &mut super::ChromaPool::default(),
            )?
        };
        Ok(super::DecodedPicture {
            y,
            uv,
            width: self.width,
            height: self.height,
            tex_width: self.width,
            tex_height: self.height,
            colour: self.colour,
        })
    }

    pub(super) unsafe fn retain(src: *mut ff::AVFrame) -> Result<Arc<Self>> {
        unsafe {
            ensure!(
                (*src).format == ff::AVPixelFormat::AV_PIX_FMT_VULKAN as i32
                    && !(*src).hw_frames_ctx.is_null()
                    && !(*src).data[0].is_null(),
                "expected Vulkan AVFrame"
            );
            let fc = &*(*(*src).hw_frames_ctx).data.cast::<ff::AVHWFramesContext>();
            ensure!(
                fc.width > 0 && fc.height > 0 && (*src).width > 0 && (*src).height > 0,
                "invalid Vulkan frame size"
            );
            let hw = &*fc.hwctx.cast::<VulkanFramesContext>();
            ensure!(
                hw.lock_frame.is_some() && hw.unlock_frame.is_some(),
                "missing Vulkan frame locks"
            );
            let formats = hw.format;
            let multi = formats[0] == vk::Format::G8_B8R8_2PLANE_420_UNORM;
            ensure!(
                multi
                    || (formats[0] == vk::Format::R8_UNORM && formats[1] == vk::Format::R8G8_UNORM),
                "unsupported Vulkan output formats {formats:?}; expected 8-bit NV12"
            );
            ensure!(
                hw.nb_layers <= 1,
                "layered Vulkan decode surfaces are not supported"
            );
            let frame = ff::av_frame_clone(src);
            ensure!(!frame.is_null(), "av_frame_clone(Vulkan) failed");
            let f = &*frame;
            let w = fc.width as u32;
            let h = fc.height as u32;
            Ok(Arc::new(Self {
                frame,
                width: f.width as u32,
                height: f.height as u32,
                tex_width: w,
                tex_height: h,
                colour: VideoColour::from_av(f.color_range, f.colorspace, f.chroma_location),
                tiling: hw.tiling,
                image_flags: hw.img_flags,
                usage: hw.usage,
                layers: hw.nb_layers.max(1) as u32,
                planes: [
                    PlaneView {
                        image_index: 0,
                        aspect: if multi {
                            vk::ImageAspectFlags::PLANE_0
                        } else {
                            vk::ImageAspectFlags::COLOR
                        },
                        format: vk::Format::R8_UNORM,
                        width: w,
                        height: h,
                    },
                    PlaneView {
                        image_index: usize::from(!multi),
                        aspect: if multi {
                            vk::ImageAspectFlags::PLANE_1
                        } else {
                            vk::ImageAspectFlags::COLOR
                        },
                        format: vk::Format::R8G8_UNORM,
                        width: w.div_ceil(2),
                        height: h.div_ceil(2),
                    },
                ],
            }))
        }
    }
    /// Identity check before importing into a renderer sharing the same VkDevice.
    pub fn device(&self) -> vk::Device {
        let (fc, _) = self.contexts();
        unsafe {
            let hw = &*(*(*fc).device_ctx)
                .hwctx
                .cast::<ff::AVVulkanDeviceContext>();
            vk::Device::from_raw(hw.act_dev as u64)
        }
    }
    fn contexts(&self) -> (*mut ff::AVHWFramesContext, *mut ff::AVVkFrame) {
        unsafe {
            (
                (*(*self.frame).hw_frames_ctx).data.cast(),
                (*self.frame).data[0].cast(),
            )
        }
    }
    /// Lock immediately before submission; drop immediately after commit, before
    /// waiting for completion. Do not recursively lock this frame on any thread.
    pub fn lock(&self) -> FrameGuard<'_> {
        let (fc, frame) = self.contexts();
        unsafe {
            ((*(*fc).hwctx.cast::<VulkanFramesContext>())
                .lock_frame
                .unwrap())(fc, frame)
        };
        FrameGuard {
            owner: self,
            _not_send: PhantomData,
        }
    }
}

/// RAII guard is deliberately !Send: FFmpeg uses a thread-owned pthread mutex.
pub struct FrameGuard<'a> {
    owner: &'a GpuFrame,
    _not_send: PhantomData<Rc<()>>,
}
impl FrameGuard<'_> {
    pub fn images(&self) -> Vec<ImageState> {
        let (fc, frame) = self.owner.contexts();
        unsafe {
            let hw = &*(*fc).hwctx.cast::<VulkanFramesContext>();
            let f = &*frame;
            f.img
                .iter()
                .take_while(|&&image| image != 0)
                .enumerate()
                .map(|(i, &image)| ImageState {
                    image: vk::Image::from_raw(image),
                    format: hw.format[i],
                    layout: vk::ImageLayout::from_raw(f.layout[i]),
                    access: vk::AccessFlags2::from_raw(f.access[i]),
                    queue_family: f.queue_family[i],
                    semaphore: vk::Semaphore::from_raw(f.sem[i]),
                    value: f.sem_value[i],
                })
                .collect()
        }
    }
    /// Publish the state of a successfully submitted GPU use. All images must be
    /// waited on at their current values and signalled at an incremented value.
    ///
    /// # Safety
    /// Submission must implement the supplied layouts/access/queue ownership and
    /// timeline signals, with proper release/acquire barriers. Never publish failed
    /// submissions. Retain the frame through completion unless its timeline signal
    /// protects *all* pending uses; FFmpeg will reuse the images after that value.
    pub unsafe fn commit(&mut self, states: &[ImageState]) -> Result<()> {
        let before = self.images();
        ensure!(before.len() == states.len(), "image count changed");
        for (old, new) in before.iter().zip(states) {
            ensure!(
                old.image == new.image
                    && old.format == new.format
                    && old.semaphore == new.semaphore
                    && new.value > old.value,
                "invalid Vulkan frame state update"
            );
        }
        let (_, frame) = self.owner.contexts();
        unsafe {
            for (i, state) in states.iter().enumerate() {
                (*frame).layout[i] = state.layout.as_raw();
                (*frame).access[i] = state.access.as_raw();
                (*frame).queue_family[i] = state.queue_family;
                (*frame).sem_value[i] = state.value;
            }
        }
        Ok(())
    }
}
impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        let (fc, frame) = self.owner.contexts();
        unsafe {
            ((*(*fc).hwctx.cast::<VulkanFramesContext>())
                .unlock_frame
                .unwrap())(fc, frame)
        };
    }
}

#[cfg(test)]
#[path = "vulkan_tests.rs"]
pub(super) mod tests;
