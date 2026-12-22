//! RTP/HEVC -> access units (on the network thread) -> GPU decode (on the
//! decode thread) -> the newest picture in a [`FrameSlot`] for presentation.

#[cfg_attr(target_os = "linux", path = "linux/audio.rs")]
pub mod audio;
#[cfg_attr(target_os = "linux", path = "linux/d3d_lock.rs")]
pub mod d3d_lock;
#[cfg_attr(target_os = "linux", path = "linux/decoder.rs")]
pub mod decoder;
pub mod depack;
pub mod mp4;

use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

#[cfg(windows)]
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
#[cfg(target_os = "linux")]
use decoder::DecodeDevice as ID3D11Device;

pub use d3d_lock::D3dLock;
pub use decoder::{DecodedPicture, Decoder};
pub use depack::{AccessUnit, DepackStats, Depacketizer};

/// Per-frame timestamps (µs on the app clock) for the latency overlay.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameTiming {
    pub rtp_ts: u32,
    pub first_pkt_us: u64,
    pub last_pkt_us: u64,
    pub decode_start_us: u64,
    pub decode_end_us: u64,
    pub bytes: usize,
    pub key: bool,
}

pub struct VideoFrame {
    #[cfg(windows)]
    pub picture: DecodedPicture,
    #[cfg(target_os = "linux")]
    pub picture: decoder::DecodedFrame,
    pub timing: FrameTiming,
    /// Monotonic frame number, to tell new frames from re-presents.
    pub seq: u64,
}

/// Newest decoded frame, handed from the decode thread to the present
/// thread. Only the latest is kept: presenting never queues behind older
/// frames.
#[derive(Default)]
pub struct FrameSlot {
    inner: Mutex<SlotState>,
    cv: Condvar,
}

#[derive(Default)]
pub struct SlotState {
    pub frame: Option<Arc<VideoFrame>>,
    /// Set by anyone who needs a re-render without a new frame
    /// (resize, overlay change).
    pub redraw: bool,
    pub quit: bool,
}

impl FrameSlot {
    pub fn publish(&self, f: Arc<VideoFrame>) {
        self.inner.lock().unwrap().frame = Some(f);
        self.cv.notify_one();
    }

    pub fn request_redraw(&self) {
        self.inner.lock().unwrap().redraw = true;
        self.cv.notify_one();
    }

    pub fn quit(&self) {
        self.inner.lock().unwrap().quit = true;
        self.cv.notify_one();
    }

    /// Block until there is a frame newer than `seen` (or a redraw / quit
    /// request). Returns the newest frame, whether it is new, and quit.
    pub fn wait(&self, seen: u64) -> (Option<Arc<VideoFrame>>, bool, bool) {
        let mut g = self.inner.lock().unwrap();
        loop {
            let newer = g.frame.as_ref().is_some_and(|f| f.seq > seen);
            if newer || g.redraw || g.quit {
                g.redraw = false;
                return (g.frame.clone(), newer, g.quit);
            }
            g = self.cv.wait(g).unwrap();
        }
    }

    /// The newest frame, if any (for a screenshot).
    pub fn latest(&self) -> Option<Arc<VideoFrame>> {
        self.inner.lock().unwrap().frame.clone()
    }

    /// Drop the current frame (e.g. after a disconnect) so its surface
    /// returns to the decoder that owns it.
    pub fn clear(&self) {
        self.inner.lock().unwrap().frame = None;
        self.cv.notify_one();
    }
}

pub enum DecoderInput {
    Au(AccessUnit),
    /// New session: drop the decoder and wait for a keyframe.
    Reset,
}

/// Shared by the AU producer, the decode thread and shutdown.
#[derive(Default)]
pub struct DecodeQueue {
    /// AUs sent but not yet taken by the decode thread.
    pending: AtomicUsize,
    stopping: AtomicBool,
}

impl DecodeQueue {
    /// Queued AUs beyond which deltas are dropped until the next keyframe:
    /// a decoder that falls behind must not grow latency without limit.
    pub const MAX_PENDING: usize = 6;

    /// Counted before the send, so the decode thread can never take it first;
    /// a failed send (decode thread gone) is uncounted again.
    pub fn send(&self, tx: &mpsc::Sender<DecoderInput>, au: AccessUnit) {
        self.pending.fetch_add(1, Ordering::Relaxed);
        if tx.send(DecoderInput::Au(au)).is_err() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::Relaxed)
    }

    /// The decode thread is too far behind to queue another delta.
    pub fn backlogged(&self) -> bool {
        self.pending() > Self::MAX_PENDING && !self.stopping.load(Ordering::Relaxed)
    }

    /// The decode thread returns at its next input without decoding it; the
    /// caller wakes an idle thread by sending any input.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    /// Next input for the decode thread. None once stopping, so shutdown
    /// never decodes a queued backlog, or when every sender is gone.
    pub fn recv(&self, rx: &mpsc::Receiver<DecoderInput>) -> Option<DecoderInput> {
        let msg = rx.recv().ok()?;
        if matches!(msg, DecoderInput::Au(_)) {
            self.pending.fetch_sub(1, Ordering::Relaxed);
        }
        (!self.stopping.load(Ordering::Acquire)).then_some(msg)
    }
}

/// COM pointers are not `Send` in the `windows` crate; the device is
/// free-threaded and every context call goes through [`D3dLock`].
struct SendDevice(ID3D11Device);
unsafe impl Send for SendDevice {}

/// Decode thread. Never blocks on presentation; on any decode error it drops
/// frames until the next keyframe and asks for one immediately.
pub fn spawn_decoder(
    device: ID3D11Device,
    lock: Arc<D3dLock>,
    rx: mpsc::Receiver<DecoderInput>,
    queue: Arc<DecodeQueue>,
    slot: Arc<FrameSlot>,
    request_keyframe: impl Fn() + Send + 'static,
    now_us: fn() -> u64,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    #[cfg(target_os = "linux")]
    use decoder::StreamingDecoder as Decoder;
    let device = SendDevice(device);
    std::thread::Builder::new().name("decode".into()).spawn(move || {
        let device = device;
        let mut decoder: Option<Decoder> = None;
        let mut waiting_key = true;
        let mut seq = 0u64;
        while let Some(msg) = queue.recv(&rx) {
            let au = match msg {
                DecoderInput::Reset => {
                    slot.clear();
                    decoder = None;
                    waiting_key = true;
                    continue;
                }
                DecoderInput::Au(au) => au,
            };
            if waiting_key && !au.key {
                continue;
            }
            if decoder.is_none() {
                match Decoder::new(&device.0, lock.clone()) {
                    Ok(d) => decoder = Some(d),
                    Err(e) => {
                        tracing::error!("cannot create decoder: {e:#}");
                        continue;
                    }
                }
            }
            let start = now_us();
            match decoder.as_mut().unwrap().decode(&au.data) {
                Ok(Some(picture)) => {
                    waiting_key = false;
                    seq += 1;
                    let timing = FrameTiming {
                        rtp_ts: au.rtp_ts,
                        first_pkt_us: au.first_pkt_us,
                        last_pkt_us: au.last_pkt_us,
                        decode_start_us: start,
                        decode_end_us: now_us(),
                        bytes: au.data.len(),
                        key: au.key,
                    };
                    slot.publish(Arc::new(VideoFrame { picture, timing, seq }));
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!("decode error: {e:#}; requesting a keyframe");
                    waiting_key = true;
                    request_keyframe();
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn au() -> AccessUnit {
        AccessUnit {
            data: Vec::new(),
            rtp_ts: 0,
            key: false,
            params: false,
            corrupt: false,
            packets: 1,
            first_pkt_us: 0,
            last_pkt_us: 0,
        }
    }

    #[test]
    fn pending_counts_queued_aus_only_and_bounds_the_backlog() {
        let queue = DecodeQueue::default();
        let (tx, rx) = mpsc::channel();
        for _ in 0..DecodeQueue::MAX_PENDING {
            queue.send(&tx, au());
        }
        tx.send(DecoderInput::Reset).unwrap();
        assert!(!queue.backlogged());
        queue.send(&tx, au());
        assert!(queue.backlogged());
        let mut taken = 0;
        while queue.pending() > 0 {
            queue.recv(&rx).unwrap();
            taken += 1;
        }
        assert_eq!(taken, DecodeQueue::MAX_PENDING + 2, "Reset is not counted");
        drop(rx);
        queue.send(&tx, au());
        assert_eq!(queue.pending(), 0, "a failed send is uncounted");
    }

    #[test]
    fn stop_discards_the_queued_backlog() {
        let queue = DecodeQueue::default();
        let (tx, rx) = mpsc::channel();
        for _ in 0..10 {
            queue.send(&tx, au());
        }
        queue.recv(&rx).unwrap();
        queue.stop();
        assert!(!queue.backlogged(), "no keyframe requests while stopping");
        assert!(queue.recv(&rx).is_none());
        drop(tx);
        assert!(queue.recv(&rx).is_none());
    }
}
