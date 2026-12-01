//! Bounded per-tile media-clock presentation scheduler.
//!
//! Schedules decoded frames for a single tile using ONLY the decoder's 90 kHz
//! RTP media timestamps and local decode-arrival `Instant`s. Each tile tracks
//! its own independent producer clock without consulting private source QPC
//! truth or coupling across tiles.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Upper bound on `PresentationConfig::pace_buffer_ms`.
pub(super) const MAX_PACE_BUFFER_MS: u32 = 16;

/// Bounded per-slot CUDA staging pool size when pacing is enabled:
/// up to 4 queued frames + 1 checked out for upload / being copied by NVDEC.
pub(super) const MAX_PACED_SLOT_BUFFERS: usize = 5;

/// Maximum queued frames per slot in paced mode.
pub(super) const MAX_PACED_QUEUE_LEN: usize = 4;

/// 10 seconds in 90 kHz RTP ticks (exact integer seconds; zero rebase drift).
const REBASE_INTERVAL_TICKS: i32 = 900_000;

/// Media discontinuity / stall gap in 90 kHz RTP ticks (150 ms) that resets the clock.
const MAX_MEDIA_GAP_TICKS: i32 = 13_500;

/// Local arrival silence threshold that resets the clock.
const MAX_ARRIVAL_GAP: Duration = Duration::from_millis(150);

/// Large upward step in arrival-minus-media offset that resets the clock.
const MAX_LATENCY_STEP: Duration = Duration::from_millis(120);

/// Largest inter-frame media interval incorporated into the cadence EMA.
const MAX_EMA_STEP: Duration = Duration::from_millis(50);

/// Hard ceiling on per-frame hold time above local decode arrival.
const MAX_HOLD_CAP: Duration = Duration::from_millis(20);

/// Upper cap on the anti-supersede inter-present spacing floor.
const MAX_MIN_STEP: Duration = Duration::from_micros(7_500);

/// Fraction (`85 / 100`) of observed media interval used as the minimum
/// inter-present spacing floor (~7.08 ms at 120 fps, above a 144 Hz / 6.94 ms
/// interval while draining bursts at ~1.25 ms per frame).
const MIN_STEP_NUM: u64 = 85;
const MIN_STEP_DEN: u64 = 100;

/// Slow upward lower-envelope drift per frame to absorb clock skew and route
/// latency increases without ratcheting on transient bursts.
const MAX_DRIFT_PER_FRAME: Duration = Duration::from_micros(40);
const DRIFT_DIVISOR: u32 = 64;

/// Additional slack beyond `max_hold` before live catchup skips an overdue head
/// frame when a fresher frame is already due.
const STALE_CATCHUP_SLACK: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PacerStats {
    pub(super) queue_drops: u64,
    pub(super) catchup_drops: u64,
    pub(super) clock_resets: u64,
    pub(super) hold_clamps: u64,
    pub(super) max_queue_depth: usize,
}

pub(super) struct QueuedFrame<T> {
    pub(super) payload: T,
    pub(super) timestamp: i64,
    pub(super) decoded_at: Instant,
    pub(super) due_at: Instant,
    pub(super) is_reset: bool,
    pub(super) clamped_at_enqueue: bool,
}

pub(super) enum PollDecision<T> {
    Empty,
    Ready(T),
    WaitUntil(Instant),
}

struct ClockAnchor {
    anchor_rtp: u32,
    anchor_time: Instant,
    last_rtp: u32,
    last_arrival: Instant,
}

/// Bounded per-slot frame queue and independent RTP/arrival presentation pacer.
pub(super) struct SlotPacer<T> {
    cushion: Duration,
    max_hold: Duration,
    max_queue_len: usize,
    queue: VecDeque<QueuedFrame<T>>,
    clock: Option<ClockAnchor>,
    media_step_ema: Option<Duration>,
    last_presented_at: Option<Instant>,
    stats: PacerStats,
}

impl<T> SlotPacer<T> {
    pub(super) fn new(pace_buffer_ms: u32) -> Self {
        let cushion = Duration::from_millis(u64::from(pace_buffer_ms));
        let max_hold = if pace_buffer_ms > 0 {
            Duration::from_millis(u64::from(pace_buffer_ms).saturating_mul(2)).min(MAX_HOLD_CAP)
        } else {
            Duration::ZERO
        };
        let max_queue_len = if pace_buffer_ms > 0 {
            MAX_PACED_QUEUE_LEN
        } else {
            1
        };
        Self {
            cushion,
            max_hold,
            max_queue_len,
            queue: VecDeque::with_capacity(max_queue_len),
            clock: None,
            media_step_ema: None,
            last_presented_at: None,
            stats: PacerStats::default(),
        }
    }

    pub(super) fn is_paced(&self) -> bool {
        !self.cushion.is_zero()
    }

    pub(super) fn len(&self) -> usize {
        self.queue.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub(super) fn stats(&self) -> PacerStats {
        self.stats
    }

    /// Enqueue a newly decoded frame, evicting the oldest queued frame if at capacity.
    pub(super) fn push(
        &mut self,
        payload: T,
        timestamp: i64,
        decoded_at: Instant,
        mut on_drop: impl FnMut(T),
    ) {
        if !self.is_paced() {
            while let Some(old) = self.queue.pop_front() {
                on_drop(old.payload);
            }
            self.queue.push_back(QueuedFrame {
                payload,
                timestamp,
                decoded_at,
                due_at: decoded_at,
                is_reset: false,
                clamped_at_enqueue: false,
            });
            return;
        }

        let (due_at, is_reset, clamped_at_enqueue) = self.schedule_arrival(timestamp, decoded_at);
        while self.queue.len() >= self.max_queue_len {
            if let Some(old) = self.queue.pop_front() {
                self.stats.queue_drops += 1;
                on_drop(old.payload);
            }
        }
        self.queue.push_back(QueuedFrame {
            payload,
            timestamp,
            decoded_at,
            due_at,
            is_reset,
            clamped_at_enqueue,
        });
        self.stats.max_queue_depth = self.stats.max_queue_depth.max(self.queue.len());
    }

    /// Reclaim the oldest queued payload when the bounded staging pool has no free
    /// buffers left for the decoder thread.
    pub(super) fn reclaim_oldest(&mut self) -> Option<T> {
        let old = self.queue.pop_front()?;
        if self.is_paced() {
            self.stats.queue_drops += 1;
        }
        Some(old.payload)
    }

    /// Pop the oldest queued frame immediately (used in immediate/pair mode and
    /// during graceful shutdown draining).
    pub(super) fn pop_immediate(&mut self) -> Option<QueuedFrame<T>> {
        self.queue.pop_front()
    }

    /// Evaluate the queue at `now`: apply live catchup if overdue backlog has
    /// accumulated, pop the front frame if due, or return the next wakeup time.
    pub(super) fn poll_due(
        &mut self,
        now: Instant,
        mut on_drop: impl FnMut(T),
    ) -> PollDecision<QueuedFrame<T>> {
        if self.queue.is_empty() {
            return PollDecision::Empty;
        }
        if !self.is_paced() {
            return match self.queue.pop_front() {
                Some(frame) => PollDecision::Ready(frame),
                None => PollDecision::Empty,
            };
        }

        // Live catchup: skip older overdue frames only when a newer frame is
        // already due, and never drop the last remaining frame in the queue.
        while self.queue.len() >= 2 {
            let front_age = now.saturating_duration_since(self.queue[0].decoded_at);
            let second_due = self.queue[1].due_at <= now;
            let full_backlog_overdue = self.queue.len() >= self.max_queue_len && second_due;
            let stale_front_overdue = front_age > self.max_hold + STALE_CATCHUP_SLACK && second_due;
            if full_backlog_overdue || stale_front_overdue {
                if let Some(old) = self.queue.pop_front() {
                    self.stats.catchup_drops += 1;
                    on_drop(old.payload);
                }
            } else {
                break;
            }
        }

        let (eff_due, clamped_by_step) = self.effective_due(&self.queue[0]);
        if eff_due <= now {
            let frame = self.queue.pop_front().expect("queue checked non-empty");
            if clamped_by_step && !frame.clamped_at_enqueue {
                self.stats.hold_clamps += 1;
            }
            PollDecision::Ready(frame)
        } else {
            PollDecision::WaitUntil(eff_due)
        }
    }

    /// Record when a successful `Present` completed for this slot so subsequent
    /// burst arrivals observe the minimum inter-present spacing floor.
    pub(super) fn note_presented(&mut self, presented_at: Instant) {
        self.last_presented_at = Some(presented_at);
    }

    /// Drain all remaining payloads (used during teardown buffer cleanup).
    pub(super) fn drain_all(&mut self) -> impl Iterator<Item = T> + '_ {
        self.queue.drain(..).map(|frame| frame.payload)
    }

    fn schedule_arrival(&mut self, timestamp: i64, decoded_at: Instant) -> (Instant, bool, bool) {
        let curr_rtp = timestamp as u32;
        let mut is_reset = false;

        match self.clock.as_mut() {
            None => {
                self.clock = Some(ClockAnchor {
                    anchor_rtp: curr_rtp,
                    anchor_time: decoded_at,
                    last_rtp: curr_rtp,
                    last_arrival: decoded_at,
                });
                self.media_step_ema = None;
                is_reset = true;
            }
            Some(anchor) => {
                let drtp = curr_rtp.wrapping_sub(anchor.last_rtp) as i32;
                let arrival_gap = decoded_at.saturating_duration_since(anchor.last_arrival);
                if drtp <= 0 || drtp > MAX_MEDIA_GAP_TICKS || arrival_gap > MAX_ARRIVAL_GAP {
                    *anchor = ClockAnchor {
                        anchor_rtp: curr_rtp,
                        anchor_time: decoded_at,
                        last_rtp: curr_rtp,
                        last_arrival: decoded_at,
                    };
                    self.media_step_ema = None;
                    self.stats.clock_resets += 1;
                    is_reset = true;
                } else {
                    let dmedia = rtp_ticks_to_duration(drtp as u32);
                    if dmedia <= MAX_EMA_STEP {
                        self.media_step_ema = Some(match self.media_step_ema {
                            None => dmedia,
                            Some(prev) => {
                                let ema_ns = (prev.as_nanos() * 7 + dmedia.as_nanos()) / 8;
                                Duration::from_nanos(ema_ns as u64)
                            }
                        });
                    }

                    // Keep anchor within 10s of current RTP so 32-bit wraparound never
                    // causes overflow or precision loss.
                    let mut since_anchor = curr_rtp.wrapping_sub(anchor.anchor_rtp) as i32;
                    while since_anchor >= REBASE_INTERVAL_TICKS {
                        anchor.anchor_rtp =
                            anchor.anchor_rtp.wrapping_add(REBASE_INTERVAL_TICKS as u32);
                        anchor.anchor_time += Duration::from_secs(10);
                        since_anchor -= REBASE_INTERVAL_TICKS;
                    }

                    if since_anchor < 0 {
                        *anchor = ClockAnchor {
                            anchor_rtp: curr_rtp,
                            anchor_time: decoded_at,
                            last_rtp: curr_rtp,
                            last_arrival: decoded_at,
                        };
                        self.media_step_ema = None;
                        self.stats.clock_resets += 1;
                        is_reset = true;
                    } else {
                        let expected_base =
                            anchor.anchor_time + rtp_ticks_to_duration(since_anchor as u32);
                        if decoded_at < expected_base {
                            // Faster arrival than baseline: pull lower envelope down immediately.
                            anchor.anchor_rtp = curr_rtp;
                            anchor.anchor_time = decoded_at;
                        } else {
                            let excess = decoded_at.duration_since(expected_base);
                            if excess > MAX_LATENCY_STEP {
                                anchor.anchor_rtp = curr_rtp;
                                anchor.anchor_time = decoded_at;
                                self.media_step_ema = None;
                                self.stats.clock_resets += 1;
                                is_reset = true;
                            } else {
                                let drift = (excess / DRIFT_DIVISOR).min(MAX_DRIFT_PER_FRAME);
                                anchor.anchor_time += drift;
                            }
                        }
                        anchor.last_rtp = curr_rtp;
                        anchor.last_arrival = decoded_at;
                    }
                }
            }
        }

        if is_reset {
            // Present first picture and post-gap/restart recovery immediately so
            // cold-start and stall-recovery gaps pay zero extra pacing hold.
            return (decoded_at, true, false);
        }

        let anchor = self.clock.as_ref().expect("clock initialized above");
        let since_anchor = curr_rtp.wrapping_sub(anchor.anchor_rtp) as i32;
        let media_offset = if since_anchor > 0 {
            rtp_ticks_to_duration(since_anchor as u32)
        } else {
            Duration::ZERO
        };
        let raw_due = anchor.anchor_time + media_offset + self.cushion;
        let hold_ceiling = decoded_at + self.max_hold;
        if raw_due <= decoded_at {
            (decoded_at, false, false)
        } else if raw_due > hold_ceiling {
            self.stats.hold_clamps += 1;
            (hold_ceiling, false, true)
        } else {
            (raw_due, false, false)
        }
    }

    fn effective_due(&self, frame: &QueuedFrame<T>) -> (Instant, bool) {
        if frame.is_reset {
            return (frame.due_at, false);
        }
        let (Some(last_presented), Some(ema)) = (self.last_presented_at, self.media_step_ema)
        else {
            return (frame.due_at, false);
        };
        let min_step_ns = (ema.as_nanos() as u64).saturating_mul(MIN_STEP_NUM) / MIN_STEP_DEN;
        let min_step = Duration::from_nanos(min_step_ns)
            .min(MAX_MIN_STEP)
            .min(self.max_hold);
        let spaced = last_presented + min_step;
        if spaced <= frame.due_at {
            return (frame.due_at, false);
        }
        let hold_ceiling = frame.decoded_at + self.max_hold;
        if spaced > hold_ceiling {
            (hold_ceiling.max(frame.due_at), true)
        } else {
            (spaced, false)
        }
    }
}

/// Convert a positive 90 kHz RTP tick delta into a `Duration` (exact to 1 ns).
fn rtp_ticks_to_duration(ticks: u32) -> Duration {
    Duration::from_nanos((u64::from(ticks) * 100_000) / 9)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICKS_120FPS: i64 = 750;
    const FRAME_120FPS_US: u64 = 8_333;

    #[test]
    fn immediate_mode_keeps_single_latest_and_counts_no_paced_stats() {
        let mut pacer = SlotPacer::new(0);
        assert!(!pacer.is_paced());
        let t0 = Instant::now();
        let mut dropped = Vec::new();
        pacer.push(1u16, 0, t0, |d| dropped.push(d));
        pacer.push(2u16, TICKS_120FPS, t0 + Duration::from_millis(2), |d| {
            dropped.push(d);
        });
        assert_eq!(dropped, vec![1]);
        assert_eq!(pacer.len(), 1);
        assert_eq!(pacer.stats(), PacerStats::default());
        match pacer.poll_due(t0 + Duration::from_millis(2), |_| {}) {
            PollDecision::Ready(frame) => assert_eq!(frame.payload, 2),
            _ => panic!("immediate mode must release immediately"),
        }
    }

    #[test]
    fn burst_updates_are_paced_apart_without_exceeding_hold_ceiling() {
        let mut pacer = SlotPacer::new(6);
        let t0 = Instant::now();
        let mut dropped = Vec::new();

        // Frame 0: cold start presents immediately at t0.
        pacer.push(0u16, 0, t0, |d| dropped.push(d));
        let f0 = match pacer.poll_due(t0, |d| dropped.push(d)) {
            PollDecision::Ready(f) => f,
            _ => panic!("first frame should present immediately"),
        };
        assert_eq!(f0.payload, 0);
        pacer.note_presented(t0 + Duration::from_micros(500));

        // Frame 1 arrives steadily on schedule at +8.333ms.
        let t1 = t0 + Duration::from_micros(FRAME_120FPS_US);
        pacer.push(1u16, TICKS_120FPS, t1, |d| dropped.push(d));
        let due1 = match pacer.poll_due(t1, |d| dropped.push(d)) {
            PollDecision::WaitUntil(d) => d,
            _ => panic!("steady frame should wait for target cushion"),
        };
        // Cushion is 6ms above t1.
        assert_eq!(due1.duration_since(t1), Duration::from_millis(6));
        let f1 = match pacer.poll_due(due1, |d| dropped.push(d)) {
            PollDecision::Ready(f) => f,
            _ => panic!("frame 1 should be ready at due1"),
        };
        assert_eq!(f1.payload, 1);
        let p1 = due1 + Duration::from_micros(500);
        pacer.note_presented(p1);

        // Now simulate a stall + burst: frame 2 arrives 14ms late, followed by frames 3 & 4
        // only 2ms and 4ms later.
        let t2 = t0 + Duration::from_micros(FRAME_120FPS_US * 2) + Duration::from_millis(14);
        pacer.push(2u16, TICKS_120FPS * 2, t2, |d| dropped.push(d));
        // Frame 2 is already past its media-clock due time -> presents immediately!
        let f2 = match pacer.poll_due(t2, |d| dropped.push(d)) {
            PollDecision::Ready(f) => f,
            _ => panic!("late frame 2 should present immediately"),
        };
        assert_eq!(f2.payload, 2);
        let p2 = t2 + Duration::from_micros(500);
        pacer.note_presented(p2);

        // Frame 3 arrives 2ms after frame 2: must NOT be presented 2ms after p2!
        let t3 = t2 + Duration::from_millis(2);
        pacer.push(3u16, TICKS_120FPS * 3, t3, |d| dropped.push(d));
        let due3 = match pacer.poll_due(t3, |d| dropped.push(d)) {
            PollDecision::WaitUntil(d) => d,
            _ => panic!("burst frame 3 should be paced after p2"),
        };
        let spacing_2_3 = due3.duration_since(p2);
        assert!(
            spacing_2_3 >= Duration::from_millis(7),
            "expected >=7ms spacing to avoid WGC superseding, got {:?}",
            spacing_2_3
        );
        assert!(
            due3.duration_since(t3) <= Duration::from_millis(12),
            "hold must stay within 2x cushion ceiling (12ms), got {:?}",
            due3.duration_since(t3)
        );
        assert!(dropped.is_empty());
    }

    #[test]
    fn bounded_queue_overflow_and_live_catchup_report_honest_drops() {
        let mut pacer = SlotPacer::new(10);
        let t0 = Instant::now();
        let mut drops = Vec::new();

        // Prime and present frame 0 so clock is active.
        pacer.push(0u16, 0, t0, |d| drops.push(d));
        let _ = pacer.poll_due(t0, |d| drops.push(d));
        pacer.note_presented(t0);

        // Push 5 frames back-to-back within 1ms without polling -> queue cap (4) evicts oldest.
        for i in 1..=5u16 {
            pacer.push(
                i,
                i64::from(i) * TICKS_120FPS,
                t0 + Duration::from_micros(u64::from(i) * 200),
                |d| drops.push(d),
            );
        }
        assert_eq!(pacer.len(), MAX_PACED_QUEUE_LEN);
        assert_eq!(drops, vec![1]);
        assert_eq!(pacer.stats().queue_drops, 1);
        assert_eq!(pacer.stats().max_queue_depth, MAX_PACED_QUEUE_LEN);

        // Now jump forward 60ms so all 4 queued frames are overdue -> live catchup skips
        // older overdue frames while keeping the freshest due frame.
        let late_now = t0 + Duration::from_millis(60);
        match pacer.poll_due(late_now, |d| drops.push(d)) {
            PollDecision::Ready(frame) => {
                assert_eq!(frame.payload, 5);
            }
            _ => panic!("overdue queue should release freshest frame on catchup"),
        }
        assert_eq!(drops, vec![1, 2, 3, 4]);
        assert_eq!(pacer.stats().catchup_drops, 3);
        assert_eq!(pacer.len(), 0);
    }

    #[test]
    fn gap_restart_and_rtp_wraparound_behave_cleanly() {
        let mut pacer = SlotPacer::new(8);
        let t0 = Instant::now();
        let mut drops = Vec::new();

        // Start near u32::MAX to test 32-bit RTP wraparound continuity.
        let rtp_start = i64::from(u32::MAX - 300);
        pacer.push(0u16, rtp_start, t0, |d| drops.push(d));
        assert!(matches!(
            pacer.poll_due(t0, |d| drops.push(d)),
            PollDecision::Ready(_)
        ));
        pacer.note_presented(t0);

        // Next frame wraps across u32::MAX by +750 ticks (8.333ms) -> continuous, NOT a reset.
        let rtp_wrapped = i64::from((rtp_start as u32).wrapping_add(750));
        let t1 = t0 + Duration::from_micros(FRAME_120FPS_US);
        pacer.push(1u16, rtp_wrapped, t1, |d| drops.push(d));
        assert_eq!(pacer.stats().clock_resets, 0);
        assert!(matches!(
            pacer.poll_due(t1, |d| drops.push(d)),
            PollDecision::WaitUntil(_)
        ));
        let _ = pacer.poll_due(t1 + Duration::from_millis(8), |d| drops.push(d));
        pacer.note_presented(t1 + Duration::from_millis(8));

        // 250ms stall/gap resets clock and releases immediately with zero hold.
        let t_gap = t1 + Duration::from_millis(250);
        let rtp_gap = i64::from((rtp_wrapped as u32).wrapping_add(22_500));
        pacer.push(2u16, rtp_gap, t_gap, |d| drops.push(d));
        assert_eq!(pacer.stats().clock_resets, 1);
        match pacer.poll_due(t_gap, |d| drops.push(d)) {
            PollDecision::Ready(frame) => {
                assert_eq!(frame.payload, 2);
                assert_eq!(frame.due_at, t_gap);
            }
            _ => panic!("post-gap frame must reset clock and present immediately"),
        }
        assert!(drops.is_empty());
    }

    #[test]
    fn reclaim_oldest_counts_queue_drop_in_paced_mode() {
        let mut pacer = SlotPacer::new(6);
        let t0 = Instant::now();
        pacer.push(10u16, 0, t0, |_| {});
        pacer.push(11u16, TICKS_120FPS, t0 + Duration::from_millis(1), |_| {});
        assert_eq!(pacer.reclaim_oldest(), Some(10));
        assert_eq!(pacer.stats().queue_drops, 1);
        assert_eq!(pacer.len(), 1);
    }

    #[test]
    fn steady_stream_rebases_cleanly_past_ten_seconds_without_reset_or_drift() {
        let mut pacer = SlotPacer::new(6);
        let t0 = Instant::now();
        let mut drops = 0u64;
        // 12.5 seconds at 120 fps = 1,500 frames (crosses the 10s rebase boundary).
        for idx in 0..1_500u64 {
            let rtp = (idx * TICKS_120FPS as u64) as i64;
            let arr = t0 + Duration::from_nanos((idx * 750 * 100_000) / 9);
            pacer.push(idx as u16, rtp, arr, |_| drops += 1);
            let due = match pacer.poll_due(arr, |_| drops += 1) {
                PollDecision::Ready(frame) => {
                    assert_eq!(idx, 0);
                    assert_eq!(frame.payload, 0);
                    arr
                }
                PollDecision::WaitUntil(d) => {
                    let hold = d.duration_since(arr);
                    assert!(
                        hold >= Duration::from_micros(5_900)
                            && hold <= Duration::from_micros(6_100),
                        "frame {idx} hold drifted unexpectedly: {hold:?}"
                    );
                    match pacer.poll_due(d, |_| drops += 1) {
                        PollDecision::Ready(frame) => assert_eq!(frame.payload, idx as u16),
                        _ => panic!("frame {idx} must be ready at its reported due time"),
                    }
                    d
                }
                PollDecision::Empty => panic!("frame {idx} vanished"),
            };
            pacer.note_presented(due + Duration::from_micros(500));
        }
        assert_eq!(drops, 0);
        assert_eq!(pacer.stats().clock_resets, 0);
        assert_eq!(pacer.stats().queue_drops, 0);
        assert_eq!(pacer.stats().catchup_drops, 0);
    }

    #[test]
    fn hold_ceiling_caps_small_pace_budget_and_records_clamp() {
        // pace_buffer_ms = 2 -> cushion = 2ms, max_hold = 4ms.
        let mut pacer = SlotPacer::new(2);
        let t0 = Instant::now();
        pacer.push(0u16, 0, t0, |_| {});
        let _ = pacer.poll_due(t0, |_| {});
        pacer.note_presented(t0);

        // Prime EMA with one normal 120fps step.
        let t1 = t0 + Duration::from_micros(FRAME_120FPS_US);
        pacer.push(1u16, TICKS_120FPS, t1, |_| {});
        let d1 = match pacer.poll_due(t1, |_| {}) {
            PollDecision::WaitUntil(d) => d,
            _ => panic!("expected wait for frame 1"),
        };
        let _ = pacer.poll_due(d1, |_| {});
        pacer.note_presented(d1);

        // Frame 2 arrives 20ms later (so media clock says immediate), presents at t2,
        // and then frame 3 arrives right behind it at t2 + 500us.
        // Because max_hold = 4ms, min_step is bounded by 4ms and total hold <= 4ms.
        let t2 = t1 + Duration::from_millis(20);
        pacer.push(2u16, TICKS_120FPS * 2, t2, |_| {});
        assert!(matches!(pacer.poll_due(t2, |_| {}), PollDecision::Ready(_)));
        pacer.note_presented(t2 + Duration::from_millis(1));

        let t3 = t2 + Duration::from_micros(500);
        pacer.push(3u16, TICKS_120FPS * 3, t3, |_| {});
        match pacer.poll_due(t3, |_| {}) {
            PollDecision::WaitUntil(d3) => {
                let hold = d3.duration_since(t3);
                assert!(
                    hold <= Duration::from_millis(4),
                    "hold {hold:?} exceeded 2x cushion ceiling (4ms)"
                );
                let _ = pacer.poll_due(d3, |_| {});
                assert_eq!(pacer.stats().hold_clamps, 1);
            }
            _ => panic!("expected frame 3 to wait up to hold ceiling"),
        }
    }

    #[test]
    fn independent_tiles_keep_separate_clocks_and_wakeups() {
        let mut left = SlotPacer::new(6);
        let mut right = SlotPacer::new(6);
        let t0 = Instant::now();

        // Left runs at 120fps (750 ticks), Right runs at 60fps (1500 ticks) with a stall.
        left.push(0u16, 0, t0, |_| {});
        right.push(0u16, 10_000, t0 + Duration::from_millis(3), |_| {});
        assert!(matches!(left.poll_due(t0, |_| {}), PollDecision::Ready(_)));
        left.note_presented(t0);
        assert!(matches!(
            right.poll_due(t0 + Duration::from_millis(3), |_| {}),
            PollDecision::Ready(_)
        ));
        right.note_presented(t0 + Duration::from_millis(3));

        // Left receives frame 1 on time; Right stalls 200ms and resets.
        let tl1 = t0 + Duration::from_micros(FRAME_120FPS_US);
        left.push(1u16, TICKS_120FPS, tl1, |_| {});
        assert!(matches!(
            left.poll_due(tl1, |_| {}),
            PollDecision::WaitUntil(_)
        ));
        assert_eq!(left.stats().clock_resets, 0);

        let tr1 = t0 + Duration::from_millis(203);
        right.push(1u16, 10_000 + 18_000, tr1, |_| {});
        assert_eq!(right.stats().clock_resets, 1);
        assert_eq!(left.stats().clock_resets, 0);
        assert!(matches!(
            right.poll_due(tr1, |_| {}),
            PollDecision::Ready(_)
        ));
    }
}
