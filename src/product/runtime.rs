use super::*;

impl Product {
    pub(super) fn now_ms(&self) -> i64 {
        self.presence_hooks.now_ms()
    }

    /// Counts active original video publications (renditions excluded) per
    /// channel in one O(M) pass under `self.live`. Returns an empty `Vec`
    /// with no allocation when no stream is live.
    pub(super) fn snapshot_live_video_by_channel(&self) -> Vec<(i64, usize)> {
        let peers = self.live.lock().unwrap();
        let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
        for p in peers.values() {
            if p.connection.close_reason().is_none()
                && matches!(p.track, Some((_, "video")))
                && p.rendition_of.is_none()
            {
                *counts.entry(p.channel).or_insert(0) += 1;
            }
        }
        counts.into_iter().collect()
    }

    pub(crate) fn emit(&self, event: ServerEvent) {
        self.events.emit(event);
    }

    /// Publish the events of commits the calling writer job made, while it
    /// still holds the writer: under `commit_publish`, as
    /// [`Product::commit_publisher`] does, so they keep commit order.
    pub(super) fn emit_committed(&self, events: impl IntoIterator<Item = ServerEvent>) {
        let _order = self.commit_publish.lock().unwrap();
        self.events.emit_batch(events);
    }

    /// Commit hook for history transactions: acquires `commit_publish` BEFORE
    /// releasing SQLite's write lock via `tx.commit()`, then publishes every
    /// committed `expired` chunk followed by any `chat`/`read` write event.
    pub(super) fn commit_publisher(
        &self,
    ) -> impl FnMut(rusqlite::Transaction<'_>, history::CommittedEvents) -> Result<()> + Send + 'static
    {
        let commit_publish = self.commit_publish.clone();
        let events_bus = self.events.clone();
        let typing = self.typing.clone();
        move |tx: rusqlite::Transaction<'_>, committed: history::CommittedEvents| {
            let _guard = commit_publish.lock().unwrap();
            tx.commit()?;
            if committed.is_empty() {
                return Ok(());
            }
            let mut out = Vec::with_capacity(
                committed.expired.len() + usize::from(committed.write.is_some()),
            );
            for exp in committed.expired {
                out.push(ServerEvent::Expired {
                    channel_id: exp.channel_id,
                    change_seq: exp.change_seq,
                    seqs: exp.seqs,
                    pins_removed: exp.pins_removed,
                    thread_roots_changed: exp.thread_roots_changed,
                });
            }
            if let Some(write) = committed.write {
                match write {
                    history::WriteEvent::Chat {
                        channel_id,
                        change_seq,
                        clear_typing_author,
                        dm_route_qualified,
                    } => {
                        if let Some(author) = clear_typing_author
                            && let Some(entries) = typing.lock().unwrap().get_mut(&channel_id)
                        {
                            entries.remove(&author);
                        }
                        out.push(ServerEvent::Chat {
                            channel_id,
                            change_seq,
                        });
                        if dm_route_qualified {
                            out.push(ServerEvent::DmRoute { channel_id });
                        }
                    }
                    history::WriteEvent::Read {
                        member_id,
                        channel_id,
                        change_seq,
                    } => {
                        out.push(ServerEvent::Read {
                            member_id,
                            channel_id,
                            change_seq,
                        });
                    }
                }
            }
            events_bus.emit_batch(out);
            Ok(())
        }
    }

    /// Drop the per-channel entries of a deleted channel (read cache, typing
    /// state, soundboard RTP clocks) and any room whose last handle is gone.
    pub(super) fn forget_channel(&self, channel: i64) {
        self.channel_read_cache.lock().unwrap().remove(&channel);
        self.typing.lock().unwrap().remove(&channel);
        self.soundboard.forget_channel(channel);
        self.rooms.lock().unwrap().retain(|_, room| room.strong_count() > 0);
    }

    pub(super) fn typing_members(&self, channel: i64) -> Vec<i64> {
        let now = Instant::now();
        let mut map = self.typing.lock().unwrap();
        let Some(entries) = map.get_mut(&channel) else {
            return Vec::new();
        };
        entries.retain(|_, entry| entry.until > now);
        let mut ids: Vec<i64> = entries.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub(super) fn check_typing_rate(&self, session_token: &str, now_ms: i64) -> Result<()> {
        const TYPING_WINDOW_MS: i64 = 5_000;
        const TYPING_LIMIT: usize = 10;
        const MAX_TYPING_TRACKED: usize = 2048;

        let key = accounts::session_token_hash(session_token);
        let mut limits = self.typing_limits.lock().unwrap();
        let cutoff = now_ms.saturating_sub(TYPING_WINDOW_MS);
        if limits.len() >= MAX_TYPING_TRACKED && !limits.contains_key(&key) {
            limits.retain(|_, q| {
                while q.front().is_some_and(|&t| t <= cutoff) {
                    q.pop_front();
                }
                !q.is_empty()
            });
            if limits.len() >= MAX_TYPING_TRACKED
                && let Some(evict) = limits
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied())
                    .map(|(k, _)| k.clone())
            {
                limits.remove(&evict);
            }
        }
        let q = limits.entry(key).or_default();
        while q.front().is_some_and(|&t| t <= cutoff) {
            q.pop_front();
        }
        if q.len() >= TYPING_LIMIT {
            let retry_after_ms = q
                .front()
                .map(|&oldest| {
                    TYPING_WINDOW_MS
                        .saturating_sub(now_ms.saturating_sub(oldest))
                        .max(1) as u64
                })
                .unwrap_or(1000);
            return Err(voice_preview::RateLimited { retry_after_ms }.into());
        }
        q.push_back(now_ms);
        Ok(())
    }

    pub(super) fn mark_typing(&self, channel: i64, member: i64, now_ms: i64) -> (Vec<i64>, bool) {
        const TYPING_EMIT_COOLDOWN_MS: i64 = 2_000;

        let now = Instant::now();
        let mut map = self.typing.lock().unwrap();
        let entries = map.entry(channel).or_default();
        entries.retain(|_, entry| entry.until > now);
        let should_emit = match entries.get_mut(&member) {
            Some(entry) => {
                entry.until = now + TYPING_TTL;
                if now_ms.saturating_sub(entry.last_emit_ms) >= TYPING_EMIT_COOLDOWN_MS {
                    entry.last_emit_ms = now_ms;
                    true
                } else {
                    false
                }
            }
            None => {
                entries.insert(
                    member,
                    TypingEntry {
                        until: now + TYPING_TTL,
                        last_emit_ms: now_ms,
                    },
                );
                true
            }
        };
        let mut ids: Vec<i64> = entries.keys().copied().collect();
        ids.sort_unstable();
        (ids, should_emit)
    }

    pub(super) fn clear_member_typing(&self, member: i64) {
        let mut map = self.typing.lock().unwrap();
        map.retain(|_, entries| {
            entries.remove(&member);
            !entries.is_empty()
        });
    }

    // A transfer invalidates the old microphone. Leave independent video
    // and watch connections on the other devices alone.
    pub(super) fn close_member_mics(&self, member: i64) {
        let peers: Vec<_> = self.live.lock().unwrap().values()
            .filter(|p| p.member == member && voice_preview::is_open_mic(p))
            .cloned()
            .collect();
        for peer in peers {
            peer.connection.close(4u8.into(), b"voice moved");
        }
    }

    pub(super) fn close_voice_media(&self, member: i64, channel_filter: Option<i64>, reason: &'static [u8]) {
        let peers: Vec<_> = self
            .live
            .lock()
            .unwrap()
            .values()
            // A voice move must not stop independent video or game audio playback.
            .filter(|p| p.member == member && (p.voice_receiver || p.track.is_some())
                && channel_filter.is_none_or(|ch| p.channel == ch))
            .cloned()
            .collect();
        for peer in peers {
            peer.connection.close(4u8.into(), reason);
        }
    }

    pub(super) fn mute_flag(&self, member: i64, initial: bool) -> Arc<AtomicBool> {
        let mut map = self.server_muted.lock().unwrap();
        let entry = map
            .entry(member)
            .or_insert_with(|| Arc::new(AtomicBool::new(initial)));
        if initial {
            entry.store(true, Ordering::Release);
        }
        entry.clone()
    }

    pub(super) fn set_member_server_muted(&self, member: i64, muted: bool) {
        let mut map = self.server_muted.lock().unwrap();
        let entry = map
            .entry(member)
            .or_insert_with(|| Arc::new(AtomicBool::new(muted)));
        entry.store(muted, Ordering::Release);
    }

    pub(super) fn clear_member_server_muted(&self, member: i64) {
        if let Some(flag) = self.server_muted.lock().unwrap().remove(&member) {
            flag.store(false, Ordering::Release);
        }
    }

    pub(super) fn is_member_server_muted_cached(&self, member: i64) -> bool {
        self.server_muted
            .lock()
            .unwrap()
            .get(&member)
            .is_some_and(|f| f.load(Ordering::Acquire))
    }

    pub(super) fn server_muted_set(&self, members: &[i64]) -> BTreeSet<i64> {
        let map = self.server_muted.lock().unwrap();
        members
            .iter()
            .copied()
            .filter(|m| map.get(m).is_some_and(|f| f.load(Ordering::Acquire)))
            .collect()
    }
    /// Acquires `presence_gate`, recovering from poison because the gate holds
    /// no data (`()`): any panic while holding it rolls back any uncommitted
    /// SQLite transaction and leaves the WAL consistent for subsequent reads.
    /// Stateful collections (`live`, `presence`, `rooms`, `typing`,
    /// `events.ring`) keep fail-closed `.unwrap()` because a mid-mutation panic
    /// could leave partial in-memory invariants.
    pub(super) fn lock_presence_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.presence_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Acquires `changes`, recovering from poison because the lock holds no
    /// data (`()`): it only serializes post-commit revocation cleanup against
    /// media admission and in-place video-format updates.
    pub(super) fn lock_changes(&self) -> std::sync::MutexGuard<'_, ()> {
        self.changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn begin_shutdown(&self) {
        self.requests.begin_shutdown();
    }

    pub(super) fn spawn_background(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        if self.requests.is_stopping() {
            return;
        }
        let mut guard = self
            .background
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(set) = guard.as_mut() {
            while set.try_join_next().is_some() {}
            set.spawn(task);
        }
    }

    pub(super) fn take_background(&self) -> Option<JoinSet<()>> {
        self.background
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    pub(super) fn interrupt_write_db(&self) {
        if let Some(handle) = self
            .write_interrupt
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            handle.interrupt();
        }
    }

    pub(super) fn interrupt_all_dbs(&self) {
        self.interrupt_write_db();
        for handle in self
            .read_interrupts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
        {
            handle.interrupt();
        }
        for handle in self
            .event_interrupts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
        {
            handle.interrupt();
        }
    }

    pub(super) fn release_host_lock(&self) {
        let lock = self
            .host_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(lock);
    }

    /// Interactive WAL-read-only checkout with bounded async queueing
    /// (`READ_QUEUE_SLOTS` = 256, `read_db_slots()` = 8..=16, deadline
    /// `DB_BUSY_WAIT` = 3 s). Connections are opened with
    /// `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`, so any write or
    /// `BEGIN IMMEDIATE` fails loudly with `SQLITE_READONLY`.
    pub(super) async fn with_read_db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        let started = Instant::now();
        let queue_permit = self
            .read_queue
            .clone()
            .try_acquire_owned()
            .inspect_err(|_| self.read_stats.overflow())
            .context("server busy")?;
        let deadline = Instant::now() + DB_BUSY_WAIT;
        let slot = tokio::select! {
            biased;
            () = self.commit_gate.wait_cancelled() => return Err(anyhow!("server stopping")),
            acquired = timeout_at(deadline, self.read_jobs.clone().acquire_owned()) => {
                acquired
                    .map_err(|_| self.read_stats.timeout())?
                    .map_err(|_| anyhow!("server stopping"))?
            }
        };
        let acquired = self.read_stats.acquired(started);
        let result = self.run_on_read_slot(slot, work).await;
        self.read_stats.completed(acquired);
        drop(queue_permit);
        result
    }

    async fn run_on_ro_pool<T: Send + 'static>(
        &self,
        slot: tokio::sync::OwnedSemaphorePermit,
        pool: &Arc<Mutex<Vec<Db>>>,
        interrupts: &Arc<Mutex<Vec<rusqlite::InterruptHandle>>>,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let path = self.path.clone();
        let pool = pool.clone();
        let interrupts = interrupts.clone();
        let commit_gate = self.commit_gate.clone();
        let auth_observed = CURRENT_REQUEST_AUTHENTICATED.try_with(Arc::clone).ok();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if commit_gate.is_cancelled() {
                return Err(anyhow!("server stopping"));
            }
            let cached = pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop();
            let mut db = match cached {
                Some(db) => db,
                None => {
                    let db = database_read_only(&path)?;
                    interrupts
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(db.get_interrupt_handle());
                    db
                }
            };
            if commit_gate.is_cancelled() {
                pool.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(db);
                return Err(anyhow!("server stopping"));
            }
            let result = accounts::with_auth_observer(auth_observed, || work(&mut db));
            pool.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(db);
            result
        })
        .await?
    }

    pub(super) async fn run_on_read_slot<T: Send + 'static>(
        &self,
        slot: tokio::sync::OwnedSemaphorePermit,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run_on_ro_pool(slot, &self.read_connections, &self.read_interrupts, work)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn read_attachment_slice_patient(
        &self,
        tx: &tokio::sync::mpsc::Sender<std::io::Result<bytes::Bytes>>,
        token: &str,
        channel_id: i64,
        attachment_id: &str,
        upload_id: &str,
        offset: u64,
        total_size: u64,
        max_bytes: usize,
    ) -> SliceRead {
        let deadline = Instant::now() + ATTACHMENT_READ_SLOT_WAIT;
        loop {
            if self.commit_gate.is_cancelled() || self.requests.is_stopping() || tx.is_closed() {
                return SliceRead::Cancelled;
            }
            let slot = tokio::select! {
                biased;
                () = self.requests.wait_stopping() => return SliceRead::Cancelled,
                () = tx.closed() => return SliceRead::Cancelled,
                () = tokio::time::sleep_until(deadline) => {
                    return SliceRead::Error(anyhow!("server busy"));
                }
                acquired = self.read_jobs.clone().acquire_owned() => match acquired {
                    Ok(slot) => slot,
                    Err(_) => return SliceRead::Cancelled,
                },
            };
            let t = token.to_owned();
            let a = attachment_id.to_owned();
            let u = upload_id.to_owned();
            let now = self.now_ms();
            let result = tokio::select! {
                biased;
                () = self.requests.wait_stopping() => return SliceRead::Cancelled,
                () = tx.closed() => return SliceRead::Cancelled,
                res = self.run_on_read_slot(slot, move |db| {
                    history::read_attachment_batch(
                        db,
                        &t,
                        channel_id,
                        &a,
                        &u,
                        offset,
                        total_size,
                        max_bytes,
                        now,
                    )
                }) => res,
            };
            match result {
                Ok(bytes) => return SliceRead::Bytes(bytes),
                Err(err) if is_transient_read_busy(&err) => {
                    let now_instant = Instant::now();
                    if now_instant >= deadline {
                        return SliceRead::Error(err);
                    }
                    let retry_at = (now_instant + Duration::from_millis(25)).min(deadline);
                    tokio::select! {
                        biased;
                        () = self.requests.wait_stopping() => return SliceRead::Cancelled,
                        () = tx.closed() => return SliceRead::Cancelled,
                        () = tokio::time::sleep_until(retry_at) => {}
                    }
                }
                Err(err) => return SliceRead::Error(err),
            }
        }
    }

    /// Serialized interactive write checkout.
    ///
    /// Up to `WRITE_QUEUE_SLOTS` (64) interactive writers may be running or
    /// queued asynchronously; excess writers immediately receive `server_busy`.
    /// Queued writers hold no blocking thread and no SQLite connection while
    /// awaiting the single FIFO `writer_slot` (size 1), and their total wait
    /// (queue + SQLite `BEGIN IMMEDIATE`) is bounded by `DB_BUSY_WAIT` (3 s).
    pub(super) async fn with_write_db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        let request_commits = CURRENT_REQUEST_COMMITS.try_with(Arc::clone).ok();
        let started = Instant::now();
        let queue_permit = self
            .write_queue
            .clone()
            .try_acquire_owned()
            .inspect_err(|_| self.write_stats.overflow())
            .context("server busy")?;
        let deadline = Instant::now() + DB_BUSY_WAIT;
        let slot = tokio::select! {
            biased;
            () = self.commit_gate.wait_cancelled() => return Err(anyhow!("server stopping")),
            acquired = timeout_at(deadline, self.writer_slot.clone().acquire_owned()) => {
                acquired
                    .map_err(|_| self.write_stats.timeout())?
                    .map_err(|_| anyhow!("server stopping"))?
            }
        };
        let acquired = self.write_stats.acquired(started);
        let result = self
            .run_on_writer(
                slot,
                deadline,
                Duration::from_millis(20),
                request_commits,
                false,
                work,
            )
            .await;
        self.write_stats.completed(acquired);
        drop(queue_permit);
        result
    }

    /// Non-queuing write checkout for opportunistic background housekeeping
    /// (impatient `presence_sweep`, periodic `maintenance`). Fails immediately
    /// with `server_busy` when another writer holds `writer_slot`, and exits
    /// immediately on shutdown.
    pub(super) async fn with_write_db_try<T: Send + 'static>(
        &self,
        wait: Duration,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if self.requests.is_stopping() || self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        let slot = self
            .writer_slot
            .clone()
            .try_acquire_owned()
            .context("server busy")?;
        let deadline = Instant::now() + wait;
        self.run_on_writer(slot, deadline, Duration::from_millis(5), None, true, work)
            .await
    }

    /// Patient FIFO-queued write checkout for `presence_sweep` after
    /// `SWEEP_SKIPS` busy skips, and for the room previews' background
    /// writers (the activity row writer and the allocator refill). Bypasses `write_queue` so a burst of
    /// interactive writers cannot starve lease housekeeping, while sharing one
    /// bounded `wait` deadline across both FIFO queueing and SQLite's lock and
    /// cancelling immediately on shutdown.
    pub(super) async fn with_write_db_patient<T: Send + 'static>(
        &self,
        wait: Duration,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if self.requests.is_stopping() || self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        let deadline = Instant::now() + wait;
        let slot = tokio::select! {
            biased;
            () = self.requests.wait_stopping() => return Err(anyhow!("server stopping")),
            () = self.commit_gate.wait_cancelled() => return Err(anyhow!("server stopping")),
            acquired = timeout_at(deadline, self.writer_slot.clone().acquire_owned()) => {
                acquired
                    .map_err(|_| anyhow!("server busy"))?
                    .map_err(|_| anyhow!("server stopping"))?
            }
        };
        if self.requests.is_stopping() || self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        self.run_on_writer(slot, deadline, Duration::from_millis(5), None, true, work)
            .await
    }

    /// Bounded write checkout for orderly-shutdown persistence (flushing final
    /// health egress buckets) between Phase 2 drain and Phase 3a
    /// `commit_gate.cancel()`. Allowed after Phase 1 sets `stop_flag`, while
    /// still obeying `commit_gate` so no write can ever commit after Phase 3a.
    pub(super) async fn with_shutdown_write_db<T: Send + 'static>(
        &self,
        wait: Duration,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        let deadline = Instant::now() + wait;
        let slot = tokio::select! {
            biased;
            () = self.commit_gate.wait_cancelled() => return Err(anyhow!("server stopping")),
            acquired = timeout_at(deadline, self.writer_slot.clone().acquire_owned()) => {
                acquired
                    .map_err(|_| anyhow!("server busy"))?
                    .map_err(|_| anyhow!("server stopping"))?
            }
        };
        if self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        self.run_on_writer(slot, deadline, Duration::from_millis(5), None, false, work)
            .await
    }

    pub(super) async fn run_on_writer<T: Send + 'static>(
        &self,
        slot: OwnedSemaphorePermit,
        deadline: Instant,
        busy_step: Duration,
        request_commits: Option<Arc<AtomicUsize>>,
        cancel_on_phase1: bool,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        struct CancelBusyState {
            cancel: Arc<AtomicBool>,
            deadline: Instant,
            step: Duration,
        }

        struct CommitHookState {
            gate: Arc<CommitGate>,
            stop_flag: Option<Arc<AtomicBool>>,
            request_commits: Option<Arc<AtomicUsize>>,
            bg_commits: AtomicUsize,
            before_commit: Option<Arc<dyn Fn() + Send + Sync>>,
            aborted_by_shutdown: AtomicBool,
        }

        unsafe extern "C" fn cancel_busy_callback(
            arg: *mut std::ffi::c_void,
            _retries: std::ffi::c_int,
        ) -> std::ffi::c_int {
            // SAFETY: `arg` points to the heap-allocated `CancelBusyState` owned
            // by `WriteConnGuard`, which restores `db.busy_timeout(DB_BUSY_WAIT)`
            // before dropping `_busy_state`.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let state = unsafe { &*(arg as *const CancelBusyState) };
                if state.cancel.load(Ordering::Acquire) {
                    return 0;
                }
                let now = Instant::now();
                if now >= state.deadline {
                    return 0;
                }
                std::thread::sleep((state.deadline - now).min(state.step));
                if state.cancel.load(Ordering::Acquire) {
                    return 0;
                }
                1
            }))
            .unwrap_or(0)
        }

        unsafe extern "C" fn commit_gate_hook(arg: *mut std::ffi::c_void) -> std::ffi::c_int {
            // SAFETY: `arg` points to the heap-allocated `CommitHookState` owned
            // by `WriteConnGuard`, which clears `sqlite3_commit_hook(None)` in
            // `Drop` before freeing `commit_state`.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let state = unsafe { &*(arg as *const CommitHookState) };
                if let Some(hook) = state.before_commit.as_ref() {
                    hook();
                }
                let mut gate = state
                    .gate
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let bg_stopped = state
                    .stop_flag
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Acquire));
                if gate.cancelled || bg_stopped {
                    state.aborted_by_shutdown.store(true, Ordering::Release);
                    return 1;
                }
                gate.unflushed_commits += 1;
                if let Some(req) = state.request_commits.as_ref() {
                    req.fetch_add(1, Ordering::AcqRel);
                } else {
                    state.bg_commits.fetch_add(1, Ordering::AcqRel);
                }
                0
            }))
            .unwrap_or(1)
        }

        struct WriteConnGuard {
            db: Option<Db>,
            pool: Arc<Mutex<Option<Db>>>,
            _busy_state: Box<CancelBusyState>,
            commit_state: Box<CommitHookState>,
        }
        impl Drop for WriteConnGuard {
            fn drop(&mut self) {
                if let Some(db) = self.db.take() {
                    // Clear raw callback pointers (`sqlite3_commit_hook` and
                    // `sqlite3_busy_handler`) and restore `DB_BUSY_WAIT` before
                    // returning `db` and before `_busy_state`/`commit_state`
                    // are freed.
                    unsafe {
                        rusqlite::ffi::sqlite3_commit_hook(
                            db.handle(),
                            None,
                            std::ptr::null_mut(),
                        );
                    }
                    let _ = db.busy_timeout(DB_BUSY_WAIT);
                    *self
                        .pool
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(db);
                }
                let bg = self.commit_state.bg_commits.swap(0, Ordering::AcqRel);
                self.commit_state.gate.release_commits(bg);
            }
        }

        let path = self.path.clone();
        let pool = self.write_connection.clone();
        let interrupt = self.write_interrupt.clone();
        let write_commits = self.write_commits.clone();
        let wal_checkpoint_notify = self.wal_checkpoint_notify.clone();
        let commit_gate = self.commit_gate.clone();
        let auth_observed = CURRENT_REQUEST_AUTHENTICATED.try_with(Arc::clone).ok();
        // Background writes (sweeps, maintenance, go-live announcements,
        // periodic health sampling) cancel as soon as Phase 1 (`stop_flag`)
        // begins so they never impede Phase 2 request draining; interactive
        // writes and orderly shutdown flushes keep running through Phase 2 and
        // cancel atomically at Phase 3a (`commit_gate.cancel_flag`).
        let busy_cancel = if cancel_on_phase1 {
            self.requests.stop_flag.clone()
        } else {
            commit_gate.cancel_flag.clone()
        };
        let bg_stop_flag = cancel_on_phase1.then(|| self.requests.stop_flag.clone());
        let before_commit = self.presence_hooks.before_commit.clone();
        let after_commit = self.presence_hooks.after_commit.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let work = work;
            if commit_gate.is_cancelled() || busy_cancel.load(Ordering::Acquire) {
                return Err(anyhow!("server stopping"));
            }
            let cached = pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            let db = match cached {
                Some(db) => db,
                None => {
                    let db = database(&path, false)?;
                    *interrupt
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                        Some(db.get_interrupt_handle());
                    db
                }
            };
            let busy_state = Box::new(CancelBusyState {
                cancel: busy_cancel.clone(),
                deadline,
                step: busy_step,
            });
            let commit_state = Box::new(CommitHookState {
                gate: commit_gate,
                stop_flag: bg_stop_flag,
                request_commits,
                bg_commits: AtomicUsize::new(0),
                before_commit,
                aborted_by_shutdown: AtomicBool::new(false),
            });
            let mut guard = WriteConnGuard {
                db: Some(db),
                pool,
                _busy_state: busy_state,
                commit_state,
            };
            {
                let db = guard.db.as_mut().expect("write connection present");
                let busy_ptr =
                    (&*guard._busy_state as *const CancelBusyState) as *mut std::ffi::c_void;
                let commit_ptr =
                    (&*guard.commit_state as *const CommitHookState) as *mut std::ffi::c_void;
                // SAFETY: `guard` owns `db`, `_busy_state`, and `commit_state`,
                // and unregisters both callbacks in `Drop` before freeing them.
                let rc = unsafe {
                    rusqlite::ffi::sqlite3_busy_handler(
                        db.handle(),
                        Some(cancel_busy_callback),
                        busy_ptr,
                    )
                };
                ensure!(rc == rusqlite::ffi::SQLITE_OK, "installing busy handler");
                unsafe {
                    rusqlite::ffi::sqlite3_commit_hook(
                        db.handle(),
                        Some(commit_gate_hook),
                        commit_ptr,
                    );
                }
            }
            let db = guard.db.as_mut().expect("write connection present");
            let result = accounts::with_auth_observer(auth_observed, || work(db));
            if result.is_err()
                && (guard
                    .commit_state
                    .aborted_by_shutdown
                    .load(Ordering::Acquire)
                    || busy_cancel.load(Ordering::Acquire))
            {
                return Err(anyhow!("server stopping"));
            }
            if result.is_ok() {
                if let Some(hook) = after_commit.as_ref() {
                    hook();
                }
                // Keep WAL bounded during heavy sustained write+read bursts
                // without stalling interactive writers on readers: every 256
                // interactive commits, stat `-wal`, run only non-blocking
                // `PASSIVE` inline when it reaches 32 MiB, and wake the
                // maintenance task to perform a short-bounded `TRUNCATE`.
                if !cancel_on_phase1 && !busy_cancel.load(Ordering::Acquire) {
                    let n = write_commits.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_multiple_of(WAL_CHECKPOINT_COMMIT_INTERVAL) {
                        let mut wal_os = path.as_os_str().to_os_string();
                        wal_os.push("-wal");
                        let wal_len = std::fs::metadata(PathBuf::from(wal_os))
                            .map(|m| m.len())
                            .unwrap_or(0);
                        if wal_len >= WAL_CHECKPOINT_THRESHOLD_BYTES {
                            let _ = db.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
                            });
                            wal_checkpoint_notify.notify_one();
                        }
                    }
                }
            }
            result
        })
        .await?
    }

    /// Read for an event wait. Unlike `with_read_db` it queues for a free event
    /// slot (up to `EVENT_DB_QUEUE`) instead of failing at once: every
    /// listener wakes for the same event, and none of them should see
    /// `server_busy` for it. Connections are opened read-only
    /// (`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`).
    pub(super) async fn with_event_db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        if self.commit_gate.is_cancelled() {
            return Err(anyhow!("server stopping"));
        }
        let slot = tokio::select! {
            biased;
            () = self.commit_gate.wait_cancelled() => return Err(anyhow!("server stopping")),
            acquired = timeout(EVENT_DB_QUEUE, self.event_jobs.clone().acquire_owned()) => {
                acquired
                    .map_err(|_| anyhow!("server busy"))?
                    .map_err(|_| anyhow!("server stopping"))?
            }
        };
        self.run_on_ro_pool(
            slot,
            &self.event_connections,
            &self.event_interrupts,
            move |db| work(db),
        )
        .await
    }
}
