//! RTP/HEVC (RFC 7798) depacketizer that closes an access unit on the RTP
//! marker bit, the moment its last packet arrives.
//!
//! idevice's `HevcDepacketizer` instead closes a frame when the *next* frame's
//! first packet shows a new timestamp (up to one frame interval late) and, on
//! loss, waits for 128 more packets before skipping the gap. Here a gap just
//! marks the current access unit corrupt; there is no reorder buffer at all.

const NAL_AP: u8 = 48;
const NAL_FU: u8 = 49;
const START_CODE: [u8; 4] = [0, 0, 0, 1];
/// Largest access unit kept. The phone's biggest frames (iPad keyframes)
/// are a few MiB; anything past this is marked corrupt instead of growing
/// without end.
const MAX_AU: usize = 32 << 20;

/// A constant 14-byte footer the displayservice appends after the last
/// fragment of each coded-slice NAL. It is not HEVC; Apple's receiver strips
/// it (fact documented in pymobiledevice3's screen_stream.py). Matched as an
/// exact suffix, so it is a no-op if absent.
const DISPLAYSERVICE_TRAILER: [u8; 14] = [
    0x04, 0xf0, 0x0a, 0xc0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x04, 0xec, 0x0a, 0xb0, 0x03,
];

#[derive(Debug, Clone)]
pub struct AccessUnit {
    /// Annex-B byte stream for one picture (parameter sets included if sent).
    pub data: Vec<u8>,
    pub rtp_ts: u32,
    /// Contains an IRAP picture (NAL types 16..=21).
    pub key: bool,
    /// Contains VPS/SPS/PPS.
    pub params: bool,
    /// A packet was lost or a fragment was broken: do not decode.
    pub corrupt: bool,
    pub packets: u32,
    pub first_pkt_us: u64,
    pub last_pkt_us: u64,
}

#[derive(Debug, Default, Clone)]
pub struct DepackStats {
    pub packets: u64,
    pub gaps: u64,
    pub lost_packets: u64,
    pub late_packets: u64,
    pub aus: u64,
    pub corrupt_aus: u64,
    pub unterminated_aus: u64,
}

#[derive(Default)]
pub struct Depacketizer {
    au: Vec<u8>,
    /// Offset in `au` of the open FU's start code; its fragments are written
    /// straight into `au` and only count once the end fragment arrives.
    fu_start: Option<usize>,
    corrupt: bool,
    key: bool,
    params: bool,
    ts: Option<u32>,
    last_seq: Option<u16>,
    packets: u32,
    first_us: u64,
    last_us: u64,
    pub stats: DepackStats,
}

impl Depacketizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one RTP packet's fields; completed access units are appended to
    /// `out`.
    pub fn push(&mut self, seq: u16, timestamp: u32, marker: bool, payload: &[u8], now_us: u64, out: &mut Vec<AccessUnit>) {
        self.stats.packets += 1;
        let mut gap = false;

        if let Some(last) = self.last_seq {
            let delta = seq.wrapping_sub(last);
            if delta == 0 || delta >= 0x8000 {
                // Duplicate or arrived after we moved on: already counted lost.
                self.stats.late_packets += 1;
                return;
            }
            if delta > 1 {
                self.stats.gaps += 1;
                self.stats.lost_packets += (delta - 1) as u64;
                self.corrupt = true;
                self.drop_fu();
                gap = true;
            }
        }
        self.last_seq = Some(seq);

        // A new timestamp before we saw a marker: the previous AU's last packet
        // was lost. Flush what we have as corrupt.
        if let Some(ts) = self.ts
            && ts != timestamp
        {
            self.stats.unterminated_aus += 1;
            self.corrupt = true;
            self.finish(out);
            // The lost packet(s) may have belonged to this new AU as well.
            self.corrupt = gap;
        }
        if self.ts.is_none() {
            self.ts = Some(timestamp);
            self.first_us = now_us;
        }
        self.packets += 1;
        self.last_us = now_us;

        self.payload(payload);

        if marker {
            self.finish(out);
        }
    }

    fn payload(&mut self, p: &[u8]) {
        if p.len() < 2 {
            return;
        }
        match (p[0] >> 1) & 0x3f {
            NAL_AP => {
                let mut i = 2;
                while i + 2 <= p.len() {
                    let size = u16::from_be_bytes([p[i], p[i + 1]]) as usize;
                    i += 2;
                    let Some(nal) = p.get(i..i + size) else {
                        self.corrupt = true;
                        return;
                    };
                    self.nal(nal);
                    i += size;
                }
            }
            NAL_FU => {
                if p.len() < 3 {
                    self.corrupt = true;
                    return;
                }
                // Fragments are written straight into `au`: stop it there.
                if self.au.len() + START_CODE.len() + p.len() > MAX_AU {
                    self.corrupt = true;
                    self.drop_fu();
                    return;
                }
                let h = p[2];
                let (start, end, ty) = (h & 0x80 != 0, h & 0x40 != 0, h & 0x3f);
                if start {
                    self.drop_fu();
                    self.fu_start = Some(self.au.len());
                    self.au.extend_from_slice(&START_CODE);
                    self.au.push((p[0] & 0x81) | (ty << 1));
                    self.au.push(p[1]);
                } else if self.fu_start.is_none() {
                    // Middle/end fragment without its start.
                    self.corrupt = true;
                    return;
                }
                self.au.extend_from_slice(&p[3..]);
                if end && let Some(at) = self.fu_start.take() {
                    let body = at + START_CODE.len();
                    if self.au[body..].ends_with(&DISPLAYSERVICE_TRAILER) {
                        self.au.truncate(self.au.len() - DISPLAYSERVICE_TRAILER.len());
                    }
                    if self.au.len() == body {
                        self.au.truncate(at);
                    } else {
                        self.flag(self.au[body]);
                    }
                }
            }
            _ => self.nal(p),
        }
    }

    fn nal(&mut self, nal: &[u8]) {
        let nal = nal.strip_suffix(&DISPLAYSERVICE_TRAILER).unwrap_or(nal);
        if nal.is_empty() {
            return;
        }
        if self.au.len() + START_CODE.len() + nal.len() > MAX_AU {
            self.corrupt = true;
            return;
        }
        self.flag(nal[0]);
        if let Some(at) = self.fu_start.as_mut() {
            // A complete NAL arriving inside an open FU goes before it.
            self.au.splice(*at..*at, START_CODE.iter().chain(nal).copied());
            *at += START_CODE.len() + nal.len();
        } else {
            self.au.extend_from_slice(&START_CODE);
            self.au.extend_from_slice(nal);
        }
    }

    fn flag(&mut self, header: u8) {
        match (header >> 1) & 0x3f {
            16..=21 => self.key = true,
            32..=34 => self.params = true,
            _ => {}
        }
    }

    /// Discard the fragments of an unfinished FU.
    fn drop_fu(&mut self) {
        if let Some(at) = self.fu_start.take() {
            self.au.truncate(at);
        }
    }

    fn finish(&mut self, out: &mut Vec<AccessUnit>) {
        let Some(ts) = self.ts.take() else { return };
        if self.fu_start.is_some() {
            self.drop_fu();
            self.corrupt = true;
        }
        self.stats.aus += 1;
        if self.corrupt {
            self.stats.corrupt_aus += 1;
        }
        // Pre-size the next AU from this one to skip regrowing it.
        let cap = self.au.len() + self.au.len() / 4 + 64;
        out.push(AccessUnit {
            data: std::mem::replace(&mut self.au, Vec::with_capacity(cap)),
            rtp_ts: ts,
            key: self.key,
            params: self.params,
            corrupt: self.corrupt,
            packets: self.packets,
            first_pkt_us: self.first_us,
            last_pkt_us: self.last_us,
        });
        self.corrupt = false;
        self.key = false;
        self.params = false;
        self.packets = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pkt(u16, u32, bool, Vec<u8>);

    fn rtp(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Pkt {
        Pkt(seq, ts, marker, payload.to_vec())
    }

    fn feed(d: &mut Depacketizer, p: &Pkt, out: &mut Vec<AccessUnit>) {
        d.push(p.0, p.1, p.2, &p.3, 0, out);
    }

    #[test]
    fn an_oversized_access_unit_stops_growing_and_is_corrupt() {
        let mut d = Depacketizer::new();
        let mut out = vec![];
        let mut payload = vec![0x26, 0x01];
        payload.resize(60_000, 0xAA);
        let n = MAX_AU / payload.len() + 2;
        for seq in 0..n {
            feed(&mut d, &rtp(seq as u16, 10, seq == n - 1, &payload), &mut out);
        }
        assert_eq!(out.len(), 1);
        assert!(out[0].corrupt);
        assert!(out[0].data.len() <= MAX_AU);
        // Fragments of one huge NAL stop too (they are written into `au`).
        let mut fu = vec![0x62, 0x01, 0x93];
        fu.resize(60_000, 0xBB);
        for seq in 0..n {
            feed(&mut d, &rtp((n + seq) as u16, 20, false, &fu), &mut out);
            fu[2] = 0x13;
        }
        assert!(d.au.len() <= MAX_AU);
        assert!(d.corrupt);
    }

    #[test]
    fn single_nal_closes_on_marker() {
        let mut d = Depacketizer::new();
        let mut out = vec![];
        // IDR_W_RADL (type 19): first byte 19<<1 = 0x26
        feed(&mut d, &rtp(1, 10, true, &[0x26, 0x01, 0xAA]), &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].key && !out[0].corrupt);
        assert_eq!(out[0].data, vec![0, 0, 0, 1, 0x26, 0x01, 0xAA]);
    }

    #[test]
    fn fu_reassembly_and_trailer_strip() {
        let mut d = Depacketizer::new();
        let mut out = vec![];
        // FU indicator type 49: 49<<1 = 0x62. FU header: S + type 1.
        feed(&mut d, &rtp(1, 10, false, &[0x62, 0x01, 0x81, 0xBB]), &mut out);
        let mut end = vec![0x62, 0x01, 0x41, 0xCC];
        end.extend_from_slice(&DISPLAYSERVICE_TRAILER);
        feed(&mut d, &rtp(2, 10, true, &end), &mut out);
        assert_eq!(out.len(), 1);
        assert!(!out[0].corrupt && !out[0].key);
        assert_eq!(out[0].data, vec![0, 0, 0, 1, 0x02, 0x01, 0xBB, 0xCC]);
    }

    #[test]
    fn gap_marks_corrupt_and_lost_marker_flushes() {
        let mut d = Depacketizer::new();
        let mut out = vec![];
        feed(&mut d, &rtp(1, 10, false, &[0x02, 0x01, 1]), &mut out);
        // seq 2 (the marker of ts=10) lost; next frame starts.
        feed(&mut d, &rtp(3, 20, true, &[0x02, 0x01, 2]), &mut out);
        assert_eq!(out.len(), 2);
        assert!(out[0].corrupt, "unterminated AU must be corrupt");
        assert!(out[1].corrupt, "AU after the gap is corrupt too");
        assert_eq!(d.stats.lost_packets, 1);
        feed(&mut d, &rtp(4, 30, true, &[0x02, 0x01, 3]), &mut out);
        assert!(!out[2].corrupt);
    }

    fn run(pkts: &[Pkt]) -> (Vec<AccessUnit>, DepackStats) {
        let mut d = Depacketizer::new();
        let mut out = vec![];
        for p in pkts {
            feed(&mut d, p, &mut out);
        }
        (out, d.stats)
    }

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| START_CODE.iter().chain(n.iter()).copied()).collect()
    }

    #[test]
    fn single_nal_param_flag_and_trailer() {
        let mut vps = vec![0x40, 0x01, 0x0C];
        vps.extend_from_slice(&DISPLAYSERVICE_TRAILER);
        let (out, _) = run(&[rtp(1, 10, false, &vps), rtp(2, 10, true, &[0x02, 0x01, 0xAA])]);
        assert_eq!(out.len(), 1);
        assert!(out[0].params && !out[0].key && !out[0].corrupt);
        assert_eq!(out[0].data, annexb(&[&[0x40, 0x01, 0x0C], &[0x02, 0x01, 0xAA]]));
        assert_eq!(out[0].packets, 2);
    }

    #[test]
    fn trailer_only_stripped_as_suffix() {
        let mut mid = vec![0x02, 0x01];
        mid.extend_from_slice(&DISPLAYSERVICE_TRAILER);
        mid.push(0xEE);
        let (out, _) = run(&[rtp(1, 10, true, &mid)]);
        assert_eq!(out[0].data, annexb(&[&mid]));
    }

    #[test]
    fn aggregation_packet() {
        // AP indicator 48<<1 = 0x60: VPS, then IDR.
        let ap = [0x60, 0x01, 0, 3, 0x40, 0x01, 0x0A, 0, 3, 0x26, 0x01, 0x0B];
        let (out, _) = run(&[rtp(1, 10, true, &ap)]);
        assert!(out[0].params && out[0].key && !out[0].corrupt);
        assert_eq!(out[0].data, annexb(&[&[0x40, 0x01, 0x0A], &[0x26, 0x01, 0x0B]]));
    }

    #[test]
    fn aggregation_packet_truncated() {
        let ap = [0x60, 0x01, 0, 3, 0x40, 0x01, 0x0A, 0, 9, 0x26, 0x01];
        let (out, _) = run(&[rtp(1, 10, true, &ap)]);
        assert!(out[0].params && !out[0].key && out[0].corrupt);
        assert_eq!(out[0].data, annexb(&[&[0x40, 0x01, 0x0A]]));
    }

    #[test]
    fn fu_start_middle_end_keyframe() {
        // FU header S|19, -, E|19; reconstructed header 19<<1 = 0x26.
        let (out, _) = run(&[
            rtp(1, 10, false, &[0x40, 0x01, 0x0C]),
            rtp(2, 10, false, &[0x62, 0x01, 0x93, 1, 2]),
            rtp(3, 10, false, &[0x62, 0x01, 0x13, 3]),
            rtp(4, 10, true, &[0x62, 0x01, 0x53, 4, 5]),
        ]);
        assert_eq!(out.len(), 1);
        assert!(out[0].key && out[0].params && !out[0].corrupt);
        assert_eq!(out[0].data, annexb(&[&[0x40, 0x01, 0x0C], &[0x26, 0x01, 1, 2, 3, 4, 5]]));
    }

    #[test]
    fn fu_start_and_end_in_one_packet() {
        let (out, _) = run(&[rtp(1, 10, true, &[0x62, 0x01, 0xC1, 9])]);
        assert!(!out[0].corrupt);
        assert_eq!(out[0].data, annexb(&[&[0x02, 0x01, 9]]));
    }

    #[test]
    fn fu_missing_middle_is_corrupt_and_dropped() {
        let (out, stats) = run(&[
            rtp(1, 10, false, &[0x02, 0x01, 0xAA]),
            rtp(2, 10, false, &[0x62, 0x01, 0x93, 1]),
            // seq 3 lost
            rtp(4, 10, true, &[0x62, 0x01, 0x53, 4]),
            rtp(5, 20, true, &[0x62, 0x01, 0xC1, 7]),
        ]);
        assert_eq!(out.len(), 2);
        assert!(out[0].corrupt && !out[0].key);
        assert_eq!(out[0].data, annexb(&[&[0x02, 0x01, 0xAA]]));
        assert!(!out[1].corrupt);
        assert_eq!(out[1].data, annexb(&[&[0x02, 0x01, 7]]));
        assert_eq!((stats.gaps, stats.lost_packets, stats.corrupt_aus), (1, 1, 1));
    }

    #[test]
    fn fu_end_without_start_is_corrupt() {
        let (out, _) = run(&[rtp(1, 10, true, &[0x62, 0x01, 0x41, 4])]);
        assert!(out[0].corrupt);
        assert!(out[0].data.is_empty());
    }

    #[test]
    fn fu_too_short_is_corrupt() {
        let (out, _) = run(&[rtp(1, 10, false, &[0x62, 0x01, 0x81, 1]), rtp(2, 10, false, &[0x62, 0x01]), rtp(3, 10, true, &[0x62, 0x01, 0x41, 2])]);
        assert!(out[0].corrupt);
        assert_eq!(out[0].data, annexb(&[&[0x02, 0x01, 1, 2]]));
    }

    #[test]
    fn fu_unterminated_at_marker_is_dropped() {
        let (out, stats) = run(&[
            rtp(1, 10, false, &[0x40, 0x01, 0x0C]),
            rtp(2, 10, true, &[0x62, 0x01, 0x93, 1]),
            // An end fragment after the AU closed has no start.
            rtp(3, 20, true, &[0x62, 0x01, 0x53, 2]),
        ]);
        assert!(out[0].corrupt && out[0].params && !out[0].key);
        assert_eq!(out[0].data, annexb(&[&[0x40, 0x01, 0x0C]]));
        assert!(out[1].corrupt && out[1].data.is_empty());
        assert_eq!(stats.corrupt_aus, 2);
    }

    #[test]
    fn fu_open_when_marker_lost_is_dropped() {
        let (out, stats) = run(&[
            rtp(1, 10, false, &[0x02, 0x01, 0xAA]),
            rtp(2, 10, false, &[0x62, 0x01, 0x81, 1]),
            rtp(3, 20, true, &[0x02, 0x01, 0xBB]),
        ]);
        assert_eq!(out.len(), 2);
        assert!(out[0].corrupt);
        assert_eq!(out[0].data, annexb(&[&[0x02, 0x01, 0xAA]]));
        assert!(!out[1].corrupt);
        assert_eq!(out[1].data, annexb(&[&[0x02, 0x01, 0xBB]]));
        assert_eq!(stats.unterminated_aus, 1);
    }

    #[test]
    fn fu_restart_discards_previous_fragments() {
        let (out, _) = run(&[rtp(1, 10, false, &[0x62, 0x01, 0x81, 1]), rtp(2, 10, false, &[0x62, 0x01, 0x93, 2]), rtp(3, 10, true, &[0x62, 0x01, 0x53, 3])]);
        assert!(!out[0].corrupt && out[0].key);
        assert_eq!(out[0].data, annexb(&[&[0x26, 0x01, 2, 3]]));
    }

    #[test]
    fn nal_inside_open_fu_comes_first() {
        let ap = [0x60, 0x01, 0, 3, 0x40, 0x01, 0x0A, 0, 3, 0x42, 0x01, 0x0B];
        let (out, _) = run(&[
            rtp(1, 10, false, &[0x62, 0x01, 0x81, 1]),
            rtp(2, 10, false, &[0x02, 0x01, 0xAA]),
            rtp(3, 10, false, &ap),
            rtp(4, 10, true, &[0x62, 0x01, 0x41, 2]),
        ]);
        assert!(!out[0].corrupt && out[0].params);
        assert_eq!(
            out[0].data,
            annexb(&[&[0x02, 0x01, 0xAA], &[0x40, 0x01, 0x0A], &[0x42, 0x01, 0x0B], &[0x02, 0x01, 1, 2]])
        );
    }

    #[test]
    fn fu_trailer_stripped_across_fragments() {
        // The trailer split over two fragments is still an exact suffix.
        let t = DISPLAYSERVICE_TRAILER;
        let mut a = vec![0x62, 0x01, 0x81, 1];
        a.extend_from_slice(&t[..5]);
        let mut b = vec![0x62, 0x01, 0x41];
        b.extend_from_slice(&t[5..]);
        let (out, _) = run(&[rtp(1, 10, false, &a), rtp(2, 10, true, &b)]);
        assert_eq!(out[0].data, annexb(&[&[0x02, 0x01, 1]]));
    }

    #[test]
    fn fu_that_is_only_trailer_emits_nothing() {
        // Reconstructed header (0x62 & 0x81) | 2 << 1 = 0x04, then 0xf0: the
        // whole NAL equals the trailer and is stripped to nothing.
        let t = DISPLAYSERVICE_TRAILER;
        let mut p = vec![0x62, t[1], 0xC2];
        p.extend_from_slice(&t[2..]);
        let (out, _) = run(&[rtp(1, 10, false, &[0x26, 0x01, 0xAA]), rtp(2, 10, true, &p)]);
        assert!(!out[0].corrupt && out[0].key && !out[0].params);
        assert_eq!(out[0].data, annexb(&[&[0x26, 0x01, 0xAA]]));
    }

    #[test]
    fn consecutive_aus_are_independent() {
        let mut d = Depacketizer::new();
        let mut out = vec![];
        let big: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
        let mut seq = 0u16;
        for ts in 1..=3u32 {
            let chunks: Vec<&[u8]> = big.chunks(1000).collect();
            for (i, c) in chunks.iter().enumerate() {
                let mut h = 0x01;
                if i == 0 {
                    h |= 0x80;
                }
                if i == chunks.len() - 1 {
                    h |= 0x40;
                }
                let mut p = vec![0x62, 0x01, h];
                p.extend_from_slice(c);
                seq += 1;
                feed(&mut d, &rtp(seq, ts, i == chunks.len() - 1, &p), &mut out);
            }
        }
        let mut nal = vec![0x02, 0x01];
        nal.extend_from_slice(&big);
        assert_eq!(out.len(), 3);
        for (i, au) in out.iter().enumerate() {
            assert_eq!(au.rtp_ts, i as u32 + 1);
            assert!(!au.corrupt && au.packets == 3);
            assert_eq!(au.data, annexb(&[&nal]));
        }
    }
}
