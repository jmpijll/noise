//! Source frame ordering for AV1 decoders. Deliver temporal units in
//! sequence order, never feed a delta frame across a gap, and resynchronise on
//! the next key frame.
use std::time::Duration;

use tokio::time::Instant;

use bytes::Bytes;

/// Frames that may wait for a missing earlier frame (streams can complete out of order).
const REORDER: usize = 4;
/// Longest wait for a missing frame before declaring it lost.
pub const REORDER_WAIT: Duration = Duration::from_millis(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub sequence: u8,
    pub keyframe: bool,
    pub rtp_time: u32,
    pub payload: Bytes,
}

#[derive(Default)]
pub struct Gate {
    next: Option<u8>,
    last_rtp: Option<u32>,
    pending: Vec<Unit>,
    since: Option<Instant>,
    /// A frame was lost; the caller should ask the source for a key frame.
    pub lost: bool,
}

impl Gate {
    pub fn synced(&self) -> bool {
        self.next.is_some()
    }

    /// Forget the decoder position, e.g. after the caller dropped a frame.
    pub fn reset(&mut self) {
        self.next = None;
        self.pending.clear();
        self.since = None;
        self.lost = true;
    }

    /// Accept one received unit; returns the units to decode, in order.
    pub fn push(&mut self, unit: Unit, now: Instant) -> Vec<Unit> {
        let mut out = Vec::new();
        // The eight-bit sequence alone cannot distinguish a late keyframe
        // from a fresh recovery frame after a long gap.
        if unit.keyframe
            && self
                .last_rtp
                .is_some_and(|last| unit.rtp_time.wrapping_sub(last) as i32 <= 0)
        {
            return out;
        }
        match self.next {
            None if unit.keyframe => self.emit(unit, &mut out),
            None => self.lost = true,
            Some(next) => {
                let ahead = unit.sequence.wrapping_sub(next) as i8;
                if ahead == 0 || unit.keyframe {
                    // A shown AV1 key frame refreshes every reference: skip the gap.
                    self.pending.retain(|p| {
                        p.sequence.wrapping_sub(unit.sequence) as i8 > 0
                            && (!unit.keyframe || p.rtp_time.wrapping_sub(unit.rtp_time) as i32 > 0)
                    });
                    self.emit(unit, &mut out);
                } else if ahead > 0 && !self.pending.iter().any(|p| p.sequence == unit.sequence) {
                    self.pending.push(unit);
                    self.since.get_or_insert(now);
                    if self.pending.len() > REORDER {
                        self.give_up();
                    }
                }
                // Late or duplicate frames are dropped.
            }
        }
        self.drain(&mut out);
        out
    }

    /// Declare a missing frame lost once it has been awaited too long.
    pub fn expire(&mut self, now: Instant) {
        if self
            .since
            .is_some_and(|since| now.duration_since(since) >= REORDER_WAIT)
        {
            self.give_up();
        }
    }

    fn emit(&mut self, unit: Unit, out: &mut Vec<Unit>) {
        self.next = Some(unit.sequence.wrapping_add(1));
        self.last_rtp = Some(unit.rtp_time);
        out.push(unit);
    }

    fn drain(&mut self, out: &mut Vec<Unit>) {
        while let Some(next) = self.next
            && let Some(i) = self.pending.iter().position(|p| p.sequence == next)
        {
            let unit = self.pending.remove(i);
            self.emit(unit, out);
        }
        if self.pending.is_empty() {
            self.since = None;
        }
    }

    /// Pending frames are deltas (key frames are emitted on arrival): all
    /// depend on the lost frame.
    fn give_up(&mut self) {
        self.lost = true;
        self.next = None;
        self.pending.clear();
        self.since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(sequence: u8, keyframe: bool) -> Unit {
        Unit {
            sequence,
            keyframe,
            rtp_time: u32::from(sequence) * 3000,
            payload: Bytes::from_static(&[0x12, 0]),
        }
    }

    fn seqs(units: &[Unit]) -> Vec<u8> {
        units.iter().map(|u| u.sequence).collect()
    }

    #[test]
    fn starts_on_keyframe_and_reorders_across_wrap() {
        let now = Instant::now();
        let mut g = Gate::default();
        assert!(g.push(unit(254, false), now).is_empty() && g.lost);
        g.lost = false;
        assert_eq!(seqs(&g.push(unit(255, true), now)), [255]);
        assert!(g.push(unit(1, false), now).is_empty());
        assert_eq!(seqs(&g.push(unit(0, false), now)), [0, 1]);
        assert!(g.push(unit(0, false), now).is_empty(), "duplicate dropped");
        assert!(!g.lost);
    }

    #[test]
    fn gap_waits_then_requires_keyframe() {
        let now = Instant::now();
        let mut g = Gate::default();
        g.push(unit(10, true), now);
        assert!(g.push(unit(12, false), now).is_empty());
        g.expire(now + Duration::from_millis(10));
        assert!(g.synced());
        g.expire(now + REORDER_WAIT);
        assert!(g.lost && !g.synced());
        assert!(g.push(unit(13, false), now).is_empty());
        assert_eq!(seqs(&g.push(unit(20, true), now)), [20]);
        assert_eq!(seqs(&g.push(unit(21, false), now)), [21]);
    }

    #[test]
    fn newer_rtp_time_accepts_a_keyframe_after_a_long_gap() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert_eq!(seqs(&gate.push(unit(10, true), now)), [10]);
        assert_eq!(seqs(&gate.push(unit(180, true), now)), [180]);
        gate.reset();
        assert!(gate.push(unit(10, true), now).is_empty());
        assert_eq!(seqs(&gate.push(unit(182, true), now)), [182]);
    }

    #[test]
    fn keyframe_ahead_skips_gap_and_overflow_drops_deltas() {
        let now = Instant::now();
        let mut g = Gate::default();
        g.push(unit(1, true), now);
        assert!(g.push(unit(3, false), now).is_empty());
        assert_eq!(seqs(&g.push(unit(5, true), now)), [5]);
        for s in [7, 8, 9, 10] {
            assert!(g.push(unit(s, false), now).is_empty());
        }
        assert!(!g.lost);
        // Fifth buffered frame overflows: 6 is lost, every buffered delta dropped.
        assert!(g.push(unit(11, false), now).is_empty());
        assert!(g.lost && !g.synced());
        assert_eq!(seqs(&g.push(unit(12, true), now)), [12]);
    }
}
