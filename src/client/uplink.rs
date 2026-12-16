//! Sender-side encoder ceiling from confirmed frame bytes and ACK delay.
//! The host's per-viewer allocation remains an independent upper bound.
use serde::Serialize;
use std::time::Duration;
use tokio::time::Instant;

const WINDOW: Duration = Duration::from_millis(32);
const DOWN_HOLD: Duration = Duration::from_millis(160);
const UP_HOLD: Duration = Duration::from_millis(550);
const EARLY_DRAIN: Duration = Duration::from_millis(65);
const SUBMISSION_HISTORY: usize = 16;
const CAPACITY_MEMORY: Duration = Duration::from_secs(30);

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

/// Decisions made since the last native diagnostic sample.
#[derive(Default)]
pub struct UplinkDecisions {
    pub queue_cuts: u32,
    pub miss_cuts: u32,
    pub rollbacks: u32,
    pub drains: u32,
}

pub struct Uplink {
    decisions: UplinkDecisions,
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
    submitted: std::collections::VecDeque<(Instant, usize)>,
    recent_capacity: Option<(Instant, u32)>,
    last_early_drain: Option<Instant>,
    early_drains: u32,
}

impl Default for Uplink {
    fn default() -> Self {
        Self {
            decisions: UplinkDecisions::default(),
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
            submitted: std::collections::VecDeque::with_capacity(SUBMISSION_HISTORY),
            recent_capacity: None,
            last_early_drain: None,
            early_drains: 0,
        }
    }
}

impl Uplink {
    pub fn take_decisions(&mut self) -> UplinkDecisions {
        std::mem::take(&mut self.decisions)
    }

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
        self.submitting_frame(grant, now, outstanding, 0);
    }

    pub fn submitting_frame(&mut self, grant: u32, now: Instant, outstanding: usize, bytes: usize) {
        // Even with reordered ACKs, at least one outstanding frame was sent
        // no later than the Nth most recent submission. This can reveal a
        // growing queue before a slow frame returns its confirmation.
        let oldest = self
            .submitted
            .len()
            .checked_sub(outstanding)
            .and_then(|i| self.submitted.get(i));
        let overdue = oldest.is_some_and(|(t, _)| {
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
            self.decisions.drains = self.decisions.drains.saturating_add(1);
        }
        if self.submitted.len() == SUBMISSION_HISTORY {
            self.submitted.pop_front();
        }
        self.submitted.push_back((now, bytes));
    }

    // A grant is a maximum. During quiet or slow capture a steady delay
    // above the tiny-frame minimum need not mean that bytes are backing up.
    // Use a full history so a single thin frame cannot suppress a cut.
    fn submitted_kbps(&self) -> Option<u32> {
        let samples = &self.submitted;
        if samples.len() < SUBMISSION_HISTORY || samples.iter().any(|(_, size)| *size == 0) {
            return None;
        }
        let elapsed = samples.back()?.0.duration_since(samples.front()?.0);
        if elapsed < Duration::from_millis(100) || elapsed > Duration::from_secs(1) {
            return None;
        }
        let bytes: u64 = samples.iter().skip(1).map(|(_, size)| *size as u64).sum();
        Some((bytes.saturating_mul(8_000) / elapsed.as_micros() as u64).min(u32::MAX as u64) as u32)
    }

    pub fn short_budget(&self, budget: Duration) -> bool {
        budget < self.normal_ack()
    }

    fn normal_ack(&self) -> Duration {
        let floor = if self.floor_us == u64::MAX { 0 } else { self.floor_us };
        Duration::from_micros(floor.saturating_add(10_000)).min(Duration::from_millis(40))
    }

    /// The capture deadline also includes time spent *before* QUIC. A miss
    /// with less time left than a normal ACK is not evidence of link loss.
    /// Keep successful timings so a genuinely growing queue is still visible.
    pub fn confirmed_with_deadline(
        &mut self,
        grant: u32,
        start: Instant,
        now: Instant,
        deadline: Instant,
        bytes: usize,
        result: Option<bool>,
    ) {
        if start >= deadline {
            return;
        }
        let short = self.short_budget(deadline.duration_since(start));
        if short && result.is_none() {
            return;
        }
        let result = result.map(|late| late && (!short || now.duration_since(start) > self.normal_ack()));
        self.confirmed(grant, start, now, bytes, result);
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
        let first_sample = self.delays.is_empty() && self.late_or_failed == 0;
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
        } else {
            // A timeout breaks the consecutive ACK trend. Otherwise a
            // previous rise keeps closing every 16 ms timeout alone.
            self.rising_acks = 0;
            self.previous_send = None;
        }
        self.late_or_failed += usize::from(result != Some(false));
        let elapsed = now.duration_since(window);
        let growing_queue =
            self.rising_acks >= 3 && self.previous_delay_us > self.floor_us.saturating_add(10_000);
        // At 30 fps every completion can be just past 32 ms. Closing
        // on a single sample forever prevents both confirmed loss and
        // sustained ACK delay from being detected. Wait one more sample
        // at these cadences, without pairing isolated 5 fps stalls.
        if first_sample && elapsed >= WINDOW && elapsed <= Duration::from_millis(50) {
            return;
        }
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
        self.probe_from = self.probe_from.filter(|(at, _)| {
            now.duration_since(*at) < Duration::from_millis(1_200)
        });
        let rollback = self.probe_from.filter(|_| confirmed_queue || growing_queue && elevated);
        let submitted = self.submitted_kbps();
        let offered = submitted.unwrap_or(current).min(current);
        // Never discount a growing queue or actual failures. A stable,
        // higher RTT on lightly offered traffic is the ambiguous case.
        let target = if growing_queue || self.late_or_failed != 0 { current } else { offered };
        let below_target = u64::from(acked) * 100 < u64::from(target) * 90;
        let queued = growing_queue && median > self.floor_us.saturating_add(6_000)
            || confirmed_queue && excess > 14_000;
        let congested = self.late_or_failed >= 2 || below_target && queued;
        let settled = self
            .last_change
            .map_or(Duration::MAX, |t| now.duration_since(t));
        let mut next = current;
        // Remember only throughput recently both offered and acknowledged
        // without queueing. A failed probe invalidates the fast return path.
        if self.recent_capacity.is_some_and(|(at, _)| now.duration_since(at) >= CAPACITY_MEMORY) {
            self.recent_capacity = None;
        }
        if self.delays.len() >= 2 && excess <= 5_000 && self.late_or_failed == 0
            && submitted.is_some() && self.probe_from.is_none()
        {
            let rate = offered.min(acked);
            if self.recent_capacity.is_none_or(|(_, previous)| rate >= previous) {
                self.recent_capacity = Some((now, rate));
            }
        }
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
                let ordinary = current.saturating_add((current / 12).max(100));
                let recovery = self.recent_capacity.map_or(0, |(_, rate)| {
                    current.saturating_add(current / 4).min(rate)
                });
                next = ordinary.max(recovery).min(grant);
            }
        }
        if next != current {
            if next < current {
                let count = if rollback.is_some() {
                    &mut self.decisions.rollbacks
                } else if self.late_or_failed >= 2 {
                    &mut self.decisions.miss_cuts
                } else {
                    &mut self.decisions.queue_cuts
                };
                *count = count.saturating_add(1);
            }
            if next < current && self.probe_from.is_some() {
                self.recent_capacity = None;
            }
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
    fn stale_capacity_and_lower_host_grants_bound_the_next_probe() {
        let start = Instant::now() + Duration::from_secs(60);
        for (age, grant, expected) in [(31, 15_000, 2_166), (1, 15_000, 2_500), (1, 2_200, 2_200)] {
            let mut path = Uplink {
                first: Some(start - Duration::from_secs(60)),
                window: Some(start),
                previous_grant: grant,
                ceiling: 2_000,
                recent_capacity: Some((start - Duration::from_secs(age), 15_000)),
                ..Uplink::default()
            };
            path.confirmed(grant, start + WINDOW / 2, start + WINDOW / 2, 4_000, Some(false));
            path.confirmed(grant, start + WINDOW, start + WINDOW, 4_000, Some(false));
            assert_eq!(path.effective_at(grant, start + WINDOW), expected);
        }
    }

    #[test]
    fn rising_acks_cannot_split_a_run_of_sixty_fps_timeouts() {
        let start = Instant::now() + Duration::from_secs(2);
        let mut path = Uplink {
            first: Some(start - Duration::from_secs(1)),
            previous_grant: 15_000,
            window: Some(start),
            rising_acks: 3,
            previous_delay_us: 45_000,
            floor_us: 10_000,
            ..Uplink::default()
        };
        for n in 1..=4 {
            let now = start + Duration::from_millis(n * 17);
            path.confirmed(15_000, now - Duration::from_millis(75), now, 0, None);
        }
        assert_eq!(path.ceiling, 7_500);
        assert_eq!(path.take_decisions().miss_cuts, 1);
        assert_eq!(path.take_decisions().miss_cuts, 0);
    }

    #[test]
    fn thirty_fps_recognizes_sustained_loss_across_window_boundaries() {
        let start = Instant::now();
        for (interval, budget, should_cut) in [(33, 65, true), (34, 65, true), (34, 2, false), (200, 65, false)] {
            let mut path = Uplink::default();
            for n in 0..60 {
                let sent = start + Duration::from_millis(n * interval);
                let deadline = sent + Duration::from_millis(budget);
                path.confirmed_with_deadline(15_000, sent, deadline, deadline, 10_000, None);
            }
            assert_eq!(path.ceiling < 15_000, should_cut, "{interval} ms, budget {budget}");
        }
    }

    #[test]
    fn short_local_budget_uses_the_measured_ack_floor() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut path = Uplink::default();
        for n in 0..180 {
            let sent = start + ms(17 * n);
            let (budget, ack) = match n {
                0..60 => (60, Some(false)),
                60..90 => (10, None),
                90..120 => (15, Some(true)),
                _ => (60, None),
            };
            path.confirmed_with_deadline(
                15_000, sent, sent + ms(if budget == 60 && ack.is_none() { 80 } else { 20 }),
                sent + ms(budget), 4_000, ack,
            );
            if n < 120 {
                assert!(path.adjustments.is_empty());
            }
        }
        assert!(path.ceiling < 15_000);
    }

    #[test]
    fn lower_content_rate_with_steady_acks_does_not_imply_a_queue() {
        let start = Instant::now();
        let mut path = Uplink::default();
        for n in 0..240 {
            let sent = start + Duration::from_millis(17 * n);
            let delay = Duration::from_millis(if n < 60 { 2 } else { 24 });
            let size = if n < 60 { 500 } else { 8_000 };
            path.submitting_frame(15_000, sent, 1, size);
            path.confirmed(15_000, sent, sent + delay, size, Some(false));
        }
        assert!(path.adjustments.is_empty());
    }

    #[test]
    fn faster_return_requires_recently_delivered_capacity_and_aborts_on_pressure() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        for sustained_cap in [false, true] {
            let mut path = Uplink::default();
            for n in 0..800 {
                let sent = start + ms(17 * n);
                let rate = path.effective_at(15_000, sent);
                let size = (rate * 17 / 8) as usize;
                let outage = (60..135).contains(&n);
                let limited = sustained_cap && n >= 135 && rate > 6_000;
                let ack = (!outage && !limited).then_some(false);
                path.submitting_frame(15_000, sent, 0, size);
                path.confirmed(15_000, sent, sent + ms(if ack.is_some() { 5 } else { 75 }), size, ack);
                if n == 134 {
                    assert_eq!(path.ceiling, 256);
                }
                if n == 725 && !sustained_cap {
                    assert!(rate >= 12_000, "{rate}");
                }
                if limited {
                    assert!(rate <= 7_500);
                }
            }
            if sustained_cap {
                assert!(path.ceiling <= 6_500);
                assert!(path.recent_capacity.is_none_or(|(_, rate)| rate <= 6_000));
            } else {
                assert_eq!(path.effective_at(15_000, start + ms(13_600)), 15_000);
            }
        }
    }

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
        assert_eq!(path.take_decisions().drains, 1);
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
            let decisions = path.take_decisions();
            assert_eq!(decisions.queue_cuts, u32::from(!probing));
            assert_eq!(decisions.rollbacks, u32::from(probing));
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
        assert_eq!(path.take_decisions().rollbacks, 1);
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
