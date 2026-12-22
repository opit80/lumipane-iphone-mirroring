const RATE: usize = 48_000;
const CH: usize = 2;
const MS: usize = RATE / 1000;
/// Samples per RTP packet (10 ms).
const FRAME: usize = 480;
/// AudioSpecificConfig: AAC-ELD (AOT 39), 48 kHz, 2 channels, 480-sample frames.
const ASC: [u8; 4] = [0xF8, 0xE6, 0x50, 0x00];
/// Jitter buffer: start here, grow on each underrun up to the cap. Over
/// Wi-Fi the fill swings ~10-130 ms (measured); 60 ms underran every few s.
const START_MS: usize = 120;
const MAX_MS: usize = 250;
/// Above target + this, drop the oldest audio (clock drift, a burst after a stall).
#[cfg_attr(target_os = "linux", allow(dead_code))]
const TRIM_MS: usize = 100;
/// Linux trims sooner, counting the callback FIFO as buffered audio.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const FAST_TRIM_MS: usize = 40;
/// After this much playback without a source underrun the target shrinks a step.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const DECAY_AFTER: Duration = Duration::from_secs(20);
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const DECAY_MS: usize = 10;

// Shared audio feed, diagnostics and jitter-buffer policy. Included in audio
// so private state stays private and the public audio API stays unchanged.

/// Hands RTP payloads to the audio thread.
#[derive(Clone)]
pub struct AudioOut {
    tx: mpsc::SyncSender<AudioPacket>,
    state: Arc<AudioState>,
}

/// Arrival uses the app's clock, shared with video first_pkt_us.
#[derive(Clone, Debug)]
pub struct AudioPacket {
    pub seq: u16,
    pub rtp_ts: u32,
    pub arrival_us: u64,
    pub data: Vec<u8>,
}

#[derive(Default)]
struct AudioState {
    muted: AtomicBool,
    recording: Mutex<(u64, Option<mpsc::SyncSender<AudioPacket>>)>,
    recording_drops: AtomicU64,
}

/// A bounded recording feed independent of decoding and the output device.
pub struct RecordingTap {
    pub rx: mpsc::Receiver<AudioPacket>,
    state: Arc<AudioState>,
    generation: u64,
}

impl Drop for RecordingTap {
    fn drop(&mut self) {
        let mut r = self.state.recording.lock().unwrap();
        if r.0 == self.generation {
            r.1 = None;
        }
    }
}

impl AudioOut {
    /// Called on the network thread: never blocks (drops if the audio thread is stuck).
    pub fn push(&self, seq: u16, rtp_ts: u32, arrival_us: u64, payload: &[u8]) {
        let packet = AudioPacket {
            seq,
            rtp_ts,
            arrival_us,
            data: payload.to_vec(),
        };
        if let Ok(r) = self.state.recording.try_lock() {
            if let Some(tx) = &r.1
                && tx.try_send(packet.clone()).is_err()
            {
                self.state.recording_drops.fetch_add(1, Relaxed);
            }
        } else {
            self.state.recording_drops.fetch_add(1, Relaxed);
        }
        let _ = self.tx.try_send(packet);
    }

    /// Changes stream volume; decoding and buffer consumption continue.
    pub fn set_muted(&self, muted: bool) {
        self.state.muted.store(muted, Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.state.muted.load(Relaxed)
    }

    pub fn recording_drops(&self) -> u64 {
        self.state.recording_drops.load(Relaxed)
    }

    /// Replaces the previous tap. An old recorder cannot detach a newer one.
    pub fn record(&self) -> RecordingTap {
        let (tx, rx) = mpsc::sync_channel(256);
        let mut r = self.state.recording.lock().unwrap();
        r.0 = r.0.wrapping_add(1);
        r.1 = Some(tx);
        RecordingTap {
            rx,
            state: self.state.clone(),
            generation: r.0,
        }
    }
}

fn buffer_ms(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(START_MS, |v| v.clamp(40, MAX_MS as u64) as usize)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AudioLatency {
    pub at_us: u64,
    pub buffer_us: u64,
    pub padding_us: u64,
    pub device_buffer_us: u64,
    /// WASAPI's fixed stream latency, reported separately from queue occupancy.
    pub stream_latency_us: u64,
    pub queue_us: u64,
    pub playing: bool,
}

impl AudioLatency {
    pub fn delay_us(self) -> u64 {
        self.buffer_us + self.padding_us + self.queue_us
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct VideoLatency {
    pub at_us: u64,
    pub delay_us: u64,
    pub scanout: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LatencySnapshot {
    pub audio: Option<AudioLatency>,
    pub video: Option<VideoLatency>,
    /// Positive means audio is later. Arrival-based estimate, not source sync.
    pub audio_minus_video_us: Option<i64>,
}

/// Playback counters since process start, including playback reopenings.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlaybackCounters {
    pub lost_packets: u64,
    pub underruns: u64,
    pub trims: u64,
}

static LOST_PACKETS: AtomicU64 = AtomicU64::new(0);
static UNDERRUNS: AtomicU64 = AtomicU64::new(0);
static TRIMS: AtomicU64 = AtomicU64::new(0);

pub fn playback_counters() -> PlaybackCounters {
    PlaybackCounters {
        lost_packets: LOST_PACKETS.load(Relaxed),
        underruns: UNDERRUNS.load(Relaxed),
        trims: TRIMS.load(Relaxed),
    }
}

#[derive(Clone, Copy)]
struct LatencyState {
    audio: Option<AudioLatency>,
    present: Option<VideoLatency>,
    scanout: Option<VideoLatency>,
}

static LATENCY: Mutex<LatencyState> = Mutex::new(LatencyState {
    audio: None,
    present: None,
    scanout: None,
});

fn publish_audio(sample: Option<AudioLatency>) {
    if let Ok(mut s) = LATENCY.try_lock() {
        s.audio = sample;
    }
}

/// Called by presentation metrics; no work is added to the video scheduler.
pub fn publish_video_latency(sample: VideoLatency) {
    if let Ok(mut s) = LATENCY.try_lock() {
        if sample.scanout {
            s.scanout = Some(sample);
        } else {
            s.present = Some(sample);
        }
    }
}

/// Samples older than two seconds are unavailable (idle, disconnect, reopen).
pub fn latency(now_us: u64) -> LatencySnapshot {
    let s = *LATENCY.lock().unwrap();
    let video = s.scanout.filter(|v| fresh(now_us, v.at_us)).or(s.present);
    latency_snapshot(s.audio, video, now_us)
}

fn fresh(now: u64, at: u64) -> bool {
    now >= at && now - at <= 2_000_000
}

fn latency_snapshot(
    audio: Option<AudioLatency>,
    video: Option<VideoLatency>,
    now: u64,
) -> LatencySnapshot {
    let audio = audio.filter(|a| fresh(now, a.at_us));
    let video = video.filter(|v| fresh(now, v.at_us));
    let difference = audio
        .zip(video)
        .filter(|(a, _)| a.playing)
        .map(|(a, v)| a.delay_us() as i64 - v.delay_us as i64);
    LatencySnapshot {
        audio,
        video,
        audio_minus_video_us: difference,
    }
}

/// What a packet with sequence number `seq` means after `last`.
#[derive(Debug, PartialEq)]
enum Gap {
    /// Duplicate or late: drop it.
    Skip,
    /// New session (or a long stall): start over.
    Restart,
    /// In order, after `lost` missing packets.
    Next { lost: u16 },
}

fn gap(last: Option<u16>, seq: u16) -> Gap {
    match last.map_or(1, |l| seq.wrapping_sub(l)) {
        0 | 0x8001.. => Gap::Skip,
        51.. => Gap::Restart,
        g => Gap::Next { lost: g - 1 },
    }
}

/// The jitter buffer target after an underrun (frames).
fn grow(target: usize) -> usize {
    (target + 10 * MS).min(MAX_MS * MS)
}

/// Output ran dry; the next packet decides what it was. Audio back within
/// reach of a larger buffer is an underrun. A longer silence, or a new
/// stream, is the phone pausing audio or the session ending.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Default)]
struct Starvation(Option<std::time::Instant>);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Starvation {
    fn begin(&mut self, now: std::time::Instant) {
        self.0.get_or_insert(now);
    }

    fn clear(&mut self) {
        self.0 = None;
    }

    /// On a packet: the stall, if it was an underrun.
    fn resume(&mut self, now: std::time::Instant) -> Option<Duration> {
        let stall = now.saturating_duration_since(self.0.take()?);
        (stall <= Duration::from_millis(MAX_MS as u64)).then_some(stall)
    }
}

/// The target after `stable` playback without a source underrun (frames),
/// never below `floor`. The caller restarts `stable` when this changes it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn decay(target: usize, floor: usize, stable: Duration) -> usize {
    if stable < DECAY_AFTER {
        return target;
    }
    target.saturating_sub(DECAY_MS * MS).max(floor).min(target)
}

/// Frames to drop so `buffered` (ring + output FIFO) falls back to `target`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn fast_trim(buffered: usize, target: usize) -> usize {
    if buffered > target + FAST_TRIM_MS * MS {
        buffered - target
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_gaps() {
        assert_eq!(gap(None, 7), Gap::Next { lost: 0 });
        assert_eq!(gap(Some(7), 8), Gap::Next { lost: 0 });
        assert_eq!(gap(Some(7), 10), Gap::Next { lost: 2 });
        assert_eq!(gap(Some(u16::MAX), 0), Gap::Next { lost: 0 }, "wraps");
        assert_eq!(gap(Some(7), 57), Gap::Next { lost: 49 });
        assert_eq!(gap(Some(7), 58), Gap::Restart);
        assert_eq!(gap(Some(7), 7), Gap::Skip, "duplicate");
        assert_eq!(gap(Some(7), 6), Gap::Skip, "late");
        assert_eq!(gap(Some(0), 0x8000), Gap::Restart);
        assert_eq!(gap(Some(0), 0x8001), Gap::Skip);
    }

    #[test]
    fn buffer_grows_to_the_cap() {
        assert_eq!(grow(START_MS * MS), (START_MS + 10) * MS);
        assert_eq!(grow(MAX_MS * MS - MS), MAX_MS * MS);
        assert_eq!(grow(MAX_MS * MS), MAX_MS * MS);
    }

    #[test]
    fn starvation_is_an_underrun_only_if_audio_returns_within_reach() {
        let t = std::time::Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut s = Starvation::default();
        assert_eq!(s.resume(ms(5)), None, "no starvation");
        s.begin(t);
        s.begin(ms(40));
        assert_eq!(s.resume(ms(150)), Some(Duration::from_millis(150)), "first start kept");
        assert_eq!(s.resume(ms(160)), None, "taken once");
        s.begin(t);
        assert_eq!(s.resume(ms(MAX_MS as u64)), Some(Duration::from_millis(MAX_MS as u64)));
        s.begin(t);
        assert_eq!(s.resume(ms(MAX_MS as u64 + 1)), None, "pause");
        // Disconnect, then a new stream: the end of the old one is no underrun.
        s.begin(t);
        s.clear();
        assert_eq!(s.resume(ms(10)), None);
    }

    #[test]
    fn buffer_decays_to_the_start_after_stable_playback() {
        let (floor, grown) = (START_MS * MS, (START_MS + 25) * MS);
        let quiet = DECAY_AFTER - Duration::from_millis(1);
        assert_eq!(decay(grown, floor, quiet), grown, "too soon");
        assert_eq!(decay(grown, floor, DECAY_AFTER), grown - DECAY_MS * MS);
        assert_eq!(decay(floor + 3 * MS, floor, DECAY_AFTER), floor, "clamped");
        assert_eq!(decay(floor, floor, Duration::from_secs(3600)), floor);
        // A user-chosen start below the default is kept as the floor.
        assert_eq!(decay(60 * MS, 40 * MS, DECAY_AFTER), 50 * MS);
        assert_eq!(decay(40 * MS, 60 * MS, DECAY_AFTER), 40 * MS, "never grows");
        let (mut target, mut steps) = (MAX_MS * MS, 0);
        while decay(target, floor, DECAY_AFTER) != target {
            target = decay(target, floor, DECAY_AFTER);
            steps += 1;
        }
        assert_eq!((target, steps), (floor, 13), "250 -> 120 ms in ~4.3 min");
    }

    #[test]
    fn fast_trim_sheds_excess_over_the_target() {
        let target = START_MS * MS;
        assert_eq!(fast_trim(0, target), 0);
        assert_eq!(
            fast_trim(target + FAST_TRIM_MS * MS, target),
            0,
            "hysteresis"
        );
        assert_eq!(
            fast_trim(target + FAST_TRIM_MS * MS + 1, target),
            FAST_TRIM_MS * MS + 1
        );
        assert_eq!(fast_trim(target + 300 * MS, target), 300 * MS);
    }

    #[test]
    fn buffer_override_is_bounded() {
        for v in [None, Some(""), Some("bad"), Some("-1")] {
            assert_eq!(buffer_ms(v), 120);
        }
        for (v, expected) in [("0", 40), ("80", 80), ("120", 120), ("9999", 250)] {
            assert_eq!(buffer_ms(Some(v)), expected);
        }
    }

    #[test]
    fn recording_tap_survives_mute_and_full_playback_queue() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let out = AudioOut {
            tx,
            state: Arc::default(),
        };
        let old = out.record();
        let tap = out.record();
        drop(old);
        out.set_muted(true);
        assert!(out.is_muted());
        for i in 0..257u16 {
            out.push(i, i as u32 * 480, 1000, &[9]);
        }
        assert_eq!(out.recording_drops(), 1);
        assert_eq!(tap.rx.try_iter().count(), 256);
        out.set_muted(false);
        out.push(258, 123_840, 2000, &[7]);
        assert_eq!(tap.rx.try_recv().unwrap().data, vec![7]);
    }

    #[test]
    fn latency_difference_has_direction_and_expires() {
        let a = AudioLatency {
            at_us: 10,
            buffer_us: 120_000,
            padding_us: 30_000,
            queue_us: 2000,
            stream_latency_us: 20_000,
            device_buffer_us: 40_000,
            playing: true,
        };
        let v = VideoLatency {
            at_us: 10,
            delay_us: 20_000,
            scanout: true,
        };
        assert_eq!(
            a.delay_us(),
            152_000,
            "diagnostics must not double count padding"
        );
        assert_eq!(
            latency_snapshot(Some(a), Some(v), 20).audio_minus_video_us,
            Some(132_000)
        );
        assert_eq!(
            latency_snapshot(
                Some(a),
                Some(VideoLatency {
                    delay_us: 200_000,
                    ..v
                }),
                20
            )
            .audio_minus_video_us,
            Some(-48_000)
        );
        assert!(
            latency_snapshot(Some(a), Some(v), 2_000_011)
                .audio_minus_video_us
                .is_none()
        );
        let buffering = latency_snapshot(
            Some(AudioLatency {
                playing: false,
                ..a
            }),
            Some(v),
            20,
        );
        assert!(buffering.audio.is_some());
        assert!(buffering.audio_minus_video_us.is_none());
    }
}

/// One log line every 10 s while audio flows.
#[derive(Default)]
struct Stats {
    since: Option<std::time::Instant>,
    packets: u64,
    lost: u64,
    errors: u64,
    underruns: u64,
    /// Output starved while the ring held audio (Linux: host xrun or late thread).
    xruns: u64,
    trims: u64,
    min_fill: usize,
    max_fill: usize,
    peak: f32,
}

impl Stats {
    fn report(&mut self, target: usize, now_us: u64) {
        let since = *self.since.get_or_insert_with(std::time::Instant::now);
        if since.elapsed() < Duration::from_secs(10) {
            return;
        }
        if self.packets > 0 {
            let db = 20.0 * self.peak.max(1e-6).log10();
            let xruns = if self.xruns > 0 {
                format!(" (+{} host xruns)", self.xruns)
            } else {
                String::new()
            };
            tracing::info!(
                "audio: {} packets, {} lost, {} undecodable, {} underruns{xruns}, {} trims, fill {}-{} ms, peak {db:.0} dBFS, buffer {} ms",
                self.packets,
                self.lost,
                self.errors,
                self.underruns,
                self.trims,
                self.min_fill,
                self.max_fill,
                target / MS
            );
            let s = latency(now_us);
            tracing::info!(audio = ?s.audio, video = ?s.video, audio_minus_video_us = ?s.audio_minus_video_us, "audio/video arrival latency");
        }
        *self = Self {
            since: Some(std::time::Instant::now()),
            min_fill: usize::MAX,
            ..Self::default()
        };
    }
}
