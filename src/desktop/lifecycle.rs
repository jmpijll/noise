//! Pure state machines for OS power/session lifecycle (sleep, wake, lock,
//! unlock) and native screen-share pause/resume (Items 3 & 4, A03, B1,
//! W170–W173, W192–W194).
//!
//! Separated from Win32 `WM_POWERBROADCAST` / `WM_WTSSESSION_CHANGE` so every
//! transition, deduplication edge case, and W193/W170 non-auto-resume rule is
//! directly unit tested.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Raw Windows power event (`WM_POWERBROADCAST` wParam).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerEvent {
    Suspend,
    ResumeAutomatic,
    ResumeSuspend,
}

/// Lifecycle event delivered to every open server page via
/// `noise-desktop-lifecycle` (`{ type: 'sleep' | 'wake' | 'lock' | 'unlock' }`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleEvent {
    Sleep,
    Wake,
    Lock,
    Unlock,
}

impl LifecycleEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sleep => "sleep",
            Self::Wake => "wake",
            Self::Lock => "lock",
            Self::Unlock => "unlock",
        }
    }
}

/// A user-presence notification may follow an automatic resume arbitrarily
/// late. Only an automatic resume can signal a missed suspend.
#[derive(Clone, Debug, Default)]
pub struct LifecycleTracker {
    sleeping: bool,
    locked: bool,
}

impl LifecycleTracker {
    /// Map a raw Windows `WM_POWERBROADCAST` event into zero, one or two
    /// lifecycle events.
    pub fn on_power(&mut self, event: PowerEvent) -> Vec<LifecycleEvent> {
        match event {
            PowerEvent::Suspend => {
                if self.sleeping {
                    return Vec::new();
                }
                self.sleeping = true;
                vec![LifecycleEvent::Sleep]
            }
            PowerEvent::ResumeAutomatic | PowerEvent::ResumeSuspend if self.sleeping => {
                self.sleeping = false;
                vec![LifecycleEvent::Wake]
            }
            PowerEvent::ResumeAutomatic => vec![LifecycleEvent::Sleep, LifecycleEvent::Wake],
            PowerEvent::ResumeSuspend => Vec::new(),
        }
    }

    pub fn on_session(&mut self, locked: bool) -> Option<LifecycleEvent> {
        if locked {
            if self.locked {
                return None;
            }
            self.locked = true;
            Some(LifecycleEvent::Lock)
        } else {
            if !self.locked {
                return None;
            }
            self.locked = false;
            Some(LifecycleEvent::Unlock)
        }
    }

    /// N1b I2: reconcile cached lock state against a direct Windows session
    /// query in both directions, returning the missing `Lock` or `Unlock` event.
    pub fn reconcile_session(&mut self, real_locked: bool) -> Option<LifecycleEvent> {
        self.on_session(real_locked)
    }

    /// True while the PC is locked or suspended (resuming a share is blocked).
    pub fn is_blocked(&self) -> bool {
        self.sleeping || self.locked
    }

    pub fn current_pause_reason(&self) -> Option<PauseReason> {
        if self.locked {
            Some(PauseReason::Lock)
        } else if self.sleeping {
            Some(PauseReason::Sleep)
        } else {
            None
        }
    }
}

/// N1b I2: interpret `WTSINFOEXW::Level` and `WTSINFOEX_LEVEL1_W::SessionFlags`
/// on Windows 8/10/11 (`WTS_SESSIONSTATE_LOCK = 0`, `WTS_SESSIONSTATE_UNLOCK = 1`).
pub fn parse_wts_session_flags(level: u32, session_flags: i32) -> Option<bool> {
    const WTS_SESSIONSTATE_LOCK: u32 = 0;
    const WTS_SESSIONSTATE_UNLOCK: u32 = 1;
    if level != 1 {
        return None;
    }
    match session_flags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// N1b B2: wait this long for a WebView2 page to confirm it stopped or paused
/// its browser share after lock/sleep before asking once more.
pub const BROWSER_SHARE_RETRY_AFTER: Duration = Duration::from_secs(5);
/// Ask the renderer directly if ordinary IPC still hasn't confirmed the retry.
pub const BROWSER_SHARE_CHECK_AFTER: Duration = Duration::from_secs(3);
/// A hung renderer cannot prevent the host from ending capture.
pub const BROWSER_SHARE_REPLY_LIMIT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopStage {
    Retry,
    AskRenderer,
    AwaitingRenderer(u64),
}

#[derive(Clone, Copy, Debug)]
struct PendingBrowserStop {
    doc_gen: u64,
    stage: StopStage,
    due: Instant,
}

/// A WebView callback can outlive a navigation, a completed share or a
/// previous reload attempt on the same document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserShareCheck {
    pub page: u64,
    doc_gen: u64,
    id: u64,
}

/// Enforcement action produced by [`BrowserShareGuard::enforce`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserShareEnforcement {
    /// Ask the page once more to stop its browser share (5 s elapsed).
    AskAgain { page: u64, doc_gen: u64 },
    /// Get the renderer's latest report independently of pending page IPC.
    Check(BrowserShareCheck),
    /// Still sending or no answer within the limit.
    Reload { page: u64, doc_gen: u64 },
}

/// Pure confirmation/timeout state machine enforcing N1b B2 for WebView2
/// browser shares on lock, sleep, or wake.
#[derive(Clone, Debug, Default)]
pub struct BrowserShareGuard {
    pending: HashMap<u64, PendingBrowserStop>,
    check_queued: Option<Instant>,
    next_check: u64,
}

impl BrowserShareGuard {
    /// Begin awaiting confirmation from `page` (`doc_gen`) that its browser
    /// share stopped or paused. Repeated events keep the original deadline.
    pub fn arm(&mut self, page: u64, doc_gen: u64, now: Instant) {
        if self
            .pending
            .get(&page)
            .is_some_and(|p| p.doc_gen == doc_gen)
        {
            return;
        }
        self.pending.insert(
            page,
            PendingBrowserStop {
                doc_gen,
                stage: StopStage::Retry,
                due: now + BROWSER_SHARE_RETRY_AFTER,
            },
        );
    }

    /// Record a `reportBrowserShare` update from `page`. Clears the guard once
    /// the share is inactive, or paused on a `canPause` page.
    pub fn confirm(&mut self, page: u64, active: bool, can_pause: bool, paused: bool) {
        if !active || (can_pause && paused) {
            self.pending.remove(&page);
        }
    }

    /// A positive answer still goes through the queue and final shell check.
    /// A compliant answer cancels the fallback even before normal IPC arrives.
    pub fn renderer_answer(&mut self, check: BrowserShareCheck, sending: bool, now: Instant) {
        let Some(entry) = self.pending.get_mut(&check.page) else {
            return;
        };
        if entry.doc_gen != check.doc_gen || entry.stage != StopStage::AwaitingRenderer(check.id) {
            return;
        }
        if sending {
            entry.due = entry.due.min(now);
        } else {
            self.pending.remove(&check.page);
        }
    }

    /// Clear any pending guard when `page` navigates, closes or reloads.
    pub fn clear_page(&mut self, page: u64) {
        self.pending.remove(&page);
    }

    /// Earliest deadline across all pending confirmations, for `ControlFlow::WaitUntil`.
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.check_queued.is_some() {
            return None;
        }
        self.pending.values().map(|p| p.due).min()
    }

    /// Queue behind IPC already posted to Tao, including when a wake or a
    /// report itself brought the event loop past its deadline.
    pub fn queue_due(&mut self, now: Instant, post: impl FnOnce() -> bool) {
        if self.next_deadline().is_some_and(|at| at <= now) {
            self.check_queued = post().then_some(now);
        }
    }

    pub fn enforce(
        &mut self,
        now: Instant,
        mut still_sending: impl FnMut(u64, u64) -> bool,
        mut apply: impl FnMut(BrowserShareEnforcement) -> bool,
    ) {
        // A second page can fall due while the first check is in the FIFO.
        // Its own check must go behind reports already queued for that page.
        let cutoff = self.check_queued.take().unwrap_or(now);
        self.pending.retain(|&page, entry| {
            if entry.due > cutoff {
                return true;
            }
            let doc_gen = entry.doc_gen;
            if !still_sending(page, doc_gen) {
                return false;
            }
            match entry.stage {
                StopStage::Retry => {
                    apply(BrowserShareEnforcement::AskAgain { page, doc_gen });
                }
                StopStage::AskRenderer => {
                    self.next_check = self.next_check.wrapping_add(1);
                    let check = BrowserShareCheck {
                        page,
                        doc_gen,
                        id: self.next_check,
                    };
                    entry.stage = StopStage::AwaitingRenderer(check.id);
                    entry.due = now + BROWSER_SHARE_REPLY_LIMIT;
                    // If script submission fails, keep the same bounded fallback.
                    apply(BrowserShareEnforcement::Check(check));
                    return true;
                }
                StopStage::AwaitingRenderer(_) => {
                    if apply(BrowserShareEnforcement::Reload { page, doc_gen }) {
                        return false;
                    }
                }
            }
            // A refused reload gets a fresh renderer check on the next attempt.
            entry.stage = StopStage::AskRenderer;
            entry.due = now + BROWSER_SHARE_CHECK_AFTER;
            true
        });
    }
}

/// Why a native share was paused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseReason {
    Lock,
    Sleep,
    Minimized,
}

impl PauseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Sleep => "sleep",
            Self::Minimized => "minimized",
        }
    }
}

/// Pure pause/resume state for one active native share (W170, W172, W193).
///
/// Rules:
/// - Lock, sleep, or minimising a shared window pauses immediately.
/// - Unlock, wake, or restoring the window NEVER resumes automatically:
///   `paused` stays `true`, and `can_resume()` becomes `true` once every
///   blocker (lock, sleep, minimised) has cleared.
/// - Only an explicit user Resume (while `can_resume()` and the source is
///   still valid) clears `paused`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharePauseState {
    pub paused: bool,
    pub locked_or_sleeping: bool,
    pub minimized: bool,
    pub reason: Option<PauseReason>,
}

/// Effect of a pause-state update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PauseChange {
    /// Whether the share just transitioned from live to paused.
    pub newly_paused: bool,
    /// Whether page/tray listeners should be notified (paused state or
    /// `can_resume` changed).
    pub notify: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeSource {
    Ready,
    Minimized,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeDecision {
    Resumed,
    NotPaused,
    Blocked(&'static str),
    SourceGone,
}

impl SharePauseState {
    pub fn can_resume(&self) -> bool {
        self.paused && !self.locked_or_sleeping && !self.minimized
    }

    pub fn on_lock_or_sleep(&mut self, reason: PauseReason) -> PauseChange {
        let was_paused = self.paused;
        let was_can_resume = self.can_resume();
        self.locked_or_sleeping = true;
        self.paused = true;
        self.reason = Some(reason);
        PauseChange {
            newly_paused: !was_paused,
            notify: !was_paused || was_can_resume != self.can_resume(),
        }
    }

    pub fn on_unlock_or_wake(&mut self, still_blocked: bool) -> PauseChange {
        let was_can_resume = self.can_resume();
        self.locked_or_sleeping = still_blocked;
        // W193: never auto-resume on unlock/wake.
        PauseChange {
            newly_paused: false,
            notify: self.paused && was_can_resume != self.can_resume(),
        }
    }

    pub fn on_minimized(&mut self, minimized: bool) -> PauseChange {
        let was_paused = self.paused;
        let was_can_resume = self.can_resume();
        self.minimized = minimized;
        if minimized {
            self.paused = true;
            if self.reason.is_none() {
                self.reason = Some(PauseReason::Minimized);
            }
        }
        // W170: restoring a minimised window never auto-resumes.
        PauseChange {
            newly_paused: !was_paused && self.paused,
            notify: (was_paused != self.paused)
                || (self.paused && was_can_resume != self.can_resume()),
        }
    }

    pub fn request_resume(&mut self, source: ResumeSource) -> ResumeDecision {
        if !self.paused {
            return ResumeDecision::NotPaused;
        }
        if self.locked_or_sleeping {
            return ResumeDecision::Blocked("Unlock this PC before resuming your share.");
        }
        if self.minimized || source == ResumeSource::Minimized {
            return ResumeDecision::Blocked("Restore the shared window before resuming.");
        }
        if source == ResumeSource::Gone {
            return ResumeDecision::SourceGone;
        }
        self.paused = false;
        self.reason = None;
        ResumeDecision::Resumed
    }
}

/// W170 / N1b I3: whether minimising the shared window should pause capture.
///
/// Full-screen games minimise on every Alt+Tab; pausing them creates unwanted
/// friction. Known games and active game-follow sessions are exempt from
/// minimise pause, while ordinary windows pause until explicitly resumed.
/// Lock and sleep still pause every share unconditionally.
pub fn should_pause_on_minimize(is_known_game: bool, following_active: bool) -> bool {
    !is_known_game && !following_active
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_deduplicates_paired_windows_wake_and_lock_events() {
        let mut tracker = LifecycleTracker::default();
        assert_eq!(
            tracker.on_power(PowerEvent::Suspend),
            [LifecycleEvent::Sleep]
        );
        assert!(tracker.on_power(PowerEvent::Suspend).is_empty());
        assert!(tracker.is_blocked());
        assert_eq!(
            tracker.on_power(PowerEvent::ResumeAutomatic),
            [LifecycleEvent::Wake]
        );
        assert!(tracker.on_power(PowerEvent::ResumeSuspend).is_empty());
        assert!(!tracker.is_blocked());

        // Modern Standby, then user presence, even hours later. No clock
        // controls this transition, and a second real cycle still recovers.
        for _ in 0..2 {
            assert_eq!(
                tracker.on_power(PowerEvent::ResumeAutomatic),
                [LifecycleEvent::Sleep, LifecycleEvent::Wake]
            );
            assert!(tracker.on_power(PowerEvent::ResumeSuspend).is_empty());
        }
        let mut fresh = LifecycleTracker::default();
        assert!(fresh.on_power(PowerEvent::ResumeSuspend).is_empty());
        assert_eq!(fresh.on_power(PowerEvent::Suspend), [LifecycleEvent::Sleep]);
        assert_eq!(
            fresh.on_power(PowerEvent::ResumeSuspend),
            [LifecycleEvent::Wake]
        );

        // Lock/unlock and I2 reconciliation work in both directions.
        assert_eq!(tracker.on_session(true), Some(LifecycleEvent::Lock));
        assert_eq!(tracker.on_session(true), None);
        assert!(tracker.is_blocked());
        assert_eq!(
            tracker.reconcile_session(false),
            Some(LifecycleEvent::Unlock)
        );
        assert_eq!(tracker.reconcile_session(false), None);
        assert!(!tracker.is_blocked());
        assert_eq!(tracker.reconcile_session(true), Some(LifecycleEvent::Lock));
        assert!(tracker.is_blocked());

        assert_eq!(parse_wts_session_flags(1, 0), Some(true));
        assert_eq!(parse_wts_session_flags(1, 1), Some(false));
        assert_eq!(parse_wts_session_flags(1, -1), None);
        assert_eq!(parse_wts_session_flags(0, 0), None);
    }

    impl BrowserShareGuard {
        fn poll(&mut self, now: Instant) -> Vec<BrowserShareEnforcement> {
            let mut actions = Vec::new();
            self.enforce(
                now,
                |_, _| true,
                |action| {
                    actions.push(action);
                    true
                },
            );
            actions
        }
    }

    #[test]
    fn queued_reports_and_rejected_reloads_keep_the_browser_guard_honest() {
        let start = Instant::now();
        let retry = start + BROWSER_SHARE_RETRY_AFTER;
        let check_at = retry + BROWSER_SHARE_CHECK_AFTER;
        let mut guard = BrowserShareGuard::default();
        for active in [false, true] {
            guard.arm(1, 10, start);
            guard.queue_due(retry, || true);
            guard.queue_due(retry, || panic!("duplicate check"));
            guard.confirm(1, active, true, true);
            assert!(guard.poll(retry).is_empty());

            guard.arm(1, 10, start);
            assert_eq!(guard.poll(retry).len(), 1);
            guard.queue_due(check_at, || true);
            guard.confirm(1, active, true, true);
            assert!(guard.poll(check_at).is_empty());

            guard.arm(1, 10, start);
            assert_eq!(guard.poll(retry).len(), 1);
            let [BrowserShareEnforcement::Check(check)] = guard.poll(check_at)[..] else {
                panic!("missing renderer check")
            };
            // Ordinary pause/end IPC received after the check was issued
            // also supersedes a live answer already on its way.
            guard.confirm(1, active, true, true);
            guard.renderer_answer(check, true, check_at);
            assert!(guard.poll(check_at + BROWSER_SHARE_REPLY_LIMIT).is_empty());
        }
        guard.arm(2, 20, start);
        guard.enforce(retry, |_, _| false, |_| panic!("already ended"));
        assert_eq!(guard.next_deadline(), None);

        guard.arm(3, 30, start);
        guard.confirm(3, true, false, true); // legacy: paused alone is insufficient
        assert_eq!(guard.poll(retry).len(), 1);
        let [BrowserShareEnforcement::Check(check)] = guard.poll(check_at)[..] else {
            panic!("missing renderer check")
        };
        guard.renderer_answer(check, true, check_at);
        guard.enforce(
            check_at,
            |_, _| true,
            |action| {
                assert!(matches!(
                    action,
                    BrowserShareEnforcement::Reload { page: 3, .. }
                ));
                false
            },
        );
        let again = check_at + BROWSER_SHARE_CHECK_AFTER;
        assert_eq!(guard.next_deadline(), Some(again));
        let [BrowserShareEnforcement::Check(next)] = guard.poll(again)[..] else {
            panic!("a refused reload must ask again")
        };
        assert_ne!(check, next);
        guard.renderer_answer(check, false, again);
        assert_eq!(
            guard.next_deadline(),
            Some(again + BROWSER_SHARE_REPLY_LIMIT)
        );
        guard.enforce(
            again + BROWSER_SHARE_REPLY_LIMIT,
            |_, _| false,
            |_| panic!("paused during retry"),
        );
        assert_eq!(guard.next_deadline(), None);
    }

    #[test]
    fn a_queued_check_only_enforces_deadlines_due_when_it_was_posted() {
        let start = Instant::now();
        let mut guard = BrowserShareGuard::default();
        guard.arm(1, 10, start);
        guard.arm(2, 20, start + Duration::from_secs(1));
        guard.queue_due(start + BROWSER_SHARE_RETRY_AFTER, || true);
        let later = start + BROWSER_SHARE_RETRY_AFTER + Duration::from_secs(2);
        assert_eq!(
            guard.poll(later),
            [BrowserShareEnforcement::AskAgain {
                page: 1,
                doc_gen: 10
            }]
        );
        guard.queue_due(later, || true);
        guard.confirm(2, false, false, false);
        assert!(guard.poll(later).is_empty());
    }

    #[test]
    fn browser_share_guard_confirms_retries_reloads_and_checks_on_wake() {
        let mut guard = BrowserShareGuard::default();
        let t0 = Instant::now();

        // Confirmation clears the guard before the 5 s retry.
        guard.arm(1, 10, t0);
        assert_eq!(guard.next_deadline(), Some(t0 + Duration::from_secs(5)));
        guard.confirm(1, false, false, false);
        assert_eq!(guard.next_deadline(), None);
        assert!(guard.poll(t0 + Duration::from_secs(10)).is_empty());

        // A `canPause` page can confirm with paused: true while active remains true.
        guard.arm(2, 20, t0);
        guard.confirm(2, true, true, false);
        assert!(
            guard.next_deadline().is_some(),
            "active+unpaused does not confirm"
        );
        guard.confirm(2, true, true, true);
        assert_eq!(guard.next_deadline(), None);

        // Unconfirmed page: retry at +5 s, ask at +8 s, force at +9 s.
        guard.arm(3, 30, t0);
        assert!(guard.poll(t0 + Duration::from_secs(4)).is_empty());
        assert_eq!(
            guard.poll(t0 + Duration::from_secs(5)),
            vec![BrowserShareEnforcement::AskAgain {
                page: 3,
                doc_gen: 30
            }]
        );
        assert_eq!(guard.next_deadline(), Some(t0 + Duration::from_secs(8)));
        assert!(guard.poll(t0 + Duration::from_secs(7)).is_empty());
        let verify = t0 + Duration::from_secs(8);
        assert!(matches!(
            guard.poll(verify)[..],
            [BrowserShareEnforcement::Check(BrowserShareCheck {
                page: 3,
                doc_gen: 30,
                ..
            })]
        ));
        assert_eq!(guard.next_deadline(), Some(verify + Duration::from_secs(1)));
        assert!(guard.poll(verify + Duration::from_millis(999)).is_empty());
        assert_eq!(
            guard.poll(verify + Duration::from_secs(1)),
            vec![BrowserShareEnforcement::Reload {
                page: 3,
                doc_gen: 30
            }]
        );
        assert_eq!(guard.next_deadline(), None);

        // Across sleep/wake: retry immediately, check 3 s later and reload on a live answer.
        guard.arm(4, 40, t0);
        let wake = t0 + Duration::from_secs(60);
        assert_eq!(
            guard.poll(wake),
            vec![BrowserShareEnforcement::AskAgain {
                page: 4,
                doc_gen: 40
            }]
        );
        let verify = wake + Duration::from_secs(3);
        let [BrowserShareEnforcement::Check(check)] = guard.poll(verify)[..] else {
            panic!("missing renderer check")
        };
        guard.renderer_answer(check, true, verify);
        assert_eq!(
            guard.poll(verify),
            vec![BrowserShareEnforcement::Reload {
                page: 4,
                doc_gen: 40
            }]
        );
    }

    #[test]
    fn share_pause_holds_across_unlock_until_explicit_resume() {
        let mut s = SharePauseState::default();
        assert!(!s.paused && !s.can_resume());
        let c = s.on_lock_or_sleep(PauseReason::Lock);
        assert!(c.newly_paused && c.notify);
        assert!(s.paused && !s.can_resume());
        assert_eq!(
            s.request_resume(ResumeSource::Ready),
            ResumeDecision::Blocked("Unlock this PC before resuming your share.")
        );

        // Unlock makes Resume available without auto-resuming (W193).
        let c = s.on_unlock_or_wake(false);
        assert!(!c.newly_paused && c.notify);
        assert!(s.paused && s.can_resume());

        // A game may be exempt from minimise polling. The same race can
        // happen before a normal window's next poll. Leave Resume available.
        assert_eq!(
            s.request_resume(ResumeSource::Minimized),
            ResumeDecision::Blocked("Restore the shared window before resuming.")
        );
        assert!(s.paused && s.can_resume());

        // Source gone on Resume refuses cleanly.
        assert_eq!(
            s.request_resume(ResumeSource::Gone),
            ResumeDecision::SourceGone
        );
        assert!(s.paused);

        // Explicit Resume with valid source restores live state.
        assert_eq!(
            s.request_resume(ResumeSource::Ready),
            ResumeDecision::Resumed
        );
        assert!(!s.paused && !s.can_resume());
    }

    #[test]
    fn minimised_window_pauses_and_requires_restore_plus_explicit_resume() {
        let mut s = SharePauseState::default();
        let c = s.on_minimized(true);
        assert!(c.newly_paused && c.notify);
        assert!(s.paused && !s.can_resume());
        assert_eq!(
            s.request_resume(ResumeSource::Ready),
            ResumeDecision::Blocked("Restore the shared window before resuming.")
        );

        // Restoring leaves it paused until Resume (W170).
        let c = s.on_minimized(false);
        assert!(!c.newly_paused && c.notify);
        assert!(s.paused && s.can_resume());
        assert_eq!(
            s.request_resume(ResumeSource::Ready),
            ResumeDecision::Resumed
        );
    }

    #[test]
    fn combined_lock_and_minimized_requires_both_cleared_before_resume() {
        let mut s = SharePauseState::default();
        s.on_minimized(true);
        s.on_lock_or_sleep(PauseReason::Lock);
        // Unlock while still minimised: cannot resume yet.
        let c = s.on_unlock_or_wake(false);
        assert!(!c.notify && !s.can_resume());
        // Restore window: now resumable.
        let c = s.on_minimized(false);
        assert!(c.notify && s.can_resume());
    }

    #[test]
    fn games_and_game_follow_are_exempt_from_minimise_pause() {
        assert!(should_pause_on_minimize(false, false));
        assert!(!should_pause_on_minimize(true, false));
        assert!(!should_pause_on_minimize(false, true));
        assert!(!should_pause_on_minimize(true, true));
    }
}
