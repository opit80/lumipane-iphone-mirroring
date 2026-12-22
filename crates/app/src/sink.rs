//! Network-thread side of the video path: RTP -> access units -> decoder.

use std::sync::{
    Arc,
    atomic::Ordering::Relaxed,
    mpsc,
};

use device::{DeviceInfo, KeyframeRequester, MediaSink};
use video::{AccessUnit, DecodeQueue, DecoderInput, Depacketizer};

use crate::metrics::Counters;

pub struct VideoSink {
    depack: Depacketizer,
    out: Vec<AccessUnit>,
    tx: mpsc::Sender<DecoderInput>,
    queue: Arc<DecodeQueue>,
    waiting_key: bool,
    shared: Arc<crate::state::Shared>,
    reported_lost: u64,
}

impl VideoSink {
    pub fn new(tx: mpsc::Sender<DecoderInput>, queue: Arc<DecodeQueue>, shared: Arc<crate::state::Shared>) -> Self {
        Self { depack: Depacketizer::new(), out: Vec::new(), tx, queue, waiting_key: true, shared, reported_lost: 0 }
    }

    fn c(&self) -> &Counters {
        &self.shared.counters
    }
}

impl MediaSink for VideoSink {
    fn session_started(&mut self, info: &DeviceInfo, _keyframes: KeyframeRequester) {
        // The device's panel, before its first frame is drawn (an iPad's
        // differs from the iPhone default; the window follows on Connected).
        self.shared.view.lock().unwrap().screen = (info.screen_w, info.screen_h);
        // Local patch: the model and colour of the body drawn around it.
        crate::models::connected(
            &info.product_type,
            (info.screen_w, info.screen_h),
            &info.device_color,
            &info.enclosure_color,
        );
        self.depack = Depacketizer::new();
        self.reported_lost = 0;
        self.waiting_key = true;
        let _ = self.tx.send(DecoderInput::Reset);
    }

    fn rtp(&mut self, seq: u16, ts: u32, marker: bool, payload: &[u8], rx_us: u64) -> bool {
        self.depack.push(seq, ts, marker, payload, rx_us, &mut self.out);
        let lost = self.depack.stats.lost_packets;
        if lost != self.reported_lost {
            self.c().lost_packets.fetch_add(lost - self.reported_lost, Relaxed);
            self.reported_lost = lost;
        }
        let mut need_keyframe = false;
        // Reuse the buffer: this runs for every packet.
        let mut aus = std::mem::take(&mut self.out);
        for au in aus.drain(..) {
            // Never feed the decoder a broken picture or a delta without its
            // reference: drop until the next keyframe, and ask for it now.
            if au.corrupt {
                self.c().corrupt_aus.fetch_add(1, Relaxed);
                self.waiting_key = true;
                need_keyframe = true;
                continue;
            }
            // A decoder that fell behind catches up at the next keyframe
            // instead of decoding an ever older backlog.
            if !au.key && !au.params && self.queue.backlogged() {
                self.waiting_key = true;
            }
            if self.waiting_key && !au.key {
                self.c().skipped_until_key.fetch_add(1, Relaxed);
                need_keyframe = true;
                continue;
            }
            self.waiting_key = false;
            if let Some(rec) = self.shared.recording.lock().unwrap().as_ref() {
                let _ = rec.send(crate::record::Msg::Au(au.data.clone(), au.rtp_ts, au.first_pkt_us, au.key));
            }
            self.queue.send(&self.tx, au);
        }
        self.out = aus;
        if need_keyframe {
            self.c().keyframe_requests.fetch_add(1, Relaxed);
        }
        need_keyframe
    }

    fn session_ended(&mut self) {
        let _ = self.tx.send(DecoderInput::Reset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDR: &[u8] = &[0x26, 0x01, 0xAA];
    const DELTA: &[u8] = &[0x02, 0x01, 0xAA];
    const VPS: &[u8] = &[0x40, 0x01, 0x0C];

    /// One AU of single-NAL packets; returns whether a keyframe was requested.
    fn push(sink: &mut VideoSink, seq: &mut u16, nals: &[&[u8]]) -> bool {
        let ts = u32::from(*seq) * 1000;
        let mut request = false;
        for (i, nal) in nals.iter().enumerate() {
            *seq += 1;
            request |= sink.rtp(*seq, ts, i + 1 == nals.len(), nal, 0);
        }
        request
    }

    #[test]
    fn backlog_drops_deltas_until_a_keyframe_but_never_keyframes_or_params() {
        let (tx, rx) = mpsc::channel();
        let queue = Arc::new(DecodeQueue::default());
        let mut sink = VideoSink::new(tx, queue.clone(), Arc::default());
        let seq = &mut 0;
        let full = DecodeQueue::MAX_PENDING + 1;
        assert!(!push(&mut sink, seq, &[IDR]));
        for _ in 1..full {
            assert!(!push(&mut sink, seq, &[DELTA]));
        }
        assert_eq!(queue.pending(), full);
        assert!(!push(&mut sink, seq, &[VPS, DELTA]), "parameter sets pass");
        assert!(push(&mut sink, seq, &[DELTA]), "dropped; keyframe requested");
        assert_eq!(queue.pending(), full + 1);
        assert!(!push(&mut sink, seq, &[IDR]), "keyframes pass a backlog");
        assert_eq!(queue.pending(), full + 2);
        assert!(push(&mut sink, seq, &[DELTA]), "still behind");
        while queue.pending() > 0 {
            queue.recv(&rx).unwrap();
        }
        // The decoder caught up, yet deltas still wait for the keyframe.
        assert!(push(&mut sink, seq, &[DELTA]));
        assert!(!push(&mut sink, seq, &[IDR]));
        assert!(!push(&mut sink, seq, &[DELTA]));
        assert_eq!(queue.pending(), 2);
    }
}
