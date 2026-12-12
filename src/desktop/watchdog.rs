//! WebView liveness (rc.3 F-04). A WebView2 browser process can stop
//! serving without exiting: the page, its session socket and the call go
//! quiet and the member drops offline with no error. Every `TICK` the
//! desktop evaluates a trivial script; a beat left unanswered for `STALL`
//! (wall-clock time since it was sent) reloads the page, and a reload that
//! does not bring it back restarts Noise.
//!
//! Only the page is judged, never Noise's own UI thread:
//! - Ticks are coalesced: one handled less than `TICK / 2` after the last is
//!   dropped (ticks queued behind a Win32 modal loop drain together).
//! - A tick handled more than `HELD` after it was sent means the UI thread
//!   itself was held (the tray menu, a size or move loop, the system menu, a
//!   file dialog): the beat in flight is retired, as its answer was held too.
//! - A gap between ticks far longer than `TICK` (sleep, hibernation) starts
//!   over instead of counting as a stall.
//! - No beat is judged while a size/move or menu loop runs (`modal`), while a
//!   script dialog is open, or while a navigation is under way (at most
//!   `NAVIGATION_GRACE`).
//!
//! Recovery is bounded too: `Reloads` spaces automatic reloads out and gives
//! up after a few within `RECOVERY_WINDOW`, for each open page on its own
//! (`PageReloads`); `restart_history` allows
//! `MAX_RESTARTS` automatic restarts within that window, then Noise asks
//! the person instead.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const TICK: Duration = Duration::from_secs(10);
/// A beat unanswered this long is a stall.
const STALL: Duration = Duration::from_secs(30);
/// A tick this late means the machine was suspended, not the WebView.
const SUSPENDED: Duration = Duration::from_secs(25);
/// A tick handled this long after it was sent: the UI thread was held.
const HELD: Duration = Duration::from_secs(3);
/// A navigation that has not finished after this is judged again.
const NAVIGATION_GRACE: Duration = Duration::from_secs(30);

/// Size/move and menu loops on the main window: incremented on entering and
/// on leaving one (odd: inside). Set from the window subclass.
static MODAL: AtomicU32 = AtomicU32::new(0);

pub fn modal_loop(entered: bool) {
    let _ = MODAL.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
        // Stay consistent if an enter or exit was missed.
        Some(if (n % 2 == 1) == entered { n } else { n.wrapping_add(1) })
    });
}

pub fn modal_epoch() -> u32 {
    MODAL.load(Ordering::SeqCst)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Wait,
    /// Evaluate the beat script and report back with this number.
    Beat(u64),
    /// The page stopped answering: reload it.
    Reload,
    /// A reload did not help: restart Noise.
    Relaunch,
}

#[derive(Default)]
pub struct Watchdog {
    seq: u64,
    /// The beat in flight and when it was sent.
    beat: Option<(u64, Instant)>,
    reloaded: bool,
    last_tick: Option<Instant>,
    modal_seen: u32,
    dialog: bool,
    navigating_until: Option<Instant>,
}

impl Watchdog {
    /// A tick sent by the ticker at `sent`, handled at `now`; `modal` is
    /// `modal_epoch()`.
    pub fn tick(&mut self, sent: Instant, now: Instant, modal: u32) -> Action {
        let gap = self.last_tick.map(|t| now.saturating_duration_since(t));
        if gap.is_some_and(|g| g < TICK / 2) {
            return Action::Wait;
        }
        self.last_tick = Some(now);
        let modal_changed = std::mem::replace(&mut self.modal_seen, modal) != modal;
        let held = now.saturating_duration_since(sent) > HELD;
        if gap.is_some_and(|g| g > SUSPENDED) || held || modal_changed {
            self.beat = None;
        }
        if self.navigating_until.is_some_and(|until| now >= until) {
            self.navigating_until = None;
        }
        if held || modal % 2 == 1 || self.dialog || self.navigating_until.is_some() {
            self.beat = None;
            return Action::Wait;
        }
        match self.beat {
            None => {
                self.seq += 1;
                self.beat = Some((self.seq, now));
                Action::Beat(self.seq)
            }
            Some((_, at)) if now.saturating_duration_since(at) < STALL => Action::Wait,
            Some(_) => {
                self.beat = None;
                if std::mem::replace(&mut self.reloaded, true) {
                    Action::Relaunch
                } else {
                    Action::Reload
                }
            }
        }
    }

    /// The page answered beat `seq`. Returns true when this ends a stall
    /// (the page came back after a reload).
    pub fn answered(&mut self, seq: u64) -> bool {
        if self.beat.map(|(s, _)| s) != Some(seq) {
            return false;
        }
        self.beat = None;
        std::mem::take(&mut self.reloaded)
    }

    /// A top-level navigation started: the old document's beat is void and
    /// the new one gets `NAVIGATION_GRACE` to load. Its script dialog, if
    /// any, went with it.
    pub fn navigation_started(&mut self, now: Instant) {
        self.beat = None;
        self.dialog = false;
        self.navigating_until = Some(now + NAVIGATION_GRACE);
    }

    pub fn navigation_finished(&mut self) {
        self.beat = None;
        self.navigating_until = None;
    }

    /// The page opened (or closed) a blocking script dialog (alert,
    /// confirm, prompt): its script is stopped meanwhile.
    pub fn script_dialog(&mut self, open: bool) {
        self.beat = None;
        self.dialog = open;
    }
}

/// The span in which automatic reloads and restarts are counted.
pub const RECOVERY_WINDOW: Duration = Duration::from_secs(120);
/// Automatic restarts allowed within `RECOVERY_WINDOW`.
const MAX_RESTARTS: usize = 2;

#[derive(Debug, PartialEq, Eq)]
pub enum ReloadPlan {
    Now,
    After(Duration),
    /// Reloading has not helped: restart instead.
    Escalate,
}

/// Automatic page reloads (a stalled page, a failed renderer): the first at
/// once, then later and later, and after three within `RECOVERY_WINDOW`
/// none (a restart is next).
#[derive(Default)]
pub struct Reloads {
    at: Vec<Instant>,
}

impl Reloads {
    pub fn plan(&mut self, now: Instant) -> ReloadPlan {
        self.at.retain(|t| now.saturating_duration_since(*t) < RECOVERY_WINDOW);
        let plan = match self.at.len() {
            0 => ReloadPlan::Now,
            1 => ReloadPlan::After(Duration::from_secs(2)),
            2 => ReloadPlan::After(Duration::from_secs(10)),
            _ => return ReloadPlan::Escalate,
        };
        self.at.push(now);
        plan
    }
}

/// Numbers spaced-out reloads, unique across pages (a page's number can
/// come back: the launcher's is made again).
static NEXT_RELOAD: AtomicU64 = AtomicU64::new(0);

/// One open page's automatic reloads (rc.8 P8-M): its own `Reloads` budget
/// and the spaced-out reload it waits for. Another page's navigation or
/// reloads neither cancel that reload nor use up the budget, so a hidden
/// server that stalls is reloaded instead of escalating to a restart that
/// would drop the call on a healthy one.
#[derive(Default)]
pub struct PageReloads {
    reloads: Reloads,
    /// The spaced-out reload it waits for, if any.
    pending: Option<u64>,
}

impl PageReloads {
    /// Plan a reload of this page; for `After`, the number that `due` takes
    /// back when the wait is over. A newer plan replaces a reload waiting.
    pub fn plan(&mut self, now: Instant) -> (ReloadPlan, u64) {
        let plan = self.reloads.plan(now);
        let number = NEXT_RELOAD.fetch_add(1, Ordering::Relaxed) + 1;
        self.pending = matches!(plan, ReloadPlan::After(_)).then_some(number);
        (plan, number)
    }

    /// This page navigated (or reloaded): the reload it waited for is not
    /// needed any more.
    pub fn navigated(&mut self) {
        self.pending = None;
    }

    /// Whether spaced-out reload `number` is still wanted; once.
    pub fn due(&mut self, number: u64) -> bool {
        self.pending.take_if(|n| *n == number).is_some()
    }
}

/// Automatic restarts so far (`--restart-history`, Unix seconds): the
/// history to hand the next Noise, or None when `MAX_RESTARTS` happened
/// within `RECOVERY_WINDOW` already and Noise should ask the person.
pub fn restart_history(prev: &[u64], now: u64) -> Option<Vec<u64>> {
    let window = RECOVERY_WINDOW.as_secs();
    let mut recent: Vec<u64> = prev.iter().copied().filter(|t| *t <= now && now - t < window).collect();
    if recent.len() >= MAX_RESTARTS {
        return None;
    }
    recent.push(now);
    Some(recent)
}

pub fn parse_history(raw: &str) -> Vec<u64> {
    raw.split(',').filter_map(|t| t.trim().parse().ok()).take(16).collect()
}

pub fn format_history(history: &[u64]) -> String {
    history.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ticks `from..to` handled on time, outside any modal loop.
    fn ticks(w: &mut Watchdog, start: Instant, from: u32, to: u32) -> Vec<Action> {
        (from..to).map(|i| w.tick(start + TICK * i, start + TICK * i, 0)).collect()
    }

    fn on_time(w: &mut Watchdog, at: Instant) -> Action {
        w.tick(at, at, 0)
    }

    #[test]
    fn a_silent_page_is_reloaded_then_noise_restarts() {
        let start = Instant::now();
        let mut w = Watchdog::default();
        assert_eq!(on_time(&mut w, start), Action::Beat(1));
        assert!(!w.answered(1), "a healthy answer ends no stall");
        assert_eq!(on_time(&mut w, start + TICK), Action::Beat(2));
        // No answer: 30 s after the beat, a reload.
        assert_eq!(ticks(&mut w, start, 2, 5), [Action::Wait, Action::Wait, Action::Reload]);
        assert_eq!(on_time(&mut w, start + TICK * 5), Action::Beat(3));
        assert_eq!(ticks(&mut w, start, 6, 9), [Action::Wait, Action::Wait, Action::Relaunch]);
    }

    #[test]
    fn a_page_that_comes_back_after_a_reload_starts_over() {
        let start = Instant::now();
        let mut w = Watchdog::default();
        on_time(&mut w, start);
        assert_eq!(ticks(&mut w, start, 1, 4), [Action::Wait, Action::Wait, Action::Reload]);
        assert_eq!(on_time(&mut w, start + TICK * 4), Action::Beat(2));
        assert!(!w.answered(1), "a stale answer does not count");
        assert!(w.answered(2), "recovered");
        assert_eq!(on_time(&mut w, start + TICK * 5), Action::Beat(3));
        assert_eq!(ticks(&mut w, start, 6, 9), [Action::Wait, Action::Wait, Action::Reload]);
    }

    #[test]
    fn a_suspended_machine_is_not_a_stall() {
        let start = Instant::now();
        let mut w = Watchdog::default();
        assert_eq!(on_time(&mut w, start), Action::Beat(1));
        assert_eq!(on_time(&mut w, start + TICK), Action::Wait);
        // An hour asleep: the beat in flight is retired, a fresh one sent.
        let later = start + Duration::from_secs(3600);
        assert_eq!(on_time(&mut w, later), Action::Beat(2));
        assert_eq!(on_time(&mut w, later + TICK), Action::Wait);
    }

    /// Review finding 1: ticks queued behind a modal loop drain together.
    #[test]
    fn ticks_drained_after_a_modal_loop_are_not_a_stall() {
        let start = Instant::now();
        let mut w = Watchdog::default();
        assert_eq!(on_time(&mut w, start), Action::Beat(1));
        // A tray menu held the UI thread for 60 s: six ticks sent meanwhile
        // are all handled at once when it closes.
        let end = start + Duration::from_secs(61);
        let drained: Vec<Action> = (1..=6).map(|i| w.tick(start + TICK * i, end, 0)).collect();
        assert!(drained.iter().all(|a| *a == Action::Wait), "{drained:?}");
        // The held beat is retired: its late answer counts for nothing and
        // the next tick on time sends a fresh one.
        assert!(!w.answered(1));
        assert_eq!(on_time(&mut w, end + TICK), Action::Beat(2));
    }

    #[test]
    fn close_ticks_are_coalesced() {
        let start = Instant::now();
        let mut w = Watchdog::default();
        assert_eq!(on_time(&mut w, start), Action::Beat(1));
        for ms in [100, 1000, 4000] {
            assert_eq!(on_time(&mut w, start + Duration::from_millis(ms)), Action::Wait);
        }
        // Only ticks at least TICK / 2 apart count towards the stall: the
        // beat is still judged by wall-clock time since it was sent.
        assert_eq!(on_time(&mut w, start + Duration::from_secs(20)), Action::Wait);
        assert_eq!(on_time(&mut w, start + Duration::from_secs(30)), Action::Reload);
    }

    #[test]
    fn no_beat_is_judged_during_a_size_move_loop_a_dialog_or_a_navigation() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut w = Watchdog::default();
        assert_eq!(w.tick(at(0), at(0), 0), Action::Beat(1));
        // Dragging the window for 50 s (epoch 1: inside the loop).
        for s in [10, 20, 30, 40, 50] {
            assert_eq!(w.tick(at(s), at(s), 1), Action::Wait);
        }
        // Out of the loop (epoch 2): a fresh beat.
        assert_eq!(w.tick(at(60), at(60), 2), Action::Beat(2));
        // A loop that began and ended between two ticks retires the beat.
        assert_eq!(w.tick(at(70), at(70), 4), Action::Beat(3));
        // A confirm() dialog open for a minute.
        w.script_dialog(true);
        for s in [80, 90, 100, 110, 120, 130] {
            assert_eq!(w.tick(at(s), at(s), 4), Action::Wait);
        }
        w.script_dialog(false);
        assert_eq!(w.tick(at(140), at(140), 4), Action::Beat(4));
        // A navigation: no beat until it finishes, or its grace runs out.
        w.navigation_started(at(145));
        assert_eq!(w.tick(at(150), at(150), 4), Action::Wait);
        assert_eq!(w.tick(at(160), at(160), 4), Action::Wait);
        w.navigation_finished();
        assert_eq!(w.tick(at(170), at(170), 4), Action::Beat(5));
        w.navigation_started(at(175));
        assert_eq!(w.tick(at(180), at(180), 4), Action::Wait);
        assert_eq!(w.tick(at(200), at(200), 4), Action::Wait);
        assert_eq!(w.tick(at(210), at(210), 4), Action::Beat(6), "a navigation that never finishes is judged again");
    }

    #[test]
    fn the_modal_epoch_stays_consistent() {
        modal_loop(false);
        let before = modal_epoch();
        modal_loop(true);
        assert_eq!(modal_epoch(), before + 1);
        assert_eq!(modal_epoch() % 2, 1);
        modal_loop(true); // a nested or repeated enter
        assert_eq!(modal_epoch() % 2, 1);
        modal_loop(false);
        assert_eq!(modal_epoch() % 2, 0);
        modal_loop(false);
        assert_eq!(modal_epoch(), before + 2);
    }

    #[test]
    fn reloads_back_off_then_escalate() {
        let start = Instant::now();
        let mut r = Reloads::default();
        assert_eq!(r.plan(start), ReloadPlan::Now);
        assert_eq!(r.plan(start + Duration::from_secs(5)), ReloadPlan::After(Duration::from_secs(2)));
        assert_eq!(r.plan(start + Duration::from_secs(20)), ReloadPlan::After(Duration::from_secs(10)));
        assert_eq!(r.plan(start + Duration::from_secs(40)), ReloadPlan::Escalate);
        assert_eq!(r.plan(start + Duration::from_secs(60)), ReloadPlan::Escalate);
        // Two minutes after the first, one has aged out.
        assert_eq!(r.plan(start + Duration::from_secs(121)), ReloadPlan::After(Duration::from_secs(10)));
        // A quiet spell starts over.
        assert_eq!(r.plan(start + Duration::from_secs(1000)), ReloadPlan::Now);
    }

    /// Review M2: one page's navigation or reloads never cancel another's
    /// spaced-out reload or use up its budget.
    #[test]
    fn each_page_reloads_on_its_own() {
        let start = Instant::now();
        let (mut a, mut b) = (PageReloads::default(), PageReloads::default());
        assert!(matches!(a.plan(start), (ReloadPlan::Now, _)));
        let (plan, number) = a.plan(start + Duration::from_secs(5));
        assert_eq!(plan, ReloadPlan::After(Duration::from_secs(2)));
        // B navigates (Add server, an invite) and stalls meanwhile: its own
        // first reload is at once, and A still waits for its own.
        b.navigated();
        assert_eq!(b.plan(start + Duration::from_secs(6)).0, ReloadPlan::Now);
        assert!(!b.due(number), "not B's");
        assert!(a.due(number));
        assert!(!a.due(number), "once");
        // A's own navigation does cancel A's waiting reload.
        let (_, number) = a.plan(start + Duration::from_secs(20));
        a.navigated();
        assert!(!a.due(number));
        // A newer plan replaces the one waiting, and A's budget is spent
        // while B's is not.
        assert_eq!(a.plan(start + Duration::from_secs(30)).0, ReloadPlan::Escalate);
        assert_eq!(b.plan(start + Duration::from_secs(30)).0, ReloadPlan::After(Duration::from_secs(2)));
        // A page made again under the same id (the launcher) starts afresh,
        // and an old number is not its own.
        let mut launcher = PageReloads::default();
        assert!(!launcher.due(number));
        assert_eq!(launcher.plan(start).0, ReloadPlan::Now);
    }

    #[test]
    fn restarts_stop_after_two_within_two_minutes() {
        let t = 1_000_000;
        let first = restart_history(&[], t).unwrap();
        assert_eq!(first, [t]);
        let second = restart_history(&first, t + 30).unwrap();
        assert_eq!(second, [t, t + 30]);
        assert_eq!(restart_history(&second, t + 60), None, "a third within two minutes asks instead");
        // Later, the old restarts no longer count.
        assert_eq!(restart_history(&second, t + 140), Some(vec![t + 30, t + 140]));
        assert_eq!(restart_history(&second, t + 500), Some(vec![t + 500]));
        // A clock that went back drops the future entries.
        assert_eq!(restart_history(&[t + 9999], t), Some(vec![t]));
        assert_eq!(parse_history(&format_history(&second)), second);
        assert_eq!(parse_history("x,12,,13"), [12, 13]);
    }
}
