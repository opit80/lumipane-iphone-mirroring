//! Bounded stereo source queue and device-format conversion for CPAL callbacks.
//! No decoding, allocation, logging or blocking locks on the callback thread.
use super::{AudioState, CH, MS, RATE, queue::StereoQueue};
use anyhow::{Result, bail};
use cpal::{
    BufferSize, Device, DeviceId, FromSample, SampleFormat, SizedSample, StreamConfig,
    SupportedBufferSize, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(super) struct CpalOut {
    // Drop the callback before its shared queue and notification receiver.
    _stream: cpal::Stream,
    host: cpal::Host,
    device: DeviceId,
    queue: Arc<OutputQueue>,
    errors: mpsc::Receiver<cpal::Error>,
    checked: Mutex<Instant>,
}

impl CpalOut {
    pub(super) fn new(state: Arc<AudioState>) -> Result<Self> {
        Self::open(state, OutputRequest::default())
    }

    fn open(state: Arc<AudioState>, request: OutputRequest) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow::anyhow!("no default audio output"))?;
        let id = device.id()?;
        let mut configs: Vec<_> = device
            .supported_output_configs()
            .map(|ranges| {
                ranges
                    .filter_map(|range| {
                        let rate =
                            (RATE as u32).clamp(range.min_sample_rate(), range.max_sample_rate());
                        range.try_with_sample_rate(rate)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Ok(default) = device.default_output_config() {
            configs.push(default);
        }
        configs.retain(|c| {
            c.channels() > 0
                && c.sample_rate() > 0
                && pcm_format(c.sample_format())
                && request.format.is_none_or(|f| f == c.sample_format())
        });
        configs.sort_by_key(config_rank);
        configs.dedup();
        let mut last = None;
        for supported in configs {
            let mut config = supported.config();
            config.buffer_size = callback_size(&supported, request.period_frames);
            // Some ALSA plugins advertise a range but reject explicit periods.
            let requested = config.buffer_size;
            for buffer in buffer_attempts(requested).into_iter().flatten() {
                config.buffer_size = buffer;
                let queue = Arc::new(OutputQueue::new());
                let (tx, errors) = mpsc::sync_channel(16);
                match build(
                    &device,
                    config,
                    supported.sample_format(),
                    queue.clone(),
                    state.clone(),
                    tx,
                )
                .and_then(|stream| {
                    stream.play()?;
                    Ok(stream)
                }) {
                    Ok(stream) => {
                        tracing::info!(
                            host = host.id().name(), device = %id,
                            rate = config.sample_rate, channels = config.channels,
                            format = ?supported.sample_format(), requested = ?requested,
                            buffer = ?config.buffer_size, actual_period = ?stream.buffer_size().ok(),
                            resampling = (config.sample_rate != RATE as u32),
                            pipewire_latency = ?std::env::var_os("PIPEWIRE_LATENCY"),
                            pipewire_quantum = ?std::env::var_os("PIPEWIRE_QUANTUM"),
                            "audio output open"
                        );
                        #[cfg(test)]
                        eprintln!(
                            "CPAL selected host={} device={id} rate={} channels={} format={:?} requested={requested:?} buffer={:?} actual_period={:?} resampling={}",
                            host.id().name(),
                            config.sample_rate,
                            config.channels,
                            supported.sample_format(),
                            config.buffer_size,
                            stream.buffer_size().ok(),
                            config.sample_rate != RATE as u32
                        );
                        return Ok(Self {
                            _stream: stream,
                            host,
                            device: id,
                            queue,
                            errors,
                            checked: Mutex::new(Instant::now()),
                        });
                    }
                    Err(e) => {
                        tracing::warn!(device = %id, ?buffer, format = ?supported.sample_format(), error = %e, "audio output configuration rejected; trying fallback");
                        last = Some(e);
                    }
                }
            }
        }
        bail!(
            "open CPAL output: {}",
            last.map_or_else(|| "no supported PCM format".into(), |e| e.to_string())
        )
    }

    pub(super) fn check(&self) -> Result<()> {
        for error in self.errors.try_iter() {
            match error.kind() {
                cpal::ErrorKind::RealtimeDenied => tracing::debug!("audio: {error}"),
                // Counted in the error callback even if its bounded channel is full.
                cpal::ErrorKind::Xrun => {}
                _ => bail!("CPAL output: {error}"),
            }
        }
        let now = Instant::now();
        if self
            .queue
            .time_us(now)
            .saturating_sub(self.queue.callback_at.load(Relaxed))
            > 2_000_000
        {
            bail!("audio output callbacks stopped");
        }
        let mut checked = self.checked.lock().unwrap();
        if now.duration_since(*checked) >= Duration::from_secs(1) {
            tracing::debug!(
                source_underruns = self.queue.source_underruns.load(Relaxed),
                host_xruns = self.queue.host_xruns.load(Relaxed),
                invalid_timestamps = self.queue.invalid_timestamps.load(Relaxed),
                callback_frames = self.queue.callback_frames.load(Relaxed),
                playback_minus_callback_us = self.stream_latency_us(),
                "audio output statistics (since open)"
            );
            *checked = now;
            let current = self
                .host
                .default_output_device()
                .ok_or_else(|| anyhow::anyhow!("default audio output removed"))?;
            if current.id()? != self.device {
                bail!("default audio output changed");
            }
        }
        Ok(())
    }

    pub(super) fn take_underrun(&self) -> bool {
        let underrun = self.queue.underrun.swap(false, Relaxed);
        if underrun {
            // The audio loop tells underruns from pauses and logs those.
            tracing::debug!(
                source_underruns = self.queue.source_underruns.load(Relaxed),
                host_xruns = self.queue.host_xruns.load(Relaxed),
                "audio output starved"
            );
        }
        underrun
    }

    pub(super) fn padding(&self) -> Result<usize> {
        Ok(self.queue.padding(Instant::now()))
    }

    /// Frames written but not yet taken by the callback (excludes device delay).
    pub(super) fn queued(&self) -> usize {
        self.queue.samples.len()
    }

    pub(super) fn free(&self) -> Result<usize> {
        Ok(self.queue.free())
    }

    pub(super) fn write(&self, ring: &mut VecDeque<f32>, frames: usize) -> Result<()> {
        self.queue
            .samples
            .write(ring, frames.min(self.queue.free()));
        Ok(())
    }

    pub(super) fn device_buffer_us(&self) -> u64 {
        self.queue.device_buffer_us.load(Relaxed)
    }

    pub(super) fn stream_latency_us(&self) -> u64 {
        self.queue.stream_latency_us.load(Relaxed)
    }
}

#[derive(Clone, Copy)]
struct OutputRequest {
    // Source-rate frames: 256/48000 is ~5.33 ms. None selects the host default.
    period_frames: Option<u32>,
    format: Option<SampleFormat>,
}

impl Default for OutputRequest {
    fn default() -> Self {
        Self {
            period_frames: Some(256),
            format: None,
        }
    }
}

fn config_rank(c: &SupportedStreamConfig) -> (u16, u32, u8) {
    // Keep stereo when possible; prefer native 48 kHz, then float/i16.
    (
        c.channels().abs_diff(CH as u16),
        c.sample_rate().abs_diff(RATE as u32),
        match c.sample_format() {
            SampleFormat::F32 => 0,
            SampleFormat::I16 => 1,
            _ => 2,
        },
    )
}

fn buffer_attempts(requested: BufferSize) -> [Option<BufferSize>; 2] {
    [
        Some(requested),
        (requested != BufferSize::Default).then_some(BufferSize::Default),
    ]
}

fn callback_size(config: &SupportedStreamConfig, period_frames: Option<u32>) -> BufferSize {
    let Some(source_frames) = period_frames else {
        return BufferSize::Default;
    };
    let frames = (source_frames as u64 * config.sample_rate() as u64)
        .div_ceil(RATE as u64)
        .clamp(1, u32::MAX as u64) as u32;
    BufferSize::Fixed(match *config.buffer_size() {
        SupportedBufferSize::Range { min, max } => frames.clamp(min, max),
        SupportedBufferSize::Unknown => frames,
    })
}

fn pcm_format(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::I8
            | SampleFormat::I16
            | SampleFormat::I24
            | SampleFormat::I32
            | SampleFormat::I64
            | SampleFormat::U8
            | SampleFormat::U16
            | SampleFormat::U24
            | SampleFormat::U32
            | SampleFormat::U64
            | SampleFormat::F32
            | SampleFormat::F64
    )
}

fn build(
    device: &Device,
    config: StreamConfig,
    format: SampleFormat,
    queue: Arc<OutputQueue>,
    state: Arc<AudioState>,
    errors: mpsc::SyncSender<cpal::Error>,
) -> Result<cpal::Stream, cpal::Error> {
    macro_rules! stream {
        ($sample:ty) => {
            build_typed::<$sample>(device, config, queue, state, errors)
        };
    }
    match format {
        SampleFormat::I8 => stream!(i8),
        SampleFormat::I16 => stream!(i16),
        SampleFormat::I24 => stream!(cpal::I24),
        SampleFormat::I32 => stream!(i32),
        SampleFormat::I64 => stream!(i64),
        SampleFormat::U8 => stream!(u8),
        SampleFormat::U16 => stream!(u16),
        SampleFormat::U24 => stream!(cpal::U24),
        SampleFormat::U32 => stream!(u32),
        SampleFormat::U64 => stream!(u64),
        SampleFormat::F32 => stream!(f32),
        SampleFormat::F64 => stream!(f64),
        _ => Err(cpal::ErrorKind::UnsupportedConfig.into()),
    }
}

fn build_typed<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: StreamConfig,
    queue: Arc<OutputQueue>,
    state: Arc<AudioState>,
    errors: mpsc::SyncSender<cpal::Error>,
) -> Result<cpal::Stream, cpal::Error> {
    let notifications = queue.clone();
    let mut converter = Converter {
        queue,
        phase: 0,
        active: false,
        latency: StreamLatency::default(),
    };
    device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            let timestamp = info.timestamp();
            // CPAL has its own stream epoch. Only subtract instants within that
            // clock; map the resulting duration onto our local monotonic Instant.
            let delay = timestamp
                .playback
                .checked_duration_since(timestamp.callback);
            if delay.is_none() {
                converter.queue.invalid_timestamps.fetch_add(1, Relaxed);
            }
            converter.render(
                data,
                config.channels as usize,
                config.sample_rate,
                state.muted.load(Relaxed),
                Instant::now(),
                delay.unwrap_or_default(),
            );
        },
        move |error| {
            if error.kind() == cpal::ErrorKind::Xrun {
                notifications.host_xruns.fetch_add(1, Relaxed);
                notifications.underrun.store(true, Relaxed);
            }
            let _ = errors.try_send(error);
        },
        Some(Duration::from_secs(2)),
    )
}

struct OutputQueue {
    samples: StereoQueue,
    limit: AtomicUsize,
    underrun: AtomicBool,
    source_underruns: AtomicU64,
    host_xruns: AtomicU64,
    invalid_timestamps: AtomicU64,
    callback_frames: AtomicUsize,
    epoch: Instant,
    callback_at: AtomicU64,
    audible_until: AtomicU64,
    device_buffer_us: AtomicU64,
    stream_latency_us: AtomicU64,
    #[cfg(test)]
    latency_samples: (Box<[CallbackSample]>, AtomicUsize),
}

#[cfg(test)]
#[derive(Default)]
struct CallbackSample {
    delay_us: AtomicU64,
    frames: AtomicU64,
    interval_us: AtomicU64,
}

impl OutputQueue {
    fn new() -> Self {
        Self {
            samples: StereoQueue::new(RATE * 2),
            limit: AtomicUsize::new(40 * MS),
            underrun: AtomicBool::new(false),
            source_underruns: AtomicU64::new(0),
            host_xruns: AtomicU64::new(0),
            invalid_timestamps: AtomicU64::new(0),
            callback_frames: AtomicUsize::new(0),
            epoch: Instant::now(),
            callback_at: AtomicU64::new(0),
            audible_until: AtomicU64::new(0),
            device_buffer_us: AtomicU64::new(0),
            stream_latency_us: AtomicU64::new(0),
            #[cfg(test)]
            latency_samples: (
                (0..16_384).map(|_| CallbackSample::default()).collect(),
                AtomicUsize::new(0),
            ),
        }
    }

    fn time_us(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.epoch).as_micros() as u64
    }

    fn padding(&self, now: Instant) -> usize {
        let in_device = self
            .audible_until
            .load(Relaxed)
            .saturating_sub(self.time_us(now))
            * RATE as u64
            / 1_000_000;
        self.samples.len() + in_device as usize
    }

    fn free(&self) -> usize {
        // Only the callback FIFO is writable. Device delay is downstream of it;
        // subtracting it can starve the FIFO when host latency exceeds 40 ms.
        self.limit.load(Relaxed).saturating_sub(self.samples.len())
    }
}

/// A fixed 32-callback moving window. Owned by the callback; no locks or
/// allocations, and the initial estimate is the first measured delay (not zero).
#[derive(Default)]
struct StreamLatency {
    samples: [u64; 32],
    next: usize,
    count: usize,
    total: u128,
}

impl StreamLatency {
    fn observe(&mut self, delay: Duration) -> u64 {
        let us = delay.as_micros().min(u64::MAX as u128) as u64;
        self.total -= self.samples[self.next] as u128;
        self.total += us as u128;
        self.samples[self.next] = us;
        self.next = (self.next + 1) % self.samples.len();
        self.count = (self.count + 1).min(self.samples.len());
        (self.total / self.count as u128) as u64
    }
}

struct Converter {
    queue: Arc<OutputQueue>,
    // Rational source position: denominator = device sample rate. Kept across
    // callbacks so 44.1/96 kHz devices don't introduce packet-boundary drift.
    phase: u64,
    // Callback-owned: producer writes cannot re-arm an old starvation event.
    active: bool,
    latency: StreamLatency,
}

impl Converter {
    fn next(&mut self, rate: u32) -> Option<[f32; CH]> {
        while self.phase >= rate as u64 {
            if !self.queue.samples.consume() {
                self.phase = 0;
                return None;
            }
            self.phase -= rate as u64;
        }
        let Some(a) = self.queue.samples.peek(0) else {
            self.phase = 0;
            return None;
        };
        let b = self.queue.samples.peek(1).unwrap_or(a);
        let fraction = self.phase as f32 / rate as f32;
        let stereo = std::array::from_fn(|c| {
            if fraction == 0.0 {
                a[c]
            } else {
                a[c] + (b[c] - a[c]) * fraction
            }
        });
        self.phase += RATE as u64;
        // Retire emitted frames immediately. Deferring this until next() kept
        // the final frame of a callback in padding and could make an empty
        // source appear nonempty for an entire callback period.
        while self.phase >= rate as u64 {
            if !self.queue.samples.consume() {
                break;
            }
            self.phase -= rate as u64;
        }
        Some(stereo)
    }

    fn render<T: SizedSample + FromSample<f32>>(
        &mut self,
        data: &mut [T],
        channels: usize,
        rate: u32,
        muted: bool,
        now: Instant,
        delay: Duration,
    ) {
        data.fill(T::EQUILIBRIUM);
        self.queue
            .callback_frames
            .store(data.len() / channels, Relaxed);
        let _previous = self
            .queue
            .callback_at
            .swap(self.queue.time_us(now), Relaxed);
        self.queue
            .stream_latency_us
            .store(self.latency.observe(delay), Relaxed);
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::Release;
            let (samples, count) = &self.queue.latency_samples;
            let index = count.load(Relaxed);
            if let Some(sample) = samples.get(index) {
                sample.delay_us.store(delay.as_micros() as u64, Relaxed);
                sample.frames.store((data.len() / channels) as u64, Relaxed);
                sample
                    .interval_us
                    .store(self.queue.time_us(now).saturating_sub(_previous), Relaxed);
                count.store(index + 1, Release);
            }
        }
        // A plugin may ignore the requested period. Allow two actual callback
        // periods within the preallocated FIFO's bound.
        let limit = (40 * MS).max((data.len() / channels * RATE).div_ceil(rate as usize) * 2);
        self.queue
            .limit
            .store(limit.min(self.queue.samples.capacity()), Relaxed);
        self.queue.device_buffer_us.store(
            (delay + Duration::from_secs_f64((data.len() / channels) as f64 / rate as f64))
                .as_micros() as u64,
            Relaxed,
        );
        let mut last = 0;
        for (i, frame) in data.chunks_exact_mut(channels).enumerate() {
            if let Some(stereo) = self.next(rate) {
                self.active = true;
                last = i + 1;
                for (c, sample) in frame.iter_mut().enumerate() {
                    let value = if muted {
                        0.0
                    } else if channels == 1 {
                        (stereo[0] + stereo[1]) * 0.5
                    } else {
                        stereo.get(c).copied().unwrap_or(0.0)
                    };
                    *sample = T::from_sample(if value.is_finite() {
                        value.clamp(-1.0, 1.0 - f32::EPSILON)
                    } else {
                        0.0
                    });
                }
            } else if self.active {
                self.active = false;
                self.queue.source_underruns.fetch_add(1, Relaxed);
                self.queue.underrun.store(true, Relaxed);
            }
        }
        if last > 0 {
            let end = now + delay + Duration::from_secs_f64(last as f64 / rate as f64);
            self.queue
                .audible_until
                .fetch_max(self.queue.time_us(end), Relaxed);
        }
    }
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "benchmark.rs"]
mod benchmark;
