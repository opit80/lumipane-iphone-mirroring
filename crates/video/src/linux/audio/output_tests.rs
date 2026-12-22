use super::*;

fn queue(samples: impl IntoIterator<Item = f32>) -> Converter {
    let queue = Arc::new(OutputQueue::new());
    let mut samples: VecDeque<_> = samples.into_iter().collect();
    let frames = samples.len() / CH;
    queue.samples.write(&mut samples, frames);
    Converter {
        queue,
        phase: 0,
        active: false,
        latency: StreamLatency::default(),
    }
}

#[test]
fn callback_period_is_small_and_within_device_limits() {
    let config = |rate, buffer| SupportedStreamConfig::new(2, rate, buffer, SampleFormat::F32);
    assert_eq!(
        callback_size(&config(48_000, SupportedBufferSize::Unknown), Some(256)),
        BufferSize::Fixed(256)
    );
    assert_eq!(
        callback_size(
            &config(
                44_100,
                SupportedBufferSize::Range {
                    min: 512,
                    max: 2048
                }
            ),
            Some(256)
        ),
        BufferSize::Fixed(512)
    );
    assert_eq!(
        callback_size(
            &config(96_000, SupportedBufferSize::Range { min: 64, max: 256 }),
            Some(256)
        ),
        BufferSize::Fixed(256)
    );
    assert_eq!(
        callback_size(&config(96_000, SupportedBufferSize::Unknown), Some(256)),
        BufferSize::Fixed(512),
        "period duration must survive sample-rate conversion"
    );
    assert_eq!(
        callback_size(&config(48_000, SupportedBufferSize::Unknown), None),
        BufferSize::Default
    );
}

#[test]
fn fallback_and_pcm_order_keep_native_stereo_float_then_i16() {
    assert_eq!(
        buffer_attempts(BufferSize::Default),
        [Some(BufferSize::Default), None]
    );
    assert_eq!(
        buffer_attempts(BufferSize::Fixed(256)),
        [Some(BufferSize::Fixed(256)), Some(BufferSize::Default)]
    );
    let config =
        |rate, format| SupportedStreamConfig::new(2, rate, SupportedBufferSize::Unknown, format);
    let mut configs = [
        config(44_100, SampleFormat::F32),
        config(48_000, SampleFormat::I16),
        config(48_000, SampleFormat::F32),
    ];
    configs.sort_by_key(config_rank);
    assert_eq!(configs[0].sample_format(), SampleFormat::F32);
    assert_eq!(configs[1].sample_format(), SampleFormat::I16);
    assert_eq!(configs[2].sample_rate(), 44_100);
}

#[test]
fn resampling_preserves_timeline_across_callbacks() {
    for rate in [44_100, 48_000, 96_000] {
        let samples: Vec<_> = (0..4800)
            .flat_map(|i| [i as f32 * 0.0001, -(i as f32) * 0.0001])
            .collect();
        let mut continuous = queue(samples.clone());
        let count = rate as usize / 10;
        let expected: Vec<_> = (0..count).map(|_| continuous.next(rate).unwrap()).collect();
        let position = 100.0 * RATE as f32 / rate as f32 * 0.0001;
        assert!((expected[100][0] - position).abs() < 1e-6);
        assert_eq!(expected[100][0], -expected[100][1]);
        assert!(continuous.next(rate).is_none());
        assert!(continuous.queue.samples.len() == 0);

        let mut chunked = queue(samples);
        let now = Instant::now();
        let mut actual = Vec::new();
        let mut left = count;
        while left > 0 {
            let frames = left.min(137);
            let mut data = vec![0.0f32; frames * CH];
            chunked.render(&mut data, CH, rate, false, now, Duration::ZERO);
            actual.extend_from_slice(data.as_chunks::<CH>().0);
            left -= frames;
        }
        assert_eq!(
            actual, expected,
            "callback boundaries must not reset resampler phase"
        );
    }
}

#[test]
fn native_rate_keeps_stereo_and_routes_front_channels() {
    let now = Instant::now();
    let mut stereo = queue([0.25, -0.5, 0.75, -0.25]);
    let mut data = [0.0f32; 4];
    stereo.render(&mut data, 2, 48_000, false, now, Duration::ZERO);
    assert_eq!(data, [0.25, -0.5, 0.75, -0.25]);

    let mut mono = queue([0.25, -0.5]);
    let mut data = [0.0f32; 1];
    mono.render(&mut data, 1, 48_000, false, now, Duration::ZERO);
    assert_eq!(data, [-0.125]);

    let mut surround = queue([0.25, -0.5]);
    let mut data = [0.0f32; 6];
    surround.render(&mut data, 6, 48_000, false, now, Duration::ZERO);
    assert_eq!(data, [0.25, -0.5, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn integer_output_clips_and_uses_unsigned_silence() {
    let now = Instant::now();
    let mut signed = queue([-2.0, 2.0, f32::NAN, f32::INFINITY]);
    let mut data = [0i16; 4];
    signed.render(&mut data, CH, 48_000, false, now, Duration::ZERO);
    assert_eq!(data, [i16::MIN, i16::MAX, 0, 0]);
    let mut unsigned = queue([0.0, 0.0]);
    let mut data = [0u16; 2];
    unsigned.render(&mut data, CH, 48_000, false, now, Duration::ZERO);
    assert_eq!(data, [32768; 2]);
}

#[test]
fn mute_consumes_audio_and_underrun_is_one_event() {
    let now = Instant::now();
    let mut output = queue([0.25, -0.5, 0.75, -0.25]);
    let mut data = [0.0f32; 2];
    output.render(&mut data, CH, 48_000, true, now, Duration::ZERO);
    assert_eq!(data, [0.0; 2]);
    output.render(&mut data, CH, 48_000, false, now, Duration::ZERO);
    assert_eq!(
        data,
        [0.75, -0.25],
        "unmute must continue at the current position"
    );
    data.fill(0.0);
    output.render(&mut data, CH, 48_000, false, now, Duration::ZERO);
    assert_eq!(data, [0.0; 2]);
    assert!(output.queue.underrun.swap(false, Relaxed));
    assert_eq!(output.queue.source_underruns.load(Relaxed), 1);
    output.render(&mut data, CH, 48_000, false, now, Duration::ZERO);
    assert!(
        !output.queue.underrun.load(Relaxed),
        "idle silence must not repeatedly count as underruns"
    );
    assert_eq!(output.queue.source_underruns.load(Relaxed), 1);
    let mut refill = VecDeque::from([0.5, -0.5]);
    output.queue.samples.write(&mut refill, 1);
    output.render(&mut data, CH, 48_000, false, now, Duration::ZERO);
    output.render(&mut data, CH, 48_000, false, now, Duration::ZERO);
    assert_eq!(output.queue.source_underruns.load(Relaxed), 2);
}

#[test]
fn linux_audio_video_estimate_uses_app_epoch_and_includes_host_delay_once() {
    use super::super::{AudioLatency, VideoLatency, latency_snapshot};
    let mut output = queue(std::iter::repeat_n(0.25, 960 * CH));
    let now = Instant::now();
    let mut data = [0.0f32; 480 * CH];
    output.render(&mut data, CH, 48_000, false, now, Duration::from_millis(10));
    // A large app epoch is deliberately unrelated to the output's local epoch.
    let app_us = 987_654_321;
    let a = AudioLatency {
        at_us: app_us,
        buffer_us: 30_000,
        padding_us: output.queue.padding(now) as u64 * 1_000_000 / RATE as u64,
        device_buffer_us: output.queue.device_buffer_us.load(Relaxed),
        stream_latency_us: output.queue.stream_latency_us.load(Relaxed),
        queue_us: 5_000,
        playing: true,
    };
    let v = VideoLatency {
        at_us: app_us,
        delay_us: 45_000,
        scanout: true,
    };
    assert_eq!(a.padding_us, 30_000); // 10 ms FIFO + 10 ms host + 10 ms emitted audio.
    let snapshot = latency_snapshot(Some(a), Some(v), app_us);
    assert_eq!(snapshot.audio_minus_video_us, Some(20_000));
    assert!(
        latency_snapshot(Some(a), Some(v), app_us + 2_000_001)
            .audio_minus_video_us
            .is_none()
    );
}

#[test]
fn padding_includes_device_audio_and_expires() {
    let mut output = queue(std::iter::repeat_n(0.25, 960 * CH));
    let now = Instant::now();
    let mut data = [0.0f32; 480 * CH];
    output.render(&mut data, CH, 48_000, false, now, Duration::from_millis(10));
    assert_eq!(output.queue.device_buffer_us.load(Relaxed), 20_000);
    assert_eq!(output.queue.stream_latency_us.load(Relaxed), 10_000);
    assert_eq!(output.queue.padding(now), output.queue.samples.len() + 960);
    assert_eq!(
        output.queue.padding(now + Duration::from_millis(30)),
        output.queue.samples.len()
    );
}

#[test]
fn stream_latency_tracks_every_callback_with_a_bounded_moving_window() {
    let mut estimate = StreamLatency::default();
    assert_eq!(estimate.observe(Duration::from_millis(20)), 20_000);
    assert_eq!(estimate.observe(Duration::from_millis(40)), 30_000);
    for _ in 0..32 {
        estimate.observe(Duration::from_millis(10));
    }
    assert_eq!(estimate.observe(Duration::from_millis(10)), 10_000);
    assert_eq!(
        estimate.observe(Duration::ZERO),
        9687,
        "zero delay is valid"
    );
}

#[test]
fn host_latency_does_not_block_writes_or_retain_emitted_source_frames() {
    let mut output = queue(std::iter::repeat_n(0.25, 480 * CH));
    let now = Instant::now();
    let mut data = [0.0f32; 480 * CH];
    output.render(&mut data, CH, 48_000, false, now, Duration::from_millis(80));
    assert_eq!(
        output.queue.samples.len(),
        0,
        "callback consumed exactly 10 ms"
    );
    assert_eq!(output.queue.padding(now), 90 * MS);
    assert_eq!(
        output.queue.free(),
        40 * MS,
        "host delay must not starve the FIFO"
    );
    assert!(
        !output.queue.underrun.load(Relaxed),
        "a full callback is not an underrun"
    );
    output.render(&mut data, CH, 48_000, false, now, Duration::from_millis(80));
    assert!(output.queue.underrun.swap(false, Relaxed));
    output.render(&mut data, CH, 48_000, false, now, Duration::from_millis(80));
    assert!(!output.queue.underrun.load(Relaxed));
    assert_eq!(output.queue.padding(now + Duration::from_millis(100)), 0);
}

#[test]
fn large_host_period_expands_the_bounded_queue() {
    let mut output = queue([]);
    let mut data = vec![0.0f32; 4800 * CH];
    output.render(&mut data, CH, 48_000, false, Instant::now(), Duration::ZERO);
    assert_eq!(
        output.queue.limit.load(Relaxed),
        9600,
        "two actual periods when ALSA ignores the request"
    );
    assert!(!output.queue.underrun.load(Relaxed));
}

#[test]
#[ignore = "requires a real default ALSA/PipeWire output; plays a short quiet tone"]
fn cpal_default_output_smoke() {
    // Apply hints in the child's environment without mutating a running
    // test harness's process environment. User overrides survive, allowing
    // separate fresh-process A/B runs with e.g. 480/48000 vs 2048/48000.
    if std::env::var_os("MIRROR_AUDIO_SMOKE_CHILD").is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "audio::output::tests::cpal_default_output_smoke",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("MIRROR_AUDIO_SMOKE_CHILD", "1");
        for (key, value) in super::super::LATENCY_HINTS {
            if std::env::var_os(key).is_none() {
                child.env(key, value);
            }
        }
        assert!(child.status().unwrap().success());
        return;
    }
    eprintln!(
        "CPAL latency hints: PIPEWIRE_LATENCY={:?}, PULSE_LATENCY_MSEC={:?}",
        std::env::var_os("PIPEWIRE_LATENCY"),
        std::env::var_os("PULSE_LATENCY_MSEC")
    );
    let output = CpalOut::new(Arc::default()).unwrap();
    let mut phase = 0usize;
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        output.check().unwrap();
        let frames = output.free().unwrap();
        let mut pcm: VecDeque<f32> = (0..frames)
            .flat_map(|_| {
                let sample =
                    (phase as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.02;
                phase += 1;
                [sample; CH]
            })
            .collect();
        output.write(&mut pcm, frames).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        output.device_buffer_us() > 0,
        "must have received output callbacks"
    );
    output.check().unwrap();
    use std::sync::atomic::Ordering::Acquire;
    let (samples, count) = &output.queue.latency_samples;
    let count = count.load(Acquire);
    assert!(count > 2, "need multiple real output callbacks");
    assert!(
        count < samples.len(),
        "diagnostic sample storage must not overflow"
    );
    // Discard startup/prepared callbacks; retain one raw value per callback.
    let warmup = 32.min(count / 5);
    let mut delays: Vec<_> = samples[warmup..count]
        .iter()
        .map(|v| v.delay_us.load(Relaxed))
        .collect();
    delays.sort_unstable();
    let percentile = |p: usize| delays[(delays.len() - 1) * p / 100];
    let mean = delays.iter().sum::<u64>() / delays.len() as u64;
    eprintln!(
        "CPAL playback-callback latency (us): callbacks={count}, warmup={warmup}, min={}, p50={}, p95={}, p99={}, max={}, mean={mean}, moving_mean={}, host_buffer_estimate={}",
        delays[0],
        percentile(50),
        percentile(95),
        percentile(99),
        delays[delays.len() - 1],
        output.stream_latency_us(),
        output.device_buffer_us()
    );
    assert!(
        delays[delays.len() - 1] > 0,
        "backend must supply a measurable playback delay"
    );
}
