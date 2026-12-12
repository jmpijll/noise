use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum PendingKey {
    Member(i64),
    Session([u8; 32]),
}

impl PendingKey {
    pub(super) fn from_offer(offer: &Offer) -> Self {
        match offer.member_id {
            Some(id) => Self::Member(id),
            None => {
                let hash = ring::digest::digest(&ring::digest::SHA256, offer.session.as_bytes());
                Self::Session(hash.as_ref().try_into().expect("SHA-256 has 32 bytes"))
            }
        }
    }
}

pub(super) struct PendingEntry {
    pub(super) id: u64,
    pub(super) shard_idx: usize,
    pub(super) evicted: Arc<AtomicBool>,
}

pub(super) type PendingMap = Arc<Mutex<HashMap<PendingKey, VecDeque<PendingEntry>>>>;

/// RAII reservation of one pending (unconnected) offer slot for a member.
/// When a member reaches `limit`, the oldest unconnected session is popped and
/// returned for eviction (`ControlCmd::Close`) instead of refusing the new
/// offer. Dropped on `Event::Connected` or when the session / offer ends.
pub(super) struct PendingGuard {
    pub(super) map: PendingMap,
    pub(super) key: PendingKey,
    pub(super) id: u64,
    pub(super) evicted: Arc<AtomicBool>,
}

impl PendingGuard {
    pub(super) fn acquire_or_evict(
        map: &PendingMap,
        key: PendingKey,
        id: u64,
        shard_idx: usize,
        limit: usize,
    ) -> (Self, Vec<(usize, u64)>) {
        let mut by_member = map.lock().unwrap();
        let queue = by_member.entry(key).or_default();
        let mut evicted_sessions = Vec::new();
        while queue.len() >= limit {
            if let Some(oldest) = queue.pop_front() {
                oldest.evicted.store(true, Ordering::Relaxed);
                evicted_sessions.push((oldest.shard_idx, oldest.id));
            }
        }
        let evicted = Arc::new(AtomicBool::new(false));
        queue.push_back(PendingEntry {
            id,
            shard_idx,
            evicted: evicted.clone(),
        });
        (
            Self {
                map: map.clone(),
                key,
                id,
                evicted,
            },
            evicted_sessions,
        )
    }

    pub(super) fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::Relaxed)
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut by_member = self.map.lock().unwrap();
        if let Some(queue) = by_member.get_mut(&self.key) {
            if let Some(pos) = queue.iter().position(|e| e.id == self.id) {
                queue.remove(pos);
            }
            if queue.is_empty() {
                by_member.remove(&self.key);
            }
        }
    }
}

/// Removes a freshly inserted `ufrag_shards` entry if `Gateway::answer` is
/// cancelled or fails before `ControlCmd::Add` is handed to the shard.
pub(super) struct UfragGuard {
    pub(super) map: Arc<RwLock<HashMap<String, usize>>>,
    pub(super) ufrag: Option<String>,
    pub(super) shard_idx: usize,
}

impl UfragGuard {
    pub(super) fn insert(
        map: Arc<RwLock<HashMap<String, usize>>>,
        ufrag: Option<String>,
        shard_idx: usize,
    ) -> Self {
        if let Some(ref u) = ufrag {
            map.write().unwrap().insert(u.clone(), shard_idx);
        }
        Self {
            map,
            ufrag,
            shard_idx,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.ufrag = None;
    }
}

impl Drop for UfragGuard {
    fn drop(&mut self) {
        if let Some(ufrag) = self.ufrag.take() {
            let mut ufrags = self.map.write().unwrap();
            if ufrags.get(&ufrag).copied() == Some(self.shard_idx) {
                ufrags.remove(&ufrag);
            }
        }
    }
}
