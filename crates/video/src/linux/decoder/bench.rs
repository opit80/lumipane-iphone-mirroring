//! Hardware benchmark instructions: [Linux wiki](../../../../../docs/wiki/Linux.md#performance--benchmarks).
use super::*;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Timings {
    pub decode: Duration,
    pub transfer: Duration,
    pub prepare: Duration,
    pub path: &'static str,
}

/// Reference for the former per-frame allocations/copies, benchmark-only.
pub(super) fn legacy_planes(f: &ff::AVFrame) -> Result<(CpuPlane, CpuPlane)> {
    let (w, h) = (f.width as usize, f.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut y = vec![0; w * h];
    let mut uv = vec![0; cw * ch * 2];
    unsafe {
        copy_plane(&mut y, w, h, f.data[0], f.linesize[0])?;
        if f.format == ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32 {
            copy_plane(&mut uv, cw * 2, ch, f.data[1], f.linesize[1])?;
        } else {
            ensure!(
                f.format == ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32
                    || f.format == ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32,
                "legacy benchmark requires 8-bit 4:2:0"
            );
            let mut u = vec![0; cw * ch];
            let mut v = vec![0; cw * ch];
            copy_plane(&mut u, cw, ch, f.data[1], f.linesize[1])?;
            copy_plane(&mut v, cw, ch, f.data[2], f.linesize[2])?;
            for ((dst, u), v) in uv.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
                dst.copy_from_slice(&[u, v]);
            }
        }
    }
    Ok((CpuPlane::owned(y, w, h), CpuPlane::owned(uv, cw * 2, ch)))
}

struct Parser {
    parser: *mut ff::AVCodecParserContext,
    ctx: *mut ff::AVCodecContext,
}
impl Drop for Parser {
    fn drop(&mut self) {
        unsafe {
            ff::av_parser_close(self.parser);
            ff::avcodec_free_context(&mut self.ctx);
        }
    }
}
pub(super) fn access_units(mut input: Vec<u8>) -> Result<Vec<Vec<u8>>> {
    ensure!(
        input.len() <= i32::MAX as usize,
        "benchmark input too large"
    );
    let len = input.len();
    input.resize(len + ff::AV_INPUT_BUFFER_PADDING_SIZE as usize, 0);
    unsafe {
        let p = Parser {
            parser: ff::av_parser_init(ff::AVCodecID::AV_CODEC_ID_HEVC),
            ctx: ff::avcodec_alloc_context3(ptr::null()),
        };
        ensure!(
            !p.parser.is_null() && !p.ctx.is_null(),
            "parser allocation failed"
        );
        let mut offset = 0;
        let mut packets = Vec::new();
        loop {
            let mut data = ptr::null_mut();
            let mut size = 0;
            let consumed = ff::av_parser_parse2(
                p.parser,
                p.ctx,
                &mut data,
                &mut size,
                if offset == len {
                    ptr::null()
                } else {
                    input.as_ptr().add(offset)
                },
                (len - offset) as i32,
                ff::AV_NOPTS_VALUE,
                ff::AV_NOPTS_VALUE,
                -1,
            );
            ensure!(consumed >= 0, "av_parser_parse2 = {consumed}");
            if size > 0 {
                packets.push(std::slice::from_raw_parts(data, size as usize).to_vec());
            }
            if offset == len {
                break;
            }
            ensure!(consumed > 0 || size > 0, "HEVC parser made no progress");
            offset += consumed as usize;
        }
        Ok(packets)
    }
}

fn report(label: &str, samples: &[Duration]) {
    let mut us: Vec<_> = samples.iter().map(|d| d.as_secs_f64() * 1e6).collect();
    us.sort_by(f64::total_cmp);
    let percentile = |p: usize| us[((us.len() * p).div_ceil(100) - 1).min(us.len() - 1)];
    eprintln!(
        "{label}: n={} mean={:.2} p50={:.2} p95={:.2} p99={:.2} us/frame",
        us.len(),
        us.iter().sum::<f64>() / us.len() as f64,
        percentile(50),
        percentile(95),
        percentile(99)
    );
}

#[test]
#[ignore = "real GPU benchmark; set MIRROR_BENCH_HEVC (see docs/wiki/Linux.md#performance--benchmarks)"]
fn benchmark_hevc_pipeline() -> Result<()> {
    let Some(path) = std::env::var_os("MIRROR_BENCH_HEVC") else {
        eprintln!("SKIP: MIRROR_BENCH_HEVC is unset");
        return Ok(());
    };
    let packets = access_units(std::fs::read(path)?)?;
    let warmup: usize = std::env::var("MIRROR_BENCH_WARMUP")
        .unwrap_or_else(|_| "30".into())
        .parse()?;
    ensure!(
        packets.len() > warmup,
        "need more access units than warmup ({warmup})"
    );
    let expected = std::env::var("MIRROR_BENCH_EXPECT").ok();
    let vulkan = if expected.as_deref() == Some("vulkan")
        || std::env::var("MIRROR_DECODE").is_ok_and(|s| s.eq_ignore_ascii_case("vulkan"))
    {
        vulkan::tests::enable_ffmpeg_debug();
        Some(VulkanDevice::standalone()?)
    } else {
        None
    };
    let mut d = if let Some(device) = &vulkan {
        Decoder::new_vulkan(device.clone())?
    } else {
        Decoder::new(&DecodeDevice::default(), Arc::default())?
    };
    let timeline = vulkan
        .as_ref()
        .map(vulkan::tests::TimelineWaiter::new)
        .transpose()?;
    d.bench_legacy = std::env::var("MIRROR_BENCH_COPY").is_ok_and(|v| v == "legacy");
    let mut decode = Vec::new();
    let mut transfer = Vec::new();
    let mut prepare = Vec::new();
    let mut total = Vec::new();
    let mut paths = BTreeMap::new();
    ensure!(
        !(vulkan.is_some() && d.bench_legacy),
        "legacy copy benchmark is CPU-only"
    );
    let mut completion = Vec::new();
    // Keep a previous picture alive, as FrameSlot/presentation do in production.
    let mut previous = None;
    for (i, au) in packets.iter().enumerate() {
        let start = Instant::now();
        let pic = d
            .decode_frame(au)?
            .ok_or_else(|| anyhow::anyhow!("AU {i} delayed: use a no-B-frame stream"))?;
        let ready_start = Instant::now();
        match &pic {
            DecodedFrame::Cpu(pic) => {
                std::hint::black_box((pic.y.upload(), pic.uv.upload()));
            }
            DecodedFrame::Vulkan(frame) => {
                timeline.as_ref().unwrap().wait(frame)?;
            }
        }
        let ready = ready_start.elapsed();
        let elapsed = start.elapsed();
        if let Some(expected) = &expected {
            ensure!(
                d.timings.path == expected,
                "expected {expected}, actual output {} at AU {i}",
                d.timings.path
            );
        }
        if i == 0 {
            match &pic {
                DecodedFrame::Cpu(pic) => eprintln!(
                    "first frame: {}x{}, Y/UV strides={}/{}, {:.2} ms (excluded from steady-state)",
                    pic.width,
                    pic.height,
                    pic.y.upload().1,
                    pic.uv.upload().1,
                    elapsed.as_secs_f64() * 1e3
                ),
                DecodedFrame::Vulkan(pic) => eprintln!(
                    "first Vulkan frame: {}x{} (allocated {}x{}), {:?}, {:.2} ms (excluded from steady-state)",
                    pic.width,
                    pic.height,
                    pic.tex_width,
                    pic.tex_height,
                    pic.planes,
                    elapsed.as_secs_f64() * 1e3
                ),
            }
        }
        if i >= warmup {
            *paths.entry(d.timings.path).or_insert(0usize) += 1;
            decode.push(d.timings.decode);
            transfer.push(d.timings.transfer);
            prepare.push(d.timings.prepare);
            total.push(elapsed);
            completion.push(ready);
        }
        previous = Some(pic);
    }
    std::hint::black_box(previous);
    eprintln!(
        "HEVC paths (actual output): {paths:?}; copy={}",
        if d.bench_legacy { "legacy" } else { "retained" }
    );
    report("send+receive (CPU API wall time)", &decode);
    report("download/retain (includes deferred GPU work)", &transfer);
    report("plane preparation/copy", &prepare);
    if vulkan.is_some() {
        report("timeline wait (deferred GPU completion)", &completion);
        report("decode->GPU complete total (no download/upload)", &total);
    } else {
        report("decode->CPU picture total", &total);
    }
    eprintln!(
        "wgpu upload: run app's benchmark_nv12_upload separately; video has no wgpu dependency"
    );
    Ok(())
}

#[test]
fn parser_emits_last_access_unit_without_a_trailing_start_code() {
    let packets = access_units(include_bytes!("../test-data/black.hevc").to_vec()).unwrap();
    assert_eq!(packets.len(), 1);
    let mut d = Decoder::open(false).unwrap();
    assert!(d.decode(&packets[0]).unwrap().is_some());
}
