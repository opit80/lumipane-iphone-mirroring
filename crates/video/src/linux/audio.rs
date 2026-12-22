//! Phone audio: RTP AAC-ELD (48 kHz stereo) -> FFmpeg -> CPAL/ALSA.
//! Uses the Windows adaptive jitter buffer and recording feed. PipeWire's
//! ALSA default device routes playback; device failures reopen the stream.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
#[path = "../audio/clock.rs"]
mod clock;
#[path = "audio/output.rs"]
mod output;
#[path = "audio/queue.rs"]
mod queue;
#[path = "../audio/recording.rs"]
mod recording;
use output::CpalOut;
use recording::Aac;
pub use recording::Recorder;

const LATENCY_HINTS: [(&str, &str); 2] = [
    ("PIPEWIRE_LATENCY", "480/48000"),
    ("PULSE_LATENCY_MSEC", "10"),
];

include!("../audio/common.rs");

pub fn spawn(now_us: fn() -> u64) -> std::io::Result<AudioOut> {
    let (tx, rx) = mpsc::sync_channel(256);
    let state = Arc::new(AudioState::default());
    state
        .muted
        .store(std::env::var("MIRROR_AUDIO").as_deref() == Ok("0"), Relaxed);
    let output = AudioOut {
        tx,
        state: state.clone(),
    };
    let target = buffer_ms(std::env::var("MIRROR_AUDIO_BUFFER_MS").ok().as_deref()) * MS;
    std::thread::Builder::new()
        .name("audio".into())
        .spawn(move || {
            // An error is usually the output device going away (headphones
            // unplugged): reopen the new default one.
            while let Err(e) = run(&rx, &state, target, now_us) {
                publish_audio(None);
                tracing::warn!("audio: {e:#}; reopening in 1 s");
                // Discard stale playback packets during recovery. Recording is fed
                // independently by push(), including while no output is available.
                let until = Instant::now() + Duration::from_secs(1);
                while Instant::now() < until {
                    match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Ok(_) => {}
                    }
                }
            }
            publish_audio(None);
        })?;
    Ok(output)
}

/// Suggest a 10 ms server quantum before opening CPAL/ALSA. Explicit user
/// values, including empty values, take precedence. This is a hint, not a
/// guarantee: inspect callback timestamps to measure the resulting latency.
///
/// # Safety
/// Call once at process startup, before starting any other threads or libraries
/// that may read the environment. Unix environment mutation is not thread safe;
/// in particular this must not be called from `spawn` or the audio worker.
pub unsafe fn init_latency_hints() {
    for (key, value) in LATENCY_HINTS {
        if std::env::var_os(key).is_none() {
            // SAFETY: the caller guarantees exclusive access to the environment.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

fn run(
    rx: &mpsc::Receiver<AudioPacket>,
    state: &Arc<AudioState>,
    target: usize,
    now_us: fn() -> u64,
) -> Result<()> {
    // Block without polling or touching FFmpeg/ALSA until phone audio arrives.
    // Keep the triggering packet: opening the output must not consume a frame
    // from the existing adaptive jitter buffer's initial fill.
    let Some((first, (mut dec, out))) =
        open_on_packet(rx, || Ok((Aac::new()?, CpalOut::new(state.clone())?)))?
    else {
        return Ok(());
    };
    let mut pending = Some(first);
    let mut ring = VecDeque::<f32>::new();
    let mut pcm = Vec::with_capacity(FRAME * CH);
    let (initial, mut target, mut playing, mut last) = (target, target, false, None::<u16>);
    let mut queue_us = 0;
    // Ring empty after the previous write; a callback starvation then is the source's.
    let mut dry = false;
    let mut starved = Starvation::default();
    let mut stable = Instant::now();
    let mut st = Stats {
        min_fill: usize::MAX,
        ..Stats::default()
    };
    loop {
        st.report(target, now_us());
        out.check()?;
        let first = if let Some(packet) = pending.take() {
            Some(packet)
        } else {
            // Nothing changes without a packet until playback starts; the
            // 1 s wait still keeps check() inside its callback watchdog.
            let wait = if playing { 5 } else { 1000 };
            match rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(p) => Some(p),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        };
        for AudioPacket {
            seq,
            data,
            arrival_us,
            ..
        } in first.into_iter().chain(rx.try_iter())
        {
            match gap(last, seq) {
                Gap::Skip => continue,
                Gap::Restart => {
                    dec.flush();
                    ring.clear();
                    playing = false;
                    // A new stream starts from the configured buffer.
                    target = initial;
                    starved.clear();
                }
                Gap::Next { lost } => {
                    // Lost packets: keep time with silence.
                    ring.extend(std::iter::repeat_n(0.0, lost as usize * FRAME * CH));
                    st.lost += lost as u64;
                    LOST_PACKETS.fetch_add(lost as u64, Relaxed);
                }
            }
            if let Some(stall) = starved.resume(Instant::now()) {
                target = grow(target);
                st.underruns += 1;
                UNDERRUNS.fetch_add(1, Relaxed);
                tracing::warn!(
                    stall_ms = stall.as_millis() as u64,
                    buffer_ms = target / MS,
                    "audio underrun: phone audio arrived late"
                );
            }
            queue_us = now_us().saturating_sub(arrival_us);
            last = Some(seq);
            st.packets += 1;
            pcm.clear();
            if dec.decode(&data, &mut pcm).is_err() || pcm.is_empty() {
                st.errors += 1;
                pcm.clear();
                pcm.resize(FRAME * CH, 0.0);
            }
            st.peak = pcm.iter().fold(st.peak, |m, s| m.max(s.abs()));
            ring.extend(pcm.iter());
        }

        if out.take_underrun() && playing {
            if dry {
                playing = false;
                starved.begin(Instant::now());
            } else {
                // The ring still held audio after the last write, which filled
                // the output FIFO: the host or this thread was late, not the
                // network. Keep playing; a bigger jitter buffer would not help.
                st.xruns += 1;
                tracing::warn!("audio host xrun: output starved with audio buffered");
            }
        }
        let frames = ring.len() / CH;
        if !playing && frames >= target {
            playing = true;
        }
        if playing {
            let excess = fast_trim(frames + out.queued(), target).min(frames);
            if excess > 0 {
                ring.drain(..excess * CH);
                st.trims += 1;
                TRIMS.fetch_add(1, Relaxed);
            }
            let n = out.free()?.min(ring.len() / CH);
            if n > 0 {
                out.write(&mut ring, n)?;
            }
            let fill = (ring.len() / CH + out.padding()?) / MS;
            st.min_fill = st.min_fill.min(fill);
            st.max_fill = st.max_fill.max(fill);
            if ring.is_empty() && out.padding()? == 0 {
                playing = false;
                starved.begin(Instant::now());
            }
        }
        if playing {
            let next = decay(target, initial, stable.elapsed());
            if next != target {
                target = next;
                stable = Instant::now();
            }
        } else {
            stable = Instant::now();
        }
        dry = ring.is_empty();
        // at_us and queue_us use the caller's monotonic app epoch, also used
        // by video. CPAL stream instants have a separate epoch: output maps only
        // their playback-callback duration to Instant for padding(). That padding
        // already includes host delay; adding stream_latency_us again would
        // double-count it in the shared audio_minus_video_us estimate. This is
        // arrival-to-output latency, not synchronization of source RTP clocks.
        publish_audio(Some(AudioLatency {
            at_us: now_us(),
            buffer_us: (ring.len() / CH) as u64 * 1_000_000 / RATE as u64,
            padding_us: out.padding()? as u64 * 1_000_000 / RATE as u64,
            device_buffer_us: out.device_buffer_us(),
            stream_latency_us: out.stream_latency_us(),
            queue_us,
            playing,
        }));
    }
}

/// Waiting is separate from opening the decoder/output so headless tests can
/// verify the actual resource gate and packet ordering without an audio device.
fn open_on_packet<T>(
    rx: &mpsc::Receiver<AudioPacket>,
    open: impl FnOnce() -> Result<T>,
) -> Result<Option<(AudioPacket, T)>> {
    match rx.recv() {
        Ok(first) => Ok(Some((first, open()?))),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
#[path = "audio/start_tests.rs"]
mod start_tests;
