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
    targets: HashMap<Track, u32>,
    effective: HashMap<Track, u32>,
    viewers: HashMap<usize, (Viewer, i64, Vec<u8>)>,
    changed: Option<tokio::sync::watch::Sender<()>>,
}

#[derive(serde::Serialize)]
pub(crate) struct Allocation {
    requested_kbps: u32,
    effective_kbps: u32,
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

    pub(crate) fn leave(&mut self, id: usize) {
        if self.viewers.remove(&id).is_some() {
            self.invalidate();
        }
    }

    pub(crate) fn unpublish(&mut self, channel: i64, track: u8) {
        if self.targets.remove(&(channel, track)).is_some() {
            self.invalidate();
        }
    }

    pub(crate) fn offer(&mut self, channel: i64, track: u8, requested: u32) -> u32 {
        let key = (channel, track);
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
        let mut copies = HashMap::<Track, u64>::new();
        let mut local = HashSet::new();
        let mut viewers = HashMap::new();
        for (viewer, channel, tracks) in self.viewers.values() {
            if *viewer == Viewer::LocalRendition {
                local.extend(tracks.iter().map(|&id| (*channel, id)));
                continue;
            }
            let viewing: &mut Vec<_> = viewers.entry(*viewer).or_default();
            for &id in tracks {
                let key = (*channel, id);
                if let Some(&rate) = self.targets.get(&key) {
                    viewing.push((rate, key));
                    *copies.entry(key).or_default() += 1;
                }
            }
        }
        for viewing in viewers.values_mut() {
            viewing.sort_unstable();
        }
        // Each viewer gets one share. Split that share among their tracks,
        // redistributing capacity from tracks that hit their requested rate.
        // A forwarded rendition has a single rate across all its subscribers.
        let allocation = |share: u64| {
            let mut rates = self.targets.clone();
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
        let mut rates = allocation(low).1;
        for (track, rate) in &mut rates {
            if !copies.contains_key(track) && !local.contains(track) {
                *rate = 0;
            }
        }
        self.effective = rates;
        self.effective[&key]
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
}
