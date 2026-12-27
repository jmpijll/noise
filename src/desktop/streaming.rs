//! The v1 streaming bridge in the Windows shell (WP8): IPC commands, bundled
//! frame messages, helper processes and host writes around
//! `crate::share_bridge`, which holds every rule (trust boundary, picker,
//! handles, transactions). This file only carries out the bridge's effects
//! on the WebView, its frames, the helper and the host.
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Condvar, Mutex, PoisonError, mpsc},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tao::event_loop::EventLoopProxy;

use super::{
    UserEvent, dispatch_window_event,
    frames::{self, SharedFrames},
    game_follow::{self, FollowDecision, GameFollower, WindowInfo},
    lifecycle::{PauseReason, ResumeDecision, ResumeSource, SharePauseState, should_pause_on_minimize},
    native_share::{self, Helper},
    resolve_ipc_doc,
    share_sources::{self, SourceKey},
};
use crate::share_bridge::{
    self, Bridge, Caps, Document, DocumentClass, Effect, FrameStep, HelperCommand, HelperLine,
    NativeSource, SourcePlan, WriteOutcome,
};

/// The app-owned origin of the bundled picker and preview frames, the only
/// documents allowed the catalogue and local previews (`frames.rs`).
pub(super) const BUNDLE_ORIGIN: Option<&str> = Some(frames::ORIGIN);

/// The commands this module answers.
pub(super) const COMMANDS: [&str; 9] = [
    "openSharePicker",
    "listShareSources",
    "selectShareSource",
    "closeSharePicker",
    "startNativeShare",
    "stopNativeShare",
    "updateNativeShare",
    "cancelShareUpdate",
    "retireNativeShares",
];

/// Everything the shell needs to carry out effects.
pub(super) struct Context<'a> {
    pub webview: &'a wry::WebView,
    pub active_url: &'a str,
    pub proxy: &'a EventLoopProxy<UserEvent>,
}

struct FollowScanRequest {
    token: u64,
    watching_game: Option<(isize, u32, String)>,
    source_closed: bool,
}

struct Starting {
    plan: share_bridge::StartPlan<SourceKey>,
    origin: String,
    follower: Option<GameFollower>,
}

/// Per-share metadata owned by the shell for pause/resume wire signalling
/// (`streaming.set_paused`) and source revalidation (W170, W172, W193).
struct ShareMeta {
    start_id: String,
    share_id: String,
    source_key: Option<SourceKey>,
    track: Option<u8>,
    generation: Option<u64>,
    pause: SharePauseState,
    pause_writer: Option<native_share::PauseWriteQueue>,
    wire_ever_paused: bool,
}

impl ShareMeta {
    fn from_plan(
        plan: &share_bridge::StartPlan<SourceKey>,
        start_id: String,
        server_url: &str,
    ) -> Self {
        let source_key = match &plan.source {
            SourcePlan::Chosen(s) => Some(s.key.clone()),
            SourcePlan::SystemPicker => None,
        };
        Self {
            start_id,
            share_id: plan.share_id.clone(),
            source_key,
            track: None,
            generation: None,
            pause: SharePauseState::default(),
            pause_writer: native_share::PauseWriteQueue::spawn(
                server_url,
                plan.pin.clone(),
                plan.session.clone(),
                plan.channel,
            ),
            wire_ever_paused: false,
        }
    }

    fn sync_wire_paused(&mut self) {
        let (Some(track), Some(generation)) = (self.track, self.generation) else {
            return;
        };
        // A fresh unpaused publication starts unpaused on the relay; only send
        // once a pause has happened (and then send every state transition to
        // `PauseWriteQueue`, which confirms delivery and retries on failure).
        if !self.wire_ever_paused && !self.pause.paused {
            return;
        }
        if self.pause.paused {
            self.wire_ever_paused = true;
        }
        if let Some(writer) = &self.pause_writer {
            writer.set_desired(native_share::PauseTarget {
                track,
                generation,
                paused: self.pause.paused,
            });
        }
    }
}

pub(super) struct Streaming {
    bridge: Bridge<SourceKey>,
    helpers: HashMap<u64, Helper>,
    caps_known: bool,
    /// Start plans waiting for the host presence probe, with the page's
    /// origin for the relay address.
    starting: HashMap<u64, Starting>,
    // The bridge serializes starts and updates. Only one accepted IPC
    // request can be waiting on a helper or a publication write.
    pending_reply: Option<(u64, Option<String>)>,
    /// The top-level page's child frames (`None` in tests).
    frames: Option<SharedFrames>,
    /// The origin allowed to embed bundled documents, read by the server.
    ancestor: Rc<RefCell<Option<String>>>,
    /// The server each share started on: its host writes (and the Stop
    /// fence) go there even after the app switched servers, until the
    /// bridge releases the share ([`Effect::Release`]).
    servers: HashMap<u64, String>,
    /// Per-share metadata for W170/W193 pause/resume signalling and source
    /// revalidation.
    meta: HashMap<u64, ShareMeta>,
    /// Whether the PC is currently locked or asleep so shares starting or
    /// switching sources stay paused immediately (N1b B1).
    shell_blocked: Option<PauseReason>,
    /// Pending source key replacement `(token, seq, key)` until committed.
    pending_source_key: Option<(u64, u64, Option<SourceKey>)>,
    /// Pending known-game flag `(token, seq, is_known_game)` until committed (N1b I3).
    pending_is_game: Option<(u64, u64, bool)>,
    /// Whether each share token is capturing a whole display (or an opaque
    /// Windows system-picker item, treated conservatively as display for C08).
    display_shares: HashMap<u64, bool>,
    /// Pending source-change display flag `(token, seq, is_display)`.
    pending_display_share: Option<(u64, u64, bool)>,
    /// Automatic launcher->game window follower for the active known-launcher share.
    follower: Option<(u64, GameFollower)>,
    /// `(token, seq)` of an in-flight automatic game-follow switch.
    follow_seq: Option<(u64, u64)>,
    // Keep following the current source until an explicit replacement lands.
    pending_follow: Option<(u64, u64, Option<GameFollower>)>,
    discard_scan: bool,
    /// True while a background window scan for game-follow is running.
    follow_scanning: bool,
    /// Gate for the lazy game-follow ticker thread: `(active, shutdown)`.
    follow_gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
    follow_ticker_started: bool,
    /// Reusable background scanner thread (spawned lazily on first poll).
    follow_scanner: Option<mpsc::Sender<FollowScanRequest>>,
    clock: Instant,
}

impl Streaming {
    pub fn new() -> Self {
        let mut bridge = Bridge::new();
        bridge.set_bundle(BUNDLE_ORIGIN);
        Self {
            bridge,
            helpers: HashMap::new(),
            caps_known: false,
            starting: HashMap::new(),
            pending_reply: None,
            frames: None,
            ancestor: Rc::default(),
            servers: HashMap::new(),
            meta: HashMap::new(),
            shell_blocked: None,
            pending_source_key: None,
            pending_is_game: None,
            display_shares: HashMap::new(),
            pending_display_share: None,
            follower: None,
            follow_seq: None,
            pending_follow: None,
            discard_scan: false,
            follow_scanning: false,
            follow_gate: Arc::new((Mutex::new((false, false)), Condvar::new())),
            follow_ticker_started: false,
            follow_scanner: None,
            clock: Instant::now(),
        }
    }

    /// Include a pending start or a helper still being retired, even when
    /// the tray no longer has a committed title.
    pub fn blocks_update(&self) -> bool {
        !self.starting.is_empty() || !self.helpers.is_empty() || self.active_share_title().is_some()
    }

    /// The active committed share's title (for the tray indicator).
    pub fn active_share_title(&self) -> Option<&str> {
        self.bridge.active_share_summary().map(|(_, title)| title)
    }

    /// `(paused, can_resume)` for the active committed native share.
    pub fn active_pause_info(&self) -> (bool, bool) {
        let Some((token, _)) = self.bridge.active_share_summary() else {
            return (false, false);
        };
        self.meta
            .get(&token)
            .map_or((false, false), |m| (m.pause.paused, m.pause.can_resume()))
    }

    fn emit_pause_event(&self, ctx: &Context, token: u64) {
        let Some(meta) = self.meta.get(&token) else { return };
        let mut detail = json!({
            "shareId": meta.share_id,
            "startId": meta.start_id,
            "state": if meta.pause.paused { "paused" } else { "live" },
            "paused": meta.pause.paused,
            "canResume": meta.pause.can_resume(),
        });
        if let Some(reason) = meta.pause.reason {
            detail["reason"] = json!(reason.as_str());
        }
        dispatch_window_event(ctx.webview, "noise-desktop-share", &detail);
    }

    fn send_helper_pause(&mut self, ctx: &Context, token: u64, paused: bool) -> bool {
        let Some(helper) = self.helpers.get_mut(&token) else { return false };
        if helper.pause(paused).is_err() {
            let _ = ctx.proxy.send_event(UserEvent::ShareHelperWriteFailed(token));
            return false;
        }
        true
    }

    /// W193 / N1b B1: pause every live or starting native share immediately on
    /// screen lock or sleep. Stops picture and stream audio at once before any
    /// HTTP acknowledgement, announces `set_paused(true)` on the wire, and
    /// keeps viewers connected.
    pub fn on_lock_or_sleep(&mut self, ctx: Option<&Context>, proxy: &EventLoopProxy<UserEvent>, reason: PauseReason) {
        self.shell_blocked = Some(reason);
        // Fence every helper before contacting any WebView or relay.
        for (&token, helper) in &mut self.helpers {
            if helper.pause(true).is_err() {
                let _ = proxy.send_event(UserEvent::ShareHelperWriteFailed(token));
            }
        }
        let tokens: Vec<u64> = self.meta.keys().copied().collect();
        for token in tokens {
            let change = match self.meta.get_mut(&token) {
                Some(meta) => {
                    let change = meta.pause.on_lock_or_sleep(reason);
                    meta.sync_wire_paused();
                    change
                }
                None => continue,
            };
            if change.notify && let Some(ctx) = ctx {
                self.emit_pause_event(ctx, token);
            }
        }
    }

    /// W193: on unlock/wake, stay paused until explicit Resume; update
    /// `canResume` once all blockers have cleared.
    pub fn on_unlock_or_wake(&mut self, ctx: Option<&Context>, still_blocked: bool) {
        if !still_blocked {
            self.shell_blocked = None;
        }
        let tokens: Vec<u64> = self.meta.keys().copied().collect();
        for token in tokens {
            let change = match self.meta.get_mut(&token) {
                Some(meta) => meta.pause.on_unlock_or_wake(still_blocked),
                None => continue,
            };
            if change.notify && let Some(ctx) = ctx {
                self.emit_pause_event(ctx, token);
            }
        }
    }

    /// W170 / N1b I3: the capture helper noticed a catalogue-selected shared
    /// window was minimised or restored. Games and active game-follow shares
    /// are exempt from minimise pause; ordinary windows pause until Resume.
    pub fn on_minimized(&mut self, ctx: &Context, token: u64, minimized: bool) {
        // The worker has the actual window and its policy. The shell's
        // source metadata can still be awaiting the format acknowledgement.
        let change = match self.meta.get_mut(&token) {
            Some(meta) => {
                let change = meta.pause.on_minimized(minimized);
                if minimized {
                    meta.sync_wire_paused();
                }
                change
            }
            None => return,
        };
        if minimized {
            self.send_helper_pause(ctx, token, true);
        }
        if change.notify {
            self.emit_pause_event(ctx, token);
        }
    }

    fn commit_minimize_policy(&self, token: u64, seq: u64) -> Option<bool> {
        let (_, _, is_game) = self.pending_is_game.filter(|&(t, s, _)| (t, s) == (token, seq))?;
        let following = self.follow_seq == Some((token, seq))
            || self.pending_follow.as_ref().is_some_and(|(t, s, follower)| {
                (*t, *s) == (token, seq) && follower.is_some()
            });
        Some(should_pause_on_minimize(is_game, following))
    }

    /// Explicit user Resume from the server page (N1b B3: requires an exact
    /// non-empty `shareId` matching the active share).
    pub fn resume_active_ipc(&mut self, ctx: &Context, share_id: &str) -> Result<(), &'static str> {
        if share_id.is_empty() {
            return Err("Missing share ID.");
        }
        self.resume_active_inner(ctx, Some(share_id))
    }

    /// Explicit user Resume from the native Windows system tray.
    pub fn resume_active_tray(&mut self, ctx: &Context) -> Result<(), &'static str> {
        self.resume_active_inner(ctx, None)
    }

    fn resume_active_inner(
        &mut self,
        ctx: &Context,
        requested_share_id: Option<&str>,
    ) -> Result<(), &'static str> {
        let Some((token, _)) = self.bridge.active_share_summary() else {
            return Err("No active share to resume.");
        };
        let (matches_id, source_key) = match self.meta.get(&token) {
            Some(meta) => {
                let ok = requested_share_id.is_none_or(|req| meta.share_id == req);
                (ok, meta.source_key.clone())
            }
            None => return Err("No active share to resume."),
        };
        if !matches_id {
            return Err("Share is no longer active.");
        }
        let source = match &source_key {
            Some(key) => share_sources::resume_source(key),
            None if self.helpers.contains_key(&token) => ResumeSource::Ready,
            None => ResumeSource::Gone,
        };
        let decision = match self.meta.get_mut(&token) {
            Some(meta) => meta.pause.request_resume(source),
            None => return Err("No active share to resume."),
        };
        match decision {
            ResumeDecision::Resumed => {
                if !self.send_helper_pause(ctx, token, false) {
                    self.stop_active(ctx);
                    return Err("The shared source is no longer available.");
                }
                if let Some(meta) = self.meta.get_mut(&token) {
                    meta.sync_wire_paused();
                }
                self.emit_pause_event(ctx, token);
                Ok(())
            }
            ResumeDecision::NotPaused => Ok(()),
            ResumeDecision::Blocked(why) => Err(why),
            ResumeDecision::SourceGone => {
                self.stop_active(ctx);
                Err("The shared source is no longer available.")
            }
        }
    }

    /// True from the moment a whole display (or opaque system-picker source) is
    /// chosen for a start or requested in a source switch, until a change away
    /// from it is confirmed or the share ends (C08 / W176 / N1b I7).
    pub fn is_sharing_display(&self) -> bool {
        self.display_shares.values().any(|&d| d)
            || self
                .pending_display_share
                .is_some_and(|(_, _, is_display)| is_display)
    }

    fn source_is_game(source: &SourcePlan<SourceKey>) -> bool {
        matches!(source, SourcePlan::Chosen(s) if s.kind == share_bridge::SourceKind::Game)
    }

    fn source_is_display(source: &SourcePlan<SourceKey>) -> bool {
        match source {
            SourcePlan::Chosen(s) => matches!(s.key, SourceKey::Display { .. }),
            // The Windows system picker does not disclose whether the user
            // picked a monitor or a window; treat conservatively as a display
            // so DM/invite banners never leak over a shared screen.
            SourcePlan::SystemPicker => true,
        }
    }

    /// Stop whichever native share is currently running (e.g. from the tray).
    pub fn stop_active(&mut self, ctx: &Context) {
        self.clear_follow();
        let effects = self.bridge.stop_active();
        self.apply(ctx, effects);
    }

    fn set_follow_active(&self, active: bool) {
        let (lock, cvar) = &*self.follow_gate;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if state.0 != active {
            state.0 = active;
            cvar.notify_one();
        }
    }

    fn clear_follow(&mut self) {
        self.follower = None;
        self.pending_follow = None;
        self.follow_seq = None;
        self.set_follow_active(false);
    }

    fn clear_helper_follow(&mut self, token: u64) {
        if self.follower.as_ref().is_some_and(|(t, _)| *t == token)
            || self.pending_follow.as_ref().is_some_and(|(t, _, _)| *t == token)
        {
            self.clear_follow();
        }
    }

    fn follower_for(source: &SourcePlan<SourceKey>) -> Option<GameFollower> {
        let SourcePlan::Chosen(s) = source else { return None };
        let SourceKey::Window { hwnd, pid } = s.key else { return None };
        let info = share_sources::window_info(hwnd, pid, &s.title)?;
        if game_follow::is_known_launcher_window(&info) {
            Some(GameFollower::new(info, share_sources::all_top_level_windows()))
        } else if game_follow::is_followable_game(&info.exe_name) {
            GameFollower::from_game(info, share_sources::all_top_level_windows())
        } else {
            None
        }
    }

    fn install_follow(&mut self, token: u64, follower: Option<GameFollower>, ctx: &Context) {
        let was_active = self.follower.is_some();
        self.follow_seq = None;
        self.discard_scan = self.follow_scanning;
        self.follower = follower.map(|f| (token, f));
        let active = self.follower.is_some();
        if active && !self.follow_ticker_started {
            self.follow_ticker_started = true;
            let gate = Arc::clone(&self.follow_gate);
            let proxy = ctx.proxy.clone();
            let _ = std::thread::Builder::new()
                .name("noise-follow-tick".into())
                .spawn(move || {
                    let (lock, cvar) = &*gate;
                    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    loop {
                        while !state.0 && !state.1 {
                            state = cvar.wait(state).unwrap_or_else(PoisonError::into_inner);
                        }
                        if state.1 {
                            break;
                        }
                        let (next, _) = cvar
                            .wait_timeout(state, Duration::from_millis(750))
                            .unwrap_or_else(PoisonError::into_inner);
                        state = next;
                        if state.1 {
                            break;
                        }
                        if state.0 && proxy.send_event(UserEvent::ShareFollowTick).is_err() {
                            break;
                        }
                    }
                });
        }
        self.set_follow_active(active);
        // The lobby itself can close before the first match frame exists.
        // Keep the worker's bounded handover window armed in both directions.
        if active || was_active {
            self.apply(
                ctx,
                vec![Effect::Helper {
                    token,
                    command: HelperCommand::FollowGrace { enabled: active },
                }],
            );
        }
    }

    /// Trigger a background scan for game-follow when a known-launcher share
    /// is live and idle.
    pub fn poll_follow(&mut self, ctx: &Context) {
        let Some((token, ref follower)) = self.follower else {
            return;
        };
        if self.follow_scanning || self.pending_follow.is_some() || follower.has_pending() {
            return;
        }
        if self.bridge.active_share_summary().map(|(t, _)| t) != Some(token) {
            return;
        }
        if self.meta.get(&token).is_some_and(|m| m.pause.paused) {
            return;
        }
        let watching_game = follower
            .watching_game()
            .map(|(h, p, e)| (h, p, e.to_owned()));
        let source_closed = follower.is_source_closed();
        let tx = self.follow_scanner.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<FollowScanRequest>();
            let proxy = ctx.proxy.clone();
            let _ = std::thread::Builder::new()
                .name("noise-follow-scan".into())
                .spawn(move || {
                    // A failed process lookup keeps the game, and its audio,
                    // for a bounded time (game_follow::UNKNOWN_LIVENESS_LIMIT).
                    let mut liveness = game_follow::LivenessGate::default();
                    let mut reported_unknown = false;
                    while let Ok(req) = rx.recv() {
                        let (game_alive, windows) = match req.watching_game {
                            Some((hwnd, pid, ref exe_name)) => {
                                let now = Instant::now();
                                if !req.source_closed && share_sources::game_window_exists(hwnd, pid) {
                                    liveness.resolve(pid, exe_name, game_follow::Liveness::Alive, now);
                                    (true, Vec::new())
                                } else {
                                    let found = share_sources::process_liveness(pid, exe_name);
                                    let unknown = found == game_follow::Liveness::Unknown;
                                    if unknown && !reported_unknown {
                                        super::log::line("share", "game-follow could not look up the game process; keeping it");
                                    }
                                    reported_unknown = unknown;
                                    let alive = liveness.resolve(pid, exe_name, found, now);
                                    (alive, share_sources::list_follow_windows())
                                }
                            }
                            None => {
                                liveness.reset();
                                (false, share_sources::list_follow_windows())
                            }
                        };
                        if proxy
                            .send_event(UserEvent::ShareFollowScanned {
                                token: req.token,
                                windows,
                                game_alive,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            tx
        });
        if tx
            .send(FollowScanRequest {
                token,
                watching_game,
                source_closed,
            })
            .is_ok()
        {
            self.follow_scanning = true;
        }
    }

    /// Apply a finished background window scan to the active game follower.
    pub fn follow_scanned(
        &mut self,
        ctx: &Context,
        token: u64,
        windows: Vec<WindowInfo>,
        game_alive: bool,
    ) {
        self.follow_scanning = false;
        if std::mem::take(&mut self.discard_scan) || self.pending_follow.is_some() {
            return;
        }
        let Some((ftoken, follower)) = self.follower.as_mut() else {
            return;
        };
        if *ftoken != token {
            return;
        }
        let now = Instant::now();
        let Some(decision) = follower.evaluate(&windows, game_alive, now) else {
            return;
        };
        let (kind_label, target) = match decision {
            FollowDecision::SwitchToGame(w) => ("game", w),
            FollowDecision::SwitchToOrigin(w) => ("launcher", w),
        };
        let key = SourceKey::Window {
            hwnd: target.hwnd,
            pid: target.pid,
        };
        let Some(mut fresh) = share_sources::revalidate(&key) else {
            follower.defer();
            return;
        };
        // The catalogue can group a launcher with games. A return to the
        // launcher must never produce a "Share game audio" action.
        fresh.kind = if kind_label == "game" {
            share_bridge::SourceKind::Game
        } else {
            share_bridge::SourceKind::Window
        };
        let Some(plan) = self.bridge.auto_switch_source(token, fresh) else {
            // A user-initiated update is already in flight; retry on next tick.
            follower.defer();
            return;
        };
        super::log::line("share", &format!("game-follow switching to {kind_label}"));
        self.follow_seq = Some((token, plan.seq));
        // N1b I3: update stored source key & game flag when the auto-switch
        // commits so Resume checks the live game window, not the closed launcher.
        self.pending_source_key = Some((token, plan.seq, Some(key)));
        self.pending_is_game = Some((token, plan.seq, kind_label == "game"));
        self.pending_display_share = Some((token, plan.seq, false));
        self.apply(
            ctx,
            vec![Effect::Helper {
                token,
                command: HelperCommand::Prepare(plan),
            }],
        );
    }

    fn settle_follow(&mut self, token: u64, seq: u64, ok: bool) {
        if self.follow_seq != Some((token, seq)) {
            return;
        }
        self.follow_seq = None;
        if let Some((t, follower)) = &mut self.follower
            && *t == token
        {
            let baseline = if ok && follower.is_on_game() {
                share_sources::all_top_level_windows()
            } else {
                HashSet::new()
            };
            follower.settle(ok, Instant::now(), baseline);
            if !ok {
                super::log::line("share", "game-follow switch failed, retrying after cooldown");
            }
        }
    }

    /// The capture worker has already changed sources when it acknowledges
    /// commit, even if a subsequent host metadata write fails.
    fn finish_source(&mut self, ctx: &Context, token: u64, seq: u64, ok: bool) {
        if self.pending_source_key.as_ref().is_some_and(|(t, s, _)| (*t, *s) == (token, seq))
            && let Some((_, _, key)) = self.pending_source_key.take()
            && ok
            && let Some(meta) = self.meta.get_mut(&token)
        {
            meta.source_key = key;
        }
        self.pending_is_game.take_if(|(t, s, _)| (*t, *s) == (token, seq));
        if self.pending_display_share.as_ref().is_some_and(|(t, s, _)| (*t, *s) == (token, seq))
            && let Some((_, _, is_display)) = self.pending_display_share.take()
            && ok
        {
            self.display_shares.insert(token, is_display);
        }
        if self.pending_follow.as_ref().is_some_and(|(t, s, _)| (*t, *s) == (token, seq))
            && let Some((_, _, follower)) = self.pending_follow.take()
            && ok
        {
            self.install_follow(token, follower, ctx);
        }
        self.settle_follow(token, seq, ok);
    }

    /// The bundled frame server's view of the active server.
    pub fn ancestor(&self) -> Rc<RefCell<Option<String>>> {
        self.ancestor.clone()
    }

    /// The frame watcher, and whether this WebView2 runtime serves the
    /// bundled frames. Without them (an older runtime) no frame URL is
    /// advertised and the sheet offers the Windows picker.
    pub fn set_frames(&mut self, frames: SharedFrames, serving: bool) {
        self.frames = Some(frames);
        if !serving {
            self.bridge.set_bundle(None);
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// The page's document class, or `None` for a page that may not use
    /// native sharing at all.
    pub fn classify(origin_url: &str, active_url: &str) -> Option<DocumentClass> {
        share_bridge::classify(origin_url, active_url, BUNDLE_ORIGIN)
    }

    /// `getState().streaming`, or `Err(())` while the probe is running (the
    /// shell answers the call when it finishes). A page that may not stream
    /// (the launcher, another origin) is answered at once.
    pub fn state(&self, class: Option<DocumentClass>) -> Result<Option<Value>, ()> {
        let Some(class) = class else { return Ok(None) };
        if !self.caps_known {
            return Err(());
        }
        Ok(self.bridge.streaming_state(self.bridge.document(class)))
    }

    /// The capability probe finished.
    pub fn set_caps(&mut self, caps: Option<Caps>) {
        self.bridge.set_caps(caps);
        self.caps_known = true;
    }

    /// A navigation started or committed, or the server changed.
    pub fn retire(&mut self, ctx: &Context) {
        // A server switch may hide the original page without unloading it.
        // Reject its pending call, never a new page's reused numeric ID.
        if let Some((id, Some(doc))) = self.pending_reply.take() {
            resolve_ipc_doc(ctx.webview, id, Some(&doc), false, &json!("Document retired"));
        }
        *self.ancestor.borrow_mut() = frames::ancestor_for(ctx.active_url);
        share_sources::release_cache();
        self.starting.clear();
        self.meta.clear();
        self.pending_source_key = None;
        self.pending_is_game = None;
        self.display_shares.clear();
        self.pending_display_share = None;
        self.clear_follow();
        let effects = self.bridge.retire();
        self.apply(ctx, effects);
    }

    /// End every helper at exit.
    pub fn shutdown(&mut self) {
        self.bridge.retire();
        self.starting.clear();
        self.meta.clear();
        self.pending_source_key = None;
        self.pending_is_game = None;
        self.display_shares.clear();
        self.pending_display_share = None;
        self.clear_follow();
        {
            let (lock, cvar) = &*self.follow_gate;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.1 = true;
            cvar.notify_one();
        }
        self.follow_scanner = None;
        self.helpers.clear();
    }

    pub fn apply(&mut self, ctx: &Context, effects: Vec<Effect<SourceKey>>) {
        for effect in effects {
            match effect {
                Effect::Reply { id, ok, value } => {
                    if let Some((_, doc)) = self.pending_reply.take_if(|(pending, _)| *pending == id) {
                        resolve_ipc_doc(ctx.webview, id, doc.as_deref(), ok, &value);
                    }
                }
                Effect::Event(detail) => {
                    dispatch_window_event(ctx.webview, "noise-desktop-share", &detail)
                }
                Effect::Helper { token, command } => {
                    if let HelperCommand::Abort { seq } = &command {
                        self.finish_source(ctx, token, *seq, false);
                    }
                    let policy = match &command {
                        HelperCommand::Commit { seq } => self.commit_minimize_policy(token, *seq),
                        _ => None,
                    };
                    if let Some(helper) = self.helpers.get_mut(&token) {
                        let exclude_pid = native_share::audio_exclude_pid(ctx.webview);
                        let mut line = share_bridge::helper_command(
                            &command,
                            native_share::source_json,
                            exclude_pid,
                        );
                        if let Some(enabled) = policy {
                            line["pauseOnMinimize"] = json!(enabled);
                        }
                        // Queued for the helper's writer thread; a failed
                        // write comes back as `helper_write_failed` (WP14
                        // item 26). A helper whose queue is full (it stopped
                        // reading) or closed fails the share the same way.
                        if helper.send(&line).is_err() {
                            let _ = ctx.proxy.send_event(UserEvent::ShareHelperWriteFailed(token));
                        }
                    }
                }
                Effect::Kill { token } => {
                    // Its server stays until the fence completed (`Release`).
                    self.starting.remove(&token);
                    self.clear_helper_follow(token);
                    if let Some(helper) = self.helpers.remove(&token) {
                        // The bridge already invalidated the transaction;
                        // the process may take up to 750 ms to end.
                        std::thread::spawn(move || drop(helper));
                    }
                }
                Effect::Write(write) => match self.servers.get(&write.token) {
                    Some(server) => native_share::write_publication(server, write, ctx.proxy.clone()),
                    // No server to send to: settle it as unreachable so the
                    // share's queue moves on.
                    None => {
                        let (token, update) = (write.token, write.update);
                        let _ = ctx.proxy.send_event(UserEvent::ShareWrite {
                            token,
                            update,
                            outcome: WriteOutcome::Refused("no_server".into()),
                        });
                    }
                },
                Effect::Release { token } => {
                    self.servers.remove(&token);
                    self.meta.remove(&token);
                    if self.pending_source_key.as_ref().is_some_and(|(t, _, _)| *t == token) {
                        self.pending_source_key = None;
                    }
                    if self.pending_is_game.is_some_and(|(t, _, _)| t == token) {
                        self.pending_is_game = None;
                    }
                    self.display_shares.remove(&token);
                    if self.pending_display_share.is_some_and(|(t, _, _)| t == token) {
                        self.pending_display_share = None;
                    }
                }
                Effect::Probe { token } => {
                    if let (Some(Starting { plan, .. }), Some(server)) = (self.starting.get(&token), self.servers.get(&token)) {
                        native_share::probe_host(server, plan, ctx.proxy.clone());
                    }
                }
                Effect::Frame { doc, message } => {
                    if let Some(frames) = &self.frames {
                        frames.borrow().post(doc.epoch, doc.frame, &message);
                    }
                }
                Effect::PickerAction(detail) => {
                    dispatch_window_event(ctx.webview, "noise-desktop-picker", &detail)
                }
            }
        }
    }

    /// Answer one of [`COMMANDS`] for a page of `class`.
    pub fn ipc(
        &mut self,
        ctx: &Context,
        msg: &super::IpcMessage,
        class: Option<DocumentClass>,
        origin_url: &str,
    ) {
        let (cmd, id, payload) = (msg.cmd.as_str(), msg.id, &msg.payload);
        let reply = |result: Result<Value, &'static str>| {
            let (ok, value) = match result {
                Ok(value) => (true, value),
                Err(error) => (false, json!(error)),
            };
            resolve_ipc_doc(ctx.webview, id, msg.doc.as_deref(), ok, &value);
        };
        let Some(class) = class else {
            reply(Err("Inactive server"));
            return;
        };
        *self.ancestor.borrow_mut() = frames::ancestor_for(ctx.active_url);
        let doc = self.bridge.document(class);
        let text = |key: &str| payload.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
        match cmd {
            "openSharePicker" => {
                let purpose = match payload.get("purpose") {
                    None | Some(Value::Null) => Ok(share_bridge::PickerPurpose::Video),
                    Some(Value::String(s)) if s == "video" => Ok(share_bridge::PickerPurpose::Video),
                    Some(Value::String(s)) if s == "audio" => Ok(share_bridge::PickerPurpose::Audio),
                    Some(_) => Err("Invalid picker purpose"),
                };
                let result = purpose.and_then(|p| self.bridge.open_picker_for(doc, p));
                reply(result.map(Value::from));
            }
            // The catalogue goes to the bundled picker frame only.
            "listShareSources" => reply(Err("Sources are listed in the picker")),
            "selectShareSource" => {
                let picker = text("pickerId");
                let now = self.now_ms();
                let purpose = self.bridge.open_picker_purpose(doc, &picker);
                let exclude_pid = native_share::audio_exclude_pid(ctx.webview);
                let fresh = self
                    .bridge
                    .picker_choice(doc, &picker, now)
                    .ok()
                    .and_then(|listed| match purpose {
                        Some(share_bridge::PickerPurpose::Audio) => {
                            share_sources::revalidate_audio(&listed.key, exclude_pid)
                        }
                        _ => {
                            let mut source = share_sources::revalidate(&listed.key)?;
                            // A launcher can appear in the Games tab alongside
                            // the actual game. Do not offer it as game-only sound.
                            if source.kind == share_bridge::SourceKind::Game
                                && let SourceKey::Window { hwnd, pid } = source.key
                                && share_sources::window_info(hwnd, pid, &source.title)
                                    .is_none_or(|w| game_follow::is_known_launcher_window(&w))
                            {
                                source.kind = share_bridge::SourceKind::Window;
                            }
                            Some(source)
                        }
                    });
                let result = self.bridge.select_source(doc, &picker, now, fresh);
                if result.is_ok() {
                    share_sources::release_cache();
                }
                reply(result);
            }
            "closeSharePicker" => {
                self.bridge.close_picker(doc, &text("pickerId"));
                share_sources::release_cache();
                reply(Ok(json!(true)));
            }
            // Host support is read from presence first; the helper launches
            // when it returns (`host_probed`).
            "startNativeShare" => match self.bridge.start(doc, payload, id) {
                Ok(plan) => {
                    self.pending_reply = Some((id, msg.doc.clone()));
                    self.servers.insert(plan.token, ctx.active_url.to_owned());
                    let mut meta = ShareMeta::from_plan(&plan, text("startId"), ctx.active_url);
                    if let Some(reason) = self.shell_blocked {
                        meta.pause.on_lock_or_sleep(reason);
                    }
                    self.meta.insert(plan.token, meta);
                    self.display_shares.insert(plan.token, Self::source_is_display(&plan.source));
                    // After an earlier share's fence, if one is still on its
                    // way (`Effect::Probe`).
                    if self.bridge.may_probe(plan.token) {
                        native_share::probe_host(ctx.active_url, &plan, ctx.proxy.clone());
                    }
                    // Freeze the baseline at the user's selection. A match
                    // launched during a slow host probe is still a new match.
                    let follower = Self::follower_for(&plan.source);
                    self.starting.insert(plan.token, Starting { plan, origin: origin_url.to_owned(), follower });
                }
                Err(error) => reply(Err(error)),
            },
            "stopNativeShare" => {
                let effects = self.bridge.stop(doc, payload);
                self.apply(ctx, effects);
                reply(Ok(json!(true)));
            }
            "updateNativeShare" => match self.bridge.update_checked(doc, payload, id, |key| {
                share_sources::revalidate_audio(key, native_share::audio_exclude_pid(ctx.webview)).is_some()
            }) {
                Ok(plan) => {
                    self.pending_reply = Some((id, msg.doc.clone()));
                    let token = plan.token;
                    let mut effects = Vec::new();
                    if let Some(source) = &plan.source {
                        let key = match source {
                            SourcePlan::Chosen(s) => Some(s.key.clone()),
                            SourcePlan::SystemPicker => None,
                        };
                        self.pending_source_key = Some((token, plan.seq, key));
                        self.pending_is_game = Some((token, plan.seq, Self::source_is_game(source)));
                        self.pending_display_share = Some((token, plan.seq, Self::source_is_display(source)));
                        self.pending_follow = Some((token, plan.seq, Self::follower_for(source)));
                    }
                    effects.push(Effect::Helper {
                        token,
                        command: HelperCommand::Prepare(plan),
                    });
                    self.apply(ctx, effects);
                }
                Err(error) => reply(Err(error)),
            },
            "cancelShareUpdate" => {
                let effects = self.bridge.cancel_update(doc, payload);
                self.apply(ctx, effects);
                reply(Ok(json!(true)));
            }
            // The page's session ended without a navigation (sign-out, a
            // lost room): retire the document as a navigation would, with
            // its pickers, unused handles, frame operations and share. A
            // share still live in a room the page keeps (`keepShareId`)
            // goes on; only the selections are retired then.
            "retireNativeShares" => {
                match self.bridge.retire_selections(doc, &text("keepShareId"), &text("keepStartId")) {
                    Some(effects) => {
                        share_sources::release_cache();
                        self.apply(ctx, effects);
                    }
                    None => self.retire(ctx),
                }
                reply(Ok(json!(true)));
            }
            _ => reply(Err("Unknown desktop command")),
        }
    }

    /// The event loop saw a child frame of the top-level page created.
    pub fn frame_created(&mut self, ctx: &Context, key: u64) {
        *self.ancestor.borrow_mut() = frames::ancestor_for(ctx.active_url);
        if let Some(frames) = &self.frames {
            frames.borrow_mut().stamp(key, self.bridge.document(DocumentClass::Host).epoch);
        }
    }

    /// A message from frame `key`'s document `doc`, posted from `source`.
    /// Only the frame's current document at a bundled URL counts, and only
    /// while the top-level page is the active host.
    pub fn frame_message(&mut self, ctx: &Context, key: u64, doc: u64, source: &str, body: &str) {
        let Some((epoch, doc)) = self.frames.as_ref().and_then(|f| f.borrow().current(key, doc)) else {
            return;
        };
        let Some(page) = share_bridge::classify_frame(source, BUNDLE_ORIGIN) else {
            return;
        };
        let top = ctx.webview.url().unwrap_or_default();
        if Self::classify(&top, ctx.active_url) != Some(DocumentClass::Host) {
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(body) else {
            return;
        };
        let frame = Document {
            epoch,
            class: DocumentClass::Bundle,
            frame: doc,
        };
        match self.bridge.frame_message(frame, page, &message, self.now_ms()) {
            FrameStep::Effects(effects) => self.apply(ctx, effects),
            FrameStep::Enumerate => {
                let purpose = self.bridge.picker_purpose(frame);
                let exclude_pid = native_share::audio_exclude_pid(ctx.webview);
                let proxy = ctx.proxy.clone();
                std::thread::spawn(move || {
                    let sources = match purpose {
                        Some(share_bridge::PickerPurpose::Audio) => {
                            share_sources::list_audio(exclude_pid)
                        }
                        _ => share_sources::list(),
                    };
                    let _ = proxy.send_event(UserEvent::ShareSources { doc: frame, sources });
                });
            }
        }
    }

    /// Frame `key`'s document `doc` navigated away or the frame is gone.
    pub fn frame_gone(&mut self, ctx: &Context, key: u64, doc: u64, destroyed: bool) {
        let Some(frames) = &self.frames else { return };
        let epoch = frames.borrow().epoch(key);
        let effects = if let Some(epoch) = epoch {
            self.bridge.frame_gone(Document {
                epoch,
                class: DocumentClass::Bundle,
                frame: doc,
            })
        } else {
            Vec::new()
        };
        if destroyed {
            frames.borrow_mut().remove(key);
        }
        if !effects.is_empty() {
            self.apply(ctx, effects);
        }
    }

    /// A listing for the picker frame finished on its worker thread.
    pub fn sources(&mut self, ctx: &Context, frame: Document, sources: Vec<NativeSource<SourceKey>>) {
        let message = self
            .bridge
            .list_sources(frame, sources)
            .unwrap_or_else(|_| json!({"op": "closed"}));
        self.apply(ctx, vec![Effect::Frame { doc: frame, message }]);
    }

    /// The presence probe for share `token` returned.
    pub fn host_probed(&mut self, ctx: &Context, token: u64, streaming: bool, endpoint: &native_share::NativeEndpoint) {
        let Some(Starting { plan, origin, follower }) = self.starting.remove(&token) else {
            return;
        };
        if !self.bridge.host_probed(token, streaming) {
            return; // Stopped or retired meanwhile: launch nothing.
        }
        let exclude_pid = native_share::audio_exclude_pid(ctx.webview);
        let initially_paused = self.shell_blocked.is_some()
            || self.meta.get(&token).is_some_and(|m| m.pause.paused);
        if let Some(reason) = self.shell_blocked
            && let Some(meta) = self.meta.get_mut(&token)
        {
            meta.pause.on_lock_or_sleep(reason);
        }
        let pause_on_minimize = should_pause_on_minimize(
            Self::source_is_game(&plan.source),
            follower.is_some(),
        );
        match Helper::start(
            &plan,
            ctx.active_url,
            &origin,
            streaming,
            endpoint,
            exclude_pid,
            initially_paused,
            pause_on_minimize,
            ctx.proxy.clone(),
        ) {
            Ok(helper) => {
                self.helpers.insert(token, helper);
                self.install_follow(token, follower, ctx);
                // If the PC locked/slept while the host probe was in flight,
                // keep the helper paused and notify the page once live.
                if initially_paused {
                    self.send_helper_pause(ctx, token, true);
                }
                // If a bundled preview frame already attached while `probe_host`
                // was in flight, its earlier `Preview { enabled: true }` effect
                // had no helper yet. Send it now so the sender preview starts.
                if self.bridge.preview_wanted(token) {
                    self.apply(
                        ctx,
                        vec![Effect::Helper {
                            token,
                            command: HelperCommand::Preview { enabled: true },
                        }],
                    );
                }
            }
            Err(error) => {
                self.clear_follow();
                let effects = self.bridge.launch_failed(token, &error.to_string());
                self.apply(ctx, effects);
            }
        }
    }

    pub fn helper_line(&mut self, ctx: &Context, token: u64, line: HelperLine) {
        let published = match &line {
            HelperLine::Published { track, generation } => Some((*track, *generation)),
            _ => None,
        };
        let failed_seq = match &line {
            HelperLine::UpdateFailed { seq, .. } => Some(*seq),
            _ => None,
        };
        let committed_seq = match &line {
            HelperLine::Committed { seq, .. } => Some(*seq),
            _ => None,
        };
        let source_closed = matches!(line, HelperLine::SourceClosed);
        let effects = self.bridge.helper_line(token, line);
        self.apply(ctx, effects);
        if let Some((track, generation)) = published {
            let should_notify = if let Some(meta) = self.meta.get_mut(&token) {
                meta.track = Some(track);
                meta.generation = Some(generation);
                meta.sync_wire_paused();
                meta.pause.paused
            } else {
                false
            };
            if should_notify {
                self.emit_pause_event(ctx, token);
            }
        }
        if let Some(seq) = failed_seq {
            self.finish_source(ctx, token, seq, false);
        } else if let Some(seq) = committed_seq {
            self.finish_source(ctx, token, seq, true);
            // N1b B1: a source change that commits while paused must stay
            // paused on both helper and wire.
            if self.meta.get(&token).is_some_and(|m| m.pause.paused) {
                self.send_helper_pause(ctx, token, true);
                if let Some(meta) = self.meta.get_mut(&token) {
                    meta.sync_wire_paused();
                }
                self.emit_pause_event(ctx, token);
            }
        }
        if source_closed {
            if let Some((t, f)) = self.follower.as_mut()
                && *t == token
            {
                f.mark_source_closed();
            }
            self.poll_follow(ctx);
        }
    }

    /// A write to share `token`'s helper failed: it can no longer take the
    /// share's commands, so it ends as failed (the page hears of it as of a
    /// helper exit) and the process is stopped off this thread.
    pub fn helper_write_failed(&mut self, ctx: &Context, token: u64) {
        let Some(helper) = self.helpers.remove(&token) else {
            return; // Killed or exited: the bridge already settled it.
        };
        self.clear_helper_follow(token);
        std::thread::spawn(move || drop(helper));
        let effects = self.bridge.helper_exit(token, false);
        self.apply(ctx, effects);
    }

    pub fn helper_exit(&mut self, ctx: &Context, token: u64) {
        let Some(mut helper) = self.helpers.remove(&token) else {
            return; // Killed: the bridge already settled it.
        };
        self.clear_helper_follow(token);
        let success = helper.wait();
        let effects = self.bridge.helper_exit(token, success);
        self.apply(ctx, effects);
    }

    pub fn write_done(&mut self, ctx: &Context, token: u64, update: Option<u64>, outcome: WriteOutcome) {
        let effects = self.bridge.write_done(token, update, outcome);
        self.apply(ctx, effects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimize_policy_travels_with_the_matching_source_commit() {
        let mut streaming = Streaming::new();
        streaming.pending_is_game = Some((7, 42, true));
        assert_eq!(streaming.commit_minimize_policy(7, 42), Some(false));
        assert_eq!(streaming.commit_minimize_policy(7, 41), None);
        streaming.pending_is_game = Some((7, 43, false));
        assert_eq!(streaming.commit_minimize_policy(7, 43), Some(true));
        streaming.follow_seq = Some((7, 43));
        assert_eq!(streaming.commit_minimize_policy(7, 43), Some(false));
    }

    #[test]
    fn helper_loss_during_source_change_releases_only_its_pending_follow() {
        let mut streaming = Streaming::new();
        streaming.pending_follow = Some((7, 42, None));
        streaming.clear_helper_follow(6);
        assert!(streaming.pending_follow.is_some());
        streaming.clear_helper_follow(7);
        assert!(streaming.pending_follow.is_none());
    }

    #[test]
    fn routes_v1_messages() {
        assert!(COMMANDS.contains(&"startNativeShare"));
        assert!(COMMANDS.contains(&"stopNativeShare"));
        assert!(COMMANDS.contains(&"openSharePicker"));
        assert!(COMMANDS.contains(&"cancelShareUpdate"));
        assert!(COMMANDS.contains(&"retireNativeShares"));
        assert!(!COMMANDS.contains(&"getState"));
        assert_eq!(BUNDLE_ORIGIN, Some("https://picker.noise.invalid"));
        assert_eq!(
            Streaming::classify("https://room.example/client/", "https://room.example/client/"),
            Some(DocumentClass::Host)
        );
        assert_eq!(Streaming::classify("http://noise.localhost/", "http://noise.localhost/"), None);
        // The bundle never runs as the top-level page.
        assert_eq!(
            Streaming::classify("https://picker.noise.invalid/picker.html", "https://room.example/client/"),
            None
        );
    }

    #[test]
    fn get_state_waits_for_the_encoder_probe() {
        let mut s = Streaming::new();
        assert!(s.state(Some(DocumentClass::Host)).is_err());
        let caps = Caps::from_json(&json!({"codecs": ["av1"], "encoder": "NVENC", "hdr": false}));
        s.set_caps(caps);
        assert_eq!(
            s.state(Some(DocumentClass::Host)).unwrap(),
            Some(json!({"version": 1, "codecs": ["av1"], "encoder": "NVENC", "hdr": false,
                "audioSourceSwitch": true,
                "pickerFrame": "https://picker.noise.invalid/picker.html",
                "previewFrame": "https://picker.noise.invalid/preview.html"}))
        );
        assert_eq!(s.state(None).unwrap(), None);
    }

    #[test]
    fn the_launcher_gets_its_state_before_the_encoder_probe() {
        let s = Streaming::new();
        // The saved-server list renders at once: no streaming for it.
        assert_eq!(s.state(None), Ok(None));
    }

    #[test]
    fn a_runtime_that_cannot_serve_frames_advertises_none() {
        let caps = || Caps::from_json(&json!({"codecs": ["av1"], "encoder": "NVENC", "hdr": false}));
        let mut s = Streaming::new();
        s.set_frames(Rc::default(), false);
        s.set_caps(caps());
        let state = s.state(Some(DocumentClass::Host)).unwrap().unwrap();
        assert!(state.get("pickerFrame").is_none() && state.get("previewFrame").is_none());
        let mut s = Streaming::new();
        s.set_frames(Rc::default(), true);
        s.set_caps(caps());
        let state = s.state(Some(DocumentClass::Host)).unwrap().unwrap();
        assert_eq!(state["pickerFrame"], "https://picker.noise.invalid/picker.html");
    }

    /// N1b I7: private notifications are hidden from the moment a display is
    /// chosen (start or pending switch) until a change away from it is
    /// confirmed.
    #[test]
    fn display_suppression_covers_starting_and_pending_switches_until_confirmed() {
        let mut s = Streaming::new();
        assert!(!s.is_sharing_display());
        // Display chosen at startNativeShare (even before helper commit).
        s.display_shares.insert(1, true);
        assert!(s.is_sharing_display());
        // Request switch away to a window: stays suppressed until confirmed.
        s.pending_display_share = Some((1, 10, false));
        assert!(s.is_sharing_display());
        // Confirm switch to window -> lifts suppression.
        s.pending_display_share = None;
        s.display_shares.insert(1, false);
        assert!(!s.is_sharing_display());
        // Request switch back to a display -> suppressed immediately before commit.
        s.pending_display_share = Some((1, 11, true));
        assert!(s.is_sharing_display());
        // Abort / cancel -> lifts suppression.
        s.pending_display_share = None;
        assert!(!s.is_sharing_display());
    }
}
