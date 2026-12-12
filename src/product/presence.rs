use super::*;

/// Snapshot of one room's active live connections: microphone join times
/// (earliest per member) and active `(stable_id, generation)` media pairs.
#[derive(Default)]
pub(super) struct RoomLive {
    pub(super) mics: BTreeMap<i64, i64>,
    pub(super) media: Vec<(usize, u64)>,
}

impl RoomLive {
    pub(super) fn record(&mut self, member: i64, joined_us: i64, stable_id: usize, generation: u64, is_mic: bool) {
        self.media.push((stable_id, generation));
        if is_mic {
            let joined = self.mics.entry(member).or_insert(joined_us);
            *joined = (*joined).min(joined_us);
        }
    }

    pub(super) fn finish(mut self) -> Self {
        self.media.sort_unstable();
        self
    }
}

/// Snapshots one voice room's live microphones and active media connections in
/// a single pass so callers can release the `live` mutex before reconciliation.
pub(super) fn snapshot_live_room<'a>(peers: impl Iterator<Item = &'a Live>, channel: i64) -> RoomLive {
    let mut room = RoomLive::default();
    for p in peers {
        if p.channel == channel && p.connection.close_reason().is_none() {
            room.record(
                p.member,
                p.joined_us,
                p.connection.stable_id(),
                p.generation,
                p.audio_source == Some(crate::rtc::AudioSource::Microphone),
            );
        }
    }
    room
}

/// The rooms an account change may change access to (room previews, C1).
pub(super) enum AccessScope {
    None,
    Rooms(Vec<i64>),
    /// The rooms granted this role.
    Role(i64),
    /// The rooms a deleted role was granted, read on the writer just before
    /// the delete (WP14 round 2): only its holders lose access, and only
    /// there.
    DeletedRole(Arc<Mutex<Option<Vec<i64>>>>),
    All,
}

/// Earliest active microphone `joined_us` for `(member, channel)` in `live`.
pub(super) fn earliest_live_mic(live: &HashMap<usize, Live>, member: i64, channel: i64) -> Option<i64> {
    live.values()
        .filter(|p| {
            p.channel == channel
                && p.member == member
                && p.connection.close_reason().is_none()
                && p.audio_source == Some(crate::rtc::AudioSource::Microphone)
        })
        .map(|p| p.joined_us)
        .min()
}

/// Groups every room's active live microphones and media connections in a
/// single O(M) pass over `live`, allowing callers to release the `live` mutex
/// before sorting and per-room reconciliation.
pub(super) fn snapshot_live_by_room(live: &HashMap<usize, Live>) -> BTreeMap<i64, RoomLive> {
    let mut by_room: BTreeMap<i64, RoomLive> = BTreeMap::new();
    for p in live.values() {
        if p.connection.close_reason().is_some() {
            continue;
        }
        by_room.entry(p.channel).or_default().record(
            p.member,
            p.joined_us,
            p.connection.stable_id(),
            p.generation,
            p.audio_source == Some(crate::rtc::AudioSource::Microphone),
        );
    }
    by_room
}

// Voice-room presence lock order and clock invariants
// ===================================================
//
// Global lock order (every path that holds two or more locks simultaneously
// MUST acquire them in strictly increasing order):
//
//   1. `renditions::Service::jobs` (`tokio::sync::Mutex`, rendition requests and format updates only)
//   2. DB pool permits             (mutually exclusive per path — never hold two DB pool permits at once):
//                                    - Read path:  `Product::read_jobs` (`Semaphore(READ_DB_SLOTS = 4)`)
//                                    - Event path: `Product::event_jobs` (`Semaphore(EVENT_DB_SLOTS = 2)`)
//                                    - Write path: `Product::write_queue` (`Semaphore(WRITE_QUEUE_SLOTS = 64)`)
//                                                  -> `Product::writer_slot` (`Semaphore(1)`, FIFO)
//   3. SQLite writer               (`BEGIN IMMEDIATE`, only under `writer_slot`; released before `changes`)
//   4. `Product::changes`          (`std::sync::Mutex<()>`, short critical section only — NEVER held across
//                                   `.await`, semaphore waits, or `BEGIN IMMEDIATE` waits; serializes
//                                   post-commit revocation cleanup against media admission and format updates)
//   5. `Product::presence_gate`    (`std::sync::Mutex<()>`, short critical section only — NEVER held across
//                                   `.await`, semaphore waits, or `BEGIN IMMEDIATE` waits)
//   6. `Product::rooms`            (`std::sync::Mutex`, leaf; released before `live`)
//   7. `Product::live`             (`std::sync::Mutex<HashMap<usize, Live>>`)
//   8. `Product::bandwidth`        (`std::sync::Mutex<Bandwidth>`, leaf under `live`)
//   9. `Product::presence`         (`std::sync::Mutex<PresenceTracker>`)
//  10. `Product::events.ring`      (`std::sync::Mutex` inside `EventBus::emit`, leaf lock)
//
// Design rules enforced by this order:
// - Writers never starve readers: WAL-read-only operations (`Request::Presence`,
//   `Product::media`, read-only account/history/admin/typing/soundboard/gif/rtc
//   ops, and the read-only fast path of `history.sync`) run on `read_jobs`
//   (4 connections) or `event_jobs` (2 connections). All writers serialize
//   through `writer_slot` (1 connection, bounded by `write_queue` = 64), so at
//   most one blocking thread and one SQLite connection ever waits on SQLite's
//   write lock.
// - Never hold `changes` or `presence_gate` across a SQLite write-lock wait or
//   any blocking I/O / `.await`. Revoking commands (`Product::change`) commit
//   SQLite first and acquire `changes` only after commit to close revoked peers.
//   Heartbeats and `LeaveWorkspace` acquire `BEGIN IMMEDIATE` first, then take
//   `presence_gate` only for the short critical section (clock read, live-mic
//   snapshot, write/commit, WAL-read reconcile).
// - `Request::Presence` does not take `changes`: it needs only a consistent WAL
//   snapshot plus `presence_gate` -> `live` -> `presence`.
// - WAL reads (`SELECT` under `presence_gate` or `changes`) never block on a
//   SQLite writer, so a blocked heartbeat, sign-out, or external writer cannot
//   stall expiry ticks, roster reads, or microphone admission in unrelated rooms.
// - Clock-after-lock rule: every mutation (`OnlineMembers`, `Product::media`
//   mic admission, `presence_sweep`) reads the monotonic presence clock AFTER
//   acquiring its write transaction (`BEGIN IMMEDIATE`) and/or `presence_gate`,
//   never before waiting on a lock.
// - Reconcile-vs-commit invariant: every reconcile read (`sync_presence_all`,
//   `sync_presence_room`, `Request::Presence`, and post-commit reconciles)
//   holds `presence_gate`, reads the clock BEFORE opening its WAL read
//   snapshot, and reconciles before releasing `presence_gate`. Because writers
//   commit before releasing `presence_gate` and the clock is monotonic, every
//   reconcile snapshot sees all prior committed renewals (`T_snap >= now_ms >=
//   T_commit`) and never announces an expiry for an already-committed renewal.

/// Single in-memory presence announcer for the host. Combines the
/// `workspace_presence::RoomAnnouncer` (per-room `as_peers_see` projection and
/// room-session start times) with the last-announced active live media set per
/// room, so every mutation, microphone or media change, presence read and 1 s
/// expiry tick reconciles through one place and emits `ServerEvent::Presence`
/// if and only if what peers see changed.
#[derive(Default)]
pub(super) struct PresenceTracker {
    pub(super) rosters: accounts::workspace_presence::RoomAnnouncer,
    pub(super) live_media: BTreeMap<i64, Vec<(usize, u64)>>,
}

impl PresenceTracker {
    pub(super) fn reconcile_room(
        &mut self,
        room: i64,
        listed: &[(i64, Option<i64>)],
        mics: &BTreeMap<i64, i64>,
        media: Vec<(usize, u64)>,
    ) -> (Vec<i64>, bool) {
        let (projection, roster_changed) = self.rosters.reconcile_room(room, listed, mics);
        let prev_media = self.live_media.get(&room).map(Vec::as_slice).unwrap_or(&[]);
        let media_changed = media.as_slice() != prev_media;
        if media_changed {
            if media.is_empty() {
                self.live_media.remove(&room);
            } else {
                self.live_media.insert(room, media);
            }
        }
        (projection, roster_changed || media_changed)
    }

    pub(super) fn reconcile_all(
        &mut self,
        listed: &accounts::workspace_presence::Rosters,
        mut live_by_room: BTreeMap<i64, RoomLive>,
    ) -> (Vec<i64>, BTreeMap<i64, Vec<i64>>) {
        let rooms: BTreeSet<i64> = listed
            .keys()
            .copied()
            .chain(live_by_room.keys().copied())
            .chain(self.rosters.tracked_rooms())
            .chain(self.live_media.keys().copied())
            .collect();
        let empty_mics = BTreeMap::new();
        let mut changed_rooms = Vec::new();
        let mut projections = BTreeMap::new();
        for room in rooms {
            let room_listed = listed.get(&room).map(Vec::as_slice).unwrap_or(&[]);
            let (projection, changed) = match live_by_room.remove(&room) {
                Some(room_live) => {
                    let room_live = room_live.finish();
                    self.reconcile_room(room, room_listed, &room_live.mics, room_live.media)
                }
                None => self.reconcile_room(room, room_listed, &empty_mics, Vec::new()),
            };
            if changed {
                changed_rooms.push(room);
            }
            if !projection.is_empty() {
                projections.insert(room, projection);
            }
        }
        (changed_rooms, projections)
    }
}

impl Product {
    /// Reconciles one voice room on an already-checked-out `Db` while holding
    /// `presence_gate`. Reads the monotonic clock BEFORE the WAL `SELECT` so
    /// committed renewals are always visible, and emits `ServerEvent::Presence`
    /// iff the room's roster or active live media changed.
    pub(super) fn reconcile_room_with_db(
        &self,
        db: &Db,
        channel: i64,
        gate: &std::sync::MutexGuard<'_, ()>,
    ) {
        self.reconcile_room_listed(db, channel, gate);
    }

    /// The room's voice members as presence lists them now, reconciled as
    /// a presence reply reconciles them (streaming v1's occupants).
    pub(super) fn room_voice_members(&self, db: &Db, channel: i64) -> Result<Vec<i64>> {
        let gate = self.lock_presence_gate();
        let listed = self.reconcile_room_listed(db, channel, &gate);
        drop(gate);
        match listed {
            Some(listed) => Ok(listed),
            None => Ok(
                accounts::workspace_presence::voice_members_at(db, channel, self.now_ms())?
                    .into_iter()
                    .map(|(member, _)| member)
                    .collect(),
            ),
        }
    }

    /// Streaming v1: the unlapsed voice leases (in `channel`, or in every
    /// room) an occupancy must still hold; `None` without streaming or when
    /// the read fails (occupancies then follow the roster alone).
    pub(super) fn streaming_leases(
        &self,
        db: &Db,
        channel: Option<i64>,
        now_ms: i64,
    ) -> Option<voice_preview::Leases> {
        self.streaming.as_ref()?;
        match accounts::workspace_presence::voice_leases_at(db, channel, now_ms) {
            Ok(rows) => {
                let mut leases = voice_preview::Leases::default();
                for (room, hash, client, member) in rows {
                    leases.insert(room, hash, client, member);
                }
                Some(leases)
            }
            Err(error) => {
                log_failure("presence leases", &error);
                None
            }
        }
    }

    /// [`Product::reconcile_room_with_db`], returning the room's members
    /// (`None` when reconciling is skipped or failed).
    pub(super) fn reconcile_room_listed(
        &self,
        db: &Db,
        channel: i64,
        _gate: &std::sync::MutexGuard<'_, ()>,
    ) -> Option<Vec<i64>> {
        if self.presence_hooks.skip_reconcile.load(Ordering::Acquire) {
            self.presence_hooks
                .skipped_room_reconciles
                .fetch_add(1, Ordering::Release);
            return None;
        }
        let now_ms = self.now_ms();
        // One read transaction: the roster and the permissions it is
        // filtered by come from the same snapshot.
        let listed = match db.unchecked_transaction().map_err(anyhow::Error::from).and_then(|tx| {
            let perms = self.perm_cache.snapshot(&tx)?;
            accounts::workspace_presence::voice_members_with(&tx, channel, now_ms, Some(&perms))
        }) {
            Ok(listed) => listed,
            Err(error) => {
                log_failure("presence sync", &error);
                return None;
            }
        };
        let room_live = {
            let live = self.live.lock().unwrap();
            snapshot_live_room(live.values(), channel)
        }
        .finish();
        let (projection, changed) = self.presence.lock().unwrap().reconcile_room(
            channel,
            &listed,
            &room_live.mics,
            room_live.media,
        );
        if let Some(state) = &self.preview {
            // Occupancy follows the roster as peers see it (C2), and with
            // streaming v1 each occupancy its own session's lease.
            let leases = self.streaming_leases(db, Some(channel), now_ms);
            state.reconcile(
                self,
                &BTreeMap::from([(channel, projection.clone())]),
                false,
                leases.as_ref(),
            );
        }
        if changed {
            self.emit(ServerEvent::Presence {
                channel_id: channel,
            });
        }
        Some(projection)
    }

    /// Reconciles all active and tracked voice rooms on an already-checked-out
    /// `Db` while holding `presence_gate`. Reads the monotonic clock BEFORE the
    /// WAL `SELECT` and emits one `ServerEvent::Presence` per changed room.
    pub(super) fn reconcile_all_with_db(&self, db: &Db, _gate: &std::sync::MutexGuard<'_, ()>) {
        if self.presence_hooks.skip_reconcile.load(Ordering::Acquire) {
            self.presence_hooks
                .skipped_all_reconciles
                .fetch_add(1, Ordering::Release);
            return;
        }
        let now_ms = self.now_ms();
        let listed = match db.unchecked_transaction().map_err(anyhow::Error::from).and_then(|tx| {
            let perms = self.perm_cache.snapshot(&tx)?;
            accounts::workspace_presence::all_voice_members_with(&tx, now_ms, Some(&perms))
        }) {
            Ok(listed) => listed,
            Err(error) => {
                log_failure("presence expiry", &error);
                return;
            }
        };
        let live_by_room = {
            let live = self.live.lock().unwrap();
            snapshot_live_by_room(&live)
        };
        let (changed, projections) = self
            .presence
            .lock()
            .unwrap()
            .reconcile_all(&listed, live_by_room);
        if let Some(state) = &self.preview {
            let leases = self.streaming_leases(db, None, now_ms);
            state.reconcile(self, &projections, true, leases.as_ref());
        }
        for channel_id in changed {
            self.emit(ServerEvent::Presence { channel_id });
        }
    }

    async fn sync_presence(
        self: &Arc<Self>,
        skipped: &AtomicUsize,
        label: &'static str,
        reconcile: impl FnOnce(&Self, &Db, &std::sync::MutexGuard<'_, ()>) + Send + 'static,
    ) {
        if self.requests.is_stopping() {
            return;
        }
        if self.presence_hooks.skip_reconcile.load(Ordering::Acquire) {
            skipped.fetch_add(1, Ordering::Release);
            return;
        }
        let product = self.clone();
        match self
            .with_event_db(move |db| {
                let gate = product.lock_presence_gate();
                reconcile(&product, db, &gate);
                Ok(())
            })
            .await
        {
            Ok(()) => {}
            Err(error)
                if error.to_string() == "server busy"
                    || error.to_string() == "server stopping" => {}
            Err(error) => log_failure(label, &error),
        }
    }

    /// Reconciles one voice room through [`PresenceTracker`] via a WAL read on
    /// an event-DB connection (never takes a SQLite write lock; takes
    /// `presence_gate` only inside `with_event_db`).
    pub(super) async fn sync_presence_room(self: &Arc<Self>, channel: i64) {
        self.sync_presence(
            &self.presence_hooks.skipped_room_reconciles,
            "presence sync",
            move |product, db, gate| product.reconcile_room_with_db(db, channel, gate),
        )
        .await;
    }

    /// Reconciles all active and tracked voice rooms through
    /// [`PresenceTracker`] via a WAL read on an event-DB connection (never
    /// takes a SQLite write lock; takes `presence_gate` only inside
    /// `with_event_db`).
    pub(super) async fn sync_presence_all(self: &Arc<Self>) {
        self.sync_presence(
            &self.presence_hooks.skipped_all_reconciles,
            "presence expiry",
            |product, db, gate| product.reconcile_all_with_db(db, gate),
        )
        .await;
    }
}
