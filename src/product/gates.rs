use super::*;

pub(super) struct CommitGateState {
    /// Monotonic Phase 3 cancellation flag (`false -> true` once).
    /// Checked under this mutex inside `sqlite3_commit_hook` immediately before
    /// SQLite commits any write transaction on the write connection.
    pub(super) cancelled: bool,
    /// Number of write transactions that passed `sqlite3_commit_hook` while
    /// `cancelled == false` whose caller reply (or background writer closure)
    /// has not yet completed flushing.
    pub(super) unflushed_commits: usize,
}

/// Mutual-exclusion barrier between SQLite `COMMIT` and Phase 3 connection
/// close (close code 5 / `server_stopping`).
///
/// Ordering proof:
/// Both `sqlite3_commit_hook` (invoked by SQLite immediately before writing
/// the commit frame to the WAL for every implicit or explicit write
/// transaction on the single write connection) and Phase 3a
/// (`CommitGate::cancel`, invoked before any endpoint closes with code 5)
/// acquire `CommitGate::state`, establishing a total order:
///
/// 1. **Phase 3a wins (`cancel()` acquires `state` first):**
///    `state.cancelled` becomes `true` before `endpoint.close(5, ...)` is
///    called. Any in-flight writer that has not yet passed the commit hook
///    (even one paused in Rust between SQLite statements, right before
///    `tx.commit()`, or a background `presence_sweep`) will subsequently
///    acquire `state` in `sqlite3_commit_hook`, observe `cancelled == true`,
///    and return non-zero (`SQLITE_CONSTRAINT_COMMITHOOK`), forcing SQLite to
///    roll back the transaction atomically. Once close code 5 or
///    `server_stopping` is sent, that write can never commit afterwards.
///
/// 2. **Commit wins (`sqlite3_commit_hook` acquires `state` first):**
///    The hook observes `cancelled == false`, increments `unflushed_commits`
///    (bound to the request's `InFlightGuard`, which is dropped only after
///    `write_reply` and `tx.stopped()` complete), and returns `0` so SQLite
///    commits. When Phase 3a subsequently acquires `state`, it sees
///    `unflushed_commits > 0` and awaits `wait_flushed()` (bounded by
///    `SHUTDOWN_REPLY_FLUSH`) BEFORE calling `interrupt_write_db()` or
///    `endpoint.close(5, ...)`. Thus every committed request has its reply
///    delivered before the connection closes.
pub(super) struct CommitGate {
    pub(super) state: Mutex<CommitGateState>,
    pub(super) flushed: tokio::sync::Notify,
    pub(super) cancel_flag: Arc<AtomicBool>,
    pub(super) cancel_tx: tokio::sync::watch::Sender<bool>,
    pub(super) cancel_rx: tokio::sync::watch::Receiver<bool>,
}

impl CommitGate {
    pub(super) fn new() -> Self {
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        Self {
            state: Mutex::new(CommitGateState {
                cancelled: false,
                unflushed_commits: 0,
            }),
            flushed: tokio::sync::Notify::new(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cancel_tx,
            cancel_rx,
        }
    }

    /// Atomically locks out all future SQLite commits. Returns `true` if one
    /// or more transactions had already passed the commit hook and have not
    /// yet finished flushing their replies.
    pub(super) fn cancel(&self) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.cancelled = true;
        self.cancel_flag.store(true, Ordering::Release);
        let _ = self.cancel_tx.send(true);
        let has_unflushed = state.unflushed_commits > 0;
        if !has_unflushed {
            self.flushed.notify_waiters();
        }
        has_unflushed
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Acquire)
    }

    pub(super) fn release_commits(&self, count: usize) {
        if count == 0 {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.unflushed_commits = state.unflushed_commits.saturating_sub(count);
        if state.unflushed_commits == 0 {
            self.flushed.notify_waiters();
        }
    }

    pub(super) async fn wait_flushed(&self) {
        loop {
            let notified = self.flushed.notified();
            {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.unflushed_commits == 0 {
                    return;
                }
            }
            notified.await;
        }
    }

    pub(super) async fn wait_cancelled(&self) {
        let mut rx = self.cancel_rx.clone();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

pub(super) struct RequestGateState {
    pub(super) stopping: bool,
    pub(super) in_flight: usize,
}

/// Race-free gate between request admission and phased graceful shutdown.
///
/// Phase 1 (`begin_shutdown`) atomically flips `stopping = true` under the
/// same mutex that `try_admit` checks, so no request can slip in after
/// shutdown begins and no admitted request can be missed by `wait_drained`.
pub(super) struct RequestGate {
    pub(super) state: Mutex<RequestGateState>,
    pub(super) drained: tokio::sync::Notify,
    pub(super) stop_flag: Arc<AtomicBool>,
    pub(super) stop_tx: tokio::sync::watch::Sender<bool>,
    pub(super) stop_rx: tokio::sync::watch::Receiver<bool>,
    pub(super) commit_gate: Arc<CommitGate>,
}

pub(super) struct InFlightGuard {
    pub(super) gate: Arc<RequestGate>,
    pub(super) commits: Arc<AtomicUsize>,
}

impl InFlightGuard {
    pub(super) fn commit_token(&self) -> Arc<AtomicUsize> {
        self.commits.clone()
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let committed = self.commits.swap(0, Ordering::AcqRel);
        self.gate.commit_gate.release_commits(committed);
        let mut state = self
            .gate
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.in_flight = state.in_flight.saturating_sub(1);
        if state.stopping && state.in_flight == 0 {
            self.gate.drained.notify_waiters();
        }
    }
}

impl RequestGate {
    pub(super) fn new(commit_gate: Arc<CommitGate>) -> Self {
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        Self {
            state: Mutex::new(RequestGateState {
                stopping: false,
                in_flight: 0,
            }),
            drained: tokio::sync::Notify::new(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            stop_tx,
            stop_rx,
            commit_gate,
        }
    }

    pub(super) fn try_admit(self: &Arc<Self>) -> Option<InFlightGuard> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.stopping {
            return None;
        }
        state.in_flight += 1;
        Some(InFlightGuard {
            gate: self.clone(),
            commits: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub(super) fn begin_shutdown(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.stopping {
            state.stopping = true;
            self.stop_flag.store(true, Ordering::Release);
            let _ = self.stop_tx.send(true);
            if state.in_flight == 0 {
                self.drained.notify_waiters();
            }
        }
    }

    pub(super) fn is_stopping(&self) -> bool {
        *self.stop_rx.borrow()
    }

    pub(super) async fn wait_stopping(&self) {
        let mut rx = self.stop_rx.clone();
        let _ = rx.wait_for(|stopping| *stopping).await;
    }

    pub(super) async fn wait_drained(&self) {
        loop {
            let notified = self.drained.notified();
            {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.stopping && state.in_flight == 0 {
                    return;
                }
            }
            notified.await;
        }
    }
}

/// Fair per-member live-call upload pacer (B-14 / W1).
///
/// Shares `total_kbps` (`NOISE_UPLOAD_KBPS`, default 32,000 kbps) evenly across
/// active authenticated uploading members without serializing uploads behind
/// one async lock.
pub(super) struct UploadPacer {
    pub(super) total_kbps: u32,
    pub(super) state: Mutex<HashMap<i64, UploadSlot>>,
}

pub(super) struct UploadSlot {
    pub(super) next_allowed: Instant,
    pub(super) last_seen: Instant,
}

impl UploadPacer {
    pub(super) const ACTIVE_WINDOW: Duration = Duration::from_secs(2);
    pub(super) const MAX_QUEUE_WAIT: Duration = Duration::from_secs(2);
    /// Floor per-member share: at 512 kbps a full 64 KiB chunk reserves 1.024 s,
    /// which always fits comfortably within `MAX_QUEUE_WAIT` (2 s).
    pub(super) const MIN_SHARE_KBPS: f64 = 512.0;
    pub(super) const MAX_ACTIVE_UPLOADERS: usize = 1024;

    pub(super) fn new(total_kbps: u32) -> Self {
        Self {
            total_kbps,
            state: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn reserve(&self, member_id: i64, raw_bytes: usize) -> Result<Option<Instant>> {
        let now = Instant::now();
        let raw_bytes = raw_bytes.clamp(1, history::MAX_CHUNK_BYTES);
        let mut map = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, slot| now.saturating_duration_since(slot.last_seen) <= Self::ACTIVE_WINDOW);
        let existing = map.contains_key(&member_id);
        if !existing && map.len() >= Self::MAX_ACTIVE_UPLOADERS {
            return Err(anyhow!("server busy"));
        }
        let active_count = if existing {
            map.len().max(1)
        } else {
            map.len() + 1
        };
        let share_kbps =
            (f64::from(self.total_kbps) / active_count as f64).max(Self::MIN_SHARE_KBPS);
        let entry = map.entry(member_id).or_insert(UploadSlot {
            next_allowed: now,
            last_seen: now,
        });
        entry.last_seen = now;
        let wait_until = entry.next_allowed;
        if wait_until > now && wait_until.saturating_duration_since(now) > Self::MAX_QUEUE_WAIT {
            return Err(anyhow!("server busy"));
        }
        let duration = Duration::from_secs_f64(raw_bytes as f64 * 0.008 / share_kbps);
        entry.next_allowed = wait_until.max(now) + duration;
        Ok((wait_until > now).then_some(wait_until))
    }
}
