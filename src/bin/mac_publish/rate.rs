//! Sender-side bitrate control, viewer-hint smoothing, and keyframe recovery.

use std::time::Duration;

use noise_relay::client::uplink::Uplink;
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RateStatus {
    pub requested_kbps: u32,
    pub host_grant_kbps: u32,
    pub uplink_ceiling_kbps: u32,
    pub viewer_ceiling_kbps: Option<u32>,
    pub effective_kbps: u32,
    pub manual: bool,
}

impl RateStatus {
    pub fn compute(
        requested_kbps: u32,
        host_grant: u32,
        uplink: &Uplink,
        viewer_ceiling_kbps: Option<u32>,
        manual: bool,
    ) -> Self {
        let grant = host_grant.min(requested_kbps);
        let uplink_ceiling_kbps = uplink.effective(grant);
        let effective_kbps = if manual {
            grant
        } else {
            uplink_ceiling_kbps
                .min(grant)
                .min(viewer_ceiling_kbps.unwrap_or(u32::MAX))
        };
        Self {
            requested_kbps,
            host_grant_kbps: grant,
            uplink_ceiling_kbps,
            viewer_ceiling_kbps,
            effective_kbps,
            manual,
        }
    }

    /// Offered budget to compare uplink ACKs against (in Auto mode, a viewer
    /// ceiling lowers offered traffic below the host grant).
    pub fn offered_kbps(self) -> u32 {
        if self.manual {
            self.host_grant_kbps
        } else {
            self.host_grant_kbps
                .min(self.viewer_ceiling_kbps.unwrap_or(u32::MAX))
        }
    }
}

/// Smooths advisory browser viewer downlink hints: requires two agreeing
/// samples before lowering and bounds upward recovery to +25% per sample.
#[derive(Default)]
pub struct DownstreamFilter {
    previous: Option<u32>,
    ceiling: Option<u32>,
}

impl DownstreamFilter {
    pub const POLL: Duration = Duration::from_millis(125);

    pub fn reset(&mut self) {
        self.previous = None;
        self.ceiling = None;
    }

    pub fn sample(&mut self, hint: Option<u32>) -> Option<u32> {
        let sustained = self.previous.zip(hint).map(|(old, new)| match self.ceiling {
            Some(limit) if old > limit && new > limit => old.min(new),
            Some(limit) if old > limit || new > limit => limit,
            _ => old.max(new),
        });
        self.previous = hint;
        self.ceiling = match (self.ceiling, sustained) {
            (Some(old), Some(next)) if old.abs_diff(next) <= old / 20 => Some(old),
            (Some(old), Some(next)) => Some(next.min(old.saturating_add((old / 4).max(1)))),
            (_, next) => next,
        };
        self.ceiling
    }
}

/// After a steep viewer-side bitrate cut (<= 60% of prior effective rate),
/// request a fresh keyframe once queued frames drain.
#[derive(Default)]
pub struct ViewerRecovery {
    previous: Option<RateStatus>,
    falling: Option<(Instant, u32)>,
    pending: Option<Instant>,
    last_request: Option<Instant>,
}

impl ViewerRecovery {
    pub fn on_keyframe(&mut self) {
        self.pending = None;
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending
    }

    pub fn check(&mut self, now: Instant, status: RateStatus) -> bool {
        let active = !status.manual && status.effective_kbps > 0;
        let old = std::mem::replace(&mut self.previous, active.then_some(status));
        let Some(old) = old.filter(|old| active && old.host_grant_kbps == status.host_grant_kbps)
        else {
            self.falling = None;
            self.pending = None;
            return false;
        };
        let rate = status.effective_kbps;
        if status.viewer_ceiling_kbps != Some(rate) || rate > old.effective_kbps {
            self.falling = None;
            self.pending = None;
        } else if rate < old.effective_kbps {
            if self
                .falling
                .is_none_or(|(at, _)| now.saturating_duration_since(at) > Duration::from_millis(500))
            {
                self.falling = Some((now, old.effective_kbps));
            }
            if self
                .falling
                .is_some_and(|(_, from)| u64::from(rate) * 5 <= u64::from(from) * 3)
                && self
                    .last_request
                    .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(2))
            {
                self.pending.get_or_insert(now + Duration::from_millis(100));
            }
        }
        if self.pending.is_some_and(|due| now >= due) {
            self.pending = None;
            self.falling = None;
            self.last_request = Some(now);
            return true;
        }
        false
    }
}

/// Rate-limits `delivery_drop` keyframe requests while letting explicit viewer,
/// resume, and format requests through immediately.
#[derive(Default)]
pub struct DropKeyframePacer {
    last_drop_request: Option<Instant>,
}

impl DropKeyframePacer {
    const COOLDOWN: Duration = Duration::from_millis(250);

    pub fn on_keyframe(&mut self) {
        self.last_drop_request = None;
    }

    pub fn should_request(&mut self, now: Instant) -> bool {
        if self
            .last_drop_request
            .is_none_or(|at| now.saturating_duration_since(at) >= Self::COOLDOWN)
        {
            self.last_drop_request = Some(now);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_status_respects_manual_and_auto_modes() {
        let uplink = Uplink::default();
        let auto = RateStatus::compute(8_000, 6_000, &uplink, Some(3_000), false);
        assert_eq!(auto.host_grant_kbps, 6_000);
        assert_eq!(auto.effective_kbps, 3_000);
        assert_eq!(auto.offered_kbps(), 3_000);

        let manual = RateStatus::compute(8_000, 6_000, &uplink, Some(3_000), true);
        assert_eq!(manual.host_grant_kbps, 6_000);
        assert_eq!(manual.effective_kbps, 6_000);
        assert_eq!(manual.offered_kbps(), 6_000);
    }

    #[test]
    fn downstream_filter_requires_two_samples_and_caps_ramp() {
        let mut filter = DownstreamFilter::default();
        assert_eq!(filter.sample(Some(4_000)), None);
        assert_eq!(filter.sample(Some(4_000)), Some(4_000));
        // Single low spike does not immediately drop the ceiling.
        assert_eq!(filter.sample(Some(2_000)), Some(4_000));
        // Second low sample confirms the drop.
        assert_eq!(filter.sample(Some(2_000)), Some(2_000));
        // Recovery is capped to +25% per confirmed step.
        assert_eq!(filter.sample(Some(8_000)), Some(2_000));
        assert_eq!(filter.sample(Some(8_000)), Some(2_500));
        // Missing hint clears ceiling.
        assert_eq!(filter.sample(None), None);
    }

    #[test]
    fn drop_keyframe_pacer_coalesces_until_cooldown_or_keyframe() {
        let mut pacer = DropKeyframePacer::default();
        let t0 = Instant::now();
        assert!(pacer.should_request(t0));
        assert!(!pacer.should_request(t0 + Duration::from_millis(50)));
        assert!(pacer.should_request(t0 + Duration::from_millis(250)));
        pacer.on_keyframe();
        assert!(pacer.should_request(t0 + Duration::from_millis(260)));
    }

    #[test]
    fn viewer_recovery_fires_after_single_drop_to_steady_rate() {
        let mut recovery = ViewerRecovery::default();
        let uplink = Uplink::default();
        let t0 = Instant::now();

        let high = RateStatus::compute(6_000, 6_000, &uplink, None, false);
        assert!(!recovery.check(t0, high));
        assert_eq!(recovery.deadline(), None);

        // One sharp viewer-driven drop (6000 -> 3000, <= 60%) schedules a 100 ms deadline.
        let low = RateStatus::compute(6_000, 6_000, &uplink, Some(3_000), false);
        let t_drop = t0 + Duration::from_millis(100);
        assert!(!recovery.check(t_drop, low));
        let due = recovery.deadline().expect("recovery deadline scheduled");
        assert_eq!(due, t_drop + Duration::from_millis(100));

        // Steady rate before deadline keeps the deadline armed without firing early.
        assert!(!recovery.check(t_drop + Duration::from_millis(50), low));
        assert_eq!(recovery.deadline(), Some(due));

        // At the deadline with the same steady rate, recovery fires once.
        assert!(recovery.check(due, low));
        assert_eq!(recovery.deadline(), None);

        // Subsequent checks at the steady rate do not re-fire.
        assert!(!recovery.check(due + Duration::from_millis(50), low));

        // A keyframe arriving before a scheduled deadline cancels it.
        let deeper = RateStatus::compute(6_000, 6_000, &uplink, Some(1_500), false);
        let t_later = due + Duration::from_secs(3);
        assert!(!recovery.check(t_later, deeper));
        assert!(recovery.deadline().is_some());
        recovery.on_keyframe();
        assert_eq!(recovery.deadline(), None);
        assert!(!recovery.check(t_later + Duration::from_millis(150), deeper));
    }
}
