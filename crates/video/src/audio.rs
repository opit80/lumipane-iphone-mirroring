//! Phone audio: RTP AAC-ELD (48 kHz stereo, 480-sample frames; found by
//! probing the stream, the answer does not say) -> FFmpeg -> WASAPI shared
//! mode. A small adaptive jitter buffer sits in between (Wi-Fi delivers
//! packets in bursts of up to ~50 ms).

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};

use anyhow::Result;

mod clock;
mod recording;
use recording::Aac;
pub use recording::Recorder;
use windows::Win32::{
    Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        IAudioClient, IAudioRenderClient, IAudioStreamVolume, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
        eConsole, eRender,
    },
    System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

include!("audio/common.rs");

pub fn spawn(now_us: fn() -> u64) -> std::io::Result<AudioOut> {
    let (tx, rx) = mpsc::sync_channel(256);
    let state = Arc::new(AudioState::default());
    state.muted.store(std::env::var("MIRROR_AUDIO").as_deref() == Ok("0"), Relaxed);
    let output = AudioOut { tx, state: state.clone() };
    let target = buffer_ms(std::env::var("MIRROR_AUDIO_BUFFER_MS").ok().as_deref()) * MS;
    std::thread::Builder::new().name("audio".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // An error is usually the output device going away (headphones
        // unplugged): reopen the new default one.
        while let Err(e) = run(&rx, &state, target, now_us) {
            publish_audio(None);
            tracing::warn!("audio: {e:#}; reopening in 1 s");
            std::thread::sleep(Duration::from_secs(1));
        }
    })?;
    Ok(output)
}

/// Returns `Ok` when the sender is gone (app exit).
fn run(rx: &mpsc::Receiver<AudioPacket>, state: &AudioState, target: usize, now_us: fn() -> u64) -> Result<()> {
    let mut dec = Aac::new()?;
    let mut muted = state.muted.load(Relaxed);
    let out = Wasapi::new(muted)?;
    let mut ring = VecDeque::<f32>::new();
    let mut pcm = Vec::with_capacity(FRAME * CH);
    let (mut target, mut playing, mut last) = (target, false, None::<u16>);
    let mut queue_us = 0;
    let mut st = Stats { min_fill: usize::MAX, ..Stats::default() };
    loop {
        st.report(target, now_us());
        let next_mute = state.muted.load(Relaxed);
        if next_mute != muted {
            out.set_muted(next_mute)?;
            muted = next_mute;
        }
        let first = match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(p) => Some(p),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        for AudioPacket { seq, data, arrival_us, .. } in first.into_iter().chain(rx.try_iter()) {
            match gap(last, seq) {
                Gap::Skip => continue,
                Gap::Restart => {
                    dec.flush();
                    ring.clear();
                    playing = false;
                }
                Gap::Next { lost } => {
                    // Lost packets: keep time with silence.
                    ring.extend(std::iter::repeat_n(0.0, lost as usize * FRAME * CH));
                    st.lost += lost as u64;
                    LOST_PACKETS.fetch_add(lost as u64, Relaxed);
                }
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

        let frames = ring.len() / CH;
        if !playing && frames >= target {
            playing = true;
        }
        if playing {
            if frames > target + TRIM_MS * MS {
                ring.drain(..(frames - target) * CH);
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
                target = grow(target);
                st.underruns += 1;
                UNDERRUNS.fetch_add(1, Relaxed);
            }
        }
        publish_audio(Some(AudioLatency {
            at_us: now_us(), buffer_us: (ring.len() / CH) as u64 * 1_000_000 / RATE as u64,
            padding_us: out.padding()? as u64 * 1_000_000 / RATE as u64,
            device_buffer_us: out.size as u64 * 1_000_000 / RATE as u64,
            stream_latency_us: out.latency_us, queue_us, playing,
        }));
    }
}

struct Wasapi {
    client: IAudioClient,
    render: IAudioRenderClient,
    size: u32,
    volume: IAudioStreamVolume,
    latency_us: u64,
}

impl Wasapi {
    fn new(muted: bool) -> Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: CH as u16,
                nSamplesPerSec: RATE as u32,
                nAvgBytesPerSec: (RATE * CH * 4) as u32,
                nBlockAlign: (CH * 4) as u16,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            // Windows converts to the mixer's format; 40 ms of device buffer.
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &fmt, None)?;
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let volume: IAudioStreamVolume = client.GetService()?;
            volume.SetAllVolumes(&[if muted { 0.0 } else { 1.0 }; CH])?;
            let latency_us = client.GetStreamLatency()?.max(0) as u64 / 10;
            client.Start()?;
            tracing::info!("audio output open ({} ms device buffer)", size as usize / MS);
            Ok(Self { client, render, size, volume, latency_us })
        }
    }

    fn padding(&self) -> Result<usize> {
        Ok(unsafe { self.client.GetCurrentPadding()? } as usize)
    }

    fn set_muted(&self, muted: bool) -> Result<()> {
        unsafe { self.volume.SetAllVolumes(&[if muted { 0.0 } else { 1.0 }; CH])?; }
        Ok(())
    }

    fn free(&self) -> Result<usize> {
        Ok(self.size as usize - self.padding()?)
    }

    fn write(&self, ring: &mut VecDeque<f32>, frames: usize) -> Result<()> {
        unsafe {
            let p = self.render.GetBuffer(frames as u32)? as *mut f32;
            let dst = std::slice::from_raw_parts_mut(p, frames * CH);
            for (d, s) in dst.iter_mut().zip(ring.drain(..frames * CH)) {
                *d = s;
            }
            self.render.ReleaseBuffer(frames as u32, 0)?;
        }
        Ok(())
    }
}

impl Drop for Wasapi {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
