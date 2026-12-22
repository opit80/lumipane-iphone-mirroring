use super::super::{DecodedFrame, Decoder};
use super::*;
use std::mem::{align_of, offset_of, size_of};

pub(in super::super) fn enable_ffmpeg_debug() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| unsafe { ff::av_log_set_level(ff::AV_LOG_DEBUG) });
}

#[test]
fn enabled_feature_chain_accepts_core_and_extension_structs() -> Result<()> {
    let all = EnabledFeatures {
        timeline_semaphore: true,
        synchronization2: true,
        sampler_ycbcr_conversion: true,
    };
    let mut v11 = vk::PhysicalDeviceVulkan11Features::default().sampler_ycbcr_conversion(true);
    let mut v12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
    let mut v13 = vk::PhysicalDeviceVulkan13Features::default().synchronization2(true);
    let core = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut v11)
        .push_next(&mut v12)
        .push_next(&mut v13);
    assert_eq!(unsafe { enabled_features(&core) }?, all);
    let mut timeline =
        vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
    let mut sync = vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
    let mut ycbcr =
        vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default().sampler_ycbcr_conversion(true);
    let extensions = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut timeline)
        .push_next(&mut sync)
        .push_next(&mut ycbcr);
    assert_eq!(unsafe { enabled_features(&extensions) }?, all);
    assert_eq!(
        unsafe { enabled_features(&vk::PhysicalDeviceFeatures2::default()) }?,
        EnabledFeatures::default()
    );
    Ok(())
}

#[test]
fn ash_and_bindgen_vulkan_feature_and_handle_abis_match() {
    // The only by-value overlay used by from_raw. Everything else uses the
    // generated FFmpeg types, so no hand-maintained AV* struct ABI is needed.
    assert_eq!(
        size_of::<vk::PhysicalDeviceFeatures2<'_>>(),
        size_of::<ff::VkPhysicalDeviceFeatures2>()
    );
    assert_eq!(
        align_of::<vk::PhysicalDeviceFeatures2<'_>>(),
        align_of::<ff::VkPhysicalDeviceFeatures2>()
    );
    assert_eq!(
        offset_of!(vk::PhysicalDeviceFeatures2<'_>, s_type),
        offset_of!(ff::VkPhysicalDeviceFeatures2, sType)
    );
    assert_eq!(
        offset_of!(vk::PhysicalDeviceFeatures2<'_>, p_next),
        offset_of!(ff::VkPhysicalDeviceFeatures2, pNext)
    );
    assert_eq!(
        offset_of!(vk::PhysicalDeviceFeatures2<'_>, features),
        offset_of!(ff::VkPhysicalDeviceFeatures2, features)
    );
    assert_eq!(
        size_of::<vk::PhysicalDeviceFeatures>(),
        size_of::<[u32; 55]>()
    );
    assert_eq!(size_of::<vk::Instance>(), size_of::<ff::VkInstance>());
    assert_eq!(
        size_of::<vk::PhysicalDevice>(),
        size_of::<ff::VkPhysicalDevice>()
    );
    assert_eq!(size_of::<vk::Device>(), size_of::<ff::VkDevice>());
    assert_eq!(size_of::<vk::Image>(), size_of::<ff::VkImage>());
    assert_eq!(size_of::<vk::Semaphore>(), size_of::<ff::VkSemaphore>());
    assert_eq!(
        size_of::<vk::AccessFlags2>(),
        size_of::<ff::VkAccessFlagBits2>()
    );
    fn send_sync<T: Send + Sync>() {}
    send_sync::<VulkanDevice>();
    send_sync::<GpuFrame>();
    send_sync::<DecodedFrame>();
}

#[test]
fn integer_flag_frames_context_matches_every_bindgen_offset() {
    assert_eq!(
        size_of::<VulkanFramesContext>(),
        size_of::<ff::AVVulkanFramesContext>()
    );
    assert_eq!(
        align_of::<VulkanFramesContext>(),
        align_of::<ff::AVVulkanFramesContext>()
    );
    macro_rules! field {
        ($name:ident) => {
            assert_eq!(
                offset_of!(VulkanFramesContext, $name),
                offset_of!(ff::AVVulkanFramesContext, $name),
                stringify!($name)
            );
        };
    }
    field!(tiling);
    field!(usage);
    field!(create_pnext);
    field!(alloc_pnext);
    field!(flags);
    field!(img_flags);
    field!(format);
    field!(nb_layers);
    field!(lock_frame);
    field!(unlock_frame);
}

#[test]
fn bindgen_hw_context_layout_matches_system_c_headers() -> Result<()> {
    // Probe the installed FFmpeg header, including every field used for interop.
    // Prefer real Vulkan SDK headers; without an SDK use only frozen Vulkan ABI
    // types (also checked against ash above), never a copy of the FFmpeg structs.
    let dir = std::env::temp_dir().join(format!("lumipane-o5-abi-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("vulkan"))?;
    let source = dir.join("probe.c");
    let binary = dir.join("probe");
    std::fs::write(
        dir.join("vulkan/vulkan.h"),
        r#"
#include <stdint.h>
#include <stddef.h>
typedef struct VkInstance_T *VkInstance;
typedef struct VkPhysicalDevice_T *VkPhysicalDevice;
typedef struct VkDevice_T *VkDevice;
typedef uint64_t VkImage, VkDeviceMemory, VkSemaphore, VkAccessFlagBits2;
typedef uint32_t VkQueueFlagBits, VkImageCreateFlags, VkDeviceQueueCreateFlags;
typedef int VkFormat, VkImageTiling, VkImageLayout, VkVideoCodecOperationFlagBitsKHR;
typedef int VkImageUsageFlagBits, VkMemoryPropertyFlagBits;
typedef struct VkAllocationCallbacks VkAllocationCallbacks;
typedef void (*PFN_vkVoidFunction)(void);
typedef PFN_vkVoidFunction (*PFN_vkGetInstanceProcAddr)(VkInstance, const char *);
typedef struct VkPhysicalDeviceFeatures2 {
 int sType; void *pNext; uint32_t features[55];
} VkPhysicalDeviceFeatures2;
"#,
    )?;
    let mut code = String::from(
        "#include <stdio.h>\n#include <stddef.h>\n#include <libavutil/hwcontext.h>\n#include <libavutil/hwcontext_vulkan.h>\nint main(void) {\n",
    );
    let mut expected = Vec::new();
    macro_rules! layout {
        ($ty:ident; $($field:ident),* $(,)?) => {
            code.push_str(&format!("printf(\"%zu %zu \", sizeof({0}), _Alignof({0}));\n", stringify!($ty)));
            expected.extend([size_of::<ff::$ty>(), align_of::<ff::$ty>()]);
            $(
                code.push_str(&format!("printf(\"%zu \", offsetof({}, {}));\n", stringify!($ty), stringify!($field)));
                expected.push(offset_of!(ff::$ty, $field));
            )*
        };
    }
    layout!(AVHWDeviceContext; hwctx, free, user_opaque);
    layout!(AVHWFramesContext; hwctx, device_ctx, sw_format, width);
    layout!(AVVulkanDeviceQueueFamily; idx, num, flags, video_caps);
    layout!(AVVulkanDeviceContext; alloc, get_proc_addr, inst, phys_dev, act_dev,
        device_features, enabled_inst_extensions, nb_enabled_inst_extensions,
        enabled_dev_extensions, nb_enabled_dev_extensions, lock_queue, unlock_queue,
        qf, nb_qf, queue_flags);
    layout!(AVVulkanFramesContext; tiling, usage, create_pnext, alloc_pnext, flags,
        img_flags, format, nb_layers, lock_frame, unlock_frame);
    layout!(AVVkFrame; img, tiling, mem, size, flags, access, layout, sem, sem_value,
        offset, queue_family, internal);
    code.push_str("return 0; }\n");
    std::fs::write(&source, code)?;
    let build = std::process::Command::new("cc")
        .args(["-std=c11", "-o"])
        .arg(&binary)
        .arg(&source)
        .arg("-idirafter")
        .arg(&dir)
        .output()?;
    ensure!(
        build.status.success(),
        "C ABI probe failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let output = std::process::Command::new(&binary).output()?;
    ensure!(output.status.success(), "C ABI probe could not execute");
    let actual: Vec<usize> = String::from_utf8(output.stdout)?
        .split_whitespace()
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()?;
    std::fs::remove_dir_all(dir)?;
    assert_eq!(actual, expected);
    Ok(())
}

// A deterministic FFmpeg refcount/metadata fixture, without loading Vulkan.
struct MockPool {
    hw: VulkanFramesContext,
    fc: ff::AVHWFramesContext,
    image: ff::AVVkFrame,
    released: Arc<std::sync::atomic::AtomicBool>,
}
unsafe extern "C" fn mock_lock(_: *mut ff::AVHWFramesContext, _: *mut ff::AVVkFrame) {}
unsafe extern "C" fn release_pool(opaque: *mut std::ffi::c_void, _: *mut u8) {
    let pool = unsafe { Box::from_raw(opaque.cast::<MockPool>()) };
    pool.released
        .store(true, std::sync::atomic::Ordering::SeqCst);
}
fn mock_frame(multiplane: bool) -> (*mut ff::AVFrame, Arc<std::sync::atomic::AtomicBool>) {
    unsafe {
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut pool = Box::new(MockPool {
            hw: std::mem::zeroed(),
            fc: std::mem::zeroed(),
            image: std::mem::zeroed(),
            released: released.clone(),
        });
        pool.hw.format[0] = if multiplane {
            vk::Format::G8_B8R8_2PLANE_420_UNORM
        } else {
            vk::Format::R8_UNORM
        };
        pool.hw.lock_frame = Some(mock_lock);
        pool.hw.unlock_frame = Some(mock_lock);
        pool.fc.width = 128;
        pool.fc.height = 96;
        pool.fc.format = ff::AVPixelFormat::AV_PIX_FMT_VULKAN;
        pool.fc.sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        pool.fc.hwctx = ptr::from_mut(&mut pool.hw).cast();
        pool.image.img[0] = 100;
        pool.image.sem[0] = 200;
        pool.image.sem_value[0] = 3;
        pool.image.queue_family[0] = vk::QUEUE_FAMILY_IGNORED;
        if !multiplane {
            pool.hw.format[1] = vk::Format::R8G8_UNORM;
            pool.image.img[1] = 101;
            pool.image.sem[1] = 201;
            pool.image.sem_value[1] = 6;
            pool.image.queue_family[1] = vk::QUEUE_FAMILY_IGNORED;
        }
        let frame = ff::av_frame_alloc();
        (*frame).width = 120;
        (*frame).height = 90;
        (*frame).format = ff::AVPixelFormat::AV_PIX_FMT_VULKAN as i32;
        (*frame).data[0] = ptr::from_mut(&mut pool.image).cast();
        (*frame).buf[0] = ff::av_buffer_create(
            (*frame).data[0],
            size_of::<ff::AVVkFrame>(),
            Some(no_free),
            ptr::null_mut(),
            0,
        );
        (*frame).hw_frames_ctx = ff::av_buffer_create(
            ptr::from_mut(&mut pool.fc).cast(),
            size_of::<ff::AVHWFramesContext>(),
            Some(release_pool),
            Box::into_raw(pool).cast(),
            0,
        );
        (frame, released)
    }
}
unsafe extern "C" fn no_free(_: *mut std::ffi::c_void, _: *mut u8) {}

#[test]
fn retained_frame_metadata_and_views_survive_original_frame() {
    for multi in [true, false] {
        let (mut raw, released) = mock_frame(multi);
        let frame = unsafe { GpuFrame::retain(raw) }.unwrap();
        unsafe { ff::av_frame_free(&mut raw) };
        assert!(!released.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            (frame.width, frame.height, frame.tex_width, frame.tex_height),
            (120, 90, 128, 96)
        );
        assert_eq!(frame.planes[1].image_index, usize::from(!multi));
        assert_eq!(
            frame.planes[1].aspect,
            if multi {
                vk::ImageAspectFlags::PLANE_1
            } else {
                vk::ImageAspectFlags::COLOR
            }
        );
        {
            let mut guard = frame.lock();
            let mut states = guard.images();
            assert_eq!(states.len(), if multi { 1 } else { 2 });
            assert!(
                unsafe { guard.commit(&states) }.is_err(),
                "must increment timeline"
            );
            for state in &mut states {
                state.value += 1;
                state.layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                state.access = vk::AccessFlags2::SHADER_SAMPLED_READ;
            }
            unsafe { guard.commit(&states) }.unwrap();
            assert_eq!(guard.images(), states);
        }
        let clone = frame.clone();
        drop(frame);
        assert!(!released.load(std::sync::atomic::Ordering::SeqCst));
        drop(clone);
        assert!(released.load(std::sync::atomic::Ordering::SeqCst));
    }
}

/// Cache loader/function tables outside the per-frame benchmark interval.
pub(in super::super) struct TimelineWaiter {
    _entry: ash::Entry,
    _instance: ash::Instance,
    _device: VulkanDevice,
    raw: ash::Device,
}
impl TimelineWaiter {
    pub(in super::super) fn new(device: &VulkanDevice) -> Result<Self> {
        let entry = unsafe { ash::Entry::load()? };
        let instance = unsafe { ash::Instance::load(entry.static_fn(), device.instance()) };
        let raw = unsafe { ash::Device::load(instance.fp_v1_0(), device.device()) };
        Ok(Self {
            _entry: entry,
            _instance: instance,
            _device: device.clone(),
            raw,
        })
    }
    pub(in super::super) fn wait(&self, frame: &GpuFrame) -> Result<()> {
        let images = frame.lock().images();
        let semaphores: Vec<_> = images.iter().map(|s| s.semaphore).collect();
        let values: Vec<_> = images.iter().map(|s| s.value).collect();
        unsafe {
            self.raw.wait_semaphores(
                &vk::SemaphoreWaitInfo::default()
                    .semaphores(&semaphores)
                    .values(&values),
                u64::MAX,
            )?
        };
        Ok(())
    }
}

#[test]
#[ignore = "requires a real Vulkan Video HEVC GPU; optional MIRROR_BENCH_HEVC for a patterned no-B-frame stream"]
fn vulkan_decode_staging_matches_cpu_nv12() -> Result<()> {
    enable_ffmpeg_debug();
    let device = VulkanDevice::standalone()?;
    let mut gpu = Decoder::new_vulkan(device.clone())?;
    let mut cpu = Decoder::open(false)?;
    let bytes = std::env::var_os("MIRROR_BENCH_HEVC")
        .map(std::fs::read)
        .transpose()?
        .unwrap_or_else(|| include_bytes!("../test-data/pattern.hevc").to_vec());
    let packets = super::super::bench::access_units(bytes)?;
    let mut pictures = Vec::new();
    for (i, packet) in packets.iter().take(16).enumerate() {
        let reference = cpu
            .decode(packet)?
            .expect("immediate CPU frame (no B-frames)");
        let picture = gpu
            .decode_frame(packet)?
            .expect("immediate Vulkan frame (no B-frames)");
        let DecodedFrame::Vulkan(frame) = picture else {
            panic!("Vulkan fell back to CPU at AU {i}")
        };
        pictures.push((frame, reference));
    }
    ensure!(!pictures.is_empty(), "no access units decoded");
    drop(gpu); // AVFrame must keep the entire Vulkan device/frame pool alive.
    for (i, (frame, reference)) in pictures.iter().enumerate() {
        diagnostic(format_args!(
            "staging readback: AU {i}, {}x{}",
            frame.width, frame.height
        ));
        let (y, uv) = readback(&device, frame)?;
        assert_eq!(
            (frame.width, frame.height),
            (reference.width, reference.height)
        );
        for (name, actual, expected) in [
            ("Y", y.as_slice(), &*reference.y),
            ("UV", uv.as_slice(), &*reference.uv),
        ] {
            assert_eq!(actual.len(), expected.len());
            let max = actual
                .iter()
                .zip(expected)
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap();
            ensure!(
                max <= 2,
                "AU {i} {name}: Vulkan/CPU maximum error {max} > 2"
            );
        }
    }
    diagnostic(format_args!(
        "decoded and compared {} Vulkan frames after decoder drop",
        pictures.len()
    ));
    Ok(())
}

#[path = "vulkan_readback.rs"]
mod staging;
use staging::readback;

#[test]
#[ignore = "requires real Vulkan Video HEVC GPU; wraps an FFmpeg-owned device as an external device"]
fn vulkan_external_device_keeps_owner_until_last_frame() -> Result<()> {
    enable_ffmpeg_debug();
    let source = VulkanDevice::standalone()?;
    let owner = Arc::new(source.clone());
    let weak = Arc::downgrade(&owner);
    let hw = source.hw();
    let names = |base: *const *const std::ffi::c_char, count: i32| -> Vec<CString> {
        (0..count as usize)
            .map(|i| unsafe { std::ffi::CStr::from_ptr(*base.add(i)).to_owned() })
            .collect()
    };
    let config = ExternalDevice {
        get_proc_addr: unsafe {
            std::mem::transmute::<
                unsafe extern "C" fn(
                    ff::VkInstance,
                    *const std::ffi::c_char,
                ) -> ff::PFN_vkVoidFunction,
                vk::PFN_vkGetInstanceProcAddr,
            >(hw.get_proc_addr.expect("FFmpeg Vulkan loader"))
        },
        instance: source.instance(),
        physical_device: source.physical_device(),
        device: source.device(),
        features: unsafe {
            ptr::read(
                ptr::from_ref(&hw.device_features).cast::<vk::PhysicalDeviceFeatures2<'static>>(),
            )
        },
        instance_extensions: names(hw.enabled_inst_extensions, hw.nb_enabled_inst_extensions),
        device_extensions: names(hw.enabled_dev_extensions, hw.nb_enabled_dev_extensions),
        queues: source.queue_families(),
        queue_flags: vk::DeviceQueueCreateFlags::from_raw(hw.queue_flags),
        lock_queue: None,
        unlock_queue: None,
    };
    // Only the wrapper submits to these queues. The source is an idle owner;
    // its feature chain and handles remain valid through the retained Arc.
    let external = unsafe { VulkanDevice::from_raw(config, owner.clone()) }?;
    assert_eq!(external.device(), source.device());
    let mut decoder = Decoder::new_vulkan(external.clone())?;
    let DecodedFrame::Vulkan(frame) = decoder
        .decode_frame(
            &super::super::bench::access_units(
                include_bytes!("../test-data/pattern.hevc").to_vec(),
            )?[0],
        )?
        .expect("immediate frame")
    else {
        panic!("external Vulkan fell back")
    };
    let _ = readback(&external, &frame)?;
    assert_eq!(frame.device(), source.device());
    drop(decoder);
    drop(external);
    drop(source);
    drop(owner);
    assert!(
        weak.upgrade().is_some(),
        "AVFrame must retain external owner after decoder/device drop"
    );
    drop(frame);
    assert!(
        weak.upgrade().is_none(),
        "last AVFrame must release external owner"
    );
    Ok(())
}

#[test]
fn bundled_pattern_exercises_luma_and_chroma_in_cpu_reference() -> Result<()> {
    // testsrc2 320x240, libx265 Main 8-bit, CRF 18, 4 frames, keyint=4/bframes=0.
    // RTX 5070 Ti reports minCodedExtent=144x144. Smaller 128x96/64x64
    // fixtures fail hwaccel setup even when the device is configured correctly.
    // A coloured fixture detects plane/aspect/stride mistakes hidden by black.
    let mut decoder = Decoder::open(false)?;
    let packets =
        super::super::bench::access_units(include_bytes!("../test-data/pattern.hevc").to_vec())?;
    assert_eq!(packets.len(), 4);
    for packet in packets {
        let picture = decoder.decode(&packet)?.expect("pattern frame");
        assert_eq!((picture.width, picture.height), (320, 240));
        assert!(picture.y.iter().max().unwrap() - picture.y.iter().min().unwrap() > 100);
        assert!(picture.uv.iter().max().unwrap() - picture.uv.iter().min().unwrap() > 100);
    }
    Ok(())
}
