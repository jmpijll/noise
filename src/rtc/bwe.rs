use super::*;

/// Viewer count up to which [`effective_bwe`] sorts on the stack.
pub(super) const BWE_STACK_VIEWERS: usize = 32;

/// [`TrackBwe::effective_for`] over `len` viewer estimates. Rooms of up to
/// [`BWE_STACK_VIEWERS`] viewers sort a stack buffer, so a BWE update or
/// `apply_cap` does not allocate.
pub(super) fn effective_bwe(values: impl Iterator<Item = u32>, len: usize) -> Option<u32> {
    if len <= BWE_STACK_VIEWERS {
        let mut buf = [0u32; BWE_STACK_VIEWERS];
        let mut n = 0;
        for (slot, v) in buf.iter_mut().zip(values) {
            *slot = v;
            n += 1;
        }
        effective_bwe_in(&mut buf[..n])
    } else {
        effective_bwe_in(&mut values.collect::<Vec<u32>>())
    }
}

/// Ignore viewers whose estimate is strictly below 50% of the median of the
/// other viewers; the lowest remaining estimate is the effective one.
pub(super) fn effective_bwe_in(vals: &mut [u32]) -> Option<u32> {
    vals.sort_unstable();
    let n = vals.len();
    if n <= 1 {
        return vals.first().copied();
    }
    // For each viewer i, the lower-median of the other (n - 1) sorted
    // viewers is at index m = (n - 2) / 2 of the remaining slice.
    let m = (n - 2) / 2;
    vals.iter()
        .enumerate()
        .find_map(|(i, &v)| {
            let other_median = if i <= m { vals[m + 1] } else { vals[m] };
            (u64::from(v).saturating_mul(2) >= u64::from(other_median)).then_some(v)
        })
        .or_else(|| vals.last().copied())
}

/// Periodically restore probe headroom when a viewer is constrained.
/// Avoid probe bursts during active congestion, but do not switch off
/// probing altogether. A viewer dropping deltas has little other traffic
/// with which to discover a recovered link.
#[derive(Default)]
pub(super) struct ProbeRecovery {
    limited_since: Option<Instant>,
    /// True once an estimate drops below `desired / 2` (75% of a relayed
    /// grant) until capacity clears `desired * 5 / 6` (125% of the grant,
    /// matching `Downstream`'s post-cut release threshold). Never activates
    /// on a clean link that stays above `desired / 2`.
    recovering: bool,
    /// Most recent fresh estimate seen across refreshes, so an ALR jump right
    /// before a periodic tick preserves its pre-jump baseline and a stalled
    /// mid-band viewer can be distinguished from one just crossing `enter`.
    prev_kbps: Option<u32>,
    /// Estimate when a periodic recovery probe fired; a clean upward jump
    /// (>= +40%) that stopped at str0m's 2x allocation-probe cap arms one
    /// prompt follow-up instead of waiting another full 6-second interval.
    probe_baseline_kbps: Option<u32>,
    /// Estimate on a periodic recovery probe tick; if a near-grant reading
    /// (>= 93.75% of grant) immediately dips >= 10% on a clear path (e.g.
    /// str0m's back-to-back allocation probe overwriting the estimate), arm
    /// one bounded-padding confirmation follow-up instead of stalling for 6 s.
    probe_peak_kbps: Option<u32>,
    followup_due: bool,
    followup_padded: bool,
    mid_cycle_used: bool,
    pub(super) minimum_kbps: u32,
}

impl ProbeRecovery {
    /// Browser publishers also follow the viewer estimate through REMB.
    /// Only probe a busy picture. After a drop the encoder may be sending
    /// well below its grant, but an idle desktop shouldn't get periodic
    /// padding up to the viewer's last known capacity.
    pub(super) fn active_browser_video(
        window_age: Duration,
        media_kbps: Option<u32>,
        estimate: Option<u32>,
    ) -> bool {
        window_age < Duration::from_secs(1)
            && matches!((media_kbps, estimate), (Some(rate), Some(bwe))
                if rate > 0 && rate.saturating_mul(2) >= bwe)
    }

    /// Two probe results can arrive between refreshes. Remember the high
    /// reading only to decide whether to probe again, never to grant media.
    pub(super) fn observe(&mut self, kbps: u32) {
        if let Some(peak) = &mut self.probe_peak_kbps {
            *peak = (*peak).max(kbps);
        }
    }

    fn reset_cycle(&mut self) {
        self.probe_baseline_kbps = None;
        self.probe_peak_kbps = None;
        self.followup_due = false;
        self.followup_padded = false;
        self.mid_cycle_used = false;
    }

    pub(super) fn target(&mut self, now: Instant, desired: u32, estimate: Option<u32>, busy: bool) -> u32 {
        self.minimum_kbps = 0;
        let enter = desired / 2;
        let exit = desired.saturating_mul(5) / 6;
        let rest = desired.saturating_mul(2) / 3;
        let high_peak = desired.saturating_mul(5) / 8;
        let mid_pad_cap = desired.saturating_mul(7) / 15;
        let Some(kbps) = estimate else {
            self.limited_since = None;
            self.recovering = false;
            self.prev_kbps = None;
            self.reset_cycle();
            return desired;
        };
        let prev = self.prev_kbps.replace(kbps);
        if kbps < enter {
            self.recovering = true;
        } else if !self.recovering || kbps >= exit {
            self.limited_since = None;
            self.recovering = false;
            self.reset_cycle();
            return desired;
        }
        let since = *self.limited_since.get_or_insert(now);
        if busy {
            self.limited_since = Some(now);
            self.reset_cycle();
            return rest;
        }
        let base_pad = if kbps < enter { kbps / 20 * 17 } else { 0 };
        let bounded_pad = (kbps / 20 * 17).min(mid_pad_cap);
        if self.followup_due {
            self.followup_due = false;
            let padded = self.followup_padded;
            self.followup_padded = false;
            self.limited_since = Some(now);
            self.minimum_kbps = if kbps < enter {
                base_pad
            } else if padded {
                bounded_pad
            } else {
                0
            };
            return desired;
        }
        let probe_base = self.probe_baseline_kbps.take();
        let probe_peak = self.probe_peak_kbps.take();
        if probe_base.is_some_and(|base| {
            let best = kbps.max(probe_peak.unwrap_or(0));
            u64::from(best) * 5 >= u64::from(base) * 7
        }) {
            self.followup_due = true;
            self.followup_padded = false;
            return rest;
        }
        if probe_peak.is_some_and(|peak| {
            peak >= high_peak
                && u64::from(kbps).saturating_mul(10) <= u64::from(peak).saturating_mul(9)
        }) {
            self.followup_due = true;
            self.followup_padded = true;
            return rest;
        }
        let elapsed = now.saturating_duration_since(since);
        if elapsed < Duration::from_secs(6)
            && !self.mid_cycle_used
            && kbps >= enter
            && prev.is_some_and(|p| {
                u64::from(kbps).saturating_mul(5) >= u64::from(p).saturating_mul(7)
            })
        {
            self.mid_cycle_used = true;
            self.followup_due = true;
            self.followup_padded = false;
            return rest;
        }
        // A rising target alone may not produce probe packets or clear a 1.5x
        // AIMD plateau when media sits well below capacity. For one refresh,
        // let the pacer fill a deeply limited or stalled mid-band stream up to
        // 85% of measured capacity (capped at 70% of grant in the mid-band so
        // during-cap retries stay below the bottleneck). The next refresh
        // always drops this floor back to 0.
        if elapsed >= Duration::from_secs(6) {
            self.limited_since = Some(now);
            self.mid_cycle_used = false;
            self.probe_baseline_kbps = Some(if kbps >= enter {
                prev.map_or(kbps, |p| p.min(kbps))
            } else {
                kbps
            });
            self.probe_peak_kbps = Some(kbps);
            let stalled_mid = kbps >= enter && prev.is_some_and(|p| p >= enter);
            self.minimum_kbps = if stalled_mid { bounded_pad } else { base_pad };
            return desired;
        }
        rest
    }
}

/// Freshness window for per-viewer BWE estimates.
const VIEWER_BWE_TTL: Duration = Duration::from_secs(4);

/// Minimum bitrate floor for adapting an asymmetric two-viewer pair (when the
/// slower viewer is strictly below 50% of the faster viewer). Estimates below
/// this floor (or below 20% of a known track grant/request) are treated as
/// extreme outliers so a collapsed link does not drag a healthy peer down to
/// an unwatchable rate.
pub(super) const PAIR_ADAPT_MIN_KBPS: u32 = 1_500;

/// How long an asymmetric two-viewer drop must persist before lowering the
/// shared track rate. Filters transient single-sample glitches or brief
/// blackouts while still adapting promptly to a sustained link cap.
pub(super) const PAIR_TRANSIENT_HOLD: Duration = Duration::from_millis(100);

pub(super) struct RelayedGrant {
    kbps: u32,
    at: Instant,
    last_hint: Option<Instant>,
    // Viewer id, provisional ceiling and onset.
    pressure: Option<(u64, u32, Instant)>,
}

impl RelayedGrant {
    fn fresh(&self, now: Instant) -> Option<u32> {
        (now.saturating_duration_since(self.at) < RELAYED_GRANT_TTL).then_some(self.kbps)
    }
}

/// Cross-shard tracker mapping downstream browser viewer BWE estimates to
/// browser video publishers on `(channel, track)`.
///
/// Publishers pull their effective cap directly from this table (`apply_cap`),
/// while `ControlCmd::ViewerBwe` acts only as a wake-up signal so dropped or
/// reordered notifications can never leave a publisher capped low.
#[derive(Default)]
pub(super) struct TrackBwe {
    pub(super) viewers: HashMap<(i64, u8), HashMap<u64, (u32, Instant)>>,
    /// `(pub_id, initial request or latest nonzero grant)` per `(channel, track)`.
    pub(super) publishers: HashMap<(i64, u8), (u64, Option<u32>)>,
    /// Probe headroom and transient state for native publishers only.
    pub(super) relayed: HashMap<(i64, u8), RelayedGrant>,
    last_relayed_sweep: Option<Instant>,
    /// For tracks with an asymmetric two-viewer pair above the extreme floor,
    /// remembers `(low_viewer_id, since)` so transient dips do not immediately
    /// pull down the healthy peer.
    pair_low: HashMap<(i64, u8), (u64, Instant)>,
    /// Most recent `PeerStats` burst-loss repair request on `(channel, track)`.
    burst_repair: HashMap<(i64, u8), Instant>,
}

/// Expire probe headroom if the native publisher stops asking for hints.
const RELAYED_GRANT_TTL: Duration = Duration::from_secs(4);

impl TrackBwe {
    /// Effective downstream viewer BWE for `(channel, track)`.
    ///
    /// - 1 viewer: adapts directly.
    /// - 2 viewers: adapts to the lower estimate once sustained past
    ///   [`PAIR_TRANSIENT_HOLD`], while ignoring extreme collapsed estimates
    ///   below [`Self::pair_adapt_floor`] when strictly below 50% of the peer.
    /// - 3+ viewers: ignores outlier viewers strictly below 50% of the median
    ///   of the other viewers so one slow link does not throttle the room.
    pub(super) fn effective_for(&self, key: (i64, u8)) -> Option<u32> {
        self.fresh_for(key, Instant::now())
    }

    fn pair_adapt_floor(&self, key: (i64, u8), now: Instant) -> u32 {
        match self.requested_for(key).or_else(|| {
            self.relayed.get(&key).and_then(|grant| grant.fresh(now))
        }) {
            Some(demand) => PAIR_ADAPT_MIN_KBPS.clamp(demand / 5, demand / 2),
            None => PAIR_ADAPT_MIN_KBPS,
        }
    }

    fn refresh_pair_low(&mut self, key: (i64, u8), now: Instant) {
        let Some(map) = self.viewers.get(&key) else {
            self.pair_low.remove(&key);
            return;
        };
        let mut fresh_count = 0usize;
        let mut first = (0u64, 0u32);
        let mut second = (0u64, 0u32);
        for (&id, &(kbps, at)) in map {
            if now.saturating_duration_since(at) < VIEWER_BWE_TTL {
                match fresh_count {
                    0 => first = (id, kbps),
                    1 => second = (id, kbps),
                    _ => {
                        self.pair_low.remove(&key);
                        return;
                    }
                }
                fresh_count += 1;
            }
        }
        if fresh_count != 2 {
            self.pair_low.remove(&key);
            return;
        }
        let ((low_id, low), (_, high)) = if first.1 <= second.1 {
            (first, second)
        } else {
            (second, first)
        };
        let floor = self.pair_adapt_floor(key, now);
        if u64::from(low).saturating_mul(2) < u64::from(high) && low >= floor {
            match self.pair_low.get(&key).copied() {
                Some((prev_id, _)) if prev_id == low_id => {}
                _ => {
                    self.pair_low.insert(key, (low_id, now));
                }
            }
        } else {
            self.pair_low.remove(&key);
        }
    }

    /// The estimate is advisory. If feedback stops, release the ceiling
    /// even if the viewer is still connected (e.g. suspended WebView).
    pub(super) fn fresh_for(&self, key: (i64, u8), now: Instant) -> Option<u32> {
        let map = self.viewers.get(&key)?;
        let mut fresh_count = 0usize;
        let mut first = (0u64, 0u32);
        let mut second = (0u64, 0u32);
        for (&id, &(kbps, at)) in map {
            if now.saturating_duration_since(at) < VIEWER_BWE_TTL {
                match fresh_count {
                    0 => first = (id, kbps),
                    1 => second = (id, kbps),
                    _ => {}
                }
                fresh_count += 1;
            }
        }
        match fresh_count {
            0 => None,
            1 => Some(first.1),
            2 => {
                let ((low_id, low), (_, high)) = if first.1 <= second.1 {
                    (first, second)
                } else {
                    (second, first)
                };
                if u64::from(low).saturating_mul(2) >= u64::from(high) {
                    return Some(low);
                }
                if low < self.pair_adapt_floor(key, now) {
                    return Some(high);
                }
                if self.pair_low.get(&key).is_some_and(|&(id, since)| {
                    id == low_id && now.saturating_duration_since(since) >= PAIR_TRANSIENT_HOLD
                }) {
                    Some(low)
                } else {
                    Some(high)
                }
            }
            _ => effective_bwe(
                map.values().filter_map(|&(kbps, at)| {
                    (now.saturating_duration_since(at) < VIEWER_BWE_TTL).then_some(kbps)
                }),
                fresh_count,
            ),
        }
    }

    pub(super) fn recent_burst_repair(&self, key: (i64, u8)) -> Option<Instant> {
        self.burst_repair.get(&key).copied()
    }

    pub(super) fn note_burst_repair(&mut self, key: (i64, u8), at: Instant) {
        self.burst_repair
            .entry(key)
            .and_modify(|prev| *prev = (*prev).max(at))
            .or_insert(at);
    }

    pub(super) fn requested_for(&self, key: (i64, u8)) -> Option<u32> {
        self.publishers.get(&key).and_then(|&(_, req)| req)
    }

    pub(super) fn register_publisher(
        &mut self,
        channel: i64,
        track: u8,
        pub_id: u64,
        requested_kbps: Option<u32>,
    ) {
        let key = (channel, track);
        self.relayed.remove(&key);
        self.publishers.insert(key, (pub_id, requested_kbps));
        if self.viewers.contains_key(&key) {
            self.refresh_pair_low(key, Instant::now());
        }
    }

    // A watcher already connected when the user raises the target must
    // be able to probe above the old request, even while REMB limits input.
    pub(super) fn update_grant(&mut self, key: (i64, u8), id: u64, kbps: u32) {
        if kbps != 0
            && let Some((owner, rate)) = self.publishers.get_mut(&key)
            && *owner == id
        {
            *rate = Some(kbps);
            if self.viewers.contains_key(&key) {
                self.refresh_pair_low(key, Instant::now());
            }
        }
    }

    /// A native sender can keep sending at the old rate for several
    /// hundred milliseconds while the measured estimate catches up.
    /// Keep a one-shot advisory ceiling separate from measured BWE.
    /// Never change grants, browser REMB or probing.
    pub(super) fn note_native_pressure(&mut self, key: (i64, u8), viewer: u64, media: u32, now: Instant) -> bool {
        let Some(sender) = self.relayed.get_mut(&key) else { return false };
        // Direct subscriptions suppress viewer hints. A grant alone is
        // insufficient evidence that anyone is reading the advisory rate.
        let grant = sender.kbps;
        if sender.last_hint.is_none_or(|t| now.saturating_duration_since(t) > Duration::from_millis(250))
            || self.publishers.contains_key(&key)
            || self.viewers.get(&key).is_none_or(|v| v.len() > 2 || !v.contains_key(&viewer))
            || media < grant / 5 * 4 || media > grant.saturating_add(grant / 4)
        {
            return false;
        }
        // One multiplicative decrease with the usual 10% wire reserve.
        // Leave low-rate sources and the extreme outlier policy alone.
        let limit = grant.min(media) / 20 * 9;
        if limit < PAIR_ADAPT_MIN_KBPS {
            return false;
        }
        sender.pressure = Some((viewer, limit, now));
        true
    }

    pub(super) fn relay_hint(
        &mut self,
        key: (i64, u8),
        grant: u32,
        adaptive: bool,
        now: Instant,
    ) -> Option<u32> {
        self.note_relayed_grant(key, grant, now);
        if adaptive {
            return self.native_hint(key, now);
        }
        // A legacy or Manual read still refreshes the probe target. It
        // also revokes a preceding Auto opt-in, even with no fresh BWE.
        if let Some(sender) = self.relayed.get_mut(&key) {
            sender.last_hint = None;
            sender.pressure = None;
        }
        self.fresh_for(key, now)
    }

    pub(super) fn native_hint(&mut self, key: (i64, u8), now: Instant) -> Option<u32> {
        let estimate = self.fresh_for(key, now)?;
        if let Some(sender) = self.relayed.get_mut(&key) {
            sender.last_hint = Some(now);
            if let Some((id, limit, at)) = sender.pressure
                && now.saturating_duration_since(at) < Duration::from_millis(600)
                && let Some(viewers) = self.viewers.get(&key)
                && viewers.len() <= 2
                && let Some(&(kbps, seen)) = viewers.get(&id)
                && now.saturating_duration_since(seen) < VIEWER_BWE_TTL
                && (viewers.len() == 1 || kbps >= self.pair_adapt_floor(key, now))
            {
                return Some(estimate.min(limit));
            }
        }
        Some(estimate)
    }

    /// The relay's current grant for a native sender on `key` (0: none).
    pub(super) fn note_relayed_grant(&mut self, key: (i64, u8), kbps: u32, now: Instant) {
        // Avoid a full scan under the shared lock on every poll.
        // Reads still check freshness per track.
        if self.last_relayed_sweep.is_none_or(|last| {
            now.saturating_duration_since(last) >= RELAYED_GRANT_TTL
        }) {
            self.relayed.retain(|_, grant| grant.fresh(now).is_some());
            self.last_relayed_sweep = Some(now);
        }
        if kbps == 0 {
            self.relayed.remove(&key);
        } else if let Some(sender) = self.relayed.get_mut(&key)
            && sender.fresh(now) == Some(kbps)
        {
            sender.at = now;
        } else {
            self.relayed.insert(key, RelayedGrant { kbps, at: now, last_hint: None, pressure: None });
        }
        if self.viewers.contains_key(&key) {
            self.refresh_pair_low(key, now);
        }
    }

    pub(super) fn probe_target(&self, channel: i64, tracks: &[u8]) -> Option<u32> {
        self.probe_target_at(channel, tracks, Instant::now())
    }

    pub(super) fn probe_target_at(&self, channel: i64, tracks: &[u8], now: Instant) -> Option<u32> {
        let total = tracks.iter().try_fold(0u32, |sum, &track| {
            let key = (channel, track);
            self.requested_for(key)
                .or_else(|| {
                    self.relayed.get(&key).and_then(|grant| grant.fresh(now))
                })
                .map(|k| sum.saturating_add(k))
        })?;
        Some((total.saturating_mul(3) / 2).clamp(3_000, MAX_BWE_DESIRED_KBPS))
    }

    pub(super) fn unregister_publisher(&mut self, channel: i64, track: u8, pub_id: u64) {
        let key = (channel, track);
        if self.publishers.get(&key).is_some_and(|&(id, _)| id == pub_id) {
            self.publishers.remove(&key);
            self.burst_repair.remove(&key);
        }
    }

    pub(super) fn update_viewer(
        &mut self,
        channel: i64,
        tracks: &[u8],
        viewer_id: u64,
        total_kbps: u32,
    ) -> Vec<u64> {
        self.update_viewer_at(channel, tracks, viewer_id, total_kbps, Instant::now())
    }

    pub(super) fn update_viewer_at(
        &mut self,
        channel: i64,
        tracks: &[u8],
        viewer_id: u64,
        total_kbps: u32,
        now: Instant,
    ) -> Vec<u64> {
        if tracks.is_empty() {
            return Vec::new();
        }
        let per_track = (total_kbps / tracks.len() as u32).max(MIN_BWE_FEEDBACK_KBPS);
        let mut wake = Vec::new();
        for &track in tracks {
            let key = (channel, track);
            let prev = self.fresh_for(key, now);
            self.viewers
                .entry(key)
                .or_default()
                .insert(viewer_id, (per_track, now));
            self.refresh_pair_low(key, now);
            let next = self.fresh_for(key, now);
            if next != prev
                && let Some(&(pub_id, _)) = self.publishers.get(&key)
                && !wake.contains(&pub_id)
            {
                wake.push(pub_id);
            }
        }
        wake
    }

    pub(super) fn remove_viewer(&mut self, channel: i64, tracks: &[u8], viewer_id: u64) -> Vec<u64> {
        self.remove_viewer_at(channel, tracks, viewer_id, Instant::now())
    }

    pub(super) fn remove_viewer_at(
        &mut self,
        channel: i64,
        tracks: &[u8],
        viewer_id: u64,
        now: Instant,
    ) -> Vec<u64> {
        let mut wake = Vec::new();
        for &track in tracks {
            let key = (channel, track);
            let prev = self.fresh_for(key, now);
            if let Some(sender) = self.relayed.get_mut(&key)
                && sender.pressure.is_some_and(|(id, _, _)| id == viewer_id)
            {
                sender.pressure = None;
            }
            let mut empty = false;
            if let Some(map) = self.viewers.get_mut(&key) {
                map.remove(&viewer_id);
                empty = map.is_empty();
            }
            if empty {
                self.viewers.remove(&key);
                self.pair_low.remove(&key);
                self.burst_repair.remove(&key);
            } else {
                self.refresh_pair_low(key, now);
            }
            let next = self.fresh_for(key, now);
            if next != prev
                && let Some(&(pub_id, _)) = self.publishers.get(&key)
                && !wake.contains(&pub_id)
            {
                wake.push(pub_id);
            }
        }
        wake
    }
}

pub(super) fn video_send_buffer_size(rate_kbps: Option<u32>) -> usize {
    match rate_kbps {
        Some(kbps) => ((kbps as usize).saturating_mul(SEND_BUFFER_VIDEO_MS) / (8 * 1150))
            .clamp(SEND_BUFFER_VIDEO_MIN, SEND_BUFFER_VIDEO_MAX),
        None => SEND_BUFFER_VIDEO_DEFAULT,
    }
}

pub(super) fn video_in_flight_slots(rate_kbps: Option<u32>) -> usize {
    match rate_kbps {
        Some(kbps) => ((kbps as usize) / 750).clamp(VIDEO_IN_FLIGHT, MAX_VIDEO_IN_FLIGHT),
        None => VIDEO_IN_FLIGHT,
    }
}

/// The connection-wide rate cap for a browser's published video.
#[derive(Debug, Default)]
pub(super) struct RateCap {
    /// Account for every published video track, including those without RTCP REMB.
    pub(super) mids: Vec<Mid>,
    pub(super) feedback_mid: Option<Mid>,
    /// True when the publisher requested a target or the host has a video budget.
    pub(super) has_host_target: bool,
    /// Requested kbps per video track.
    pub(super) request: u32,
    /// Startup kbps per unwatched video track.
    pub(super) startup: u32,
    pub(super) host_budget: Option<u32>,
    /// Allowance for the session's published audio.
    pub(super) audio: u32,
    /// The host's effective kbps per video mid.
    pub(super) targets: HashMap<Mid, u32>,
    /// Minimum downstream browser viewer BWE per video mid.
    pub(super) viewer_bwe: HashMap<Mid, u32>,
    /// True once viewer BWE has constrained an otherwise uncapped publisher,
    /// so clearing all viewer constraints emits one release REMB.
    pub(super) viewer_bwe_engaged: bool,
    /// The last REMB sent and when.
    pub(super) sent: Option<(u32, Instant)>,
}

impl RateCap {
    /// Refresh the session-wide ceiling from the host allocation and any
    /// downstream viewer BWE constraints.
    pub(super) fn decide(&self, now: Instant) -> Option<u32> {
        if self.mids.is_empty() {
            return None;
        }
        let total = if self.has_host_target {
            let mut granted = 0u32;
            let mut startup = 0u32;
            for &mid in &self.mids {
                // A pending grant gets only the bounded startup allowance.
                let kbps = self.targets.get(&mid).copied().unwrap_or_default();
                let bwe = self.viewer_bwe.get(&mid).copied();
                if kbps == 0 {
                    let s = bwe.map_or(self.startup, |b| self.startup.min(b));
                    startup = startup.saturating_add(s);
                } else {
                    let g = bwe.map_or(kbps, |b| kbps.min(b));
                    granted = granted.saturating_add(g);
                }
            }
            let room = self.host_budget.unwrap_or(u32::MAX).saturating_sub(granted);
            granted
                .saturating_add(startup.min(room))
                .saturating_add(self.audio)
        } else {
            let constrained = self
                .viewer_bwe
                .values()
                .any(|&b| b < DEFAULT_VIDEO_START_KBPS);
            if constrained {
                let mut video = 0u32;
                for &mid in &self.mids {
                    let rate = self
                        .viewer_bwe
                        .get(&mid)
                        .copied()
                        .unwrap_or(self.startup);
                    video = video.saturating_add(rate);
                }
                video.saturating_add(self.audio)
            } else if self.viewer_bwe_engaged {
                RELEASE_REMB_KBPS
            } else {
                return None;
            }
        };
        match self.sent {
            Some((last, at)) if last == total && now - at < REMB_REFRESH => None,
            Some((last, at))
                if total > last
                    && total != RELEASE_REMB_KBPS
                    && (total - last).saturating_mul(100) < last.saturating_mul(REMB_HYSTERESIS_PCT)
                    && now - at < REMB_REFRESH =>
            {
                None
            }
            _ => Some(total),
        }
    }
}

#[cfg(test)]
mod probe_recovery_tests {
    use super::*;

    #[test]
    fn browser_recovery_needs_recent_demand_and_clear_feedback() {
        let fresh = Duration::from_millis(400);
        assert!(ProbeRecovery::active_browser_video(fresh, Some(2300), Some(3200)));
        assert!(!ProbeRecovery::active_browser_video(fresh, Some(200), Some(3200)));
        assert!(!ProbeRecovery::active_browser_video(fresh, None, Some(3200)));
        assert!(!ProbeRecovery::active_browser_video(fresh, Some(2300), None));
        assert!(!ProbeRecovery::active_browser_video(Duration::from_secs(1), Some(2300), Some(3200)));
        let start = Instant::now();
        let mut recovery = ProbeRecovery::default();
        for sec in 0..=14 {
            let busy = sec == 6;
            let target = recovery.target(start + Duration::from_secs(sec), 27000, Some(3200), busy);
            assert_eq!(target, if sec == 12 { 27000 } else { 18000 });
            assert_eq!(recovery.minimum_kbps, if sec == 12 { 2720 } else { 0 });
        }
    }

    #[test]
    fn overwritten_capacity_jump_gets_one_clear_path_retry() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        for (busy, peak, expected) in [(false, 9_942, 18_000), (true, 9_942, 12_000), (false, 8_100, 12_000)] {
            let mut r = ProbeRecovery::default();
            r.observe(30_000); // Outside a probe window.
            assert_eq!(r.target(at(0), 18_000, Some(6_937), false), 12_000);
            assert_eq!(r.target(at(6), 18_000, Some(6_937), false), 18_000);
            r.observe(peak);
            r.observe(7_516);
            assert_eq!(r.target(at(7), 18_000, Some(8_010), busy), 12_000);
            assert_eq!(r.target(at(8), 18_000, Some(8_010), false), expected);
            assert_eq!(r.target(at(9), 18_000, Some(8_010), false), 12_000);
            assert_eq!(r.target(at(10), 18_000, Some(8_010), false), 12_000);
        }
    }

    #[test]
    fn stalled_mid_band_periodic_retry_uses_bounded_one_refresh_padding() {
        // Measured nextSharedCheck leg 6 plateau: 7500 grant (desired 11250),
        // stuck at 6388 kbps inside [5625, 9375) where AIMD is capped at 1.5x
        // payload and ALR is inactive.
        let mut recovery = ProbeRecovery::default();
        let start = Instant::now();
        assert_eq!(recovery.target(start, 11_250, Some(5_091), false), 7_500);
        // Sitting in [enter, exit) for a full 6 s cycle gets bounded padding
        // capped at 70% of grant (5250 kbps) on the periodic retry only.
        for s in 1..6 {
            assert_eq!(
                recovery.target(start + Duration::from_secs(s), 11_250, Some(6_388), false),
                7_500
            );
            assert_eq!(recovery.minimum_kbps, 0);
        }
        assert_eq!(
            recovery.target(start + Duration::from_secs(6), 11_250, Some(6_388), false),
            11_250
        );
        assert_eq!(recovery.minimum_kbps, 5_250);
        // Next refresh immediately drops padding back to 0.
        assert_eq!(
            recovery.target(start + Duration::from_secs(7), 11_250, Some(6_388), false),
            7_500
        );
        assert_eq!(recovery.minimum_kbps, 0);
        // Busy feedback resets the timer and suppresses padding.
        assert_eq!(
            recovery.target(start + Duration::from_secs(12), 11_250, Some(6_388), true),
            7_500
        );
        assert_eq!(recovery.minimum_kbps, 0);
        assert_eq!(
            recovery.target(start + Duration::from_secs(13), 11_250, Some(6_388), false),
            7_500
        );
    }

    #[test]
    fn pre_probe_alr_jump_preserves_baseline_and_arms_single_followup() {
        // Measured nextOneFinal leg 4 shape (12000 grant / 18000 desired):
        // ALR jumped 5280 -> 12075 right before the 6 s tick, then p2 jitter
        // overwrote it down to 7592 (+43.8% over 5280). Preserving the
        // pre-jump baseline arms one follow-up with padding (< enter=9000).
        let mut one = ProbeRecovery::default();
        let start = Instant::now();
        assert_eq!(one.target(start, 18_000, Some(5_280), false), 12_000);
        assert_eq!(
            one.target(start + Duration::from_secs(5), 18_000, Some(5_280), false),
            12_000
        );
        assert_eq!(
            one.target(start + Duration::from_secs(6), 18_000, Some(12_075), false),
            18_000
        );
        assert_eq!(one.minimum_kbps, 0);
        assert_eq!(
            one.target(start + Duration::from_secs(7), 18_000, Some(7_592), false),
            12_000
        );
        assert_eq!(
            one.target(start + Duration::from_secs(8), 18_000, Some(7_592), false),
            18_000
        );
        assert_eq!(one.minimum_kbps, 7_592 / 20 * 17);
        // Follow-up must not chain into another 2 s probe if estimate holds.
        assert_eq!(
            one.target(start + Duration::from_secs(9), 18_000, Some(7_592), false),
            12_000
        );
        assert_eq!(
            one.target(start + Duration::from_secs(10), 18_000, Some(7_592), false),
            12_000
        );

        // Measured nextSharedAfter leg 3 shape (7500 grant / 11250 desired):
        // ALR jumped 5063 -> 8144 right before the 6 s tick, then held 7847
        // (+55% over 5063), arming one unpadded follow-up instead of waiting 6 s.
        let mut shared = ProbeRecovery::default();
        assert_eq!(shared.target(start, 11_250, Some(5_063), false), 7_500);
        assert_eq!(
            shared.target(start + Duration::from_secs(5), 11_250, Some(5_063), false),
            7_500
        );
        assert_eq!(
            shared.target(start + Duration::from_secs(6), 11_250, Some(8_144), false),
            11_250
        );
        assert_eq!(
            shared.target(start + Duration::from_secs(7), 11_250, Some(7_847), false),
            7_500
        );
        assert_eq!(
            shared.target(start + Duration::from_secs(8), 11_250, Some(7_847), false),
            11_250
        );
        assert_eq!(shared.minimum_kbps, 0);
    }

    #[test]
    fn high_peak_probe_overwrite_arms_padded_confirmation_without_during_cap_false_triggers() {
        // Measured nextSharedCheck leg 6 post-lift overwrite: 5617 -> 7263 on
        // the 6 s tick (>= 93.75% of 7500 grant = 7031), then clean dip to
        // 5746 on the next refresh arms one bounded-padding confirmation.
        let mut post = ProbeRecovery::default();
        let start = Instant::now();
        assert_eq!(post.target(start, 11_250, Some(5_091), false), 7_500);
        assert_eq!(
            post.target(start + Duration::from_secs(5), 11_250, Some(5_617), false),
            7_500
        );
        assert_eq!(
            post.target(start + Duration::from_secs(6), 11_250, Some(7_263), false),
            11_250
        );
        assert_eq!(post.minimum_kbps, 0);
        assert_eq!(
            post.target(start + Duration::from_secs(7), 11_250, Some(5_746), false),
            7_500
        );
        assert_eq!(
            post.target(start + Duration::from_secs(8), 11_250, Some(5_746), false),
            11_250
        );
        assert_eq!(post.minimum_kbps, 5_746 / 20 * 17);
        assert_eq!(
            post.target(start + Duration::from_secs(9), 11_250, Some(5_746), false),
            7_500
        );
        assert_eq!(post.minimum_kbps, 0);

        // During-cap bounce from 4314 -> 5562 -> 6137 (all below high_peak
        // 7031 and < +40% from the 5562 probe tick) must NOT trigger an extra
        // during-cap follow-up.
        let mut cap = ProbeRecovery::default();
        assert_eq!(cap.target(start, 11_250, Some(5_562), false), 7_500);
        assert_eq!(
            cap.target(start + Duration::from_secs(5), 11_250, Some(4_314), false),
            7_500
        );
        assert_eq!(
            cap.target(start + Duration::from_secs(6), 11_250, Some(5_562), false),
            11_250
        );
        assert_eq!(
            cap.target(start + Duration::from_secs(7), 11_250, Some(6_137), false),
            7_500
        );
        assert_eq!(
            cap.target(start + Duration::from_secs(8), 11_250, Some(6_444), false),
            7_500
        );
    }

    #[test]
    fn mid_cycle_clean_jump_arms_one_unpadded_confirmation_without_delaying_due_probe() {
        let mut mid = ProbeRecovery::default();
        let start = Instant::now();
        assert_eq!(mid.target(start, 11_250, Some(4_500), false), 7_500);
        // +50% clean jump into [enter, exit) mid-cycle arms one confirmation.
        assert_eq!(
            mid.target(start + Duration::from_secs(3), 11_250, Some(6_800), false),
            7_500
        );
        assert_eq!(
            mid.target(start + Duration::from_secs(4), 11_250, Some(6_800), false),
            11_250
        );
        assert_eq!(mid.minimum_kbps, 0);
        // A second mid-cycle jump before the next 6 s periodic probe does not
        // chain another follow-up.
        assert_eq!(
            mid.target(start + Duration::from_secs(5), 11_250, Some(4_800), false),
            7_500
        );
        assert_eq!(
            mid.target(start + Duration::from_secs(6), 11_250, Some(7_000), false),
            7_500
        );
        assert_eq!(
            mid.target(start + Duration::from_secs(7), 11_250, Some(7_000), false),
            7_500
        );
    }
}
