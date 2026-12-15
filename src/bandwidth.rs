use std::collections::{HashMap, HashSet};

type Track = (i64, u8);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Viewer {
    Calibration(usize),
    Session([u8; 32]),
    LocalRendition,
}

impl Viewer {
    pub(crate) fn session(token: &str) -> Self {
        let hash = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
        Self::Session(hash.as_ref().try_into().expect("SHA-256 has 32 bytes"))
    }
}

/// Payload capacity available after the host has reserved uplink for voice and
/// transport overhead. All quantities are decimal kilobits per second.
#[derive(Default)]
pub(crate) struct Bandwidth {
    budget: Option<u32>,
    // Optional feedback only. Never feed an adapted rate back into the
    // allocator as the publisher's new requested ceiling.
    pub(crate) gateway: std::sync::Weak<crate::rtc::Gateway>,
    targets: HashMap<Track, u32>,
    effective: HashMap<Track, u32>,
    /// Committed publication targets, kept until the track is unpublished.
    committed: HashMap<Track, u32>,
    viewers: HashMap<usize, (Viewer, i64, Vec<u8>)>,
    changed: Option<tokio::sync::watch::Sender<()>>,
}

#[derive(serde::Serialize)]
pub(crate) struct Allocation {
    pub(crate) requested_kbps: u32,
    pub(crate) effective_kbps: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    limiting_reason: Option<&'static str>,
}

impl Bandwidth {
    pub(crate) fn changes(&mut self) -> tokio::sync::watch::Receiver<()> {
        self.changed
            .get_or_insert_with(|| tokio::sync::watch::channel(()).0)
            .subscribe()
    }

    fn invalidate(&mut self) {
        self.effective.clear();
        if let Some(changed) = &self.changed {
            changed.send_replace(());
        }
    }

    pub(crate) fn new(budget: Option<u32>) -> Self {
        Self {
            budget,
            ..Self::default()
        }
    }

    pub(crate) fn watch(&mut self, id: usize, viewer: Viewer, channel: i64, tracks: &[u8]) {
        self.invalidate();
        self.viewers.insert(id, (viewer, channel, tracks.to_vec()));
    }

    /// Distinct member sessions watching video now (health page), without
    /// host-local rendition workers or calibration viewers.
    pub(crate) fn viewer_count(&self) -> usize {
        self.viewers
            .values()
            .filter(|(viewer, _, tracks)| matches!(viewer, Viewer::Session(_)) && !tracks.is_empty())
            .map(|(viewer, _, _)| *viewer)
            .collect::<HashSet<_>>()
            .len()
    }

    pub(crate) fn leave(&mut self, id: usize) {
        if self.viewers.remove(&id).is_some() {
            self.invalidate();
        }
    }

    pub(crate) fn unpublish(&mut self, channel: i64, track: u8) {
        self.committed.remove(&(channel, track));
        if self.targets.remove(&(channel, track)).is_some() {
            self.invalidate();
        }
    }

    pub(crate) fn offer(&mut self, channel: i64, track: u8, requested: u32) -> u32 {
        let key = (channel, track);
        // A committed publication target (`streaming set_publication`)
        // replaces what the publisher's own control requests ask for.
        let requested = self.committed.get(&key).copied().unwrap_or(requested);
        let Some(budget) = self.budget else {
            self.targets.insert(key, requested);
            return requested;
        };
        if self.targets.insert(key, requested) == Some(requested) {
            if let Some(rate) = self.effective.get(&key) {
                return *rate;
            }
        } else {
            self.invalidate();
        }
        let grants = allocate(&self.targets, self.subscriptions(), budget);
        self.effective = grants.rates;
        self.effective[&key]
    }

    /// Every receiver binding now, one entry per copy: the viewing session
    /// and the track (host-local rendition workers marked).
    fn subscriptions(&self) -> impl Iterator<Item = (Viewer, Track)> + '_ {
        self.viewers
            .values()
            .flat_map(|(viewer, channel, tracks)| tracks.iter().map(move |&id| (*viewer, (*channel, id))))
    }

    /// Commit a publication's requested rate (decimal kbps): it replaces
    /// the publisher's own requests until the track is unpublished or
    /// published again, and the grants are recomputed now.
    pub(crate) fn commit(&mut self, channel: i64, track: u8, requested: u32) -> u32 {
        let key = (channel, track);
        self.committed.insert(key, requested);
        // The helper can already be waiting for NEXT_VIDEO_UPDATE with
        // the old grant when the desktop commits its new quality. Uncapped
        // offers skip the allocator and its change notification.
        if self.budget.is_none() && self.targets.get(&key) != Some(&requested) {
            self.invalidate();
        }
        self.offer(channel, track, requested)
    }

    /// A new publication on `track`: no committed rate from an earlier one.
    pub(crate) fn published(&mut self, channel: i64, track: u8) {
        self.committed.remove(&(channel, track));
    }

    /// The allocation now and with extra receiver copies of an extra
    /// target, from one snapshot of every live target and subscription
    /// (the `streaming preview` projection), leaving out the bindings of
    /// the `idle` connections (receive legs that are not receiving). Each
    /// scenario in `extras` adds its copies to the snapshot; the first
    /// result is the snapshot alone.
    pub(crate) fn project(
        &self,
        proposal: (Track, u32),
        extras: &[Vec<(Viewer, Track)>],
        idle: &HashSet<usize>,
    ) -> Vec<Grants> {
        let budget = self.budget.unwrap_or(u32::MAX);
        let active = || {
            self.viewers
                .iter()
                .filter(|(id, _)| !idle.contains(id))
                .flat_map(|(_, (viewer, channel, tracks))| {
                    tracks.iter().map(move |&id| (*viewer, (*channel, id)))
                })
        };
        let mut targets = self.targets.clone();
        let mut results = vec![allocate(&targets, active(), budget)];
        targets.insert(proposal.0, proposal.1);
        for extra in extras {
            results.push(allocate(&targets, active().chain(extra.iter().copied()), budget));
        }
        results
    }

    /// The payload budget in decimal kbps, `None` when uncapped.
    pub(crate) fn budget(&self) -> Option<u32> {
        self.budget
    }

    /// The publisher's requested bitrate for `(channel, track)` in decimal kbps,
    /// if the track has registered a target or committed publication rate.
    pub(crate) fn requested(&self, channel: i64, track: u8) -> Option<u32> {
        let key = (channel, track);
        self.committed
            .get(&key)
            .or_else(|| self.targets.get(&key))
            .copied()
    }

    pub(crate) fn allocation(&mut self, channel: i64, track: u8) -> Option<Allocation> {
        let requested = *self.targets.get(&(channel, track))?;
        let effective = self.offer(channel, track, requested);
        let limiting_reason = (effective < requested).then(|| {
            if effective == 0
                && !self
                    .viewers
                    .values()
                    .any(|(_, c, ids)| *c == channel && ids.contains(&track))
            {
                "no_viewers"
            } else {
                "server_upload"
            }
        });
        Some(Allocation {
            requested_kbps: requested,
            effective_kbps: effective,
            limiting_reason,
        })
    }
}

/// The grants of one allocation: the single per-copy rate of every
/// target and the total forwarded payload.
pub(crate) struct Grants {
    pub(crate) rates: HashMap<Track, u32>,
    pub(crate) total: u64,
}

/// Allocate `budget` (decimal payload kbps) among `targets` watched through
/// `subscriptions` (one entry per receiver copy). Copies are grouped by
/// viewing session; each session's share is split among its requested
/// tracks in ascending target order, redistributing unused capacity; a
/// track's grant is the minimum over its receivers; the share is the
/// largest whose forwarded total fits the budget. Host-local rendition
/// workers keep their source at its target and cost nothing; a target with
/// no copies gets zero.
fn allocate(
    targets: &HashMap<Track, u32>,
    subscriptions: impl Iterator<Item = (Viewer, Track)>,
    budget: u32,
) -> Grants {
    // Dense snapshot of the targets: every binary-search step below resets one
    // reusable rate buffer from `requested` instead of cloning the map.
    let keys: Vec<Track> = targets.keys().copied().collect();
    let requested: Vec<u32> = keys.iter().map(|key| targets[key]).collect();
    let index: HashMap<Track, usize> = keys.iter().enumerate().map(|(i, &key)| (key, i)).collect();
    let mut copies = vec![0u64; keys.len()];
    let mut local = vec![false; keys.len()];
    let mut viewers = HashMap::<Viewer, Vec<(u32, Track, usize)>>::new();
    for (viewer, key) in subscriptions {
        if viewer == Viewer::LocalRendition {
            if let Some(&i) = index.get(&key) {
                local[i] = true;
            }
            continue;
        }
        let viewing = viewers.entry(viewer).or_default();
        if let Some(&i) = index.get(&key) {
            viewing.push((requested[i], key, i));
            copies[i] += 1;
        }
    }
    // Ascending target order, ties by track (the index follows the track).
    let viewers: Vec<Vec<(u32, usize)>> = viewers
        .into_values()
        .map(|mut viewing| {
            viewing.sort_unstable();
            viewing
                .into_iter()
                .map(|(wanted, _, i)| (wanted, i))
                .collect()
        })
        .collect();
    let watched: Vec<(usize, u64)> = copies
        .iter()
        .enumerate()
        .filter(|&(_, &n)| n > 0)
        .map(|(i, &n)| (i, n))
        .collect();
    // Each viewer gets one share. Split that share among their tracks,
    // redistributing capacity from tracks that hit their requested rate.
    // A forwarded rendition has a single rate across all its subscribers.
    let mut rates = requested.clone();
    let allocation = |share: u64, rates: &mut [u32]| {
        rates.copy_from_slice(&requested);
        for viewing in &viewers {
            let mut remaining = share;
            for (index, &(wanted, i)) in viewing.iter().enumerate() {
                let grant = u64::from(wanted).min(remaining / (viewing.len() - index) as u64);
                remaining -= grant;
                rates[i] = rates[i].min(grant as u32);
            }
        }
        watched
            .iter()
            .map(|&(i, n)| u64::from(rates[i]) * n)
            .sum::<u64>()
    };
    let mut low = 0;
    let mut high = u64::from(budget);
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if allocation(mid, &mut rates) <= u64::from(budget) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let total = allocation(low, &mut rates);
    let rates = keys
        .iter()
        .enumerate()
        .map(|(i, &key)| {
            let rate = if copies[i] == 0 && !local[i] {
                0
            } else {
                rates[i]
            };
            (key, rate)
        })
        .collect();
    Grants { rates, total }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uncapped_publisher_can_read_its_target_until_it_unpublishes() {
        let mut rates = Bandwidth::default();
        assert!(rates.allocation(2, 21).is_none());
        assert_eq!(rates.offer(2, 21, 50_000), 50_000);
        let allocation = rates.allocation(2, 21).unwrap();
        assert_eq!(allocation.requested_kbps, 50_000);
        assert_eq!(allocation.effective_kbps, 50_000);
        assert_eq!(allocation.limiting_reason, None);
        rates.unpublish(2, 21);
        assert!(rates.allocation(2, 21).is_none());
    }

    #[test]
    fn a_local_transcoder_needs_the_source_but_uses_no_server_upload() {
        let mut rates = Bandwidth::new(Some(12_000));
        rates.watch(1, Viewer::LocalRendition, 1, &[1]);
        rates.watch(2, Viewer::session("viewer"), 1, &[2]);
        assert_eq!(rates.offer(1, 1, 50_000), 50_000);
        assert_eq!(rates.offer(1, 2, 15_000), 12_000);
    }

    #[test]
    fn a_zero_budget_distinguishes_a_blocked_viewer_from_an_empty_room() {
        let mut rates = Bandwidth::new(Some(0));
        assert_eq!(rates.offer(1, 21, 20_000), 0);
        assert_eq!(rates.allocation(1, 21).unwrap().limiting_reason, Some("no_viewers"));
        rates.watch(1, Viewer::session("viewer"), 1, &[21]);
        let allocation = rates.allocation(1, 21).unwrap();
        assert_eq!(allocation.effective_kbps, 0);
        assert_eq!(allocation.limiting_reason, Some("server_upload"));
        rates.leave(1);
        assert_eq!(rates.allocation(1, 21).unwrap().limiting_reason, Some("no_viewers"));
    }

    #[test]
    fn join_limits_a_shared_rendition_and_leaving_restores_the_target() {
        let mut rates = Bandwidth::new(Some(75_000));
        assert_eq!(rates.offer(1, 1, 50_000), 0);
        assert_eq!(
            rates.allocation(1, 1).unwrap().limiting_reason,
            Some("no_viewers")
        );
        rates.watch(1, Viewer::Calibration(1), 1, &[1]);
        assert_eq!(rates.offer(1, 1, 50_000), 50_000);
        rates.watch(2, Viewer::Calibration(2), 1, &[1]);
        assert_eq!(rates.offer(1, 1, 50_000), 37_500);
        let capped = rates.allocation(1, 1).unwrap();
        assert_eq!(capped.requested_kbps, 50_000);
        assert_eq!(capped.limiting_reason, Some("server_upload"));
        rates.leave(2);
        assert_eq!(rates.offer(1, 1, 50_000), 50_000);
        assert_eq!(rates.allocation(1, 1).unwrap().limiting_reason, None);
    }

    #[test]
    fn a_viewer_gets_one_share_across_tiles_and_unused_capacity_is_redistributed() {
        let mut rates = Bandwidth::new(Some(60_000));
        let first = Viewer::session("one device");
        rates.watch(1, first, 5, &[1]);
        rates.watch(3, first, 5, &[2]);
        rates.watch(2, Viewer::session("another device"), 6, &[1]);
        rates.offer(5, 1, 2_000);
        rates.offer(5, 2, 99_000);
        assert_eq!(rates.offer(6, 1, 99_000), 30_000);
        assert_eq!(rates.offer(5, 2, 99_000), 28_000);
        assert_eq!(rates.offer(6, 1, 8_000), 8_000);
        assert_eq!(rates.offer(5, 2, 99_000), 50_000);
    }

    /// The rc.4 allocator (a `HashMap` clone per binary-search step), kept as
    /// the reference the dense-buffer `allocate` must match bit for bit.
    fn allocate_reference(
        targets: &HashMap<Track, u32>,
        subscriptions: impl Iterator<Item = (Viewer, Track)>,
        budget: u32,
    ) -> Grants {
        let mut copies = HashMap::<Track, u64>::new();
        let mut local = HashSet::new();
        let mut viewers = HashMap::<Viewer, Vec<(u32, Track)>>::new();
        for (viewer, key) in subscriptions {
            if viewer == Viewer::LocalRendition {
                local.insert(key);
                continue;
            }
            let viewing = viewers.entry(viewer).or_default();
            if let Some(&rate) = targets.get(&key) {
                viewing.push((rate, key));
                *copies.entry(key).or_default() += 1;
            }
        }
        for viewing in viewers.values_mut() {
            viewing.sort_unstable();
        }
        let allocation = |share: u64| {
            let mut rates = targets.clone();
            for viewing in viewers.values() {
                let mut remaining = share;
                for (index, &(wanted, key)) in viewing.iter().enumerate() {
                    let grant = u64::from(wanted).min(remaining / (viewing.len() - index) as u64);
                    remaining -= grant;
                    let rate = rates.get_mut(&key).expect("known track");
                    *rate = (*rate).min(grant as u32);
                }
            }
            let total = copies
                .iter()
                .map(|(key, n)| u64::from(rates[key]) * n)
                .sum::<u64>();
            (total, rates)
        };
        let mut low = 0;
        let mut high = u64::from(budget);
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if allocation(mid).0 <= u64::from(budget) {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let (total, mut rates) = allocation(low);
        for (track, rate) in &mut rates {
            if !copies.contains_key(track) && !local.contains(track) {
                *rate = 0;
            }
        }
        Grants { rates, total }
    }

    fn assert_same(targets: &HashMap<Track, u32>, subs: &[(Viewer, Track)], budget: u32) {
        let dense = allocate(targets, subs.iter().copied(), budget);
        let reference = allocate_reference(targets, subs.iter().copied(), budget);
        assert_eq!(dense.total, reference.total, "total for budget {budget}");
        assert_eq!(dense.rates, reference.rates, "rates for budget {budget}");
    }

    #[test]
    fn dense_allocate_matches_the_reference_on_the_fixed_cases() {
        let a = Viewer::session("a");
        let b = Viewer::session("b");
        // No targets, no subscriptions.
        assert_same(&HashMap::new(), &[], 10_000);
        // A target without viewers, one with a local rendition, one watched.
        let targets = HashMap::from([((1, 1), 50_000), ((1, 2), 15_000), ((1, 3), 9_000)]);
        let subs = [
            (Viewer::LocalRendition, (1, 1)),
            (a, (1, 2)),
            // Subscriptions to unknown tracks are ignored.
            (b, (9, 9)),
            (Viewer::LocalRendition, (9, 8)),
        ];
        for budget in [0, 1, 7_500, 12_000, 15_000, 75_000, u32::MAX] {
            assert_same(&targets, &subs, budget);
        }
        // Equal requested rates order by track, as the reference does.
        let targets = HashMap::from([((2, 4), 8_000), ((2, 1), 8_000), ((1, 9), 8_000)]);
        let subs = [(a, (2, 4)), (a, (2, 1)), (a, (1, 9)), (b, (2, 1))];
        for budget in [0, 5_000, 11_111, 24_000, 40_000] {
            assert_same(&targets, &subs, budget);
        }
    }

    #[test]
    fn dense_allocate_matches_the_reference_on_random_multi_viewer_rooms() {
        // xorshift64*: deterministic, no extra dev-dependency.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move |bound: u64| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D) % bound.max(1)
        };
        for _ in 0..400 {
            let tracks = 1 + next(12) as usize;
            let mut targets = HashMap::new();
            for _ in 0..tracks {
                let key = (next(3) as i64, next(16) as u8);
                targets.insert(
                    key,
                    [500, 2_000, 8_000, 8_000, 50_000][next(5) as usize] + next(3) as u32,
                );
            }
            let keys: Vec<Track> = targets.keys().copied().collect();
            let mut subs = Vec::new();
            for _ in 0..next(40) {
                let viewer = match next(8) {
                    0 => Viewer::LocalRendition,
                    1 => Viewer::Calibration(next(4) as usize),
                    n => Viewer::Session([n as u8 + next(6) as u8; 32]),
                };
                let key = if next(10) == 0 {
                    (7, 200) // not a target
                } else {
                    keys[next(keys.len() as u64) as usize]
                };
                subs.push((viewer, key));
            }
            let budget = match next(4) {
                0 => 0,
                1 => next(5_000) as u32,
                2 => next(200_000) as u32,
                _ => u32::MAX,
            };
            assert_same(&targets, &subs, budget);
        }
    }
}
