//! Sender-side encoder ceiling from confirmed frame bytes and ACK delay.
//! The host's per-viewer allocation remains an independent upper bound.
use serde::Serialize;
use std::time::Duration;
use tokio::time::Instant;

const WINDOW: Duration = Duration::from_millis(32);
const DOWN_HOLD: Duration = Duration::from_millis(160);
const UP_HOLD: Duration = Duration::from_millis(550);
const EARLY_DRAIN: Duration = Duration::from_millis(65);

#[derive(Serialize)]
struct Adjustment {
    after_first_feedback_ms: u64,
    host_grant_kbps: u32,
    encoder_ceiling_kbps: u32,
    acknowledged_kbps: u32,
    min_confirm_us: u64,
    p50_confirm_us: u64,
    late_or_failed: usize,
    drain_ms: u64,
}

pub struct Uplink {
    first: Option<Instant>,
    window: Option<Instant>,
    previous_grant: u32,
    ceiling: u32,
    floor_us: u64,
    recent_floor_us: u64,
    floor_epoch: Option<Instant>,
    previous_send: Option<Instant>,
    previous_delay_us: u64,
    rising_acks: u8,
    drain: Option<(Instant, u32)>,
    probe_from: Option<(Instant, u32)>,
    last_change: Option<Instant>,
    last_pressure: Option<Instant>,
    elevated_window: Option<Instant>,
    bytes: u64,
    delays: Vec<u64>,
    late_or_failed: usize,
    adjustments: std::collections::VecDeque<Adjustment>,
    previous_adjustments: u64,
    submitted: std::collections::VecDeque<Instant>,
    last_early_drain: Option<Instant>,
    early_drains: u32,
}

impl Default for Uplink {
    fn default() -> Self {
        Self {
            first: None,
            window: None,
            previous_grant: 0,
            ceiling: u32::MAX,
            floor_us: u64::MAX,
            recent_floor_us: u64::MAX,
            floor_epoch: None,
            previous_send: None,
            previous_delay_us: 0,
            rising_acks: 0,
            drain: None,
            probe_from: None,
            last_change: None,
            last_pressure: None,
            elevated_window: None,
            bytes: 0,
            delays: Vec::with_capacity(32),
            late_or_failed: 0,
            adjustments: Default::default(),
            previous_adjustments: 0,
            submitted: std::collections::VecDeque::with_capacity(16),
            last_early_drain: None,
            early_drains: 0,
        }
    }
}

impl Uplink {
    pub fn effective(&self, host: u32) -> u32 {
        self.effective_at(host, Instant::now())
    }

    fn effective_at(&self, host: u32, now: Instant) -> u32 {
        let limit = host.min(self.ceiling);
        match self.drain {
            Some((until, rate)) if now < until => limit.min(rate),
            _ => limit,
        }
    }

    /// Last completed rate change, excluding temporary early queue drains.
    /// Used by the generated-window probe while the sender is still live.
    pub fn latest_adjustment(&self) -> Option<&impl Serialize> {
        self.adjustments.back()
    }

    pub fn report(&self) -> serde_json::Value {
        serde_json::json!({"enabled":true, "tcp_equal_priority_streams":"write_order",
            "early_queue_drains":self.early_drains, "adjustments":self.adjustments,
            "older_adjustments":self.previous_adjustments})
    }

    pub fn submitting(&mut self, grant: u32, now: Instant, outstanding: usize) {
        // Even with reordered ACKs, at least one outstanding frame was sent
        // no later than the Nth most recent submission. This can reveal a
        // growing queue before a slow frame returns its confirmation.
        let oldest = self
            .submitted
            .len()
            .checked_sub(outstanding)
            .and_then(|i| self.submitted.get(i));
        let overdue = oldest.is_some_and(|t| {
            now.duration_since(*t).as_micros() > u128::from(self.floor_us.saturating_add(6_000))
        });
        if outstanding >= 3
            && overdue
            && grant != 0
            && self.previous_grant == grant
            && self
                .first
                .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(500))
            && self
                .last_early_drain
                .is_none_or(|t| now.duration_since(t) >= UP_HOLD)
            && self
                .last_change
                .is_none_or(|t| now.duration_since(t) >= DOWN_HOLD)
        {
            let rate = (self.ceiling.min(grant) / 4).max(grant.min(256));
            self.drain = Some((now + EARLY_DRAIN, rate));
            self.last_early_drain = Some(now);
            self.early_drains += 1;
        }
        if self.submitted.len() == 16 {
            self.submitted.pop_front();
        }
        self.submitted.push_back(now);
    }

    pub fn confirmed(
        &mut self,
        grant: u32,
        start: Instant,
        now: Instant,
        bytes: usize,
        result: Option<bool>,
    ) {
        if grant == 0 {
            return;
        }
        let first = *self.first.get_or_insert(now);
        let window = *self.window.get_or_insert(now);
        if self.previous_grant != grant || now.duration_since(window) > Duration::from_secs(1) {
            self.window = Some(now);
            self.bytes = 0;
            self.delays.clear();
            self.late_or_failed = 0;
            self.previous_grant = grant;
            self.elevated_window = None;
            self.rising_acks = 0;
            self.previous_delay_us = 0;
            self.previous_send = None;
            self.probe_from = None;
            return;
        }
        if result.is_some() {
            let delay = now.duration_since(start).as_micros() as u64;
            self.bytes += bytes as u64;
            let age = now.duration_since(*self.floor_epoch.get_or_insert(now));
            if age >= Duration::from_secs(5) {
                self.floor_us = if age >= Duration::from_secs(10) {
                    delay
                } else {
                    self.recent_floor_us
                };
                self.recent_floor_us = u64::MAX;
                self.floor_epoch = Some(now);
            }
            self.recent_floor_us = self.recent_floor_us.min(delay);
            self.floor_us = self.floor_us.min(delay);
            self.rising_acks = if self.previous_send.is_some_and(|s| start > s)
                && delay > self.previous_delay_us + 1_500
            {
                self.rising_acks.saturating_add(1)
            } else {
                0
            };
            self.previous_delay_us = delay;
            self.previous_send = Some(start);
            self.delays.push(delay);
        }
        self.late_or_failed += usize::from(result != Some(false));
        let elapsed = now.duration_since(window);
        let growing_queue =
            self.rising_acks >= 3 && self.previous_delay_us > self.floor_us.saturating_add(10_000);
        if elapsed < WINDOW && !(growing_queue && elapsed >= Duration::from_millis(16)) {
            return;
        }
        self.delays.sort_unstable();
        // Nearest-rank p50. At 60 fps a window often contains exactly two
        // ACKs. Picking the upper middle then uses the maximum, so a single
        // delayed ACK per pair can look like persistent queue pressure.
        let median = self.delays.get(self.delays.len().saturating_sub(1) / 2).copied().unwrap_or(0);
        let acked =
            (self.bytes * 8_000 / elapsed.as_micros() as u64).min(u64::from(u32::MAX)) as u32;
        let current = grant.min(self.ceiling);
        // One 32 ms window can straddle a scheduler pause or a delayed
        // ACK. That can depress measured throughput and raise the median
        // together even though the next window drains at full rate. Require
        // corroboration for moderate delay, including during an upward probe.
        // Keep the fast path for sustained growth, deep queues and failures.
        let excess = median.saturating_sub(self.floor_us);
        let elevated = self.delays.len() >= 2 && excess > 10_000;
        let repeated = self.elevated_window.is_some_and(|at| {
            now.duration_since(at) <= WINDOW * 3
        });
        self.elevated_window = elevated.then_some(now);
        let confirmed_queue = elevated && (repeated || self.delays.len() >= 3 && excess >= 20_000);
        let rollback = self.probe_from.filter(|(at, _)| {
            now.duration_since(*at) < Duration::from_millis(1_200)
                && (confirmed_queue || growing_queue && elevated)
        });
        let below_target = u64::from(acked) * 100 < u64::from(current) * 90;
        let queued = growing_queue && median > self.floor_us.saturating_add(6_000)
            || confirmed_queue && excess > 14_000;
        let congested = self.late_or_failed >= 2 || below_target && queued;
        let settled = self
            .last_change
            .map_or(Duration::MAX, |t| now.duration_since(t));
        let mut next = current;
        // Cold-start service times are unrelated to sustained link capacity.
        if now.duration_since(first) >= Duration::from_millis(500) {
            if let Some((_, previous)) = rollback {
                // A probe can fill the queue while all offered bytes still get
                // acknowledged. Return to the last sustainable setting.
                next = current.min(previous);
                self.last_pressure = Some(now);
            } else if congested {
                let onset = self
                    .last_pressure
                    .is_none_or(|t| now.duration_since(t) > UP_HOLD);
                self.last_pressure = Some(now);
                if settled >= DOWN_HOLD && (onset || below_target) {
                    // Once drained, confirmed bytes may already sustain the
                    // reduced encoder rate. A persistently higher RTT alone
                    // is insufficient reason to repeatedly cut that rate.
                    let upper = if onset {
                        current.saturating_mul(68) / 100
                    } else {
                        current
                    };
                    next = (acked.saturating_mul(85) / 100).clamp(current / 2, upper);
                    next = next.max(grant.min(256));
                }
            } else if current < grant
                && !self.delays.is_empty()
                && median <= self.floor_us.saturating_add(5_000)
                && self.late_or_failed == 0
                && settled >= UP_HOLD
                && self
                    .last_pressure
                    .is_none_or(|t| now.duration_since(t) >= UP_HOLD)
            {
                next = current.saturating_add((current / 12).max(100)).min(grant);
            }
        }
        if next != current {
            self.probe_from = (next > current).then_some((now, current));
            // A new steady bitrate alone can leave several queued frames on the
            // wire. Keep producing references while briefly making room for audio.
            let drain_ms = if next < current { 70 } else { 0 };
            self.drain = (drain_ms > 0).then(|| {
                (
                    now + Duration::from_millis(drain_ms),
                    (next / 3).max(grant.min(256)),
                )
            });
            self.ceiling = if next == grant { u32::MAX } else { next };
            self.last_change = Some(now);
            if self.adjustments.len() == 512 {
                self.adjustments.pop_front();
                self.previous_adjustments += 1;
            }
            self.adjustments.push_back(Adjustment {
                after_first_feedback_ms: now.duration_since(first).as_millis() as u64,
                host_grant_kbps: grant,
                encoder_ceiling_kbps: next,
                acknowledged_kbps: acked,
                min_confirm_us: self.floor_us,
                p50_confirm_us: median,
                late_or_failed: self.late_or_failed,
                drain_ms,
            });
        }
        self.bytes = 0;
        self.delays.clear();
        self.late_or_failed = 0;
        self.window = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_delayed_and_prompt_acks_do_not_cut_a_quiet_share() {
        let start = Instant::now();
        let mut path = Uplink::default();
        // 2.4 Mbps of actual content under a 3.5 Mbps ceiling. Every
        // second ACK catches up to the original floor. There is no queue.
        for n in 0..240 {
            let sent = start + Duration::from_micros(n * 16_667);
            let ack = sent + Duration::from_micros(if n % 2 == 0 { 300 } else { 14_900 });
            path.confirmed(3500, sent, ack, 5000, Some(false));
            assert_eq!(path.effective_at(3500, ack), 3500, "frame {n}");
        }
    }

    #[test]
    fn higher_delay_at_the_full_offered_rate_does_not_collapse_the_encoder() {
        let mut path = Uplink::default();
        let start = Instant::now();
        for i in 0..1400 {
            let now = start + Duration::from_millis(i * 10);
            let delay = if i < 100 { 21 } else { 45 };
            path.confirmed(
                50_000,
                now - Duration::from_millis(delay),
                now,
                62_500,
                Some(false),
            );
            assert_eq!(path.effective_at(50_000, now), 50_000);
        }
        assert_eq!(path.floor_us, 45_000);
    }

    #[test]
    fn draining_has_an_end_and_preserves_a_smaller_host_grant() {
        let now = Instant::now();
        let path = Uplink {
            ceiling: 24_000,
            drain: Some((now + Duration::from_millis(70), 8_000)),
            ..Uplink::default()
        };
        assert_eq!(path.effective_at(50_000, now), 8_000);
        assert_eq!(path.effective_at(4_000, now), 4_000);
        assert_eq!(
            path.effective_at(50_000, now + Duration::from_millis(70)),
            24_000
        );
    }

    #[test]
    fn overdue_outstanding_frames_drain_once_without_reducing_the_grant() {
        let start = Instant::now();
        let mut path = Uplink {
            first: Some(start - Duration::from_secs(1)),
            floor_us: 20_000,
            previous_grant: 50_000,
            ..Uplink::default()
        };
        for i in 0..4 {
            path.submitting(50_000, start + Duration::from_millis(i * 8), i as usize);
        }
        let now = start + Duration::from_millis(32);
        assert_eq!(path.early_drains, 0);
        path.submitting(50_000, now, 4);
        path.submitting(50_000, now + Duration::from_millis(8), 5);
        assert_eq!(path.early_drains, 1);
        assert_eq!(path.effective_at(50_000, now), 12_500);
        assert_eq!(path.effective_at(50_000, now + EARLY_DRAIN), 50_000);
    }

    #[test]
    fn single_delayed_ack_window_does_not_cut_a_healthy_sender() {
        let start = Instant::now();
        for probing in [false, true] {
            let mut path = Uplink {
                first: Some(start - Duration::from_secs(2)),
                window: Some(start),
                previous_grant: 12_000,
                floor_us: 200,
                recent_floor_us: 200,
                probe_from: probing.then_some((start, 11_000)),
                ..Uplink::default()
            };
            // 8 Mbps acknowledged over 33 ms, 15 ms median delay. No
            // late frames. This single window used to cost seconds of rate.
            for i in 1..=3 {
                let t = start + Duration::from_millis(i * 11);
                path.confirmed(12_000, t - Duration::from_millis(15), t, 11_000, Some(false));
            }
            assert_eq!(path.effective_at(12_000, start + WINDOW), 12_000);
            assert!(path.adjustments.is_empty());
            // A second elevated window is evidence of sustained pressure.
            for i in 4..=6 {
                let t = start + Duration::from_millis(i * 11);
                path.confirmed(12_000, t - Duration::from_millis(15), t, 11_000, Some(false));
            }
            assert!(path.ceiling < 12_000);
        }
    }

    #[test]
    fn rolls_back_a_rate_probe_with_full_acks_but_queued_frames() {
        let start = Instant::now();
        let mut path = Uplink {
            first: Some(start - Duration::from_secs(1)),
            window: Some(start),
            previous_grant: 50_000,
            floor_us: 20_000,
            recent_floor_us: 20_000,
            ceiling: 29_272,
            probe_from: Some((start, 27_021)),
            last_change: Some(start),
            ..Uplink::default()
        };
        for i in 1..=4 {
            let now = start + Duration::from_millis(10 * i);
            path.confirmed(
                50_000,
                now - Duration::from_millis(58),
                now,
                36_600,
                Some(false),
            );
        }
        assert_eq!(path.ceiling, 27_021);
        assert!(path.probe_from.is_none());
    }

    #[test]
    fn backs_off_on_queued_acks_and_recovers_under_the_host_ceiling() {
        let mut path = Uplink::default();
        let start = Instant::now();
        for i in 0..1500 {
            let now = start + Duration::from_millis(i * 10);
            let (delay, bytes) = if (100..200).contains(&i) {
                (45, 36000)
            } else {
                (20, 62000)
            };
            path.confirmed(
                50_000,
                now - Duration::from_millis(delay),
                now,
                bytes,
                Some(false),
            );
            if i == 99 {
                assert_eq!(path.effective_at(50_000, now), 50_000);
            }
            if i == 198 {
                assert!(path.ceiling < 32_000);
            }
        }
        assert_eq!(
            path.effective_at(50_000, start + Duration::from_secs(15)),
            50_000
        );
        assert_eq!(path.effective(22_500), 22_500);
        assert_eq!(path.effective(0), 0);
    }
}
