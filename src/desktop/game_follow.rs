//! Automatic launcher-to-game window following for native Windows shares.
//!
//! Some games run their lobby/launcher and actual match in separate processes
//! and windows — notably League of Legends (`LeagueClientUx.exe` ->
//! `League of Legends.exe`). While the user shares a known launcher window,
//! this module watches for a newly launched matching game window to appear,
//! asks the live share bridge to switch capture (and per-app audio) onto it
//! without ending the share, and switches back to the launcher after the game
//! process exits.
//!
//! Pure logic only (no Win32 calls), so every rule and transition is unit
//! tested headlessly.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

/// Cooldown before retrying a target window whose capture preparation failed
/// (for example an exclusive-fullscreen game with Fullscreen Optimizations
/// disabled, where WGC `CreateForWindow` cannot obtain frames).
const FAILED_TARGET_COOLDOWN: Duration = Duration::from_secs(3);

/// Grace period after the followed game process exits before switching back to
/// the launcher, guarding against brief process/window teardown transitions.
pub const RETURN_GRACE: Duration = Duration::from_secs(2);

/// Snapshot of one visible, shareable top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    /// Executable file name, ASCII lower-case (e.g. `"league of legends.exe"`).
    pub exe_name: String,
    pub title: String,
}

/// Known launcher -> game process pairs.
struct LauncherRule {
    launchers: &'static [&'static str],
    games: &'static [&'static str],
    /// Optional case-insensitive substring required in the game window title
    /// (used for shared runtimes like `javaw.exe`).
    title_contains: Option<&'static str>,
}

const KNOWN_RULES: &[LauncherRule] = &[
    // League of Legends: client / Riot Client -> match process.
    LauncherRule {
        launchers: &[
            "leagueclientux.exe",
            "leagueclientuxrender.exe",
            "leagueclient.exe",
            "riotclientux.exe",
            "riotclientservices.exe",
        ],
        games: &["league of legends.exe"],
        title_contains: None,
    },
    // Valorant: Riot Client -> Unreal shipping binary.
    LauncherRule {
        launchers: &["riotclientux.exe", "riotclientservices.exe"],
        games: &["valorant-win64-shipping.exe"],
        title_contains: None,
    },
    // Minecraft launchers -> Java runtime running Minecraft.
    LauncherRule {
        launchers: &[
            "minecraft.exe",
            "minecraftlauncher.exe",
            "prismlauncher.exe",
            "multimc.exe",
            "atlauncher.exe",
            "gdlauncher.exe",
            "curseforge.exe",
            "modrinth app.exe",
        ],
        games: &["javaw.exe", "java.exe"],
        title_contains: Some("minecraft"),
    },
    // Battle.net launcher -> Blizzard games.
    LauncherRule {
        launchers: &["battle.net.exe"],
        games: &[
            "wow.exe",
            "wowclassic.exe",
            "overwatch.exe",
            "diablo iv.exe",
            "hearthstone.exe",
            "heroesofthestorm_x64.exe",
            "starcraft ii.exe",
            "sc2_x64.exe",
        ],
        title_contains: None,
    },
];

/// Recognize the windowed lobby and borderless or windowed match in the picker.
/// Never infer the process from a window title alone.
pub(super) fn league_window(name: &str) -> bool {
    matches!(
        name,
        "leagueclient.exe" | "leagueclientux.exe" | "leagueclientuxrender.exe" | "league of legends.exe"
    )
}

/// Recognize supported windowed games without matching shared runtimes
/// such as arbitrary Java apps. Other games can use borderless fullscreen.
pub(super) fn game_executable(name: &str) -> bool {
    KNOWN_RULES.iter().any(|rule| rule.title_contains.is_none() && rule.games.contains(&name))
}

/// Whether `exe_name` (ASCII lower-case) is a known game launcher in the table.
pub fn is_known_launcher(exe_name: &str) -> bool {
    KNOWN_RULES
        .iter()
        .any(|rule| rule.launchers.contains(&exe_name))
}

/// Whether `candidate` matches a known launcher->game pair for `origin`.
pub fn matches_known_pair(origin: &WindowInfo, candidate: &WindowInfo) -> bool {
    if (candidate.hwnd, candidate.pid) == (origin.hwnd, origin.pid) {
        return false;
    }
    KNOWN_RULES.iter().any(|rule| {
        rule.launchers.contains(&origin.exe_name.as_str())
            && rule.games.contains(&candidate.exe_name.as_str())
            && rule.title_contains.is_none_or(|needle| {
                candidate.title.to_ascii_lowercase().contains(needle)
            })
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowDecision {
    SwitchToGame(WindowInfo),
    SwitchToOrigin(WindowInfo),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FollowMode {
    OnOrigin,
    OnGame {
        hwnd: isize,
        pid: u32,
        exe_name: String,
        exited_at: Option<Instant>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingIntent {
    ToGame(WindowInfo),
    ToOrigin(WindowInfo),
}

/// Per-share state machine tracking a known launcher window and any followed game.
#[derive(Debug)]
pub struct GameFollower {
    origin: WindowInfo,
    mode: FollowMode,
    pending: Option<PendingIntent>,
    failed: HashMap<(isize, u32), Instant>,
    /// Top-level `(hwnd, pid)` pairs that already existed when the share started
    /// or when the last follow switch settled; ignored so pre-existing game
    /// windows never hijack an explicit launcher pick.
    baseline: HashSet<(isize, u32)>,
}

impl GameFollower {
    pub fn new(origin: WindowInfo, mut baseline: HashSet<(isize, u32)>) -> Self {
        baseline.insert((origin.hwnd, origin.pid));
        Self {
            origin,
            mode: FollowMode::OnOrigin,
            pending: None,
            failed: HashMap::new(),
            baseline,
        }
    }

    /// True while capture is currently following a companion game window
    /// rather than the originally shared launcher.
    pub fn is_on_game(&self) -> bool {
        matches!(self.mode, FollowMode::OnGame { .. })
    }

    /// The `(hwnd, pid, exe_name)` of the currently followed game window, if any.
    pub fn watching_game(&self) -> Option<(isize, u32, &str)> {
        match &self.mode {
            FollowMode::OnGame {
                hwnd,
                pid,
                exe_name,
                ..
            } => Some((*hwnd, *pid, exe_name.as_str())),
            FollowMode::OnOrigin => None,
        }
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A busy bridge or a window disappearing between scan and selection is
    /// not a failed capture. Retry on the next scan without a cooldown.
    pub fn defer(&mut self) {
        self.pending = None;
    }

    /// Remember that the currently captured game window closed so we look for
    /// the launcher without waiting on a stale cooldown.
    pub fn clear_origin_cooldown(&mut self) {
        self.failed
            .retain(|(h, p), _| *h != self.origin.hwnd || *p != self.origin.pid);
    }

    fn cooled_down(&self, w: &WindowInfo, now: Instant) -> bool {
        self.failed
            .get(&(w.hwnd, w.pid))
            .is_some_and(|at| now.saturating_duration_since(*at) < FAILED_TARGET_COOLDOWN)
    }

    /// Evaluate the current scan and decide whether the share should
    /// automatically switch to a newly launched known game window or back to
    /// its launcher after the game process exits.
    ///
    /// `game_alive` is checked independently of visibility (via `IsWindow` +
    /// same-PID / process liveness) so alt-tabbing out of an exclusive-fullscreen
    /// game never flips back to the launcher.
    pub fn evaluate(
        &mut self,
        windows: &[WindowInfo],
        game_alive: bool,
        now: Instant,
    ) -> Option<FollowDecision> {
        if self.pending.is_some() {
            return None;
        }
        self.failed
            .retain(|_, at| now.saturating_duration_since(*at) < FAILED_TARGET_COOLDOWN);

        // The scanner only supplies match candidates when the old HWND has
        // gone. League can replace it during loading without exiting, or
        // reconnect with a new process before the lobby is ready.
        if let Some((hwnd, pid, exe)) = self.watching_game()
            && league_window(exe)
            && let Some(next) = windows.iter().find(|w| {
                w.exe_name == exe
                    && (w.hwnd, w.pid) != (hwnd, pid)
                    && (w.pid == pid || !game_alive)
                    && !self.baseline.contains(&(w.hwnd, w.pid))
                    && !self.cooled_down(w, now)
            })
        {
            self.pending = Some(PendingIntent::ToGame(next.clone()));
            return Some(FollowDecision::SwitchToGame(next.clone()));
        }
        match &mut self.mode {
            FollowMode::OnOrigin => {
                let target = windows
                    .iter()
                    .find(|w| {
                        !self.baseline.contains(&(w.hwnd, w.pid))
                            && !self.cooled_down(w, now)
                            && matches_known_pair(&self.origin, w)
                    })?
                    .clone();
                self.pending = Some(PendingIntent::ToGame(target.clone()));
                Some(FollowDecision::SwitchToGame(target))
            }
            FollowMode::OnGame { exited_at, .. } => {
                if game_alive {
                    *exited_at = None;
                    return None;
                }
                let since = *exited_at.get_or_insert(now);
                if now.saturating_duration_since(since) < RETURN_GRACE {
                    return None;
                }
                // The game process exited and the grace period elapsed: switch
                // back to the original launcher window if it is still open, or
                // to a relaunched instance of the same launcher executable
                // (e.g. LoL's "Close client during game").
                let back = windows
                    .iter()
                    .find(|w| {
                        w.hwnd == self.origin.hwnd
                            && w.pid == self.origin.pid
                            && w.exe_name == self.origin.exe_name
                            && !self.cooled_down(w, now)
                    })
                    .or_else(|| {
                        windows.iter().find(|w| {
                            (w.exe_name == self.origin.exe_name
                                || (is_known_launcher(&self.origin.exe_name)
                                    && league_window(&self.origin.exe_name)
                                    && league_window(&w.exe_name)
                                    && is_known_launcher(&w.exe_name)))
                                && !self.cooled_down(w, now)
                        })
                    })?
                    .clone();
                self.pending = Some(PendingIntent::ToOrigin(back.clone()));
                Some(FollowDecision::SwitchToOrigin(back))
            }
        }
    }

    /// Return the new mode (game or launcher) on a successful switch.
    /// Refresh the pre-existing window snapshot on return to the launcher.
    /// On entry a replacement can already exist by the time capture commits.
    pub fn settle(
        &mut self,
        ok: bool,
        now: Instant,
        mut baseline: HashSet<(isize, u32)>,
    ) -> Option<bool> {
        let intent = self.pending.take()?;
        match (intent, ok) {
            (PendingIntent::ToGame(target), true) => {
                self.baseline.insert((target.hwnd, target.pid));
                self.mode = FollowMode::OnGame {
                    hwnd: target.hwnd,
                    pid: target.pid,
                    exe_name: target.exe_name,
                    exited_at: None,
                };
                Some(true)
            }
            (PendingIntent::ToOrigin(target), true) => {
                baseline.insert((target.hwnd, target.pid));
                self.baseline = baseline;
                self.origin = target;
                self.mode = FollowMode::OnOrigin;
                Some(false)
            }
            (PendingIntent::ToGame(target) | PendingIntent::ToOrigin(target), false) => {
                self.failed.insert((target.hwnd, target.pid), now);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(hwnd: isize, pid: u32, exe: &str, title: &str) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid,
            exe_name: exe.to_ascii_lowercase(),
            title: title.to_owned(),
        }
    }

    fn base(windows: &[&WindowInfo]) -> HashSet<(isize, u32)> {
        windows.iter().map(|w| (w.hwnd, w.pid)).collect()
    }

    #[test]
    fn lol_client_switches_to_match_and_back_to_client_after_exit_grace() {
        let client = win(100, 1000, "LeagueClientUx.exe", "League of Legends");
        let match_win = win(200, 2000, "League of Legends.exe", "League of Legends (TM) Client");
        let t0 = Instant::now();
        let mut follower = GameFollower::new(client.clone(), base(&[&client]));

        // Lobby only: stay on client.
        assert_eq!(follower.evaluate(std::slice::from_ref(&client), false, t0), None);
        assert!(!follower.is_on_game());

        // Match launches after share started: switch to League of Legends.exe.
        assert_eq!(
            follower.evaluate(&[client.clone(), match_win.clone()], false, t0),
            Some(FollowDecision::SwitchToGame(match_win.clone()))
        );
        // While switch is in flight, do not trigger another switch.
        assert_eq!(
            follower.evaluate(&[client.clone(), match_win.clone()], false, t0),
            None
        );
        assert_eq!(follower.settle(true, t0, base(&[&client, &match_win])), Some(true));
        assert!(follower.is_on_game());

        // During match: stay on game.
        assert_eq!(
            follower.evaluate(&[client.clone(), match_win.clone()], true, t0),
            None
        );

        // Match process exits: wait through RETURN_GRACE before switching back.
        let t1 = t0 + Duration::from_secs(60);
        assert_eq!(follower.evaluate(std::slice::from_ref(&client), false, t1), None);
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client), false, t1 + Duration::from_secs(1)),
            None
        );
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client), false, t1 + RETURN_GRACE),
            Some(FollowDecision::SwitchToOrigin(client.clone()))
        );
        assert_eq!(
            follower.settle(true, t1 + RETURN_GRACE, base(&[&client])),
            Some(false)
        );
        assert!(!follower.is_on_game());
    }

    #[test]
    fn lol_close_client_during_game_switches_back_to_relaunched_client() {
        let client1 = win(100, 1000, "LeagueClientUx.exe", "League of Legends");
        let match_win = win(200, 2000, "League of Legends.exe", "League of Legends (TM) Client");
        let client2 = win(300, 3000, "LeagueClientUx.exe", "League of Legends");
        let t0 = Instant::now();
        let mut follower = GameFollower::new(client1.clone(), base(&[&client1]));

        assert_eq!(
            follower.evaluate(std::slice::from_ref(&match_win), false, t0),
            Some(FollowDecision::SwitchToGame(match_win.clone()))
        );
        assert_eq!(follower.settle(true, t0, base(&[&match_win])), Some(true));

        // Match closed, client hasn't relaunched yet: record exit and wait.
        let t1 = t0 + Duration::from_secs(120);
        assert_eq!(follower.evaluate(&[], false, t1), None);

        // Client relaunches after grace period with a new HWND and PID: switch
        // back and adopt it as the new origin.
        let t2 = t1 + RETURN_GRACE + Duration::from_secs(1);
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client2), false, t2),
            Some(FollowDecision::SwitchToOrigin(client2.clone()))
        );
        assert_eq!(follower.settle(true, t2, base(&[&client2])), Some(false));
        assert!(!follower.is_on_game());

        // Next match follows from the relaunched client too.
        let match2 = win(400, 4000, "League of Legends.exe", "League of Legends (TM) Client");
        assert_eq!(
            follower.evaluate(&[client2, match2.clone()], false, t2),
            Some(FollowDecision::SwitchToGame(match2))
        );
    }

    #[test]
    fn riot_client_follows_lol_and_valorant() {
        let riot = win(10, 100, "RiotClientUx.exe", "Riot Client");
        let val = win(20, 200, "VALORANT-Win64-Shipping.exe", "VALORANT");
        let lol = win(30, 300, "League of Legends.exe", "League of Legends (TM) Client");
        assert!(is_known_launcher("riotclientux.exe"));
        assert!(matches_known_pair(&riot, &val));
        assert!(matches_known_pair(&riot, &lol));
    }

    #[test]
    fn minecraft_launcher_requires_minecraft_title_for_javaw() {
        let launcher = win(1, 10, "PrismLauncher.exe", "Prism Launcher");
        let mc = win(2, 20, "javaw.exe", "Minecraft* 1.21.4");
        let other_java = win(3, 30, "javaw.exe", "IntelliJ IDEA");
        assert!(is_known_launcher("prismlauncher.exe"));
        assert!(matches_known_pair(&launcher, &mc));
        assert!(!matches_known_pair(&launcher, &other_java));
    }

    /// W1: minimising or moving an ordinary app (Excel) must never switch to a
    /// sibling app in the same folder (Outlook).
    #[test]
    fn minimised_excel_never_switches_to_outlook() {
        let excel = win(10, 1000, "EXCEL.EXE", "Budget.xlsx - Excel");
        let outlook = win(20, 2000, "OUTLOOK.EXE", "Inbox - Outlook");
        let t0 = Instant::now();
        assert!(!is_known_launcher(&excel.exe_name));

        let mut follower = GameFollower::new(excel.clone(), base(&[&excel]));
        // Excel is minimised (absent from visible windows) and Outlook is new:
        // must never switch.
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&outlook), false, t0),
            None
        );
        // Same if Excel is visible alongside Outlook.
        assert_eq!(
            follower.evaluate(&[excel, outlook], false, t0),
            None
        );
        assert!(!follower.is_on_game());
    }

    /// W1: sharing File Explorer must never switch to a child process launched
    /// from the Start menu or taskbar, even a known game or fullscreen app.
    #[test]
    fn explorer_never_switches_to_a_child_process() {
        let explorer = win(10, 100, "explorer.exe", "Downloads");
        let mail = win(20, 200, "thunderbird.exe", "Mail");
        let game = win(30, 300, "League of Legends.exe", "League of Legends (TM) Client");
        let t0 = Instant::now();
        assert!(!is_known_launcher(&explorer.exe_name));

        let mut follower = GameFollower::new(explorer.clone(), base(&[&explorer]));
        assert_eq!(
            follower.evaluate(&[explorer.clone(), mail.clone(), game.clone()], false, t0),
            None
        );
        // Even if Explorer is minimised / on another desktop.
        assert_eq!(follower.evaluate(&[mail, game], false, t0), None);
        assert!(!follower.is_on_game());
    }

    /// W2a: a game window that already existed when the share started (or when
    /// the last switch settled) must not hijack the share.
    #[test]
    fn preexisting_game_window_does_not_trigger_switch() {
        let bnet = win(10, 100, "Battle.net.exe", "Battle.net");
        let existing_wow = win(20, 200, "Wow.exe", "World of Warcraft");
        let t0 = Instant::now();

        // WoW was already open when the user explicitly shared Battle.net.
        let mut follower = GameFollower::new(bnet.clone(), base(&[&bnet, &existing_wow]));
        assert_eq!(
            follower.evaluate(&[bnet.clone(), existing_wow.clone()], false, t0),
            None
        );
        assert!(!follower.is_on_game());

        // A newly launched game window (not in the baseline) DOES follow.
        let new_overwatch = win(30, 300, "Overwatch.exe", "Overwatch");
        assert_eq!(
            follower.evaluate(&[bnet.clone(), existing_wow.clone(), new_overwatch.clone()], false, t0),
            Some(FollowDecision::SwitchToGame(new_overwatch.clone()))
        );
        assert_eq!(
            follower.settle(true, t0, base(&[&bnet, &existing_wow, &new_overwatch])),
            Some(true)
        );

        // When Overwatch exits and we return to Battle.net, the still-open
        // pre-existing WoW window is in the post-switch baseline too, so it
        // must not immediately hijack the share after returning to Battle.net.
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(
            follower.evaluate(&[bnet.clone(), existing_wow.clone()], false, t1),
            None
        );
        assert_eq!(
            follower.evaluate(&[bnet.clone(), existing_wow.clone()], false, t1 + RETURN_GRACE),
            Some(FollowDecision::SwitchToOrigin(bnet.clone()))
        );
        assert_eq!(
            follower.settle(true, t1 + RETURN_GRACE, base(&[&bnet, &existing_wow])),
            Some(false)
        );
        assert_eq!(
            follower.evaluate(&[bnet, existing_wow], false, t1 + RETURN_GRACE + Duration::from_secs(2)),
            None
        );
    }

    /// W2b: alt-tabbing out of an exclusive-fullscreen game minimises the game
    /// window (removing it from the visible list) while its process stays alive;
    /// the share must NOT flip back to the launcher until the process exits and
    /// the grace period elapses.
    #[test]
    fn alt_tab_out_of_fullscreen_game_does_not_flip_back_to_launcher() {
        let client = win(100, 1000, "LeagueClientUx.exe", "League of Legends");
        let match_win = win(200, 2000, "League of Legends.exe", "League of Legends (TM) Client");
        let t0 = Instant::now();
        let mut follower = GameFollower::new(client.clone(), base(&[&client]));

        assert_eq!(
            follower.evaluate(&[client.clone(), match_win.clone()], false, t0),
            Some(FollowDecision::SwitchToGame(match_win.clone()))
        );
        assert_eq!(follower.settle(true, t0, base(&[&client, &match_win])), Some(true));

        // Alt-tab: match_win is minimised (absent from visible `windows`),
        // launcher is visible, but `game_alive` is still true.
        let t1 = t0 + Duration::from_secs(10);
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client), true, t1),
            None
        );
        // Even staying alt-tabbed far longer than RETURN_GRACE must not flip back.
        let t2 = t1 + Duration::from_secs(300);
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client), true, t2),
            None
        );
        assert!(follower.is_on_game());

        // Now the game process genuinely exits: still wait RETURN_GRACE.
        let t3 = t2 + Duration::from_secs(5);
        assert_eq!(follower.evaluate(std::slice::from_ref(&client), false, t3), None);
        // If liveness briefly returns before grace ends, the exit timer resets.
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client), true, t3 + Duration::from_secs(1)),
            None
        );
        let t4 = t3 + Duration::from_secs(2);
        assert_eq!(follower.evaluate(std::slice::from_ref(&client), false, t4), None);
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client), false, t4 + RETURN_GRACE),
            Some(FollowDecision::SwitchToOrigin(client))
        );
    }

    #[test]
    fn league_retries_a_busy_bridge_and_reattaches_to_a_recreated_match() {
        let t = Instant::now();
        let lobby = win(1, 10, "LeagueClientUxRender.exe", "League of Legends");
        // The lobby closed. A new process can reuse its handle.
        let first = win(1, 20, "League of Legends.exe", "Loading");
        let replaced = win(3, 20, "League of Legends.exe", "Match");
        let restarted = win(4, 30, "League of Legends.exe", "Reconnect");
        let other = win(5, 40, "other.exe", "League of Legends");
        assert!(is_known_launcher(&lobby.exe_name) && league_window(&lobby.exe_name));
        assert!(league_window(&first.exe_name) && !league_window(&other.exe_name));
        let mut f = GameFollower::new(lobby, HashSet::new());
        assert!(f.evaluate(std::slice::from_ref(&first), false, t).is_some());
        f.defer();
        assert!(f.evaluate(std::slice::from_ref(&first), false, t).is_some());
        f.settle(true, t, base(&[&first, &replaced]));
        assert_eq!(f.evaluate(std::slice::from_ref(&restarted), true, t), None);
        assert_eq!(f.evaluate(&[other, replaced.clone()], true, t),
            Some(FollowDecision::SwitchToGame(replaced.clone())));
        f.settle(true, t, base(&[&replaced]));
        assert_eq!(f.evaluate(std::slice::from_ref(&restarted), false, t),
            Some(FollowDecision::SwitchToGame(restarted.clone())));
        f.settle(true, t, base(&[&restarted]));
        let back = win(6, 50, "LeagueClientUx.exe", "League of Legends");
        assert_eq!(f.evaluate(std::slice::from_ref(&back), false, t), None);
        assert_eq!(f.evaluate(std::slice::from_ref(&back), false, t + RETURN_GRACE),
            Some(FollowDecision::SwitchToOrigin(back.clone())));
    }

    #[test]
    fn failed_target_respects_cooldown_before_retry() {
        let client = win(100, 1000, "LeagueClientUx.exe", "League of Legends");
        let match_win = win(200, 2000, "League of Legends.exe", "League of Legends (TM) Client");
        let t0 = Instant::now();
        let mut follower = GameFollower::new(client.clone(), base(&[&client]));

        assert!(
            follower
                .evaluate(&[client.clone(), match_win.clone()], false, t0)
                .is_some()
        );
        assert_eq!(follower.settle(false, t0, HashSet::new()), None);
        assert!(!follower.is_on_game());

        // Immediately after failure: cooled down, do not hammer WGC.
        assert_eq!(
            follower.evaluate(
                &[client.clone(), match_win.clone()],
                false,
                t0 + Duration::from_secs(2)
            ),
            None
        );
        // After cooldown expires: retry cleanly.
        assert_eq!(
            follower.evaluate(
                &[client, match_win.clone()],
                false,
                t0 + FAILED_TARGET_COOLDOWN
            ),
            Some(FollowDecision::SwitchToGame(match_win))
        );
    }
}
