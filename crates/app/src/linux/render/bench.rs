//! Separately measures the wgpu part, since video deliberately has no wgpu dependency.
use super::*;
use std::time::{Duration, Instant};

#[test]
#[ignore = "real Vulkan GPU upload benchmark; see docs/wiki/Linux.md#performance--benchmarks"]
fn benchmark_nv12_upload() -> Result<()> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))?;
    let info = adapter.get_info();
    eprintln!(
        "upload adapter: {} ({:?}, {:?})",
        info.name, info.device_type, info.backend
    );
    if let Ok(expected) = std::env::var("MIRROR_BENCH_ADAPTER") {
        anyhow::ensure!(
            info.name.to_lowercase().contains(&expected.to_lowercase()),
            "expected adapter containing {expected}, got {}",
            info.name
        );
    }
    let (d, q) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let (width, height) = (1290u32, 2796u32);
    let stride = width.next_multiple_of(64);
    let y = vec![128; (stride * height) as usize];
    let uv = vec![128; (stride * height.div_ceil(2)) as usize];
    let planes = Planes {
        y: texture(&d, width, height, wgpu::TextureFormat::R8Unorm),
        uv: texture(
            &d,
            width.div_ceil(2),
            height.div_ceil(2),
            wgpu::TextureFormat::Rg8Unorm,
        ),
    };
    let mut enqueue = Vec::new();
    let mut complete = Vec::new();
    for i in 0..210 {
        let start = Instant::now();
        upload(&q, &planes.y, &y, stride);
        upload(&q, &planes.uv, &uv, stride);
        let queued = start.elapsed();
        let index = q.submit([]);
        // Deliberately serialized: completion cost is a diagnostic upper bound,
        // production submits without a CPU wait and also renders/presents.
        d.poll(wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: None,
        })?;
        if i >= 30 {
            enqueue.push(queued);
            complete.push(start.elapsed());
        }
    }
    let report = |name: &str, samples: &[Duration]| {
        let mut us: Vec<_> = samples.iter().map(|d| d.as_secs_f64() * 1e6).collect();
        us.sort_by(f64::total_cmp);
        eprintln!(
            "{name}: n={} mean={:.2} p50={:.2} p95={:.2} p99={:.2} us/frame",
            us.len(),
            us.iter().sum::<f64>() / us.len() as f64,
            us[us.len() / 2],
            us[(us.len() * 95).div_ceil(100) - 1],
            us[(us.len() * 99).div_ceil(100) - 1]
        );
    };
    eprintln!("NV12 {width}x{height}, stride {stride}, 30 warmup + 180 measured frames");
    report("write_texture Y+UV enqueue (CPU)", &enqueue);
    report(
        "write+submit+GPU-complete (serialized wall time)",
        &complete,
    );
    Ok(())
}
