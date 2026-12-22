//! RTP sample positions relative to the first video keyframe.
use super::{AudioPacket, Gap, RATE, gap};

#[derive(Default)]
pub(super) struct PacketClock {
    last: Option<(u16, u32, i64)>,
}

impl PacketClock {
    pub(super) fn position(&mut self, p: &AudioPacket, start_us: u64) -> Option<(i64, bool)> {
        let gap = gap(self.last.map(|l| l.0), p.seq);
        if gap == Gap::Skip {
            return None;
        }
        let delta = self
            .last
            .map_or(0, |l| p.rtp_ts.wrapping_sub(l.1) as i32 as i64);
        let restart = gap == Gap::Restart || !(0..=RATE as i64 * 5).contains(&delta);
        let position = match self.last {
            Some((_, _, pos)) if !restart => pos + delta,
            _ => ((p.arrival_us as i128 - start_us as i128) * RATE as i128 / 1_000_000) as i64,
        };
        self.last = Some((p.seq, p.rtp_ts, position));
        Some((position, restart))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(seq: u16, rtp_ts: u32, arrival_us: u64) -> AudioPacket {
        AudioPacket {
            seq,
            rtp_ts,
            arrival_us,
            data: vec![1, 2],
        }
    }

    #[test]
    fn recording_clock_uses_rtp_and_keyframe_epoch() {
        let mut clock = PacketClock::default();
        let start = 1_000_000;
        assert_eq!(
            clock.position(&packet(65535, u32::MAX - 479, start - 5_000), start),
            Some((-240, false))
        );
        assert_eq!(
            clock.position(&packet(0, 0, start + 40_000), start),
            Some((240, false)),
            "arrival jitter is ignored"
        );
        assert_eq!(
            clock.position(&packet(2, 960, start + 41_000), start),
            Some((1200, false)),
            "missing packet leaves a gap"
        );
        assert_eq!(clock.position(&packet(2, 960, start + 42_000), start), None);
        assert_eq!(clock.position(&packet(1, 480, start + 43_000), start), None);
        assert_eq!(
            clock.position(&packet(80, 0, start + 100_000), start),
            Some((4800, true)),
            "restart reanchors to arrival"
        );
    }

    #[test]
    fn timestamp_discontinuities_reanchor_but_five_second_gap_does_not() {
        let start = 1_000_000;
        for (delta, expected) in [
            (240_000i32, (240_000, false)),
            (240_001, (48_000, true)),
            (-1, (48_000, true)),
        ] {
            let mut clock = PacketClock::default();
            assert_eq!(
                clock.position(&packet(1, 5000, start), start),
                Some((0, false))
            );
            assert_eq!(
                clock.position(
                    &packet(2, 5000u32.wrapping_add_signed(delta), start + 1_000_000),
                    start
                ),
                Some(expected)
            );
        }
    }
}
