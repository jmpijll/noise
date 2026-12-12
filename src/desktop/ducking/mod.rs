//! Native audio ducking decision logic ("Lower other apps while people talk").
//!
//! All policy, session selection, base-volume tracking, external-change
//! handling, endpoint switching, write-ahead crash recovery, worker loop, and
//! WebView2 failure classification live here behind platform-free traits
//! ([`SessionMixer`] and [`RecoveryStore`]). The thin Windows Core Audio
//! (WASAPI) adapter lives in [`win`].

pub mod win;

use std::{
    collections::{HashMap, HashSet},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// Valid attenuation percentages per Desktop contract v2.
pub const VALID_DUCK_PERCENTS: [u8; 3] = [0, 20, 50];

/// Floating-point rounding tolerance when checking whether a live session
/// volume still matches Noise's own written scalar (for mute-only filtering,
/// pre-restore external-change detection, and crash recovery).
///
/// Kept tight (~1e-4) so even a small manual slider edit (e.g. 0.40 -> 0.41)
/// is recognized as a user edit and never overwritten.
pub const VOLUME_MATCH_EPSILON: f32 = 1e-4;

/// Returns `true` when `percent` is one of the allowed contract values (0, 20, 50).
pub fn is_valid_duck_percent(percent: u8) -> bool {
    VALID_DUCK_PERCENTS.contains(&percent)
}

/// Sanitizes a persisted `duckPercent` loaded from disk; invalid values fall
/// back to Off (`0`).
pub fn sanitize_duck_percent(percent: u8) -> u8 {
    if is_valid_duck_percent(percent) {
        percent
    } else {
        0
    }
}

/// How long other apps stay lowered after the page reports that remote
/// speech ended (rc.3 F-05): normal pauses between words and sentences
/// (the report measured 0.9-1.8 s gaps) no longer pump the volume.
pub const SPEECH_RELEASE_HOLD: Duration = Duration::from_millis(1500);

/// Linear attenuation factor `1 - duckPercent / 100`.
pub fn duck_factor(percent: u8) -> f32 {
    1.0 - f32::from(percent) / 100.0
}

fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Target attenuated volume for `base`, clamped to `[0.0, 1.0]`.
pub fn ducked_volume(base: f32, percent: u8) -> f32 {
    clamp_volume(clamp_volume(base) * duck_factor(percent))
}

/// Returns `true` if `pid` is system/idle (`0`), is one of `excluded_roots`, or
/// descends from any PID in `excluded_roots` according to `parent_of`.
///
/// Guards against cycles from reused PIDs.
pub fn is_in_excluded_tree(
    pid: u32,
    excluded_roots: &[u32],
    parent_of: &HashMap<u32, u32>,
) -> bool {
    if pid == 0 {
        return true;
    }
    let mut current = pid;
    let mut visited = HashSet::new();
    for _ in 0..64 {
        if excluded_roots.contains(&current) {
            return true;
        }
        if !visited.insert(current) {
            return false;
        }
        match parent_of.get(&current).copied() {
            Some(parent) if parent != 0 && parent != current => current = parent,
            _ => return false,
        }
    }
    false
}

/// WebView2 `ProcessFailed` kinds mapped from `COREWEBVIEW2_PROCESS_FAILED_KIND`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WebViewFailureKind {
    BrowserProcessExited,
    RenderProcessExited,
    RenderProcessUnresponsive,
    FrameRenderProcessExited,
    UtilityProcessExited,
    SandboxHelperProcessExited,
    GpuProcessExited,
    PpapiPluginProcessExited,
    PpapiBrokerProcessExited,
    Unknown,
}

impl WebViewFailureKind {
    /// Returns `true` only when the failed process owns the top-level document
    /// running the room speaking monitor, so Noise must clear `remote_speech`
    /// and restore ducked apps immediately. Recoverable auxiliary restarts
    /// (such as GPU, subframe, or utility processes) keep current speech state.
    pub fn clears_remote_speech(self) -> bool {
        matches!(
            self,
            Self::BrowserProcessExited
                | Self::RenderProcessExited
                | Self::RenderProcessUnresponsive
        )
    }
}

/// Failure from an OS audio mixer operation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MixerError {
    /// The endpoint or session is unavailable or disconnected.
    Unavailable,
    /// Reading or writing the session failed transiently.
    IoFailed,
}

/// Snapshot of a single audio playback session on a render endpoint.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    /// Unique session instance identifier (WASAPI `GetSessionInstanceIdentifier`).
    pub id: String,
    /// Persistent per-app / per-session identifier across restarts (WASAPI
    /// `GetSessionIdentifier`), used to reconcile persisted volumes after
    /// session expiry or disconnect.
    pub persistent_id: Option<String>,
    /// Owning process ID (`0` for system/cross-process sessions).
    pub pid: u32,
    /// `true` when WASAPI reports `IsSystemSoundsSession() == S_OK`.
    pub is_system_sounds: bool,
    /// `true` when the session is in `AudioSessionStateExpired`.
    pub expired: bool,
    /// Current master volume in `[0.0, 1.0]`, or `None` when the read failed.
    /// The engine must never invent a base volume when this is `None`.
    pub volume: Option<f32>,
    /// Current mute state (observed only; ducking must never alter mute).
    pub muted: bool,
}

/// Platform-free interface to the OS per-application audio session mixer.
///
/// Implementations must NEVER modify a session's mute state, and must
/// register session event callbacks BEFORE reading a newly adopted session's
/// initial volume so external edits between subscribe and read are not lost.
pub trait SessionMixer {
    /// Opaque session handle delivered by `IAudioSessionNotification::OnSessionCreated`.
    type AnnouncedSession: Send;

    /// Returns the ID of the active default render endpoint, or `None` if no
    /// render endpoint is currently available.
    fn active_endpoint(&mut self) -> Option<String>;

    /// Lists sessions on `endpoint_id`, subscribing to notifications for newly
    /// seen eligible sessions before reading their volumes.
    ///
    /// Returns `Err` when the endpoint or enumerator could not be queried (so
    /// callers never mistake an enumeration failure for an empty session list).
    fn sessions(&mut self, endpoint_id: &str) -> Result<Vec<SessionInfo>, MixerError>;

    /// Adopts the session control handed directly to `OnSessionCreated`,
    /// subscribing to its volume/state events before reading its volume.
    fn adopt_announced_session(
        &mut self,
        endpoint_id: &str,
        announced: Self::AnnouncedSession,
    ) -> Result<Option<SessionInfo>, MixerError>;

    /// Reads the live master volume of `session_id` on `endpoint_id`.
    fn get_volume(&mut self, endpoint_id: &str, session_id: &str) -> Result<f32, MixerError>;

    /// Sets the master volume of `session_id` on `endpoint_id` to `volume`
    /// (clamped to `[0.0, 1.0]`), tagged with Noise's event context GUID so
    /// the resulting mixer notification is recognized as `from_self = true`.
    /// Must never touch mute state.
    fn set_volume(
        &mut self,
        endpoint_id: &str,
        session_id: &str,
        volume: f32,
    ) -> Result<(), MixerError>;

    /// Returns `true` if `pid` belongs to Noise itself or one of its child
    /// processes (WebView2 browser/renderer/audio utility, capture helpers).
    fn is_noise_process(&mut self, pid: u32) -> bool;

    /// Updates the excluded root PIDs (Noise + WebView2 browser).
    fn set_excluded_roots(&mut self, _roots: Vec<u32>) {}

    /// Releases session/endpoint notification subscriptions for `endpoint_id`
    /// once no active ducked, pending-restore, or recently-restored entries
    /// remain on it.
    fn release_endpoint(&mut self, _endpoint_id: &str) {}

    /// Releases a single disconnected session handle.
    fn release_session(&mut self, _endpoint_id: &str, _session_id: &str) {}
}

/// Write-ahead recovery record for a session lowered by Noise, written
/// durably BEFORE attenuation so the next launch can restore sessions if Noise
/// is hard-killed (`TerminateProcess`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEntry {
    pub endpoint_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_id: Option<String>,
    pub base_volume: f32,
    pub applied_volume: f32,
    /// When updating an already-ducked session to a new target (e.g. 20% -> 50%),
    /// the previous attenuated volume is recorded in the pre-write WAL so a kill
    /// either before OR after the mixer write still recognizes and restores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_applied_volume: Option<f32>,
    /// Pre-existing sibling session instance IDs sharing `persistent_id` that
    /// were already running independently and must never be raised by recovery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_sibling_ids: Vec<String>,
}

impl RecoveryEntry {
    /// Returns `true` when `live` matches the attenuated scalar Noise wrote
    /// (or the prior attenuated scalar during an in-flight target change)
    /// within [`VOLUME_MATCH_EPSILON`].
    pub fn matches_applied(&self, live: f32) -> bool {
        if !live.is_finite() {
            return false;
        }
        (live - self.applied_volume).abs() <= VOLUME_MATCH_EPSILON
            || self
                .previous_applied_volume
                .is_some_and(|prev| (live - prev).abs() <= VOLUME_MATCH_EPSILON)
    }
}

/// Durable write-ahead persistence for active ducked and pending-restore sessions.
pub trait RecoveryStore: Send {
    fn load(&self) -> Vec<RecoveryEntry>;
    fn save(&mut self, entries: &[RecoveryEntry]) -> Result<(), String>;
    fn clear(&mut self);
}

#[derive(Clone, Debug, PartialEq)]
struct DuckedSession {
    persistent_id: Option<String>,
    base_volume: f32,
    applied_volume: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct PendingRestore {
    endpoint_id: String,
    session_id: String,
    persistent_id: Option<String>,
    base_volume: f32,
    applied_volume: f32,
    previous_applied_volume: Option<f32>,
    excluded_sibling_ids: Vec<String>,
}

impl PendingRestore {
    fn to_recovery_entry(&self) -> RecoveryEntry {
        RecoveryEntry {
            endpoint_id: self.endpoint_id.clone(),
            session_id: self.session_id.clone(),
            persistent_id: self.persistent_id.clone(),
            base_volume: self.base_volume,
            applied_volume: self.applied_volume,
            previous_applied_volume: self.previous_applied_volume,
            excluded_sibling_ids: self.excluded_sibling_ids.clone(),
        }
    }

    fn matches_applied(&self, live: f32) -> bool {
        self.to_recovery_entry().matches_applied(live)
    }

    fn matches_single_session(&self, endpoint_id: &str, session: &SessionInfo) -> bool {
        if self.endpoint_id != endpoint_id {
            return false;
        }
        if self.session_id == session.id {
            return true;
        }
        self.persistent_id.is_some()
            && self.persistent_id == session.persistent_id
            && !self.excluded_sibling_ids.iter().any(|s| s == &session.id)
    }
}

enum PersistentMatch<'a> {
    /// Exact `session_id` matched.
    Exact(&'a SessionInfo),
    /// Unambiguous single non-excluded live instance with matching `persistent_id`
    /// carrying our applied volume.
    UniquePersistent(&'a SessionInfo),
    /// Live instance(s) exist for `persistent_id` and none carry our applied volume.
    NoInstanceCarriesApplied,
    /// More than one non-excluded live instance matches `persistent_id` (or read failed):
    /// do not guess and write nothing.
    Ambiguous,
    /// No non-excluded live instance exists for this session/app yet.
    Absent,
}

/// Tracks a session just restored so that an external volume edit racing
/// between our pre-restore `get_volume` read and `set_volume` write can still
/// be reconciled when its `OnSimpleVolumeChanged` callback arrives right after.
#[derive(Clone, Debug, PartialEq)]
struct RecentRestore {
    restored_base: f32,
    applied_volume: f32,
}

/// Platform-free audio ducking state machine.
///
/// Restores every lowered session on [`Self::shutdown`] and on [`Drop`]
/// (covering clean quit and panic unwind).
pub struct DuckingEngine<M: SessionMixer, R: RecoveryStore> {
    mixer: M,
    recovery: R,
    duck_percent: u8,
    remote_speech: bool,
    active_endpoint: Option<String>,
    ducked: HashMap<String, DuckedSession>,
    pending_restores: Vec<PendingRestore>,
    recently_restored: HashMap<(String, String), RecentRestore>,
    /// Tracks observed `(endpoint_id, persistent_id) -> session_ids` so pre-existing
    /// sibling instances are recorded in `excluded_sibling_ids` when an instance
    /// disconnects or fails to restore.
    known_sessions: HashMap<(String, String), HashSet<String>>,
}

impl<M: SessionMixer, R: RecoveryStore> DuckingEngine<M, R> {
    pub fn new(mixer: M, recovery: R, initial_duck_percent: u8) -> Self {
        Self {
            mixer,
            recovery,
            duck_percent: sanitize_duck_percent(initial_duck_percent),
            remote_speech: false,
            active_endpoint: None,
            ducked: HashMap::new(),
            pending_restores: Vec::new(),
            recently_restored: HashMap::new(),
            known_sessions: HashMap::new(),
        }
    }

    pub fn duck_percent(&self) -> u8 {
        self.duck_percent
    }

    pub fn remote_speech(&self) -> bool {
        self.remote_speech
    }

    pub fn active_endpoint(&self) -> Option<&str> {
        self.active_endpoint.as_deref()
    }

    pub fn pending_restore_count(&self) -> usize {
        self.pending_restores.len()
    }

    pub fn mixer(&self) -> &M {
        &self.mixer
    }

    pub fn mixer_mut(&mut self) -> &mut M {
        &mut self.mixer
    }

    pub fn recovery(&self) -> &R {
        &self.recovery
    }

    fn should_duck(&self) -> bool {
        self.remote_speech && self.duck_percent > 0
    }

    fn is_eligible(&mut self, session: &SessionInfo) -> bool {
        !session.expired
            && !session.is_system_sounds
            && session.pid != 0
            && !self.mixer.is_noise_process(session.pid)
    }

    fn record_known_session(&mut self, endpoint_id: &str, session: &SessionInfo) {
        if let Some(pid) = &session.persistent_id {
            self.known_sessions
                .entry((endpoint_id.to_owned(), pid.clone()))
                .or_default()
                .insert(session.id.clone());
        }
    }

    fn known_siblings_for(
        &self,
        endpoint_id: &str,
        session_id: &str,
        persistent_id: Option<&str>,
    ) -> Vec<String> {
        let Some(pid) = persistent_id else {
            return Vec::new();
        };
        let mut out: Vec<String> = self
            .known_sessions
            .get(&(endpoint_id.to_owned(), pid.to_owned()))
            .into_iter()
            .flat_map(|set| set.iter())
            .filter(|id| id.as_str() != session_id)
            .cloned()
            .collect();
        if self.active_endpoint.as_deref() == Some(endpoint_id) {
            for (other_id, other) in &self.ducked {
                if other_id != session_id
                    && other.persistent_id.as_deref() == Some(pid)
                    && !out.contains(other_id)
                {
                    out.push(other_id.clone());
                }
            }
        }
        out.sort();
        out
    }

    fn match_pending_in_sessions<'a>(
        item: &PendingRestore,
        sessions: &'a [SessionInfo],
        ducked: &HashMap<String, DuckedSession>,
        is_active_endpoint: bool,
    ) -> PersistentMatch<'a> {
        let exact = sessions.iter().find(|s| s.id == item.session_id);
        if let Some(s) = exact
            && !s.expired
        {
            return PersistentMatch::Exact(s);
        }
        if let Some(pid) = item.persistent_id.as_ref() {
            let candidates: Vec<&SessionInfo> = sessions
                .iter()
                .filter(|s| {
                    !s.expired
                        && !s.is_system_sounds
                        && s.pid != 0
                        && s.id != item.session_id
                        && s.persistent_id.as_ref() == Some(pid)
                        && !item.excluded_sibling_ids.iter().any(|ex| ex == &s.id)
                        && !(is_active_endpoint && ducked.contains_key(&s.id))
                })
                .collect();
            if !candidates.is_empty() {
                let unknown_vol = candidates.iter().any(|s| s.volume.is_none());
                let matching_vol: Vec<&SessionInfo> = candidates
                    .iter()
                    .copied()
                    .filter(|s| s.volume.is_some_and(|v| item.matches_applied(v)))
                    .collect();
                if candidates.len() == 1 && matching_vol.len() == 1 {
                    return PersistentMatch::UniquePersistent(matching_vol[0]);
                } else if matching_vol.is_empty() && !unknown_vol {
                    return PersistentMatch::NoInstanceCarriesApplied;
                } else {
                    // More than one non-excluded live instance shares `persistent_id`,
                    // or a candidate's volume could not be read: do not guess.
                    return PersistentMatch::Ambiguous;
                }
            }
        }
        if let Some(s) = exact {
            return PersistentMatch::Exact(s);
        }
        PersistentMatch::Absent
    }

    /// Loads any recovery journal left by a prior hard crash and attempts to
    /// restore every session still at Noise's attenuated scalar.
    ///
    /// Principle (Fix F): a journal record is removed ONLY after a successful
    /// restore write OR after proof that the live session no longer carries our
    /// applied volume. Absent apps, failed enumerations, ambiguous sibling
    /// matches, and failed writes stay in `pending_restores` + journal.
    pub fn recover_previous_crash(&mut self) {
        let entries = self.recovery.load();
        if entries.is_empty() {
            return;
        }
        for entry in entries {
            self.push_pending(PendingRestore {
                endpoint_id: entry.endpoint_id,
                session_id: entry.session_id,
                persistent_id: entry.persistent_id,
                base_volume: entry.base_volume,
                applied_volume: entry.applied_volume,
                previous_applied_volume: entry.previous_applied_volume,
                excluded_sibling_ids: entry.excluded_sibling_ids,
            });
        }
        // At startup no session handles are cached in the mixer yet; enumerate
        // via `sessions(&endpoint_id)` so enumeration failures preserve records.
        self.retry_pending_restores_inner(false);
    }

    /// Retries any restores that previously failed, awaited an absent/expired
    /// app's reopening, or came from startup crash recovery.
    pub fn retry_pending_restores(&mut self) {
        self.retry_pending_restores_inner(true);
    }

    fn retry_pending_restores_inner(&mut self, try_direct_handle: bool) {
        if self.pending_restores.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_restores);
        let mut by_endpoint: HashMap<String, Vec<PendingRestore>> = HashMap::new();
        for item in pending {
            by_endpoint
                .entry(item.endpoint_id.clone())
                .or_default()
                .push(item);
        }

        let mut still_pending = Vec::new();
        for (endpoint_id, items) in by_endpoint {
            // Try direct handle restore first for exact `session_id` when live
            // session handles may already be held; collect items that need an
            // endpoint session scan.
            let mut need_scan = Vec::new();
            for item in items {
                if !try_direct_handle {
                    need_scan.push(item);
                    continue;
                }
                match self.mixer.get_volume(&endpoint_id, &item.session_id) {
                    Ok(live) if live.is_finite() => {
                        if item.matches_applied(live) {
                            let restore = clamp_volume(item.base_volume);
                            if !self.write_restore(&endpoint_id, &item.session_id, restore, item.applied_volume) {
                                still_pending.push(item);
                            }
                        }
                        // Else: live volume differs from applied -> user changed it; resolved!
                    }
                    _ => need_scan.push(item),
                }
            }

            if !need_scan.is_empty() {
                match self.mixer.sessions(&endpoint_id) {
                    Err(_) => {
                        still_pending.extend(need_scan);
                    }
                    Ok(sessions) => {
                        let is_active = self.active_endpoint.as_deref() == Some(endpoint_id.as_str());
                        for item in need_scan {
                            match Self::match_pending_in_sessions(&item, &sessions, &self.ducked, is_active) {
                                PersistentMatch::Exact(session) => {
                                    if session.is_system_sounds
                                        || session.pid == 0
                                        || self.mixer.is_noise_process(session.pid)
                                    {
                                        continue;
                                    }
                                    let Some(live) = session.volume else {
                                        still_pending.push(item);
                                        continue;
                                    };
                                    if item.matches_applied(live) {
                                        let restore = clamp_volume(item.base_volume);
                                        if !self.write_restore(&endpoint_id, &session.id, restore, item.applied_volume) {
                                            still_pending.push(item);
                                        }
                                    }
                                    // Else: live volume differs from applied -> resolved!
                                }
                                PersistentMatch::UniquePersistent(session) => {
                                    if self.mixer.is_noise_process(session.pid) {
                                        continue;
                                    }
                                    let restore = clamp_volume(item.base_volume);
                                    if !self.write_restore(&endpoint_id, &session.id, restore, item.applied_volume) {
                                        still_pending.push(item);
                                    }
                                }
                                PersistentMatch::NoInstanceCarriesApplied => {
                                    // Live instance(s) exist and none carry our applied
                                    // volume -> safe to drop record without writing.
                                }
                                PersistentMatch::Ambiguous | PersistentMatch::Absent => {
                                    // Fix F & Fix G: do NOT guess on ambiguous siblings,
                                    // and do NOT drop records for absent apps!
                                    still_pending.push(item);
                                }
                            }
                        }
                    }
                }
            }

            // Reassign temporarily so maybe_release_endpoint sees still_pending for this ep.
            self.pending_restores.append(&mut still_pending);
            self.maybe_release_endpoint(&endpoint_id);
        }

        self.sync_recovery_best_effort();
    }

    /// Updates remote speech activity (`setRemoteSpeech(boolean)`).
    pub fn set_remote_speech(&mut self, active: bool) {
        self.retry_pending_restores();
        if self.remote_speech == active {
            return;
        }
        self.remote_speech = active;
        if self.should_duck() {
            let _ = self.apply_ducking();
        } else {
            let _ = self.restore_all();
        }
    }

    /// Updates the configured attenuation percentage (`0`, `20`, or `50`).
    ///
    /// Rejects invalid values, journal failures, or mixer write/restore
    /// failures without changing the committed percentage; rolls back any
    /// partial multi-session updates on failure.
    pub fn set_duck_percent(&mut self, percent: u8) -> Result<(), String> {
        if !is_valid_duck_percent(percent) {
            return Err("duckPercent must be 0, 20 or 50.".to_owned());
        }
        self.retry_pending_restores();
        if self.duck_percent == percent {
            if percent == 0 && !self.pending_restores.is_empty() {
                return Err("Could not restore all audio sessions.".to_owned());
            }
            return Ok(());
        }
        let prev = self.duck_percent;
        self.duck_percent = percent;
        if self.should_duck() {
            if let Err(err) = self.apply_ducking() {
                self.duck_percent = prev;
                // Fix E: roll back any sessions already moved during this partial update.
                if prev == 0 {
                    let _ = self.restore_all();
                } else {
                    let _ = self.apply_ducking();
                }
                return Err(err);
            }
        } else if let Err(err) = self.restore_all() {
            self.duck_percent = prev;
            return Err(err);
        }
        Ok(())
    }

    /// Adopts and processes a session handed directly to `OnSessionCreated`.
    pub fn on_announced_session(
        &mut self,
        endpoint_id: &str,
        announced: M::AnnouncedSession,
    ) {
        let Ok(Some(session)) = self.mixer.adopt_announced_session(endpoint_id, announced) else {
            return;
        };
        self.on_session_created(endpoint_id, session);
    }

    /// Handles a newly created audio session on `endpoint_id`.
    ///
    /// Even when speech is inactive, checks `pending_restores` so a previously
    /// expired/disconnected app reopening with a Windows-persisted lowered
    /// volume is restored back to its base immediately.
    #[allow(clippy::needless_pass_by_value)] // Public API signature kept stable.
    pub fn on_session_created(&mut self, endpoint_id: &str, session: SessionInfo) {
        if session.expired
            || session.is_system_sounds
            || session.pid == 0
            || self.mixer.is_noise_process(session.pid)
        {
            return;
        }

        if !self.should_duck() {
            self.reconcile_idle_session_with_pending(endpoint_id, &session);
            self.record_known_session(endpoint_id, &session);
            self.maybe_release_endpoint(endpoint_id);
            return;
        }
        if self.active_endpoint.as_deref() != Some(endpoint_id) {
            self.record_known_session(endpoint_id, &session);
            return;
        }
        if self.ducked.contains_key(&session.id) {
            self.record_known_session(endpoint_id, &session);
            return;
        }

        let Some(observed_vol) = session.volume.filter(|v| v.is_finite()) else {
            // Blocker 9: never fabricate 1.0 when volume read failed.
            self.record_known_session(endpoint_id, &session);
            return;
        };

        // Fix F: check pending_restores WITHOUT removing it yet, AND check
        // self.ducked (e.g. an expired prior instance of the same app still in
        // self.ducked) so a reopening session inherits the ORIGINAL base (0.80)
        // rather than double-ducking its inherited 0.40!
        let (base, prev_applied, pending_idx) =
            self.resolve_inherited_base_for_speech(endpoint_id, &session, observed_vol);
        let _ = self.duck_single_session(
            endpoint_id,
            &session.id,
            session.persistent_id.clone(),
            base,
            prev_applied,
            pending_idx,
        );
        self.record_known_session(endpoint_id, &session);
    }

    /// Re-scans sessions on `endpoint_id` (for refresh/recovery paths).
    pub fn on_sessions_changed(&mut self, endpoint_id: &str) {
        self.retry_pending_restores();
        if !self.should_duck() {
            return;
        }
        if self.active_endpoint.as_deref() != Some(endpoint_id) {
            return;
        }
        let Ok(sessions) = self.mixer.sessions(endpoint_id) else {
            // Enumeration failed transiently: never prune tracked sessions.
            return;
        };
        for session in sessions {
            if !self.ducked.contains_key(&session.id) {
                self.on_session_created(endpoint_id, session);
            }
        }
    }

    /// Handles a combined WASAPI `OnSimpleVolumeChanged` notification.
    ///
    /// - Notifications tagged with Noise's event context (`from_self == true`)
    ///   are ignored (and clear matching `recently_restored` guards).
    /// - Mute-only toggles where `new_volume` still matches our `applied_volume`
    ///   within [`VOLUME_MATCH_EPSILON`] do NOT rebase or write volume.
    /// - External edits racing a recent restore are reconciled so the user's
    ///   newer value wins.
    pub fn on_volume_changed(
        &mut self,
        endpoint_id: &str,
        session_id: &str,
        new_volume: f32,
        _muted: bool,
        from_self: bool,
    ) {
        if !new_volume.is_finite() {
            return;
        }

        // Reconcile against any restore that just ran on this session.
        let key = (endpoint_id.to_owned(), session_id.to_owned());
        if let Some(recent) = self.recently_restored.get(&key).cloned() {
            if from_self {
                if (new_volume - recent.restored_base).abs() <= VOLUME_MATCH_EPSILON {
                    self.recently_restored.remove(&key);
                    self.maybe_release_endpoint(endpoint_id);
                }
                return;
            }
            // External event arrived before our restore echo!
            if (new_volume - recent.applied_volume).abs() <= VOLUME_MATCH_EPSILON {
                // Mute-only toggle at the old attenuated level: not a volume edit.
                return;
            }
            // User changed the slider to `new_volume` right around our restore.
            // If our restore overwrote it with `restored_base`, put the user's
            // value back so the external edit wins!
            if let Ok(live) = self.mixer.get_volume(endpoint_id, session_id)
                && (live - recent.restored_base).abs() <= VOLUME_MATCH_EPSILON
            {
                let _ = self
                    .mixer
                    .set_volume(endpoint_id, session_id, clamp_volume(new_volume));
            }
            self.recently_restored.remove(&key);
            self.maybe_release_endpoint(endpoint_id);
            return;
        }

        if from_self || !self.should_duck() {
            return;
        }
        if self.active_endpoint.as_deref() != Some(endpoint_id) {
            return;
        }
        let Some(existing) = self.ducked.get(session_id).cloned() else {
            return;
        };

        // Blocker 2: a mute-only event delivers the unchanged attenuated scalar;
        // do NOT treat it as a user volume edit or rebase!
        if (new_volume - existing.applied_volume).abs() <= VOLUME_MATCH_EPSILON {
            return;
        }

        let new_base = clamp_volume(new_volume);
        let target = ducked_volume(new_base, self.duck_percent);
        if (target - new_base).abs() <= VOLUME_MATCH_EPSILON {
            // e.g. user dragged slider to 0.0: no attenuation write needed, just
            // record the new base and keep journal consistent.
            if let Some(entry) = self.ducked.get_mut(session_id) {
                entry.base_volume = new_base;
                entry.applied_volume = target;
            }
            self.sync_recovery_best_effort();
            return;
        }

        // Blocker 5: write-ahead journal BEFORE writing the re-ducked volume.
        // Live volume is currently `new_base`, so a kill before the write leaves
        // the session at its new base, and a kill after restores to `new_base`.
        let planned = RecoveryEntry {
            endpoint_id: endpoint_id.to_owned(),
            session_id: session_id.to_owned(),
            persistent_id: existing.persistent_id.clone(),
            base_volume: new_base,
            applied_volume: target,
            previous_applied_volume: None,
            excluded_sibling_ids: self.known_siblings_for(
                endpoint_id,
                session_id,
                existing.persistent_id.as_deref(),
            ),
        };
        if self.save_journal_with(Some(planned)).is_err() {
            // Journal unavailable: do not attenuate; the session is already at
            // the user's new base so drop it from `ducked` to avoid restoring an
            // obsolete base later.
            self.ducked.remove(session_id);
            return;
        }

        match self.mixer.set_volume(endpoint_id, session_id, target) {
            Ok(()) => {
                let actual = self
                    .mixer
                    .get_volume(endpoint_id, session_id)
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(target);
                if let Some(entry) = self.ducked.get_mut(session_id) {
                    entry.base_volume = new_base;
                    entry.applied_volume = actual;
                }
                if (actual - target).abs() > 1e-6 {
                    self.sync_recovery_best_effort();
                }
            }
            Err(_) => {
                self.ducked.remove(session_id);
                self.sync_recovery_best_effort();
            }
        }
    }

    /// Handles `OnStateChanged(AudioSessionStateExpired)`.
    ///
    /// Blocker 8: Windows persists rendering-session master volume per app, and
    /// an expired session's `IAudioSessionControl2` / `ISimpleAudioVolume` is
    /// still held by Noise and usually still writable. Keep the handle and
    /// tracked entry so speech-off restores the persistent app volume directly
    /// (and falls back to `pending_restores` if the handle stops accepting writes).
    pub fn on_session_expired(&mut self, _endpoint_id: &str, _session_id: &str) {}

    /// Handles `OnSessionDisconnected`.
    ///
    /// The handle is no longer usable, so release it, but preserve the restore
    /// record in `pending_restores` (and the journal) so when the same app
    /// reopens under a new instance ID inheriting the lowered persistent volume,
    /// Noise restores it back to `base_volume`.
    pub fn on_session_disconnected(&mut self, endpoint_id: &str, session_id: &str) {
        self.mixer.release_session(endpoint_id, session_id);
        self.recently_restored
            .remove(&(endpoint_id.to_owned(), session_id.to_owned()));
        if self.active_endpoint.as_deref() == Some(endpoint_id)
            && let Some(entry) = self.ducked.remove(session_id)
        {
            let excluded_sibling_ids = self.known_siblings_for(
                endpoint_id,
                session_id,
                entry.persistent_id.as_deref(),
            );
            self.push_pending(PendingRestore {
                endpoint_id: endpoint_id.to_owned(),
                session_id: session_id.to_owned(),
                persistent_id: entry.persistent_id,
                base_volume: entry.base_volume,
                applied_volume: entry.applied_volume,
                previous_applied_volume: None,
                excluded_sibling_ids,
            });
            self.sync_recovery_best_effort();
        }
    }

    /// Handles a default render endpoint change.
    ///
    /// Restores every lowered session on the previous endpoint (keeping failed
    /// restores pending in the journal), switches to `new_endpoint`, and if
    /// speech is currently active ducks the new endpoint from its own volumes.
    pub fn on_endpoint_changed(&mut self, new_endpoint: Option<String>) {
        if new_endpoint == self.active_endpoint {
            self.retry_pending_restores();
            return;
        }
        let _ = self.restore_all();
        self.active_endpoint = new_endpoint;
        self.retry_pending_restores();
        if self.should_duck() && self.active_endpoint.is_some() {
            let _ = self.apply_ducking_on_current_endpoint();
        }
    }

    /// Re-queries the mixer for the current active endpoint.
    pub fn refresh_endpoint(&mut self) {
        let current = self.mixer.active_endpoint();
        self.on_endpoint_changed(current);
    }

    /// Restores every lowered session, retries pending restores, and disables
    /// active speech state. Idempotent; also invoked automatically by [`Drop`].
    pub fn shutdown(&mut self) {
        self.remote_speech = false;
        let _ = self.restore_all();
        self.retry_pending_restores();
        self.recently_restored.clear();
        if let Some(ep) = self.active_endpoint.clone() {
            self.mixer.release_endpoint(&ep);
        }
    }

    fn apply_ducking(&mut self) -> Result<(), String> {
        let current_ep = self.mixer.active_endpoint();
        if current_ep != self.active_endpoint {
            let _ = self.restore_all();
            self.active_endpoint = current_ep;
        }
        self.apply_ducking_on_current_endpoint()
    }

    fn apply_ducking_on_current_endpoint(&mut self) -> Result<(), String> {
        let Some(ep) = self.active_endpoint.clone() else {
            self.sync_recovery_best_effort();
            return Ok(());
        };
        let sessions = self
            .mixer
            .sessions(&ep)
            .map_err(|_| "Could not enumerate audio sessions.".to_owned())?;

        let mut seen_ids = HashSet::new();
        for session in sessions {
            if !self.is_eligible(&session) {
                continue;
            }
            seen_ids.insert(session.id.clone());
            let Some(observed) = session.volume.filter(|v| v.is_finite()) else {
                // Blocker 9: skip session when volume read failed.
                self.record_known_session(&ep, &session);
                continue;
            };

            let (base, prev_applied, pending_idx, needs_write) = match self.ducked.get(&session.id) {
                Some(existing) => {
                    let base = if (observed - existing.applied_volume).abs() > VOLUME_MATCH_EPSILON
                    {
                        clamp_volume(observed)
                    } else {
                        existing.base_volume
                    };
                    let target = ducked_volume(base, self.duck_percent);
                    let changed = (existing.applied_volume - target).abs() > VOLUME_MATCH_EPSILON
                        || (existing.base_volume - base).abs() > VOLUME_MATCH_EPSILON;
                    (base, Some(existing.applied_volume), None, changed)
                }
                None => {
                    let (base, prev_applied, pending_idx) =
                        self.resolve_inherited_base_for_speech(&ep, &session, observed);
                    (base, prev_applied, pending_idx, true)
                }
            };

            self.record_known_session(&ep, &session);

            if needs_write {
                self.duck_single_session(
                    &ep,
                    &session.id,
                    session.persistent_id,
                    base,
                    prev_applied,
                    pending_idx,
                )?;
            }
        }

        // Fix D: cover every tracked/callback-only session that was omitted
        // from `sessions(&ep)` so percentage changes (e.g. 50% -> 20%) apply
        // to announced-only sessions as well.
        let tracked_only: Vec<(String, DuckedSession)> = self
            .ducked
            .iter()
            .filter(|(id, _)| !seen_ids.contains(id.as_str()))
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        for (session_id, existing) in tracked_only {
            let observed = self
                .mixer
                .get_volume(&ep, &session_id)
                .map_err(|_| "Could not read tracked session volume.".to_owned())?;
            if !observed.is_finite() {
                return Err("Tracked session returned non-finite volume.".to_owned());
            }
            let base = if (observed - existing.applied_volume).abs() > VOLUME_MATCH_EPSILON {
                clamp_volume(observed)
            } else {
                existing.base_volume
            };
            let target = ducked_volume(base, self.duck_percent);
            let changed = (existing.applied_volume - target).abs() > VOLUME_MATCH_EPSILON
                || (existing.base_volume - base).abs() > VOLUME_MATCH_EPSILON;
            if changed {
                self.duck_single_session(
                    &ep,
                    &session_id,
                    existing.persistent_id,
                    base,
                    Some(existing.applied_volume),
                    None,
                )?;
            }
        }

        Ok(())
    }

    /// Write-ahead journals the planned attenuation BEFORE calling `set_volume`,
    /// then tightens the journal with the observed post-write scalar.
    ///
    /// - Returns `Err` if the journal save OR mixer write fails (Fix E).
    /// - Consumes `consume_pending_idx` ONLY AFTER `set_volume` succeeds (Fix F).
    fn duck_single_session(
        &mut self,
        endpoint_id: &str,
        session_id: &str,
        persistent_id: Option<String>,
        base: f32,
        previous_applied: Option<f32>,
        consume_pending_idx: Option<usize>,
    ) -> Result<(), String> {
        let target = ducked_volume(base, self.duck_percent);
        let excluded_sibling_ids =
            self.known_siblings_for(endpoint_id, session_id, persistent_id.as_deref());
        let planned = RecoveryEntry {
            endpoint_id: endpoint_id.to_owned(),
            session_id: session_id.to_owned(),
            persistent_id: persistent_id.clone(),
            base_volume: base,
            applied_volume: target,
            previous_applied_volume: previous_applied,
            excluded_sibling_ids,
        };
        // Blocker 5: journal durably BEFORE writing to the mixer. If the journal
        // save fails, perform ZERO mixer writes.
        self.save_journal_with(Some(planned))?;

        match self.mixer.set_volume(endpoint_id, session_id, target) {
            Ok(()) => {
                let actual = self
                    .mixer
                    .get_volume(endpoint_id, session_id)
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(target);
                self.recently_restored
                    .remove(&(endpoint_id.to_owned(), session_id.to_owned()));
                self.ducked.insert(
                    session_id.to_owned(),
                    DuckedSession {
                        persistent_id,
                        base_volume: base,
                        applied_volume: actual,
                    },
                );
                if let Some(idx) = consume_pending_idx
                    && idx < self.pending_restores.len()
                {
                    self.pending_restores.remove(idx);
                }
                // Tighten WAL once the new volume has landed (clears
                // `previous_applied_volume`, drops consumed pending entry, and
                // records exact quantized `actual`).
                if previous_applied.is_some()
                    || consume_pending_idx.is_some()
                    || (actual - target).abs() > 1e-6
                {
                    self.sync_recovery_best_effort();
                }
                Ok(())
            }
            Err(_) => {
                // Mixer write failed: restore journal to actual state (keeping
                // any `pending_restores[consume_pending_idx]` intact!) and
                // report failure (Fix E & Fix F).
                self.sync_recovery_best_effort();
                Err("Could not update audio session volume.".to_owned())
            }
        }
    }

    /// Write a base volume back and remember it as restored (so a later
    /// scan does not take it for a user change). False when the write failed.
    fn write_restore(&mut self, endpoint_id: &str, session_id: &str, restore: f32, applied_volume: f32) -> bool {
        if self.mixer.set_volume(endpoint_id, session_id, restore).is_err() {
            return false;
        }
        self.recently_restored.insert(
            (endpoint_id.to_owned(), session_id.to_owned()),
            RecentRestore {
                restored_base: restore,
                applied_volume,
            },
        );
        true
    }

    /// A ducked session whose restore failed stays pending and journaled.
    fn keep_pending(&mut self, ep: &str, session_id: String, entry: DuckedSession) {
        let excluded_sibling_ids = self.known_siblings_for(ep, &session_id, entry.persistent_id.as_deref());
        self.push_pending(PendingRestore {
            endpoint_id: ep.to_owned(),
            session_id,
            persistent_id: entry.persistent_id,
            base_volume: entry.base_volume,
            applied_volume: entry.applied_volume,
            previous_applied_volume: None,
            excluded_sibling_ids,
        });
    }

    fn restore_all(&mut self) -> Result<(), String> {
        let previous = std::mem::take(&mut self.ducked);
        let Some(ep) = self.active_endpoint.clone() else {
            self.sync_recovery_best_effort();
            return Ok(());
        };

        let mut any_failed = false;
        for (session_id, entry) in previous {
            let live = self.mixer.get_volume(&ep, &session_id);
            match live {
                Ok(current) if current.is_finite() => {
                    // Blocker 3: if live volume differs from our applied scalar,
                    // the user or app already changed it; preserve their value!
                    if (current - entry.applied_volume).abs() > VOLUME_MATCH_EPSILON {
                        continue;
                    }
                    let restore = clamp_volume(entry.base_volume);
                    if !self.write_restore(&ep, &session_id, restore, entry.applied_volume) {
                        any_failed = true;
                        // Blocker 4: keep pending & journaled for retry.
                        self.keep_pending(&ep, session_id, entry);
                    }
                }
                _ => {
                    any_failed = true;
                    // Blocker 4 & 8: live volume read failed (e.g. disconnected
                    // handle or transient error); keep pending & journaled!
                    self.keep_pending(&ep, session_id, entry);
                }
            }
        }

        self.maybe_release_endpoint(&ep);
        self.sync_recovery_best_effort();
        if any_failed {
            Err("Could not restore all audio sessions.".to_owned())
        } else {
            Ok(())
        }
    }

    /// Resolves whether a newly appearing session during active speech
    /// inherited Noise's lowered volume from either a `pending_restores` entry
    /// or an already-tracked (e.g. expired) `self.ducked` entry sharing the
    /// same `persistent_id`. Never consumes `pending_restores` ahead of a
    /// successful replacement write (Fix F).
    fn resolve_inherited_base_for_speech(
        &self,
        endpoint_id: &str,
        session: &SessionInfo,
        observed_vol: f32,
    ) -> (f32, Option<f32>, Option<usize>) {
        // 1. Check pending_restores for an unambiguous match carrying our applied volume.
        if let Some(idx) = self.pending_restores.iter().position(|p| {
            p.matches_single_session(endpoint_id, session) && p.matches_applied(observed_vol)
        }) {
            let p = &self.pending_restores[idx];
            return (p.base_volume, Some(observed_vol), Some(idx));
        }

        // 2. Check self.ducked (e.g. an expired prior instance still tracked on
        // this endpoint) for the same persistent_id carrying our applied volume.
        if self.active_endpoint.as_deref() == Some(endpoint_id)
            && let Some(pid) = session.persistent_id.as_ref()
            && let Some(existing) = self.ducked.values().find(|d| {
                d.persistent_id.as_ref() == Some(pid)
                    && (observed_vol - d.applied_volume).abs() <= VOLUME_MATCH_EPSILON
            })
        {
            return (existing.base_volume, Some(observed_vol), None);
        }

        (clamp_volume(observed_vol), None, None)
    }

    /// Reconciles a session arriving while idle (`!should_duck()`) against
    /// `pending_restores`, respecting Fix G's sibling-ambiguity rule.
    fn reconcile_idle_session_with_pending(&mut self, endpoint_id: &str, session: &SessionInfo) {
        let Some(idx) = self
            .pending_restores
            .iter()
            .position(|p| p.matches_single_session(endpoint_id, session))
        else {
            return;
        };
        let Some(live) = session.volume.filter(|v| v.is_finite()) else {
            return;
        };
        let pending = self.pending_restores[idx].clone();

        // If matching via persistent_id (not exact session_id), check if other
        // live sessions on the endpoint create ambiguity (Fix G).
        if pending.session_id != session.id
            && let Some(pid) = session.persistent_id.as_ref()
            && let Ok(all) = self.mixer.sessions(endpoint_id)
        {
            let non_excluded: Vec<&SessionInfo> = all
                .iter()
                .filter(|s| {
                    !s.expired
                        && !s.is_system_sounds
                        && s.pid != 0
                        && s.id != pending.session_id
                        && s.persistent_id.as_ref() == Some(pid)
                        && !pending.excluded_sibling_ids.iter().any(|ex| ex == &s.id)
                })
                .collect();
            let includes_new = non_excluded.iter().any(|s| s.id == session.id);
            let total_candidates = non_excluded.len() + usize::from(!includes_new);
            if total_candidates > 1 {
                let any_carries_applied = pending.matches_applied(live)
                    || non_excluded
                        .iter()
                        .any(|s| s.volume.is_some_and(|v| pending.matches_applied(v)));
                if !any_carries_applied {
                    self.pending_restores.remove(idx);
                    self.sync_recovery_best_effort();
                }
                return;
            }
        }

        if !pending.matches_applied(live) {
            self.pending_restores.remove(idx);
            self.sync_recovery_best_effort();
            return;
        }

        let restore = clamp_volume(pending.base_volume);
        if self.write_restore(endpoint_id, &session.id, restore, pending.applied_volume) {
            self.pending_restores.remove(idx);
            self.sync_recovery_best_effort();
        }
    }

    fn push_pending(&mut self, item: PendingRestore) {
        if let Some(existing) = self
            .pending_restores
            .iter_mut()
            .find(|p| p.endpoint_id == item.endpoint_id && p.session_id == item.session_id)
        {
            *existing = item;
        } else {
            self.pending_restores.push(item);
        }
    }

    fn maybe_release_endpoint(&mut self, endpoint_id: &str) {
        let has_ducked =
            self.active_endpoint.as_deref() == Some(endpoint_id) && !self.ducked.is_empty();
        let has_pending = self
            .pending_restores
            .iter()
            .any(|p| p.endpoint_id == endpoint_id);
        let has_recent = self
            .recently_restored
            .keys()
            .any(|(ep, _)| ep == endpoint_id);
        if !has_ducked && !has_pending && !has_recent {
            self.mixer.release_endpoint(endpoint_id);
        }
    }

    fn build_journal_entries(&self, planned: Option<RecoveryEntry>) -> Vec<RecoveryEntry> {
        let mut by_key: HashMap<(String, String), RecoveryEntry> = HashMap::new();
        for p in &self.pending_restores {
            by_key.insert(
                (p.endpoint_id.clone(), p.session_id.clone()),
                p.to_recovery_entry(),
            );
        }
        if let Some(ep) = &self.active_endpoint {
            for (session_id, entry) in &self.ducked {
                let excluded_sibling_ids =
                    self.known_siblings_for(ep, session_id, entry.persistent_id.as_deref());
                by_key.insert(
                    (ep.clone(), session_id.clone()),
                    RecoveryEntry {
                        endpoint_id: ep.clone(),
                        session_id: session_id.clone(),
                        persistent_id: entry.persistent_id.clone(),
                        base_volume: entry.base_volume,
                        applied_volume: entry.applied_volume,
                        previous_applied_volume: None,
                        excluded_sibling_ids,
                    },
                );
            }
        }
        if let Some(p) = planned {
            by_key.insert((p.endpoint_id.clone(), p.session_id.clone()), p);
        }
        let mut entries: Vec<RecoveryEntry> = by_key.into_values().collect();
        entries.sort_by(|a, b| {
            a.endpoint_id
                .cmp(&b.endpoint_id)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        entries
    }

    fn save_journal_with(&mut self, planned: Option<RecoveryEntry>) -> Result<(), String> {
        let entries = self.build_journal_entries(planned);
        if entries.is_empty() {
            self.recovery.clear();
            Ok(())
        } else {
            self.recovery.save(&entries)
        }
    }

    fn sync_recovery_best_effort(&mut self) {
        let _ = self.save_journal_with(None);
    }
}

impl<M: SessionMixer, R: RecoveryStore> Drop for DuckingEngine<M, R> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Completion callback invoked when a queued `SetDuckPercent` finishes.
type ReplyCallback = Box<dyn FnOnce(Result<(), String>) + Send>;

/// Ensures every queued `SetDuckPercent` request receives an acknowledgement
/// even if the ducking worker exits, panics, or its channel drops before
/// processing the message.
pub struct ReplyGuard {
    on_done: Option<ReplyCallback>,
}

impl ReplyGuard {
    pub fn new(on_done: impl FnOnce(Result<(), String>) + Send + 'static) -> Self {
        Self {
            on_done: Some(Box::new(on_done)),
        }
    }

    pub fn complete(mut self, result: Result<(), String>) {
        if let Some(cb) = self.on_done.take() {
            cb(result);
        }
    }
}

impl Drop for ReplyGuard {
    fn drop(&mut self) {
        if let Some(cb) = self.on_done.take() {
            cb(Err("Audio ducking worker stopped.".to_owned()));
        }
    }
}

/// Messages processed sequentially on the dedicated ducking worker thread.
pub enum WorkerMsg<S> {
    SetRemoteSpeech(bool),
    /// The page's speech edges: an end is held for `SPEECH_RELEASE_HOLD`
    /// and dropped if speech starts again within it (rc.3 F-05).
    SetRemoteSpeechHeld(bool),
    SetDuckPercent {
        percent: u8,
        reply: ReplyGuard,
    },
    SetExcludedRoots(Vec<u32>),
    EndpointChanged(Option<String>),
    RefreshEndpoint,
    SessionCreated {
        endpoint_id: String,
        session: S,
    },
    SessionsChanged(String),
    VolumeChanged {
        endpoint_id: String,
        session_id: String,
        volume: f32,
        muted: bool,
        from_self: bool,
    },
    SessionExpired {
        endpoint_id: String,
        session_id: String,
    },
    SessionDisconnected {
        endpoint_id: String,
        session_id: String,
    },
    RetryPendingRestores,
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
    Shutdown,
}

/// Default interval between idle retries when pending restores exist (Fix F).
pub const DEFAULT_IDLE_RETRY_INTERVAL: Duration = Duration::from_secs(3);

/// Generic handle to the background ducking worker thread.
///
/// Used directly by both the production Windows WASAPI adapter (`win.rs`) and
/// unit tests with fake mixers/workers.
pub struct DuckingWorkerHandle<S: Send + 'static> {
    available: bool,
    tx: Option<mpsc::Sender<WorkerMsg<S>>>,
    worker: Option<JoinHandle<()>>,
}

impl<S: Send + 'static> DuckingWorkerHandle<S> {
    /// Spawns the ducking worker thread using injected apartment, mixer, and
    /// recovery-store factories with [`DEFAULT_IDLE_RETRY_INTERVAL`].
    ///
    /// If `init_apartment` fails (e.g. `RPC_E_CHANGED_MODE`), `make_mixer` is
    /// never called and the returned handle reports `is_available() == false`.
    pub fn start_with<M, R, G, FInit, FMixer, FStore>(
        initial_duck_percent: u8,
        init_apartment: FInit,
        make_mixer: FMixer,
        make_store: FStore,
    ) -> Self
    where
        M: SessionMixer<AnnouncedSession = S> + 'static,
        R: RecoveryStore + 'static,
        G: 'static,
        FInit: FnOnce() -> Result<G, ()> + Send + 'static,
        FMixer: FnOnce(mpsc::Sender<WorkerMsg<S>>) -> Result<M, ()> + Send + 'static,
        FStore: FnOnce() -> R + Send + 'static,
    {
        Self::start_with_retry_interval(
            initial_duck_percent,
            DEFAULT_IDLE_RETRY_INTERVAL,
            init_apartment,
            make_mixer,
            make_store,
        )
    }

    /// Spawns the ducking worker thread with an explicit idle-retry interval
    /// used only while `engine.pending_restore_count() > 0`.
    pub fn start_with_retry_interval<M, R, G, FInit, FMixer, FStore>(
        initial_duck_percent: u8,
        idle_retry_interval: Duration,
        init_apartment: FInit,
        make_mixer: FMixer,
        make_store: FStore,
    ) -> Self
    where
        M: SessionMixer<AnnouncedSession = S> + 'static,
        R: RecoveryStore + 'static,
        G: 'static,
        FInit: FnOnce() -> Result<G, ()> + Send + 'static,
        FMixer: FnOnce(mpsc::Sender<WorkerMsg<S>>) -> Result<M, ()> + Send + 'static,
        FStore: FnOnce() -> R + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let worker_tx = tx.clone();

        let builder = thread::Builder::new().name("noise-ducking".into());
        let handle = builder.spawn(move || {
            let apt = match init_apartment() {
                Ok(apt) => apt,
                Err(()) => {
                    drop(rx);
                    let _ = ready_tx.send(false);
                    return;
                }
            };
            // Fix C: `rx` (which can hold queued COM controls) and `engine`
            // (which holds all WASAPI handles and COM registrations) live
            // strictly inside this inner block so EVERY COM object is drained
            // and dropped BEFORE `apt` runs `CoUninitialize`.
            {
                let rx = rx;
                let Ok(mixer) = make_mixer(worker_tx) else {
                    while rx.try_recv().is_ok() {}
                    drop(rx);
                    let _ = ready_tx.send(false);
                    return;
                };
                let store = make_store();
                let mut engine = DuckingEngine::new(mixer, store, initial_duck_percent);
                engine.recover_previous_crash();
                let _ = ready_tx.send(true);

                // A held end of the page's speech (F-05).
                let mut release_at: Option<Instant> = None;
                loop {
                    let held = release_at.map(|t| t.saturating_duration_since(Instant::now()));
                    let wait = match (engine.pending_restore_count() > 0, held) {
                        (true, Some(held)) => Some(held.min(idle_retry_interval)),
                        (true, None) => Some(idle_retry_interval),
                        (false, held) => held,
                    };
                    let next = match wait {
                        Some(wait) => match rx.recv_timeout(wait) {
                            Ok(msg) => Some(msg),
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if release_at.is_some_and(|t| Instant::now() >= t) {
                                    release_at = None;
                                    engine.set_remote_speech(false);
                                }
                                if engine.pending_restore_count() > 0 {
                                    engine.retry_pending_restores();
                                }
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => None,
                        },
                        None => rx.recv().ok(),
                    };
                    let Some(msg) = next else { break };
                    match msg {
                        WorkerMsg::SetRemoteSpeech(active) => {
                            release_at = None;
                            engine.set_remote_speech(active);
                        }
                        WorkerMsg::SetRemoteSpeechHeld(true) => {
                            release_at = None;
                            engine.set_remote_speech(true);
                        }
                        WorkerMsg::SetRemoteSpeechHeld(false) => {
                            if engine.remote_speech() && release_at.is_none() {
                                release_at = Some(Instant::now() + SPEECH_RELEASE_HOLD);
                            }
                        }
                        WorkerMsg::SetDuckPercent { percent, reply } => {
                            let result = engine.set_duck_percent(percent);
                            reply.complete(result);
                        }
                        WorkerMsg::SetExcludedRoots(roots) => {
                            engine.mixer_mut().set_excluded_roots(roots);
                        }
                        WorkerMsg::EndpointChanged(ep) => engine.on_endpoint_changed(ep),
                        WorkerMsg::RefreshEndpoint => engine.refresh_endpoint(),
                        WorkerMsg::SessionCreated {
                            endpoint_id,
                            session,
                        } => engine.on_announced_session(&endpoint_id, session),
                        WorkerMsg::SessionsChanged(ep) => engine.on_sessions_changed(&ep),
                        WorkerMsg::VolumeChanged {
                            endpoint_id,
                            session_id,
                            volume,
                            muted,
                            from_self,
                        } => engine.on_volume_changed(
                            &endpoint_id,
                            &session_id,
                            volume,
                            muted,
                            from_self,
                        ),
                        WorkerMsg::SessionExpired {
                            endpoint_id,
                            session_id,
                        } => engine.on_session_expired(&endpoint_id, &session_id),
                        WorkerMsg::SessionDisconnected {
                            endpoint_id,
                            session_id,
                        } => engine.on_session_disconnected(&endpoint_id, &session_id),
                        WorkerMsg::RetryPendingRestores => engine.retry_pending_restores(),
                        #[cfg(test)]
                        WorkerMsg::Flush(done) => {
                            let _ = done.send(());
                        }
                        WorkerMsg::Shutdown => break,
                    }
                }

                // Explicit restore, engine drop, and queued-message drain
                // BEFORE `apt` runs `CoUninitialize`.
                engine.shutdown();
                drop(engine);
                while rx.try_recv().is_ok() {}
                drop(rx);
            }
            drop(apt);
        });

        match handle {
            Ok(join) => {
                let available = ready_rx
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap_or(false);
                if available {
                    Self {
                        available: true,
                        tx: Some(tx),
                        worker: Some(join),
                    }
                } else {
                    let _ = tx.send(WorkerMsg::Shutdown);
                    let _ = join.join();
                    Self {
                        available: false,
                        tx: None,
                        worker: None,
                    }
                }
            }
            Err(_) => Self {
                available: false,
                tx: None,
                worker: None,
            },
        }
    }

    pub fn is_available(&self) -> bool {
        self.available
    }

    /// Posts a remote-speech edge in strict FIFO order.
    pub fn set_remote_speech(&self, active: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(WorkerMsg::SetRemoteSpeech(active));
        }
    }

    /// The page's remote-speech edge: an end waits `SPEECH_RELEASE_HOLD`,
    /// so a pause between words does not bring other apps back up.
    pub fn set_remote_speech_held(&self, active: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(WorkerMsg::SetRemoteSpeechHeld(active));
        }
    }

    /// Enqueues a `duckPercent` update in strict FIFO order and invokes
    /// `on_done` only once the worker acknowledges applying it (or immediately
    /// with `Err` if the worker is unavailable or stopped).
    pub fn set_duck_percent_async(
        &self,
        percent: u8,
        on_done: impl FnOnce(Result<(), String>) + Send + 'static,
    ) {
        let reply = ReplyGuard::new(on_done);
        let Some(tx) = &self.tx else {
            reply.complete(Err(
                "This version of Noise for Windows cannot lower other apps.".to_owned(),
            ));
            return;
        };
        if let Err(err) = tx.send(WorkerMsg::SetDuckPercent { percent, reply }) {
            // `err.0` carries the `ReplyGuard`, which fires `Err` on drop.
            drop(err);
        }
    }

    /// Best-effort rollback helper (e.g. if disk persistence fails after apply).
    pub fn set_duck_percent_fire_and_forget(&self, percent: u8) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(WorkerMsg::SetDuckPercent {
                percent,
                reply: ReplyGuard::new(|_| {}),
            });
        }
    }

    /// Updates the set of root PIDs excluded from ducking (Noise + WebView2).
    pub fn set_excluded_roots(&self, roots: Vec<u32>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(WorkerMsg::SetExcludedRoots(roots));
        }
    }

    /// Exposes a clone of the worker sender for test harnesses driving adapter
    /// callbacks through the exact production queue.
    #[cfg(test)]
    pub(crate) fn sender(&self) -> Option<mpsc::Sender<WorkerMsg<S>>> {
        self.tx.clone()
    }

    /// Synchronization barrier for tests that waits for all previously queued
    /// messages to finish WITHOUT modifying `duck_percent` or `remote_speech`.
    #[cfg(test)]
    pub(crate) fn flush_for_test(&self) {
        if let Some(tx) = &self.tx {
            let (done_tx, done_rx) = mpsc::channel();
            if tx.send(WorkerMsg::Flush(done_tx)).is_ok() {
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
            }
        }
    }

    /// Synchronously restores every lowered session and stops the worker thread.
    /// Safe to call multiple times.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(WorkerMsg::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl<S: Send + 'static> Drop for DuckingWorkerHandle<S> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[derive(Clone, Debug)]
    struct FakeSession {
        endpoint: String,
        info: SessionInfo,
        /// Whether this session appears in `sessions()` enumeration snapshots.
        in_snapshot: bool,
        /// Whether `get_volume`/`set_volume` can still access this handle.
        handle_writable: bool,
        /// Optional one-shot faults.
        fail_next_read: bool,
        fail_next_write: bool,
    }

    #[derive(Clone, Debug, PartialEq)]
    enum OpLog {
        Subscribe { session_id: String },
        ReadVolume { session_id: String, volume: f32 },
        SaveJournal(Vec<RecoveryEntry>),
        ClearJournal,
        WriteVolume { endpoint: String, session_id: String, volume: f32 },
    }

    #[derive(Clone, Debug)]
    struct FakeAnnouncedSession {
        endpoint: String,
        id: String,
        persistent_id: Option<String>,
        pid: u32,
        is_system_sounds: bool,
        volume: f32,
        muted: bool,
    }

    #[derive(Default)]
    struct SharedFakeState {
        active_endpoint: Option<String>,
        sessions: Vec<FakeSession>,
        /// Simulates Windows persisting per-app master volume keyed by `persistent_id`.
        persisted_app_volumes: HashMap<(String, String), f32>,
        excluded_roots: Vec<u32>,
        parent_of: HashMap<u32, u32>,
        subscribed: HashSet<(String, String)>,
        fail_next_enum: bool,
        /// Optional external volume edit injected immediately after subscribing
        /// to `session_id` and before reading its initial volume (Blocker 9).
        inject_edit_after_subscribe: HashMap<String, f32>,
        journal: Vec<RecoveryEntry>,
        fail_journal_saves: bool,
        ops: Vec<OpLog>,
        released_endpoints: Vec<String>,
    }

    #[derive(Clone)]
    struct PauseGate {
        state: Arc<(Mutex<bool>, Condvar)>,
    }

    impl PauseGate {
        fn new() -> Self {
            Self {
                state: Arc::new((Mutex::new(false), Condvar::new())),
            }
        }
        fn pause(&self) {
            *self.state.0.lock().unwrap() = true;
        }
        fn resume(&self) {
            *self.state.0.lock().unwrap() = false;
            self.state.1.notify_all();
        }
        fn wait_if_paused(&self) {
            let mut paused = self.state.0.lock().unwrap();
            while *paused {
                paused = self.state.1.wait(paused).unwrap();
            }
        }
    }

    struct FakeMixer {
        state: Arc<Mutex<SharedFakeState>>,
        write_gate: Option<PauseGate>,
        tx: Option<mpsc::Sender<WorkerMsg<FakeAnnouncedSession>>>,
    }

    impl FakeMixer {
        fn new(endpoint: &str) -> (Self, Arc<Mutex<SharedFakeState>>) {
            let state = Arc::new(Mutex::new(SharedFakeState {
                active_endpoint: Some(endpoint.to_owned()),
                excluded_roots: vec![100, 200],
                parent_of: HashMap::from([
                    (200, 100), // WebView2 browser <- Noise
                    (201, 200), // WebView2 audio utility <- WebView2 browser
                    (202, 201), // grandchild media worker <- WebView2 audio utility
                    (150, 100), // noise-probe helper <- Noise
                    (900, 800), // unrelated app WebView2
                ]),
                ..Default::default()
            }));
            (
                Self {
                    state: Arc::clone(&state),
                    write_gate: None,
                    tx: None,
                },
                state,
            )
        }

        fn add_session(&mut self, endpoint: &str, info: SessionInfo) {
            let mut st = self.state.lock().unwrap();
            if let Some(pid) = &info.persistent_id
                && let Some(v) = info.volume
            {
                st.persisted_app_volumes
                    .insert((endpoint.to_owned(), pid.clone()), v);
            }
            st.sessions.push(FakeSession {
                endpoint: endpoint.to_owned(),
                info,
                in_snapshot: true,
                handle_writable: true,
                fail_next_read: false,
                fail_next_write: false,
            });
        }

        fn volume(&self, session_id: &str) -> f32 {
            self.state
                .lock()
                .unwrap()
                .sessions
                .iter()
                .find(|s| s.info.id == session_id)
                .and_then(|s| s.info.volume)
                .expect("session volume should exist")
        }

        fn muted(&self, session_id: &str) -> bool {
            self.state
                .lock()
                .unwrap()
                .sessions
                .iter()
                .find(|s| s.info.id == session_id)
                .map(|s| s.info.muted)
                .expect("session should exist")
        }

        fn external_set_volume(&mut self, session_id: &str, volume: f32) {
            let mut guard = self.state.lock().unwrap();
            let st = &mut *guard;
            if let Some(s) = st.sessions.iter_mut().find(|s| s.info.id == session_id) {
                s.info.volume = Some(volume);
                if let Some(pid) = &s.info.persistent_id {
                    let ep = s.endpoint.clone();
                    st.persisted_app_volumes.insert((ep, pid.clone()), volume);
                }
            }
        }

        fn external_set_mute(&mut self, session_id: &str, muted: bool) {
            let mut st = self.state.lock().unwrap();
            if let Some(s) = st.sessions.iter_mut().find(|s| s.info.id == session_id) {
                s.info.muted = muted;
            }
        }

        fn write_count(&self) -> usize {
            self.state
                .lock()
                .unwrap()
                .ops
                .iter()
                .filter(|op| matches!(op, OpLog::WriteVolume { .. }))
                .count()
        }
    }

    impl SessionMixer for FakeMixer {
        type AnnouncedSession = FakeAnnouncedSession;

        fn active_endpoint(&mut self) -> Option<String> {
            self.state.lock().unwrap().active_endpoint.clone()
        }

        fn sessions(&mut self, endpoint_id: &str) -> Result<Vec<SessionInfo>, MixerError> {
            let mut guard = self.state.lock().unwrap();
            let st = &mut *guard;
            if st.fail_next_enum {
                st.fail_next_enum = false;
                return Err(MixerError::Unavailable);
            }
            let excluded_roots = &st.excluded_roots;
            let parent_of = &st.parent_of;
            let subscribed = &mut st.subscribed;
            let inject = &mut st.inject_edit_after_subscribe;
            let ops = &mut st.ops;
            let mut out = Vec::new();
            let mut pending_edits = Vec::new();

            for s in st.sessions.iter_mut().filter(|s| s.endpoint == endpoint_id && s.in_snapshot) {
                let mut info = s.info.clone();
                let eligible = !info.expired
                    && !info.is_system_sounds
                    && !is_in_excluded_tree(info.pid, excluded_roots, parent_of);
                if eligible && subscribed.insert((endpoint_id.to_owned(), info.id.clone())) {
                    ops.push(OpLog::Subscribe {
                        session_id: info.id.clone(),
                    });
                    if let Some(edit_vol) = inject.remove(&info.id) {
                        s.info.volume = Some(edit_vol);
                        info.volume = Some(edit_vol);
                        pending_edits.push((info.id.clone(), edit_vol, info.muted));
                    }
                }
                if s.fail_next_read {
                    s.fail_next_read = false;
                    info.volume = None;
                } else if let Some(v) = info.volume {
                    ops.push(OpLog::ReadVolume {
                        session_id: info.id.clone(),
                        volume: v,
                    });
                }
                out.push(info);
            }
            drop(guard);

            if let Some(tx) = &self.tx {
                for (session_id, volume, muted) in pending_edits {
                    let _ = tx.send(WorkerMsg::VolumeChanged {
                        endpoint_id: endpoint_id.to_owned(),
                        session_id,
                        volume,
                        muted,
                        from_self: false,
                    });
                }
            }
            Ok(out)
        }

        fn adopt_announced_session(
            &mut self,
            endpoint_id: &str,
            announced: Self::AnnouncedSession,
        ) -> Result<Option<SessionInfo>, MixerError> {
            let mut st = self.state.lock().unwrap();
            let key = (endpoint_id.to_owned(), announced.id.clone());
            let excluded = announced.is_system_sounds
                || is_in_excluded_tree(announced.pid, &st.excluded_roots, &st.parent_of);
            if !excluded && st.subscribed.insert(key) {
                st.ops.push(OpLog::Subscribe {
                    session_id: announced.id.clone(),
                });
            }
            let mut volume = announced.volume;
            if let Some(edit) = st.inject_edit_after_subscribe.remove(&announced.id) {
                volume = edit;
            }
            let info = SessionInfo {
                id: announced.id.clone(),
                persistent_id: announced.persistent_id.clone(),
                pid: announced.pid,
                is_system_sounds: announced.is_system_sounds,
                expired: false,
                volume: Some(volume),
                muted: announced.muted,
            };
            st.ops.push(OpLog::ReadVolume {
                session_id: announced.id.clone(),
                volume,
            });
            // Ensure writable handle exists in fake state (even if absent from snapshot!).
            if let Some(existing) = st
                .sessions
                .iter_mut()
                .find(|s| s.endpoint == endpoint_id && s.info.id == announced.id)
            {
                existing.info.volume = Some(volume);
                existing.handle_writable = true;
            } else {
                st.sessions.push(FakeSession {
                    endpoint: announced.endpoint,
                    info: info.clone(),
                    in_snapshot: false,
                    handle_writable: true,
                    fail_next_read: false,
                    fail_next_write: false,
                });
            }
            Ok(Some(info))
        }

        fn get_volume(&mut self, endpoint_id: &str, session_id: &str) -> Result<f32, MixerError> {
            let mut st = self.state.lock().unwrap();
            let Some(s) = st
                .sessions
                .iter_mut()
                .find(|s| s.endpoint == endpoint_id && s.info.id == session_id)
            else {
                return Err(MixerError::Unavailable);
            };
            if !s.handle_writable {
                return Err(MixerError::Unavailable);
            }
            if s.fail_next_read {
                s.fail_next_read = false;
                return Err(MixerError::IoFailed);
            }
            s.info.volume.ok_or(MixerError::IoFailed)
        }

        fn set_volume(
            &mut self,
            endpoint_id: &str,
            session_id: &str,
            volume: f32,
        ) -> Result<(), MixerError> {
            if let Some(gate) = &self.write_gate {
                gate.wait_if_paused();
            }
            let clamped = volume.clamp(0.0, 1.0);
            let mut st = self.state.lock().unwrap();
            let Some(idx) = st
                .sessions
                .iter()
                .position(|s| s.endpoint == endpoint_id && s.info.id == session_id)
            else {
                return Err(MixerError::Unavailable);
            };
            if !st.sessions[idx].handle_writable {
                return Err(MixerError::Unavailable);
            }
            if st.sessions[idx].fail_next_write {
                st.sessions[idx].fail_next_write = false;
                return Err(MixerError::IoFailed);
            }
            st.sessions[idx].info.volume = Some(clamped);
            if let Some(pid) = st.sessions[idx].info.persistent_id.clone() {
                st.persisted_app_volumes
                    .insert((endpoint_id.to_owned(), pid), clamped);
            }
            st.ops.push(OpLog::WriteVolume {
                endpoint: endpoint_id.to_owned(),
                session_id: session_id.to_owned(),
                volume: clamped,
            });
            Ok(())
        }

        fn is_noise_process(&mut self, pid: u32) -> bool {
            let st = self.state.lock().unwrap();
            is_in_excluded_tree(pid, &st.excluded_roots, &st.parent_of)
        }

        fn release_endpoint(&mut self, endpoint_id: &str) {
            let mut st = self.state.lock().unwrap();
            st.subscribed.retain(|(ep, _)| ep != endpoint_id);
            st.released_endpoints.push(endpoint_id.to_owned());
        }

        fn release_session(&mut self, endpoint_id: &str, session_id: &str) {
            let mut st = self.state.lock().unwrap();
            st.subscribed
                .remove(&(endpoint_id.to_owned(), session_id.to_owned()));
        }
    }

    #[derive(Clone)]
    struct SharedRecoveryStore {
        state: Arc<Mutex<SharedFakeState>>,
    }

    impl SharedRecoveryStore {
        fn new(state: Arc<Mutex<SharedFakeState>>) -> Self {
            Self { state }
        }
        fn snapshot(&self) -> Vec<RecoveryEntry> {
            self.state.lock().unwrap().journal.clone()
        }
    }

    impl RecoveryStore for SharedRecoveryStore {
        fn load(&self) -> Vec<RecoveryEntry> {
            self.state.lock().unwrap().journal.clone()
        }

        fn save(&mut self, entries: &[RecoveryEntry]) -> Result<(), String> {
            let mut st = self.state.lock().unwrap();
            if st.fail_journal_saves {
                return Err("Recovery journal unavailable.".to_owned());
            }
            st.journal = entries.to_vec();
            st.ops.push(OpLog::SaveJournal(entries.to_vec()));
            Ok(())
        }

        fn clear(&mut self) {
            let mut st = self.state.lock().unwrap();
            st.journal.clear();
            st.ops.push(OpLog::ClearJournal);
        }
    }

    fn app_session(id: &str, pid: u32, volume: f32, muted: bool) -> SessionInfo {
        SessionInfo {
            id: id.to_owned(),
            persistent_id: Some(format!("app:{id}")),
            pid,
            is_system_sounds: false,
            expired: false,
            volume: Some(volume),
            muted,
        }
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-5,
            "expected {expected}, got {actual}"
        );
    }

    fn sync_worker(handle: &DuckingWorkerHandle<FakeAnnouncedSession>, pct: u8) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        handle.set_duck_percent_async(pct, move |r| {
            let _ = tx.send(r);
        });
        rx.recv_timeout(Duration::from_secs(2))
            .expect("worker reply timed out")
    }

    // ------------------------------------------------------------------
    // Core behavior tests (round 1 preserved)
    // ------------------------------------------------------------------

    #[test]
    fn duck_applies_factors_at_20_and_50_and_zero_does_nothing() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        mixer.add_session("speakers", app_session("music", 501, 0.5, false));

        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(shared), 0);
        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("game"), 0.8);
        assert_close(engine.mixer().volume("music"), 0.5);
        assert_eq!(engine.mixer().write_count(), 0);

        engine.set_duck_percent(20).unwrap();
        assert_close(engine.mixer().volume("game"), 0.64);
        assert_close(engine.mixer().volume("music"), 0.40);

        engine.set_duck_percent(50).unwrap();
        assert_close(engine.mixer().volume("game"), 0.40);
        assert_close(engine.mixer().volume("music"), 0.25);

        engine.set_duck_percent(20).unwrap();
        assert_close(engine.mixer().volume("game"), 0.64);
        assert_close(engine.mixer().volume("music"), 0.40);

        engine.set_duck_percent(0).unwrap();
        assert_close(engine.mixer().volume("game"), 0.8);
        assert_close(engine.mixer().volume("music"), 0.5);
        assert_eq!(engine.ducked.len(), 0);
    }

    #[test]
    fn mute_state_is_preserved_across_duck_and_restore() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("muted-game", 500, 0.4, true));
        mixer.add_session("speakers", app_session("unmuted-music", 501, 0.8, false));

        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(shared), 50);
        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("muted-game"), 0.2);
        assert!(engine.mixer().muted("muted-game"));
        assert_close(engine.mixer().volume("unmuted-music"), 0.4);
        assert!(!engine.mixer().muted("unmuted-music"));

        engine.set_remote_speech(false);
        assert_close(engine.mixer().volume("muted-game"), 0.4);
        assert!(engine.mixer().muted("muted-game"));
        assert_close(engine.mixer().volume("unmuted-music"), 0.8);
        assert!(!engine.mixer().muted("unmuted-music"));
    }

    #[test]
    fn excludes_noise_webview_helpers_system_sounds_and_handles_cycles() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("noise-self", 100, 1.0, false));
        mixer.add_session("speakers", app_session("webview-browser", 200, 1.0, false));
        mixer.add_session("speakers", app_session("webview-audio", 201, 1.0, false));
        mixer.add_session("speakers", app_session("webview-media-grandchild", 202, 1.0, false));
        mixer.add_session("speakers", app_session("noise-probe-helper", 150, 1.0, false));
        mixer.add_session(
            "speakers",
            SessionInfo {
                id: "system-sounds".into(),
                persistent_id: None,
                pid: 4,
                is_system_sounds: true,
                expired: false,
                volume: Some(0.5),
                muted: false,
            },
        );
        mixer.add_session("speakers", app_session("pid-zero", 0, 0.7, false));
        mixer.add_session("speakers", app_session("other-app-webview", 900, 0.8, false));
        mixer.add_session("speakers", app_session("game", 500, 0.6, false));

        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(shared), 50);
        engine.set_remote_speech(true);

        assert_close(engine.mixer().volume("noise-self"), 1.0);
        assert_close(engine.mixer().volume("webview-browser"), 1.0);
        assert_close(engine.mixer().volume("webview-audio"), 1.0);
        assert_close(engine.mixer().volume("webview-media-grandchild"), 1.0);
        assert_close(engine.mixer().volume("noise-probe-helper"), 1.0);
        assert_close(engine.mixer().volume("system-sounds"), 0.5);
        assert_close(engine.mixer().volume("pid-zero"), 0.7);
        assert_close(engine.mixer().volume("other-app-webview"), 0.4);
        assert_close(engine.mixer().volume("game"), 0.3);

        let cyclic = HashMap::from([(10, 11), (11, 10), (12, 12)]);
        assert!(!is_in_excluded_tree(10, &[100], &cyclic));
        assert!(!is_in_excluded_tree(12, &[100], &cyclic));
        assert!(is_in_excluded_tree(0, &[100], &cyclic));
    }

    #[test]
    fn external_change_during_speech_becomes_new_base_and_self_writes_are_ignored() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("music", 501, 0.8, false));

        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(shared), 50);
        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("music"), 0.4);

        let writes_before = engine.mixer().write_count();
        engine.on_volume_changed("speakers", "music", 0.4, false, true);
        assert_close(engine.mixer().volume("music"), 0.4);
        assert_eq!(engine.mixer().write_count(), writes_before);

        engine.mixer_mut().external_set_volume("music", 0.6);
        engine.on_volume_changed("speakers", "music", 0.6, false, false);
        assert_close(engine.mixer().volume("music"), 0.3);

        let writes_after = engine.mixer().write_count();
        engine.on_volume_changed("speakers", "music", 0.3, false, true);
        assert_close(engine.mixer().volume("music"), 0.3);
        assert_eq!(engine.mixer().write_count(), writes_after);

        engine.set_remote_speech(false);
        assert_close(engine.mixer().volume("music"), 0.6);
    }

    #[test]
    fn endpoint_change_restores_old_and_starts_new_from_its_own_volumes() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("speaker-app", 501, 0.8, false));
        mixer.add_session("headphones", app_session("headphone-app", 502, 0.9, false));

        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(Arc::clone(&shared)), 50);
        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("speaker-app"), 0.4);
        assert_close(engine.mixer().volume("headphone-app"), 0.9);

        shared.lock().unwrap().active_endpoint = Some("headphones".into());
        engine.on_endpoint_changed(Some("headphones".into()));
        assert_close(engine.mixer().volume("speaker-app"), 0.8);
        assert_close(engine.mixer().volume("headphone-app"), 0.45);

        shared.lock().unwrap().active_endpoint = None;
        engine.on_endpoint_changed(None);
        assert_close(engine.mixer().volume("headphone-app"), 0.9);
        assert_eq!(engine.ducked.len(), 0);

        shared.lock().unwrap().active_endpoint = Some("speakers".into());
        engine.on_endpoint_changed(Some("speakers".into()));
        assert_close(engine.mixer().volume("speaker-app"), 0.4);

        engine.set_remote_speech(false);
        assert_close(engine.mixer().volume("speaker-app"), 0.8);
        shared.lock().unwrap().active_endpoint = Some("headphones".into());
        engine.on_endpoint_changed(Some("headphones".into()));
        assert_close(engine.mixer().volume("headphone-app"), 0.9);
    }

    #[test]
    fn drop_and_panic_unwind_restore_all_lowered_sessions() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        mixer.add_session("speakers", app_session("music", 501, 0.5, false));
        let store = SharedRecoveryStore::new(Arc::clone(&shared));
        let shared_check = Arc::clone(&shared);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut engine = DuckingEngine::new(mixer, store, 50);
            engine.set_remote_speech(true);
            assert_close(engine.mixer().volume("game"), 0.4);
            assert_close(engine.mixer().volume("music"), 0.25);
            assert_eq!(engine.recovery().snapshot().len(), 2);
            panic!("simulated panic while ducking");
        }));

        assert!(result.is_err());
        let st = shared_check.lock().unwrap();
        assert_close(
            st.sessions.iter().find(|s| s.info.id == "game").unwrap().info.volume.unwrap(),
            0.8,
        );
        assert_close(
            st.sessions.iter().find(|s| s.info.id == "music").unwrap().info.volume.unwrap(),
            0.5,
        );
        assert!(st.journal.is_empty());
    }

    // ------------------------------------------------------------------
    // Round-2 Blocker Tests (Blockers 1 through 11)
    // ------------------------------------------------------------------

    /// A worker ducking one announced session ("game", volume 0.8) at 50 %
    /// while the page reports speech; and its current volume.
    fn f05_ducked_game() -> (DuckingWorkerHandle<FakeAnnouncedSession>, impl Fn() -> f32) {
        let (mixer, shared) = FakeMixer::new("speakers");
        let store = SharedRecoveryStore::new(Arc::clone(&shared));
        let handle = DuckingWorkerHandle::start_with(50, || Ok(()), move |_| Ok(mixer), move || store);
        handle.set_remote_speech_held(true);
        sync_worker(&handle, 50).unwrap();
        handle
            .sender()
            .unwrap()
            .send(WorkerMsg::SessionCreated {
                endpoint_id: "speakers".into(),
                session: FakeAnnouncedSession {
                    endpoint: "speakers".into(),
                    id: "game".into(),
                    persistent_id: Some("app:game".into()),
                    pid: 601,
                    is_system_sounds: false,
                    volume: 0.8,
                    muted: false,
                },
            })
            .unwrap();
        sync_worker(&handle, 50).unwrap();
        let volume = move || {
            shared.lock().unwrap().sessions.iter().find(|s| s.info.id == "game").unwrap().info.volume.unwrap()
        };
        assert_close(volume(), 0.4);
        (handle, volume)
    }

    /// rc.3 F-05: the page's end of speech is held, so a pause between words
    /// keeps other apps lowered; they come back once the hold runs out.
    #[test]
    fn f05_a_pause_in_speech_keeps_other_apps_lowered() {
        let (mut handle, volume) = f05_ducked_game();
        handle.set_remote_speech_held(false);
        sync_worker(&handle, 50).unwrap();
        assert_close(volume(), 0.4);
        handle.set_remote_speech_held(true);
        thread::sleep(SPEECH_RELEASE_HOLD / 2);
        sync_worker(&handle, 50).unwrap();
        assert_close(volume(), 0.4);
        // Speech ends: back up once the hold has run out.
        handle.set_remote_speech_held(false);
        thread::sleep(SPEECH_RELEASE_HOLD + Duration::from_millis(400));
        sync_worker(&handle, 50).unwrap();
        assert_close(volume(), 0.8);
        handle.shutdown();
    }

    /// The immediate path (navigation, deafen, a failed WebView) does not
    /// wait for a hold in progress.
    #[test]
    fn f05_an_immediate_end_overrides_the_hold() {
        let (mut handle, volume) = f05_ducked_game();
        handle.set_remote_speech_held(false);
        handle.set_remote_speech(false);
        sync_worker(&handle, 50).unwrap();
        assert_close(volume(), 0.8);
        handle.shutdown();
    }

    /// Blocker 1: New sessions announced via `OnSessionCreated` may be absent
    /// from `GetSessionEnumerator`. Go through the exact production callback ->
    /// worker queue -> `adopt_announced_session` -> engine path.
    #[test]
    fn blocker_1_callback_session_missing_from_snapshot_is_ducked_and_restored() {
        let (mixer, shared) = FakeMixer::new("speakers");
        let store = SharedRecoveryStore::new(Arc::clone(&shared));
        let mut handle = DuckingWorkerHandle::start_with(
            50,
            || Ok(()),
            move |_| Ok(mixer),
            move || store,
        );
        assert!(handle.is_available());

        handle.set_remote_speech(true);
        // Wait for speech(true) to process.
        sync_worker(&handle, 50).unwrap();

        // Dispatch callback with a writable session that is NOT in the enumerator snapshot.
        let tx = handle.sender().unwrap();
        tx.send(WorkerMsg::SessionCreated {
            endpoint_id: "speakers".into(),
            session: FakeAnnouncedSession {
                endpoint: "speakers".into(),
                id: "late-game".into(),
                persistent_id: Some("app:late-game".into()),
                pid: 600,
                is_system_sounds: false,
                volume: 0.8,
                muted: false,
            },
        })
        .unwrap();
        sync_worker(&handle, 50).unwrap();

        assert_close(
            shared
                .lock()
                .unwrap()
                .sessions
                .iter()
                .find(|s| s.info.id == "late-game")
                .unwrap()
                .info
                .volume
                .unwrap(),
            0.4,
        );

        handle.set_remote_speech(false);
        sync_worker(&handle, 50).unwrap();

        assert_close(
            shared
                .lock()
                .unwrap()
                .sessions
                .iter()
                .find(|s| s.info.id == "late-game")
                .unwrap()
                .info
                .volume
                .unwrap(),
            0.8,
        );
        handle.shutdown();
    }

    /// Blocker 2: A mute-only `OnSimpleVolumeChanged` event delivers the
    /// unchanged attenuated scalar (0.4); it must NOT rebase 0.4 -> 0.2.
    #[test]
    fn blocker_2_mute_only_event_does_not_change_base() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(shared), 50);

        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("game"), 0.4);

        let writes_before = engine.mixer().write_count();
        engine.mixer_mut().external_set_mute("game", true);
        engine.on_volume_changed("speakers", "game", 0.4, true, false);

        assert_close(engine.mixer().volume("game"), 0.4);
        assert_eq!(engine.mixer().write_count(), writes_before);

        engine.set_remote_speech(false);
        assert_close(engine.mixer().volume("game"), 0.8);
        assert!(engine.mixer().muted("game"));
    }

    /// Blocker 3: Restore racing an external volume edit preserves the user's
    /// edit in BOTH orderings (live edit before restore read, AND concurrent
    /// edit between restore read and write with late callback delivery).
    #[test]
    fn blocker_3_restore_preserves_external_edit_across_orderings_and_triggers() {
        // Ordering A: live slider changes to 0.3 before speech-off / endpoint-change / shutdown,
        // callback delivered AFTER restore.
        for trigger in ["speech_off", "endpoint_change", "shutdown"] {
            let (mut mixer, shared) = FakeMixer::new("speakers");
            mixer.add_session("speakers", app_session("game", 500, 0.8, false));
            let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(Arc::clone(&shared)), 50);

            engine.set_remote_speech(true);
            assert_close(engine.mixer().volume("game"), 0.4);

            // External edit happens in Windows mixer; callback held in flight.
            engine.mixer_mut().external_set_volume("game", 0.3);

            match trigger {
                "speech_off" => engine.set_remote_speech(false),
                "endpoint_change" => {
                    shared.lock().unwrap().active_endpoint = Some("headphones".into());
                    engine.on_endpoint_changed(Some("headphones".into()));
                }
                "shutdown" => engine.shutdown(),
                _ => unreachable!(),
            }
            // Late callback arrives after restore.
            engine.on_volume_changed("speakers", "game", 0.3, false, false);
            assert_close(engine.mixer().volume("game"), 0.3);
        }

        // Ordering B: restore writes 0.8 first (simulating a user edit to 0.3
        // landing between restore's get_volume and set_volume), then the user's
        // 0.3 callback arrives BEFORE our 0.8 from_self echo -> reconciled to 0.3!
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(shared), 50);
        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("game"), 0.4);
        engine.set_remote_speech(false);
        assert_close(engine.mixer().volume("game"), 0.8);
        // Late external 0.3 callback arrives ahead of restore's from_self echo.
        engine.on_volume_changed("speakers", "game", 0.3, false, false);
        assert_close(engine.mixer().volume("game"), 0.3);
    }

    /// Blocker 4: Failed restores and failed enumerations preserve pending
    /// entries and the journal, and retry cleanly when access returns (both
    /// during normal operation and startup recovery).
    #[test]
    fn blocker_4_failed_restore_and_enumeration_remain_recoverable_and_retry() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        let store = SharedRecoveryStore::new(Arc::clone(&shared));
        let mut engine = DuckingEngine::new(mixer, store.clone(), 50);

        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("game"), 0.4);

        // Transient enumeration failure during speech must NOT prune tracked sessions.
        shared.lock().unwrap().fail_next_enum = true;
        engine.on_sessions_changed("speakers");
        assert_eq!(engine.ducked.len(), 1);

        // One-shot write failure on restore: journal MUST survive!
        shared.lock().unwrap().sessions[0].fail_next_write = true;
        engine.set_remote_speech(false);
        assert_close(engine.mixer().volume("game"), 0.4);
        assert_eq!(engine.pending_restore_count(), 1);
        assert!(
            store
                .snapshot()
                .iter()
                .any(|e| e.session_id == "game" && (e.base_volume - 0.8).abs() < 1e-5)
        );

        // Retry once write succeeds: restores 0.8 and clears journal!
        engine.retry_pending_restores();
        assert_close(engine.mixer().volume("game"), 0.8);
        assert_eq!(engine.pending_restore_count(), 0);
        assert!(store.snapshot().is_empty());

        // Startup recovery with failed enumeration preserves journal, then succeeds on retry.
        let (mut mixer2, shared2) = FakeMixer::new("speakers");
        mixer2.add_session("speakers", app_session("game", 500, 0.4, false));
        shared2.lock().unwrap().journal = vec![RecoveryEntry {
            endpoint_id: "speakers".into(),
            session_id: "game".into(),
            persistent_id: Some("app:game".into()),
            base_volume: 0.8,
            applied_volume: 0.4,
            previous_applied_volume: None,
            excluded_sibling_ids: Vec::new(),
        }];
        shared2.lock().unwrap().fail_next_enum = true;
        let store2 = SharedRecoveryStore::new(Arc::clone(&shared2));
        let mut engine2 = DuckingEngine::new(mixer2, store2.clone(), 50);
        engine2.recover_previous_crash();
        assert_close(engine2.mixer().volume("game"), 0.4);
        assert_eq!(store2.snapshot().len(), 1);

        engine2.retry_pending_restores();
        assert_close(engine2.mixer().volume("game"), 0.8);
        assert!(store2.snapshot().is_empty());
    }

    /// Blocker 5: Write-ahead journal is saved durably BEFORE every attenuation
    /// write; journal failure causes zero mixer writes; a target change
    /// (20% -> 50%) is recoverable at BOTH pre-write and post-write boundaries.
    #[test]
    fn blocker_5_write_ahead_journal_precedes_writes_and_handles_all_boundaries() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(Arc::clone(&shared)), 20);
        engine.set_remote_speech(true);

        // Verify SaveJournal(base=0.8, applied=0.64) strictly preceded WriteVolume(0.64).
        {
            let st = shared.lock().unwrap();
            let save_idx = st
                .ops
                .iter()
                .position(|op| {
                    matches!(
                        op,
                        OpLog::SaveJournal(entries)
                            if entries.iter().any(|e| e.session_id == "game"
                                && (e.base_volume - 0.8).abs() < 1e-5
                                && (e.applied_volume - 0.64).abs() < 1e-5)
                    )
                })
                .expect("journal save must be logged");
            let write_idx = st
                .ops
                .iter()
                .position(|op| {
                    matches!(
                        op,
                        OpLog::WriteVolume { session_id, volume, .. }
                            if session_id == "game" && (*volume - 0.64).abs() < 1e-5
                    )
                })
                .expect("volume write must be logged");
            assert!(save_idx < write_idx, "journal save must precede mixer write");
        }

        // Now transition 20% -> 50% and capture the pre-write WAL snapshot.
        engine.set_duck_percent(50).unwrap();
        let pre_write_wal = {
            let st = shared.lock().unwrap();
            st.ops
                .iter()
                .find_map(|op| match op {
                    OpLog::SaveJournal(entries)
                        if entries.iter().any(|e| {
                            e.session_id == "game"
                                && (e.applied_volume - 0.4).abs() < 1e-5
                                && e.previous_applied_volume
                                    .is_some_and(|p| (p - 0.64).abs() < 1e-5)
                        }) =>
                    {
                        Some(entries.clone())
                    }
                    _ => None,
                })
                .expect("pre-write WAL must record both previous (0.64) and target (0.40)")
        };

        // Simulate hard kill at BOTH boundaries of the 20% -> 50% transition:
        for live_at_crash in [0.64f32, 0.40f32] {
            let (mut crash_mixer, crash_shared) = FakeMixer::new("speakers");
            crash_mixer.add_session("speakers", app_session("game", 500, live_at_crash, false));
            crash_shared.lock().unwrap().journal = pre_write_wal.clone();
            let mut recovered =
                DuckingEngine::new(crash_mixer, SharedRecoveryStore::new(crash_shared), 50);
            recovered.recover_previous_crash();
            assert_close(recovered.mixer().volume("game"), 0.8);
        }

        // Unavailable journal store -> ZERO mixer writes!
        let (mut unavail_mixer, unavail_shared) = FakeMixer::new("speakers");
        unavail_mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        unavail_shared.lock().unwrap().fail_journal_saves = true;
        let mut unavail_engine = DuckingEngine::new(
            unavail_mixer,
            SharedRecoveryStore::new(Arc::clone(&unavail_shared)),
            50,
        );
        unavail_engine.set_remote_speech(true);
        assert_eq!(unavail_engine.mixer().write_count(), 0);
        assert_close(unavail_engine.mixer().volume("game"), 0.8);
    }

    /// Blocker 6: Recovery must not override a small manual slider edit (0.40 -> 0.41).
    #[test]
    fn blocker_6_recovery_does_not_override_small_manual_edit() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.41, false));
        shared.lock().unwrap().journal = vec![RecoveryEntry {
            endpoint_id: "speakers".into(),
            session_id: "game".into(),
            persistent_id: Some("app:game".into()),
            base_volume: 0.8,
            applied_volume: 0.4,
            previous_applied_volume: None,
            excluded_sibling_ids: Vec::new(),
        }];
        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(shared), 50);
        engine.recover_previous_crash();
        assert_close(engine.mixer().volume("game"), 0.41);
        assert_eq!(engine.mixer().write_count(), 0);
    }

    /// Blocker 7: `set_duck_percent_async` stays pending until the worker
    /// actually applies and acknowledges, and rejects when the worker closes.
    #[test]
    fn blocker_7_worker_ack_waits_for_apply_and_rejects_stopped_worker() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        let gate = PauseGate::new();
        mixer.write_gate = Some(gate.clone());
        let store = SharedRecoveryStore::new(Arc::clone(&shared));

        let mut handle = DuckingWorkerHandle::start_with(
            50,
            || Ok(()),
            move |_| Ok(mixer),
            move || store,
        );
        handle.set_remote_speech(true);
        sync_worker(&handle, 50).unwrap();
        assert_close(
            shared.lock().unwrap().sessions[0].info.volume.unwrap(),
            0.4,
        );

        // Pause the worker before its restore write and issue 50 -> Off.
        gate.pause();
        let (ack_tx, ack_rx) = mpsc::channel();
        handle.set_duck_percent_async(0, move |res| {
            let _ = ack_tx.send(res);
        });

        // Reply MUST remain pending while the worker has not yet applied Off.
        assert!(matches!(
            ack_rx.recv_timeout(Duration::from_millis(80)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));

        // Resume worker: now restore runs and reply resolves Ok(()).
        gate.resume();
        assert_eq!(
            ack_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Ok(())
        );
        assert_close(
            shared.lock().unwrap().sessions[0].info.volume.unwrap(),
            0.8,
        );

        // Close worker: subsequent duckPercent write MUST reject.
        handle.shutdown();
        let (refused_tx, refused_rx) = mpsc::channel();
        handle.set_duck_percent_async(20, move |res| {
            let _ = refused_tx.send(res);
        });
        assert!(
            refused_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .is_err()
        );
    }

    /// Blocker 8: Expired sessions restore persisted per-app volume through the
    /// kept control handle, AND disconnected sessions restore when the same app
    /// reopens under a new instance ID (while ignoring unrelated apps).
    #[test]
    fn blocker_8_expired_and_disconnected_sessions_restore_persisted_app_volume() {
        // Case A: Ordinary expiry while control handle is still writable.
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game#1", 500, 0.8, false));
        shared.lock().unwrap().sessions[0].info.persistent_id = Some("app:game".into());

        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(Arc::clone(&shared)), 50);
        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("game#1"), 0.4);

        // Stream expires while control handle remains writable.
        shared.lock().unwrap().sessions[0].info.expired = true;
        engine.on_session_expired("speakers", "game#1");

        // Speech ends -> restores persisted volume via kept control handle!
        engine.set_remote_speech(false);
        assert_close(
            *shared
                .lock()
                .unwrap()
                .persisted_app_volumes
                .get(&("speakers".into(), "app:game".into()))
                .unwrap(),
            0.8,
        );

        // Reopen under new instance ID inheriting persisted volume -> 0.8!
        let inherited = *shared
            .lock()
            .unwrap()
            .persisted_app_volumes
            .get(&("speakers".into(), "app:game".into()))
            .unwrap();
        let mut reopened = app_session("game#2", 505, inherited, false);
        reopened.persistent_id = Some("app:game".into());
        engine.mixer_mut().add_session("speakers", reopened.clone());
        engine.on_session_created("speakers", reopened);
        assert_close(engine.mixer().volume("game#2"), 0.8);

        // Case B: Disconnected handle (unwritable) -> pending restore reconciles
        // when the same app reopens, and does NOT touch an unrelated app.
        let (mut mixer2, shared2) = FakeMixer::new("speakers");
        let mut g1 = app_session("game#1", 500, 0.8, false);
        g1.persistent_id = Some("app:game".into());
        mixer2.add_session("speakers", g1);
        let mut engine2 = DuckingEngine::new(mixer2, SharedRecoveryStore::new(Arc::clone(&shared2)), 50);

        engine2.set_remote_speech(true);
        assert_close(engine2.mixer().volume("game#1"), 0.4);
        shared2.lock().unwrap().sessions[0].handle_writable = false;
        engine2.on_session_disconnected("speakers", "game#1");
        engine2.set_remote_speech(false);
        assert_eq!(engine2.pending_restore_count(), 1);

        // Unrelated app opens at 0.4 -> must NOT be altered!
        let mut other = app_session("other#1", 700, 0.4, false);
        other.persistent_id = Some("app:other".into());
        engine2.mixer_mut().add_session("speakers", other.clone());
        engine2.on_session_created("speakers", other);
        assert_close(engine2.mixer().volume("other#1"), 0.4);

        // Same game reopens under new instance ID inheriting persisted 0.4 -> restored to 0.8!
        let mut g2 = app_session("game#2", 509, 0.4, false);
        g2.persistent_id = Some("app:game".into());
        engine2.mixer_mut().add_session("speakers", g2.clone());
        engine2.on_session_created("speakers", g2);
        assert_close(engine2.mixer().volume("game#2"), 0.8);
        assert_eq!(engine2.pending_restore_count(), 0);
    }

    /// Blocker 9: Failed volume read never invents 1.0, and subscribing happens
    /// BEFORE reading the initial volume so an interleaved edit is not lost.
    #[test]
    fn blocker_9_failed_read_skips_and_subscribe_precedes_read() {
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.3, false));
        shared.lock().unwrap().sessions[0].fail_next_read = true;
        let mut engine = DuckingEngine::new(mixer, SharedRecoveryStore::new(Arc::clone(&shared)), 50);

        // First read fails: zero writes, real volume remains 0.3 (NOT overwritten with 0.5 / 1.0!).
        engine.set_remote_speech(true);
        assert_eq!(engine.mixer().write_count(), 0);
        assert_close(engine.mixer().volume("game"), 0.3);

        // Next refresh succeeds with real 0.3 -> ducks to 0.15, restores to 0.3.
        engine.on_sessions_changed("speakers");
        assert_close(engine.mixer().volume("game"), 0.15);
        engine.set_remote_speech(false);
        assert_close(engine.mixer().volume("game"), 0.3);

        // Interleaving: verify Subscribe precedes ReadVolume and an edit between
        // subscribe and read is observed as the base!
        let (mut mixer2, shared2) = FakeMixer::new("speakers");
        mixer2.add_session("speakers", app_session("game", 500, 0.3, false));
        shared2
            .lock()
            .unwrap()
            .inject_edit_after_subscribe
            .insert("game".into(), 0.6);
        let mut engine2 = DuckingEngine::new(mixer2, SharedRecoveryStore::new(Arc::clone(&shared2)), 50);
        engine2.set_remote_speech(true);

        {
            let st = shared2.lock().unwrap();
            let sub_idx = st
                .ops
                .iter()
                .position(|op| matches!(op, OpLog::Subscribe { session_id } if session_id == "game"))
                .expect("subscribe logged");
            let read_idx = st
                .ops
                .iter()
                .position(|op| matches!(op, OpLog::ReadVolume { session_id, .. } if session_id == "game"))
                .expect("read logged");
            assert!(sub_idx < read_idx, "subscribe must precede initial volume read");
        }
        assert_close(engine2.mixer().volume("game"), 0.3); // 50% of interleaved 0.6
        engine2.set_remote_speech(false);
        assert_close(engine2.mixer().volume("game"), 0.6);
    }

    /// Blocker 10: Recoverable WebView2 process failures (GPU, subframe, utility)
    /// keep ducking active; browser / main renderer failures restore immediately.
    #[test]
    fn blocker_10_webview_failure_classification_preserves_ducking_on_gpu_restart() {
        assert!(!WebViewFailureKind::GpuProcessExited.clears_remote_speech());
        assert!(!WebViewFailureKind::FrameRenderProcessExited.clears_remote_speech());
        assert!(!WebViewFailureKind::UtilityProcessExited.clears_remote_speech());
        assert!(!WebViewFailureKind::SandboxHelperProcessExited.clears_remote_speech());
        assert!(WebViewFailureKind::BrowserProcessExited.clears_remote_speech());
        assert!(WebViewFailureKind::RenderProcessExited.clears_remote_speech());
        assert!(WebViewFailureKind::RenderProcessUnresponsive.clears_remote_speech());
    }

    /// Blocker 11: Failed COM MTA init prevents mixer construction and reports
    /// `is_available() == false`; successful init invokes mixer and cleans up
    /// apartment guard on shutdown.
    #[test]
    fn blocker_11_worker_disables_ducking_when_apartment_init_fails() {
        let factory_calls = Arc::new(AtomicUsize::new(0));
        let factory_calls_clone = Arc::clone(&factory_calls);
        let (_, shared) = FakeMixer::new("speakers");
        let store = SharedRecoveryStore::new(shared);

        let handle = DuckingWorkerHandle::<FakeAnnouncedSession>::start_with(
            50,
            || Err::<(), ()>(()),
            move |_| {
                factory_calls_clone.fetch_add(1, Ordering::SeqCst);
                let (m, _) = FakeMixer::new("speakers");
                Ok(m)
            },
            move || store,
        );
        assert!(!handle.is_available());
        assert_eq!(factory_calls.load(Ordering::SeqCst), 0);

        // Verify apartment guard is dropped (uninitialized) on normal shutdown.
        let uninit_called = Arc::new(AtomicBool::new(false));
        let uninit_clone = Arc::clone(&uninit_called);
        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let (mixer2, shared2) = FakeMixer::new("speakers");
        let store2 = SharedRecoveryStore::new(shared2);
        let mut ok_handle = DuckingWorkerHandle::start_with(
            50,
            move || Ok(Guard(uninit_clone)),
            move |_| Ok(mixer2),
            move || store2,
        );
        assert!(ok_handle.is_available());
        ok_handle.shutdown();
        assert!(uninit_called.load(Ordering::SeqCst));
    }

    // ------------------------------------------------------------------
    // Round-3 Final Fix Tests (Fixes C, D, E, F, G)
    // ------------------------------------------------------------------

    /// Fix C: Every queued COM control (including a `SessionCreated` queued
    /// AFTER `Shutdown` while the worker is blocked) and the mixer MUST drop
    /// strictly BEFORE the apartment guard runs `CoUninitialize`.
    #[test]
    fn r3_c_queued_com_controls_and_mixer_drop_before_apartment_exit() {
        struct DropRecorder {
            label: &'static str,
            log: Arc<Mutex<Vec<&'static str>>>,
        }
        impl Drop for DropRecorder {
            fn drop(&mut self) {
                self.log.lock().unwrap().push(self.label);
            }
        }

        struct RecordingMixer {
            gate: PauseGate,
            _drop_guard: DropRecorder,
        }
        impl SessionMixer for RecordingMixer {
            type AnnouncedSession = DropRecorder;
            fn active_endpoint(&mut self) -> Option<String> {
                Some("speakers".into())
            }
            fn sessions(&mut self, _: &str) -> Result<Vec<SessionInfo>, MixerError> {
                self.gate.wait_if_paused();
                Ok(Vec::new())
            }
            fn adopt_announced_session(
                &mut self,
                _: &str,
                _: DropRecorder,
            ) -> Result<Option<SessionInfo>, MixerError> {
                Ok(None)
            }
            fn get_volume(&mut self, _: &str, _: &str) -> Result<f32, MixerError> {
                Err(MixerError::Unavailable)
            }
            fn set_volume(&mut self, _: &str, _: &str, _: f32) -> Result<(), MixerError> {
                Ok(())
            }
            fn is_noise_process(&mut self, _: u32) -> bool {
                false
            }
        }
        struct EmptyStore;
        impl RecoveryStore for EmptyStore {
            fn load(&self) -> Vec<RecoveryEntry> { Vec::new() }
            fn save(&mut self, _: &[RecoveryEntry]) -> Result<(), String> { Ok(()) }
            fn clear(&mut self) {}
        }

        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let gate = PauseGate::new();
        let gate_worker = gate.clone();
        let log_apt = Arc::clone(&log);
        let log_mixer = Arc::clone(&log);

        let mut handle = DuckingWorkerHandle::<DropRecorder>::start_with(
            50,
            move || {
                Ok(DropRecorder {
                    label: "apartment_exited",
                    log: log_apt,
                })
            },
            move |_| {
                Ok(RecordingMixer {
                    gate: gate_worker,
                    _drop_guard: DropRecorder {
                        label: "mixer_dropped",
                        log: log_mixer,
                    },
                })
            },
            || EmptyStore,
        );
        assert!(handle.is_available());

        // Block the worker inside `sessions()`, then enqueue Shutdown FOLLOWED BY
        // a SessionCreated carrying a COM control recorder.
        gate.pause();
        handle.set_remote_speech(true);
        let tx = handle.sender().unwrap();
        tx.send(WorkerMsg::Shutdown).unwrap();
        tx.send(WorkerMsg::SessionCreated {
            endpoint_id: "speakers".into(),
            session: DropRecorder {
                label: "control_dropped",
                log: Arc::clone(&log),
            },
        })
        .unwrap();
        drop(tx);

        gate.resume();
        handle.shutdown();

        let events = log.lock().unwrap().clone();
        let ctrl_idx = events
            .iter()
            .position(|e| *e == "control_dropped")
            .expect("queued control must drop");
        let mixer_idx = events
            .iter()
            .position(|e| *e == "mixer_dropped")
            .expect("mixer must drop");
        let apt_idx = events
            .iter()
            .position(|e| *e == "apartment_exited")
            .expect("apartment must exit");
        assert!(
            ctrl_idx < apt_idx,
            "queued COM control dropped AFTER apartment exit: {events:?}"
        );
        assert!(
            mixer_idx < apt_idx,
            "mixer dropped AFTER apartment exit: {events:?}"
        );
    }

    /// Fix D: A callback-only session (absent from enumeration snapshot) MUST
    /// receive percentage updates (50% -> 20% = 0.64) before `setPrefs` resolves.
    #[test]
    fn r3_d_callback_only_session_receives_percent_updates() {
        let (mixer, shared) = FakeMixer::new("speakers");
        let store = SharedRecoveryStore::new(Arc::clone(&shared));
        let mut handle = DuckingWorkerHandle::start_with(
            50,
            || Ok(()),
            move |_| Ok(mixer),
            move || store,
        );

        handle.set_remote_speech(true);
        handle.flush_for_test();

        let tx = handle.sender().unwrap();
        tx.send(WorkerMsg::SessionCreated {
            endpoint_id: "speakers".into(),
            session: FakeAnnouncedSession {
                endpoint: "speakers".into(),
                id: "callback-game".into(),
                persistent_id: Some("app:callback-game".into()),
                pid: 601,
                is_system_sounds: false,
                volume: 0.80,
                muted: false,
            },
        })
        .unwrap();
        handle.flush_for_test();
        let v1 = shared.lock().unwrap().sessions[0].info.volume.unwrap();
        assert_close(v1, 0.40);

        // Switch 50% -> 20%: MUST read 0.64 before/at ack resolution!
        sync_worker(&handle, 20).unwrap();
        let v2 = shared.lock().unwrap().sessions[0].info.volume.unwrap();
        assert_close(v2, 0.64);

        handle.set_remote_speech(false);
        handle.flush_for_test();
        let v3 = shared.lock().unwrap().sessions[0].info.volume.unwrap();
        assert_close(v3, 0.80);
        handle.shutdown();
    }

    /// Fix E: Off reports Err when restore fails (pref stays at 50, journal kept),
    /// and a partial multi-session percent update reports Err and rolls back the
    /// already-moved session.
    #[test]
    fn r3_e_failed_restore_or_partial_multi_session_write_rejects_and_rolls_back() {
        // Subcase 1: 50% -> Off with a failing restore write MUST return Err
        // and leave duck_percent at 50 (with journal intact for retry).
        let (mut mixer, shared) = FakeMixer::new("speakers");
        mixer.add_session("speakers", app_session("game", 500, 0.8, false));
        let store = SharedRecoveryStore::new(Arc::clone(&shared));
        let mut engine = DuckingEngine::new(mixer, store.clone(), 50);

        engine.set_remote_speech(true);
        assert_close(engine.mixer().volume("game"), 0.4);
        shared.lock().unwrap().sessions[0].fail_next_write = true;
        assert!(engine.set_duck_percent(0).is_err());
        assert_eq!(engine.duck_percent(), 50);
        assert_close(engine.mixer().volume("game"), 0.4);
        assert!(!store.snapshot().is_empty());

        // Subsequent Off succeeds once write works again.
        engine.set_duck_percent(0).unwrap();
        assert_eq!(engine.duck_percent(), 0);
        assert_close(engine.mixer().volume("game"), 0.8);
        assert!(store.snapshot().is_empty());

        // Subcase 2: Multi-session 20% -> 50% where session 1 writes 0.40 and
        // session 2 fails -> returns Err, pref stays 20%, session 1 rolled back to 0.64!
        let (mut mixer2, shared2) = FakeMixer::new("speakers");
        mixer2.add_session("speakers", app_session("game", 500, 0.8, false));
        mixer2.add_session("speakers", app_session("music", 501, 1.0, false));
        let mut engine2 = DuckingEngine::new(mixer2, SharedRecoveryStore::new(Arc::clone(&shared2)), 20);
        engine2.set_remote_speech(true);
        assert_close(engine2.mixer().volume("game"), 0.64);
        assert_close(engine2.mixer().volume("music"), 0.80);

        shared2.lock().unwrap().sessions[1].fail_next_write = true;
        assert!(engine2.set_duck_percent(50).is_err());
        assert_eq!(engine2.duck_percent(), 20);
        assert_close(engine2.mixer().volume("game"), 0.64);
        assert_close(engine2.mixer().volume("music"), 0.80);
    }

    /// Fix F: Covers all three cases Sol reproduced + idle worker retry timer:
    /// 1) absent app at startup keeps journal record and restores on reopen;
    /// 2) failed replacement write on reopen during speech keeps pending record;
    /// 3) expired app reopening during speech inherits original base (0.80), not 0.40;
    /// 4) idle worker timer automatically retries pending restores without extra messages.
    #[test]
    fn r3_f_recovery_records_survive_absent_startup_failed_reopen_and_reopen_during_speech() {
        // Case 1: App absent at startup -> record MUST survive and restore when app reopens!
        let (mixer1, shared1) = FakeMixer::new("speakers");
        shared1.lock().unwrap().journal = vec![RecoveryEntry {
            endpoint_id: "speakers".into(),
            session_id: "game#old".into(),
            persistent_id: Some("app:game".into()),
            base_volume: 0.80,
            applied_volume: 0.40,
            previous_applied_volume: None,
            excluded_sibling_ids: Vec::new(),
        }];
        let store1 = SharedRecoveryStore::new(Arc::clone(&shared1));
        let mut engine1 = DuckingEngine::new(mixer1, store1.clone(), 50);
        engine1.recover_previous_crash();
        assert_eq!(engine1.pending_restore_count(), 1);
        assert_eq!(store1.snapshot().len(), 1);

        // App reopens later at Windows-persisted 0.40 -> restored to 0.80!
        let mut reopened = app_session("game#new", 600, 0.40, false);
        reopened.persistent_id = Some("app:game".into());
        engine1.mixer_mut().add_session("speakers", reopened.clone());
        engine1.on_session_created("speakers", reopened);
        assert_close(engine1.mixer().volume("game#new"), 0.80);
        assert_eq!(engine1.pending_restore_count(), 0);
        assert!(store1.snapshot().is_empty());

        // Case 2: Reopen during speech with failed replacement write MUST NOT
        // consume the pending restore or wipe the journal!
        let (mut mixer2, shared2) = FakeMixer::new("speakers");
        let mut g1 = app_session("game#1", 500, 0.80, false);
        g1.persistent_id = Some("app:game".into());
        mixer2.add_session("speakers", g1);
        let store2 = SharedRecoveryStore::new(Arc::clone(&shared2));
        let mut engine2 = DuckingEngine::new(mixer2, store2.clone(), 50);
        engine2.set_remote_speech(true);
        assert_close(engine2.mixer().volume("game#1"), 0.40);
        {
            let mut st = shared2.lock().unwrap();
            st.sessions[0].handle_writable = false;
            st.sessions[0].in_snapshot = false;
        }
        engine2.on_session_disconnected("speakers", "game#1");
        assert_eq!(engine2.pending_restore_count(), 1);

        // Switch to 20% while game#1 is disconnected, then game#2 reopens at 0.40
        // with a failing write -> pending restore & journal MUST survive!
        engine2.set_duck_percent(20).unwrap();
        let mut g2 = app_session("game#2", 505, 0.40, false);
        g2.persistent_id = Some("app:game".into());
        engine2.mixer_mut().add_session("speakers", g2.clone());
        shared2.lock().unwrap().sessions[1].fail_next_write = true;
        engine2.on_session_created("speakers", g2);
        assert_eq!(engine2.pending_restore_count(), 1);
        assert!(
            store2
                .snapshot()
                .iter()
                .any(|e| (e.base_volume - 0.80).abs() < 1e-5)
        );
        // Once speech stops and retry runs, game#2 restores to original base 0.80!
        engine2.set_remote_speech(false);
        engine2.retry_pending_restores();
        assert_close(engine2.mixer().volume("game#2"), 0.80);
        assert!(store2.snapshot().is_empty());

        // Case 3: Expired app reopening during speech inherits original base 0.80
        // (NOT double-ducked 0.40 -> 0.20, and restores to 0.80 on silence!).
        let (mut mixer3, shared3) = FakeMixer::new("speakers");
        let mut e1 = app_session("game#1", 500, 0.80, false);
        e1.persistent_id = Some("app:game".into());
        mixer3.add_session("speakers", e1);
        let mut engine3 = DuckingEngine::new(mixer3, SharedRecoveryStore::new(Arc::clone(&shared3)), 50);
        engine3.set_remote_speech(true);
        assert_close(engine3.mixer().volume("game#1"), 0.40);
        shared3.lock().unwrap().sessions[0].info.expired = true;
        engine3.on_session_expired("speakers", "game#1");

        let mut e2 = app_session("game#2", 510, 0.40, false);
        e2.persistent_id = Some("app:game".into());
        engine3.mixer_mut().add_session("speakers", e2.clone());
        engine3.on_session_created("speakers", e2);
        assert_close(engine3.mixer().volume("game#2"), 0.40);
        engine3.set_remote_speech(false);
        assert_close(engine3.mixer().volume("game#2"), 0.80);

        // Case 4: Production idle retry timer automatically restores a pending
        // session without any further messages!
        let (mut mixer4, shared4) = FakeMixer::new("speakers");
        mixer4.add_session("speakers", app_session("game", 500, 0.80, false));
        let store4 = SharedRecoveryStore::new(Arc::clone(&shared4));
        let mut worker = DuckingWorkerHandle::start_with_retry_interval(
            50,
            Duration::from_millis(20),
            || Ok(()),
            move |_| Ok(mixer4),
            move || store4,
        );
        worker.set_remote_speech(true);
        worker.flush_for_test();
        let w1 = shared4.lock().unwrap().sessions[0].info.volume.unwrap();
        assert_close(w1, 0.40);

        shared4.lock().unwrap().sessions[0].fail_next_write = true;
        worker.set_remote_speech(false);
        worker.flush_for_test();
        // The restore write was attempted and failed (the fault is consumed).
        // Whether the 20 ms idle timer has already retried by the time this
        // thread looks is scheduling, so the lowered volume is not asserted
        // here: under a loaded parallel run the retry could win that race.
        assert!(!shared4.lock().unwrap().sessions[0].fail_next_write);

        // Do NOT send any retry message; wait for the worker's idle timer to fire.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            let cur = shared4.lock().unwrap().sessions[0].info.volume.unwrap();
            if (cur - 0.80).abs() < 1e-5 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        let w3 = shared4.lock().unwrap().sessions[0].info.volume.unwrap();
        assert_close(w3, 0.80);
        let journal_empty = shared4.lock().unwrap().journal.is_empty();
        assert!(journal_empty);
        worker.shutdown();
    }

    /// Fix G: Recovery never raises an independent sibling instance sharing
    /// `GetSessionIdentifier`, never guesses when multiple live instances match,
    /// restores only when unambiguous, and drops the record once no instance
    /// carries our applied value.
    #[test]
    fn r3_g_recovery_never_raises_sibling_or_guesses_when_ambiguous() {
        // Subcase 1: Pre-existing sibling B at user-set 0.40 alongside instance A
        // (0.80 -> 0.40). A disconnects; retry MUST leave sibling B at 0.40!
        let (mut mixer1, shared1) = FakeMixer::new("speakers");
        let mut inst_a = app_session("app#a", 500, 0.80, false);
        inst_a.persistent_id = Some("app:chrome".into());
        let mut inst_b = app_session("app#b", 501, 0.80, false);
        inst_b.persistent_id = Some("app:chrome".into());
        mixer1.add_session("speakers", inst_a);
        mixer1.add_session("speakers", inst_b);
        let mut engine1 = DuckingEngine::new(mixer1, SharedRecoveryStore::new(Arc::clone(&shared1)), 50);

        engine1.set_remote_speech(true);
        assert_close(engine1.mixer().volume("app#a"), 0.40);
        assert_close(engine1.mixer().volume("app#b"), 0.40);

        // Disconnect A while sibling B is alive, then end speech and have user
        // set sibling B independently to 0.40.
        shared1.lock().unwrap().sessions[0].handle_writable = false;
        shared1.lock().unwrap().sessions[0].in_snapshot = false;
        engine1.on_session_disconnected("speakers", "app#a");
        engine1.set_remote_speech(false);
        assert_close(engine1.mixer().volume("app#b"), 0.80);

        // User independently drags sibling B to 0.40; retry MUST NOT raise B to 0.80!
        engine1.mixer_mut().external_set_volume("app#b", 0.40);
        let writes_before = engine1.mixer().write_count();
        engine1.retry_pending_restores();
        assert_close(engine1.mixer().volume("app#b"), 0.40);
        assert_eq!(engine1.mixer().write_count(), writes_before);

        // Subcase 2: Ambiguous startup recovery with two live instances both at
        // 0.40 sharing the same persistent_id -> write NOTHING (never raise both!).
        let (mut mixer2, shared2) = FakeMixer::new("speakers");
        let mut s1 = app_session("app#1", 600, 0.40, false);
        s1.persistent_id = Some("app:chrome".into());
        let mut s2 = app_session("app#2", 601, 0.40, false);
        s2.persistent_id = Some("app:chrome".into());
        mixer2.add_session("speakers", s1);
        mixer2.add_session("speakers", s2);
        shared2.lock().unwrap().journal = vec![RecoveryEntry {
            endpoint_id: "speakers".into(),
            session_id: "app#old".into(),
            persistent_id: Some("app:chrome".into()),
            base_volume: 0.80,
            applied_volume: 0.40,
            previous_applied_volume: None,
            excluded_sibling_ids: Vec::new(),
        }];
        let mut engine2 = DuckingEngine::new(mixer2, SharedRecoveryStore::new(Arc::clone(&shared2)), 50);
        engine2.recover_previous_crash();
        assert_eq!(engine2.mixer().write_count(), 0);
        assert_close(engine2.mixer().volume("app#1"), 0.40);
        assert_close(engine2.mixer().volume("app#2"), 0.40);

        // Once both instances move off 0.40 (no instance carries applied value),
        // retry drops the record without writing!
        engine2.mixer_mut().external_set_volume("app#1", 0.70);
        engine2.mixer_mut().external_set_volume("app#2", 0.65);
        engine2.retry_pending_restores();
        assert_eq!(engine2.pending_restore_count(), 0);
        assert_eq!(engine2.mixer().write_count(), 0);
    }
}
