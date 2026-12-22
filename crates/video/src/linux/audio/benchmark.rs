//! Real-output A/B probe. Each invocation inherits the desktop's host/device
//! routing and server quantum; it never changes PipeWire's global settings.
use super::*;

fn values(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.into())
}

#[test]
#[ignore = "requires real ALSA/PipeWire output; compares default/480/256 periods and f32/i16 with quiet tones"]
fn cpal_output_latency_matrix() {
    // Start a fresh process with the same hints as the app. Environment writes
    // in a running test harness would race with CPAL/ALSA and other tests.
    if std::env::var_os("MIRROR_AUDIO_BENCH_CHILD").is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "audio::output::benchmark::cpal_output_latency_matrix",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("MIRROR_AUDIO_BENCH_CHILD", "1");
        for (key, value) in super::super::LATENCY_HINTS {
            if std::env::var_os(key).is_none() {
                child.env(key, value);
            }
        }
        assert!(child.status().unwrap().success());
        return;
    }

    eprintln!(
        "CPAL hosts={:?}, default_host={}, PIPEWIRE_LATENCY={:?}, PIPEWIRE_QUANTUM={:?}, PULSE_LATENCY_MSEC={:?}; server hints are not measurements; inspect pw-top QUANT/RATE too",
        cpal::available_hosts(),
        cpal::default_host().id().name(),
        std::env::var_os("PIPEWIRE_LATENCY"),
        std::env::var_os("PIPEWIRE_QUANTUM"),
        std::env::var_os("PULSE_LATENCY_MSEC")
    );
    let periods = match values("MIRROR_AUDIO_BENCH_PERIOD", "all").as_str() {
        "all" => vec![Some(480), Some(256), None],
        "480" => vec![Some(480)],
        "256" => vec![Some(256)],
        "default" => vec![None],
        other => panic!("invalid MIRROR_AUDIO_BENCH_PERIOD: {other}"),
    };
    let formats = match values("MIRROR_AUDIO_BENCH_FORMAT", "all").as_str() {
        "all" => vec![Some(SampleFormat::F32), Some(SampleFormat::I16)],
        "auto" => vec![None],
        "f32" => vec![Some(SampleFormat::F32)],
        "i16" => vec![Some(SampleFormat::I16)],
        other => panic!("invalid MIRROR_AUDIO_BENCH_FORMAT: {other}"),
    };
    let seconds: u64 = values("MIRROR_AUDIO_BENCH_SECONDS", "6").parse().unwrap();
    assert!(
        (3..=60).contains(&seconds),
        "bench duration must be 3..=60 s per case"
    );
    let mut measured = 0;
    for format in formats {
        for &period_frames in &periods {
            let request = OutputRequest {
                period_frames,
                format,
            };
            match CpalOut::open(Arc::default(), request) {
                Ok(output) => {
                    measure(output, request, seconds);
                    measured += 1;
                }
                Err(error) => {
                    eprintln!("UNAVAILABLE period={period_frames:?} format={format:?}: {error:#}");
                    // Explicit single-case probes must fail on missing devices,
                    // permissions, formats, etc. A matrix may omit unsupported PCM.
                    assert!(
                        periods.len() > 1 || values("MIRROR_AUDIO_BENCH_FORMAT", "all") == "all"
                    );
                }
            }
        }
    }
    assert!(measured > 0, "no real-output case could be measured");
}

fn measure(output: CpalOut, request: OutputRequest, seconds: u64) {
    let mut phase = 0usize;
    let mut pcm = VecDeque::with_capacity(RATE * CH);
    let start = Instant::now();
    let until = start + Duration::from_secs(seconds);
    while Instant::now() < until {
        output.check().unwrap();
        let frames = output.free().unwrap();
        pcm.extend((0..frames).flat_map(|_| {
            let value = (phase as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.02;
            phase = (phase + 1) % RATE;
            [value; CH]
        }));
        output.write(&mut pcm, frames).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    output.check().unwrap();
    let moving_mean = output.stream_latency_us();
    let host_buffer = output.device_buffer_us();
    let queue = output.queue.clone();
    drop(output); // Finish callbacks before reading the diagnostic samples.
    use std::sync::atomic::Ordering::Acquire;
    let (samples, count) = &queue.latency_samples;
    let count = count.load(Acquire);
    assert!(count > 32, "need multiple real output callbacks");
    assert!(
        count < samples.len(),
        "diagnostic sample storage overflowed; shorten the probe"
    );
    let warmup = 32.min(count / 5);
    let samples = &samples[warmup..count];
    let distribution = |field: fn(&CallbackSample) -> &AtomicU64| {
        let mut values: Vec<_> = samples.iter().map(|s| field(s).load(Relaxed)).collect();
        values.sort_unstable();
        [
            values[0],
            values[(values.len() - 1) / 2],
            values[(values.len() - 1) * 95 / 100],
            values[(values.len() - 1) * 99 / 100],
            values[values.len() - 1],
        ]
    };
    let delay = distribution(|s| &s.delay_us);
    eprintln!(
        "CPAL_RESULT period_source_frames={:?} format={:?} seconds={seconds} callbacks={count} warmup={warmup} distribution=min/p50/p95/p99/max playback_minus_callback_us={delay:?} callback_frames={:?} callback_interval_us={:?} moving_mean_us={moving_mean} host_buffer_estimate_us={host_buffer} source_underruns={} host_xruns={} invalid_timestamps={}",
        request.period_frames,
        request.format,
        distribution(|s| &s.frames),
        distribution(|s| &s.interval_us),
        queue.source_underruns.load(Relaxed),
        queue.host_xruns.load(Relaxed),
        queue.invalid_timestamps.load(Relaxed)
    );
    assert!(
        delay[4] > 0,
        "backend must supply a measurable playback delay"
    );
    assert_eq!(
        queue.invalid_timestamps.load(Relaxed),
        0,
        "playback timestamp preceded callback"
    );
    // Underruns/xruns are comparison results, not hidden by a failing assertion.
    // Callback timestamps estimate host latency; they do not measure DAC-to-ear
    // delay, Bluetooth buffering or phone-to-speaker A/V synchronization.
}
