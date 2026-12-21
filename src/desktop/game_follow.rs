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

/// How long a followed game whose process cannot be looked up counts as still
/// running. A failed lookup (a process snapshot that could not be taken, an
/// unexpected `OpenProcess` error) says nothing about the game, so it must not
/// switch capture and per-app audio back to the launcher. A lookup that keeps
/// failing for this long hands the decision to the exit grace as if the game
/// had exited, so a share never stays on a game that is gone.
pub const UNKNOWN_LIVENESS_LIMIT: Duration = Duration::from_secs(30);

/// One process lookup for the followed game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    /// The process runs the expected executable.
    Alive,
    /// The process is gone, or its PID now belongs to another executable.
    Exited,
    /// The lookup itself failed; the process may still be running.
    Unknown,
}

/// Turns process lookups for the followed game into the `game_alive` flag of
/// [`GameFollower::evaluate`], treating failed lookups as alive for at most
/// [`UNKNOWN_LIVENESS_LIMIT`].
#[derive(Debug, Default)]
pub struct LivenessGate {
    /// The game `(pid, exe_name)` the failed lookups belong to.
    game: Option<(u32, String)>,
    unknown_since: Option<Instant>,
}

impl LivenessGate {
    pub fn resolve(&mut self, pid: u32, exe_name: &str, liveness: Liveness, now: Instant) -> bool {
        if self
            .game
            .as_ref()
            .is_none_or(|(p, e)| *p != pid || e != exe_name)
        {
            self.game = Some((pid, exe_name.to_owned()));
            self.unknown_since = None;
        }
        match liveness {
            Liveness::Alive => {
                self.unknown_since = None;
                true
            }
            Liveness::Exited => {
                self.unknown_since = None;
                false
            }
            Liveness::Unknown => {
                let since = *self.unknown_since.get_or_insert(now);
                now.saturating_duration_since(since) < UNKNOWN_LIVENESS_LIMIT
            }
        }
    }

    /// No game is followed any more.
    pub fn reset(&mut self) {
        self.game = None;
        self.unknown_since = None;
    }
}

/// Snapshot of one visible, shareable top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    /// Executable file name, ASCII lower-case (e.g. `"league of legends.exe"`).
    pub exe_name: String,
    pub title: String,
    /// Win32 window class name (e.g. `"GLFW30"`, `"LWJGL"`, `"SunAwtFrame"`).
    pub window_class: String,
    /// Ancestor `(pid, exe_name)` pairs from immediate parent upwards, used to
    /// disambiguate multi-instance launchers and games without guessing.
    pub ancestors: Vec<(u32, String)>,
    /// Window surface area (`width * height`) in pixels.
    pub area: u64,
}

/// Known launcher -> game process pairs.
struct LauncherRule {
    launchers: &'static [&'static str],
    games: &'static [&'static str],
    /// Return-target launchers (in priority order) when a share starts directly
    /// on the game process (e.g. League of Legends already in match). Empty for
    /// games whose lobby lives inside the game process itself.
    return_launchers: &'static [&'static str],
    /// True for Java/Minecraft rules where shared runtimes (`javaw.exe`) must
    /// be verified by Minecraft title or proven launcher lineage + LWJGL/GLFW
    /// surface (never from GLFW alone, never Java desktop/launcher UIs).
    minecraft_java: bool,
}

const MINECRAFT_LAUNCHERS: &[&str] = &[
    "minecraft.exe",
    "minecraftlauncher.exe",
    "prismlauncher.exe",
    "multimc.exe",
    "polymc.exe",
    "atlauncher.exe",
    "gdlauncher.exe",
    "gdlauncher-carbon.exe",
    "gdlauncher carbon.exe",
    "curseforge.exe",
    "modrinth app.exe",
    "ftb app.exe",
    "ftb-app.exe",
    "ftba.exe",
    "techniclauncher.exe",
    "lunar client.exe",
    "badlion client.exe",
    "feather launcher.exe",
    "feather.exe",
    "hmcl.exe",
    "plain craft launcher 2.exe",
    "pcl2.exe",
    "sklauncher.exe",
    "tlauncher.exe",
    "bakaxl.exe",
    "x minecraft launcher.exe",
    "xmcl.exe",
];

const LEAGUE_CLIENT_LAUNCHERS: &[&str] = &[
    "leagueclientux.exe",
    "leagueclientuxrender.exe",
    "leagueclient.exe",
];

const KNOWN_RULES: &[LauncherRule] = &[
    // League of Legends: client / Riot Client -> match process, and match ->
    // League client when sharing started already in game.
    LauncherRule {
        launchers: &[
            "leagueclientux.exe",
            "leagueclientuxrender.exe",
            "leagueclient.exe",
            "riotclientux.exe",
            "riotclientservices.exe",
        ],
        games: &["league of legends.exe"],
        return_launchers: LEAGUE_CLIENT_LAUNCHERS,
        minecraft_java: false,
    },
    // Valorant: Riot Client -> Unreal shipping binary.
    LauncherRule {
        launchers: &["riotclientux.exe", "riotclientservices.exe"],
        games: &["valorant-win64-shipping.exe"],
        return_launchers: &[],
        minecraft_java: false,
    },
    // Minecraft launchers (vanilla and modded) -> Java runtime running Minecraft
    // or Minecraft Bedrock.
    LauncherRule {
        launchers: MINECRAFT_LAUNCHERS,
        games: &["javaw.exe", "java.exe", "minecraft.windows.exe"],
        return_launchers: &[],
        minecraft_java: true,
    },
    // Battle.net launcher -> Blizzard games.
    LauncherRule {
        launchers: &["battle.net.exe"],
        games: &[
            "wow.exe",
            "wowclassic.exe",
            "wowt.exe",
            "wow_beta.exe",
            "overwatch.exe",
            "diablo iv.exe",
            "diablo iii64.exe",
            "d2r.exe",
            "hearthstone.exe",
            "heroesofthestorm_x64.exe",
            "starcraft ii.exe",
            "sc2_x64.exe",
        ],
        return_launchers: &[],
        minecraft_java: false,
    },
    // Final Fantasy XIV launcher -> DX11 client.
    LauncherRule {
        launchers: &["ffxivboot.exe", "ffxivboot64.exe", "ffxivlauncher.exe", "ffxivlauncher64.exe", "xivlauncher.exe"],
        games: &["ffxiv_dx11.exe"],
        return_launchers: &[],
        minecraft_java: false,
    },
];

/// Well-known standalone windowed game executables (never shared runtimes such
/// as `javaw.exe` or `electron.exe`).
const STANDALONE_GAMES: &[&str] = &[
    "minecraft.windows.exe",
    "cs2.exe",
    "dota2.exe",
    "r5apex.exe",
    "rocketleague.exe",
    "robloxplayerbeta.exe",
    "eldenring.exe",
    "bg3.exe",
    "bg3_dx11.exe",
    "terraria.exe",
    "stardew valley.exe",
    "factorio.exe",
    "rimworldwin64.exe",
    "pathofexile.exe",
    "pathofexilesteam.exe",
    "pathofexilex64.exe",
    "pathofexile2.exe",
    "pathofexile2steam.exe",
    "genshinimpact.exe",
    "starrail.exe",
    "deadlock.exe",
    "helldivers2.exe",
    "rustclient.exe",
    "escapefromtarkov.exe",
    "rainbowsix.exe",
    "rainbowsix_vulkan.exe",
    "destiny2.exe",
    "projectzomboid64.exe",
    "valheim.exe",
    "phasmophobia.exe",
    "among us.exe",
    "tslgame.exe",
    "gta5.exe",
    "gta5_enhanced.exe",
    "rdr2.exe",
    "cyberpunk2077.exe",
    "witcher3.exe",
    "skyrimse.exe",
    "fallout4.exe",
    "starfield.exe",
    "hades.exe",
    "hades2.exe",
    "hollow_knight.exe",
    "celeste.exe",
    "osu!.exe",
    "geometrydash.exe",
    "btd6.exe",
    "warframe.x64.exe",
    "lostark.exe",
    "blackdesert64.exe",
    "vrchat.exe",
    "tf_win64.exe",
    "left4dead2.exe",
    "portal2.exe",
    "subnautica.exe",
];

fn is_java_runtime(exe_name: &str) -> bool {
    matches!(exe_name, "javaw.exe" | "java.exe")
}

fn is_java_ui_class(window_class: &str) -> bool {
    window_class.eq_ignore_ascii_case("SunAwtFrame")
        || window_class.eq_ignore_ascii_case("SunAwtDialog")
        || window_class.starts_with("GlassWndClass")
        || window_class.starts_with("SWT_Window")
}

fn is_lwjgl_class(window_class: &str) -> bool {
    window_class.eq_ignore_ascii_case("GLFW30") || window_class.eq_ignore_ascii_case("LWJGL")
}

fn is_java_launcher_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    [
        "atlauncher",
        "technic launcher",
        "hmcl",
        "hello minecraft",
        "sklauncher",
        "tlauncher",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_minecraft_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    ["minecraft", "lunar client", "badlion", "feather client"]
        .iter()
        .any(|needle| lower.contains(needle))
}

pub(super) fn is_minecraft_launcher_exe(exe_name: &str) -> bool {
    MINECRAFT_LAUNCHERS.contains(&exe_name)
}

/// Java-based Minecraft launchers (ATLauncher, Technic, HMCL, SKlauncher) can
/// run inside `javaw.exe` with a Swing/JavaFX desktop UI window.
pub(super) fn is_java_minecraft_launcher(w: &WindowInfo) -> bool {
    is_java_runtime(&w.exe_name)
        && !is_lwjgl_class(&w.window_class)
        && is_java_launcher_title(&w.title)
}

/// Recognize a Minecraft Java or Bedrock game window without guessing from
/// GLFW/LWJGL alone and without matching Java launcher/IDE desktop UIs.
pub(super) fn is_minecraft_game_window(
    exe_name: &str,
    window_class: &str,
    title: &str,
    ancestors: &[(u32, String)],
) -> bool {
    if exe_name == "minecraft.windows.exe" {
        return true;
    }
    if !is_java_runtime(exe_name) {
        return false;
    }
    if is_java_ui_class(window_class) {
        return false;
    }
    if is_minecraft_title(title) && !is_java_launcher_title(title) {
        return true;
    }
    // Modpacks frequently replace the window title (e.g. "All the Mods 10",
    // "GT: New Horizons"). Require BOTH an LWJGL/GLFW 3D surface AND proven
    // process-tree lineage from a known Minecraft launcher.
    is_lwjgl_class(window_class)
        && ancestors
            .iter()
            .any(|(_, exe)| is_minecraft_launcher_exe(exe))
}

/// Recognize the windowed lobby and borderless or windowed match in the picker.
/// Never infer the process from a window title alone.
pub(super) fn league_window(name: &str) -> bool {
    matches!(
        name,
        "leagueclient.exe" | "leagueclientux.exe" | "leagueclientuxrender.exe" | "league of legends.exe"
    )
}

/// Priority rank for League client windows when returning from a match.
/// Prefer `leagueclientux.exe` (which owns the CEF process tree and audio)
/// over renderer/bootstrapper helper processes.
pub(super) fn league_client_rank(exe_name: &str) -> Option<usize> {
    LEAGUE_CLIENT_LAUNCHERS
        .iter()
        .position(|&name| name == exe_name)
}

/// Recognize supported windowed games without matching shared runtimes
/// such as arbitrary Java apps. Other games can use borderless fullscreen.
pub(super) fn game_executable(name: &str) -> bool {
    if is_java_runtime(name) {
        return false;
    }
    KNOWN_RULES
        .iter()
        .any(|rule| !rule.minecraft_java && rule.games.contains(&name))
        || STANDALONE_GAMES.contains(&name)
        || name.ends_with("-win64-shipping.exe")
}

/// Whether `exe_name` (ASCII lower-case) is a known game launcher in the table.
pub fn is_known_launcher(exe_name: &str) -> bool {
    KNOWN_RULES
        .iter()
        .any(|rule| rule.launchers.contains(&exe_name))
}

/// Whether `win` is a known game launcher window (including Java-hosted
/// Minecraft launchers such as ATLauncher, Technic, or HMCL).
pub fn is_known_launcher_window(win: &WindowInfo) -> bool {
    is_known_launcher(&win.exe_name) || is_java_minecraft_launcher(win)
}

/// Whether starting a share directly on `exe_name` (already in game) should
/// arm game-follow so closing the match transitions cleanly back to the lobby.
pub fn is_followable_game(exe_name: &str) -> bool {
    KNOWN_RULES
        .iter()
        .any(|rule| !rule.return_launchers.is_empty() && rule.games.contains(&exe_name))
}

fn rule_matches_origin(rule: &LauncherRule, origin: &WindowInfo) -> bool {
    rule.launchers.contains(&origin.exe_name.as_str())
        || (rule.minecraft_java && is_java_minecraft_launcher(origin))
}

fn rule_matches_candidate(rule: &LauncherRule, origin: &WindowInfo, candidate: &WindowInfo) -> bool {
    if !rule.games.contains(&candidate.exe_name.as_str()) {
        return false;
    }
    if !rule.minecraft_java {
        return true;
    }
    if candidate.exe_name == "minecraft.windows.exe" {
        return true;
    }
    if is_java_ui_class(&candidate.window_class) || is_java_launcher_title(&candidate.title) {
        return false;
    }
    // A title alone is fine for a picker suggestion, never for silently
    // switching both the picture and process audio to another Java window.
    if !is_lwjgl_class(&candidate.window_class) {
        return false;
    }
    if is_minecraft_title(&candidate.title) {
        return true;
    }
    // Custom-titled modded Minecraft: require BOTH an LWJGL/GLFW 3D surface
    // AND proven launcher lineage (either our shared launcher PID or a known
    // Minecraft launcher ancestor). Never guess from GLFW alone.
    candidate.ancestors.iter().any(|(pid, _)| *pid == origin.pid)
        || candidate
            .ancestors
            .iter()
            .any(|(_, exe)| is_minecraft_launcher_exe(exe))
}

/// Whether `candidate` matches a known launcher->game pair for `origin`.
pub fn matches_known_pair(origin: &WindowInfo, candidate: &WindowInfo) -> bool {
    if (candidate.hwnd, candidate.pid) == (origin.hwnd, origin.pid) {
        return false;
    }
    KNOWN_RULES
        .iter()
        .any(|rule| rule_matches_origin(rule, origin) && rule_matches_candidate(rule, origin, candidate))
}

fn is_known_root_ancestor(exe_name: &str) -> bool {
    is_known_launcher(exe_name)
        || matches!(exe_name, "riotclientservices.exe" | "leagueclient.exe")
}

/// Lineage confidence tier for a candidate game relative to `origin`:
/// - `3`: direct/transitive descendant of `origin.pid` (exact instance proof)
/// - `2`: shares a non-shell launcher ancestor with `origin` (e.g. LoL sibling)
/// - `1`: rule match with no competing launcher lineage
fn lineage_tier(origin: &WindowInfo, candidate: &WindowInfo) -> u8 {
    if candidate.ancestors.iter().any(|(pid, _)| *pid == origin.pid) {
        return 3;
    }
    let shared_launcher_ancestor = candidate.ancestors.iter().any(|(pid, exe)| {
        *pid != 0
            && is_known_root_ancestor(exe)
            && origin.ancestors.iter().any(|(opid, _)| opid == pid)
    });
    if shared_launcher_ancestor {
        return 2;
    }
    1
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
    origin: Option<WindowInfo>,
    /// Launchers eligible as a return target when started already in game.
    return_launchers: &'static [&'static str],
    mode: FollowMode,
    pending: Option<PendingIntent>,
    failed: HashMap<(isize, u32), Instant>,
    /// Top-level `(hwnd, pid)` pairs that already existed when the share started
    /// or when the last follow switch settled; ignored so pre-existing game
    /// windows never hijack an explicit launcher pick.
    baseline: HashSet<(isize, u32)>,
    /// PIDs present in `baseline`, used to identify pre-existing competing
    /// launcher instances in multi-instance setups.
    baseline_pids: HashSet<u32>,
    /// Set when the capture worker reports `SourceClosed` while follow-grace is
    /// active, so the scanner searches for replacement/return windows even if a
    /// closing window handle still briefly passes `IsWindow`.
    source_closed: bool,
}

impl GameFollower {
    pub fn new(origin: WindowInfo, mut baseline: HashSet<(isize, u32)>) -> Self {
        baseline.insert((origin.hwnd, origin.pid));
        let baseline_pids = baseline.iter().map(|(_, p)| *p).collect();
        let return_launchers = if league_window(&origin.exe_name) && is_known_launcher(&origin.exe_name) {
            LEAGUE_CLIENT_LAUNCHERS
        } else {
            &[]
        };
        Self {
            origin: Some(origin),
            return_launchers,
            mode: FollowMode::OnOrigin,
            pending: None,
            failed: HashMap::new(),
            baseline,
            baseline_pids,
            source_closed: false,
        }
    }

    /// Start following when the user began sharing already inside a
    /// launcher-coupled game (such as a live League of Legends match).
    pub fn from_game(game: WindowInfo, mut baseline: HashSet<(isize, u32)>) -> Option<Self> {
        let rule = KNOWN_RULES
            .iter()
            .find(|r| !r.return_launchers.is_empty() && r.games.contains(&game.exe_name.as_str()))?;
        baseline.insert((game.hwnd, game.pid));
        let baseline_pids = baseline.iter().map(|(_, p)| *p).collect();
        Some(Self {
            origin: None,
            return_launchers: rule.return_launchers,
            mode: FollowMode::OnGame {
                hwnd: game.hwnd,
                pid: game.pid,
                exe_name: game.exe_name,
                exited_at: None,
            },
            pending: None,
            failed: HashMap::new(),
            baseline,
            baseline_pids,
            source_closed: false,
        })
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

    pub fn is_source_closed(&self) -> bool {
        self.source_closed
    }

    /// A busy bridge or a window disappearing between scan and selection is
    /// not a failed capture. Retry on the next scan without a cooldown.
    pub fn defer(&mut self) {
        self.pending = None;
    }

    /// Remember that the currently captured window closed (WGC `SourceClosed`)
    /// so we search for a replacement or launcher without waiting on a stale
    /// cooldown.
    pub fn mark_source_closed(&mut self) {
        self.source_closed = true;
        self.clear_origin_cooldown();
    }

    /// Remember that the currently captured game window closed so we look for
    /// the launcher without waiting on a stale cooldown.
    pub fn clear_origin_cooldown(&mut self) {
        if let Some(origin) = &self.origin {
            self.failed
                .retain(|(h, p), _| *h != origin.hwnd || *p != origin.pid);
        } else {
            self.failed.clear();
        }
    }

    fn cooled_down(&self, w: &WindowInfo, now: Instant) -> bool {
        self.failed
            .get(&(w.hwnd, w.pid))
            .is_some_and(|at| now.saturating_duration_since(*at) < FAILED_TARGET_COOLDOWN)
    }

    /// Pick the single unambiguous best window from `(tier, window)` pairs.
    /// Multiple windows from the same PID pick the largest surface; distinct
    /// PIDs tying at the best tier fail safely by returning `None`.
    fn pick_unambiguous(scored: Vec<(u8, &WindowInfo)>) -> Option<&WindowInfo> {
        let best_tier = scored.iter().map(|(t, _)| *t).max()?;
        let top: Vec<&WindowInfo> = scored
            .into_iter()
            .filter_map(|(t, w)| (t == best_tier).then_some(w))
            .collect();
        let first_pid = top.first()?.pid;
        if top.iter().any(|w| w.pid != first_pid) {
            return None;
        }
        top.into_iter().max_by_key(|w| w.area)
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

        // Same-PID replacement (e.g. League replacing its loading HWND, or a
        // modded Minecraft splash window handing off to the main GLFW surface)
        // is allowed even if the new HWND was pre-created hidden in `baseline`.
        // For League, also allow reattaching to a newly spawned match PID if
        // the previous match process exited (e.g. quick reconnect before lobby).
        if let Some((hwnd, pid, exe)) = self.watching_game() {
            let same_pid = windows
                .iter()
                .filter(|w| {
                    w.pid == pid
                        && w.exe_name == exe
                        && (w.hwnd, w.pid) != (hwnd, pid)
                        // A Java-hosted launcher has the same executable as
                        // the game. Keep using the selected launcher's PID
                        // as evidence when a modpack replaces its window.
                        && (!is_java_runtime(exe)
                            || self.origin.as_ref().is_some_and(|origin| matches_known_pair(origin, w)))
                        && !self.cooled_down(w, now)
                })
                .max_by_key(|w| w.area);
            if let Some(next) = same_pid {
                let next = next.clone();
                self.pending = Some(PendingIntent::ToGame(next.clone()));
                return Some(FollowDecision::SwitchToGame(next));
            }
            if league_window(exe) && !game_alive {
                let restarted: Vec<(u8, &WindowInfo)> = windows
                    .iter()
                    .filter(|w| {
                        w.exe_name == exe
                            && (w.hwnd, w.pid) != (hwnd, pid)
                            && !self.baseline.contains(&(w.hwnd, w.pid))
                            && !self.cooled_down(w, now)
                    })
                    .map(|w| {
                        let tier = self
                            .origin
                            .as_ref()
                            .map_or(1, |origin| lineage_tier(origin, w));
                        (tier, w)
                    })
                    .collect();
                if let Some(next) = Self::pick_unambiguous(restarted) {
                    let next = next.clone();
                    self.pending = Some(PendingIntent::ToGame(next.clone()));
                    return Some(FollowDecision::SwitchToGame(next));
                }
            }
        }
        match &mut self.mode {
            FollowMode::OnOrigin => {
                let origin = self.origin.as_ref()?;
                // Pre-existing competing launcher instances (another launcher
                // open when the share began, or another instance of the same
                // launcher executable). A helper launcher spawned *after* start
                // (e.g. CurseForge -> Minecraft.exe) is not competing.
                let competing_launchers: HashSet<u32> = windows
                    .iter()
                    .filter(|w| {
                        w.pid != origin.pid
                            && is_known_launcher_window(w)
                            && (self.baseline_pids.contains(&w.pid)
                                || w.exe_name == origin.exe_name)
                    })
                    .map(|w| w.pid)
                    .collect();
                let is_origin_ancestor = |apid: u32| {
                    origin.ancestors.iter().any(|(opid, _)| *opid == apid)
                };
                let scored: Vec<(u8, &WindowInfo)> = windows
                    .iter()
                    .filter(|w| {
                        !self.baseline.contains(&(w.hwnd, w.pid))
                            && !self.cooled_down(w, now)
                            && matches_known_pair(origin, w)
                    })
                    .filter_map(|w| {
                        let tier = lineage_tier(origin, w);
                        // Exclude games proven to belong to a competing
                        // launcher instance (even if that launcher was
                        // minimized) unless `origin` itself is in their
                        // ancestor chain or the ancestor is shared with origin.
                        let from_competing = w.ancestors.iter().any(|(apid, exe)| {
                            *apid != origin.pid
                                && !is_origin_ancestor(*apid)
                                && (competing_launchers.contains(apid)
                                    || (is_known_launcher(exe)
                                        && (self.baseline_pids.contains(apid)
                                            || exe == &origin.exe_name)))
                        });
                        if tier < 3 && from_competing {
                            return None;
                        }
                        Some((tier, w))
                    })
                    .collect();
                let target = Self::pick_unambiguous(scored)?.clone();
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
                // to a relaunched instance of the matching launcher (preferring
                // `leagueclientux.exe` over renderer helper windows for LoL).
                let exact = self.origin.as_ref().and_then(|origin| {
                    windows.iter().find(|w| {
                        w.hwnd == origin.hwnd
                            && w.pid == origin.pid
                            && w.exe_name == origin.exe_name
                            && !self.cooled_down(w, now)
                    })
                });
                let back = exact
                    .or_else(|| {
                        if !self.return_launchers.is_empty() {
                            let ranked = windows
                                .iter()
                                .filter(|w| !self.cooled_down(w, now))
                                .filter_map(|w| {
                                    let rank = self
                                        .return_launchers
                                        .iter()
                                        .position(|&exe| exe == w.exe_name)?;
                                    // Higher score for earlier (preferred) rank.
                                    let tier = (self.return_launchers.len() - rank) as u8;
                                    Some((tier, w))
                                })
                                .collect();
                            if let Some(best) = Self::pick_unambiguous(ranked) {
                                return Some(best);
                            }
                        }
                        let origin = self.origin.as_ref()?;
                        let relaunched: Vec<(u8, &WindowInfo)> = windows
                            .iter()
                            .filter(|w| {
                                w.exe_name == origin.exe_name && !self.cooled_down(w, now)
                            })
                            .map(|w| (1, w))
                            .collect();
                        Self::pick_unambiguous(relaunched)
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
                self.source_closed = false;
                self.baseline.insert((target.hwnd, target.pid));
                self.baseline_pids.insert(target.pid);
                self.mode = FollowMode::OnGame {
                    hwnd: target.hwnd,
                    pid: target.pid,
                    exe_name: target.exe_name,
                    exited_at: None,
                };
                Some(true)
            }
            (PendingIntent::ToOrigin(target), true) => {
                self.source_closed = false;
                baseline.insert((target.hwnd, target.pid));
                self.baseline_pids = baseline.iter().map(|(_, p)| *p).collect();
                self.baseline = baseline;
                self.origin = Some(target);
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
            window_class: String::new(),
            ancestors: Vec::new(),
            area: 1920 * 1080,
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
        let mut mc = win(2, 20, "javaw.exe", "Minecraft* 1.21.4");
        assert!(!matches_known_pair(&launcher, &mc));
        mc.window_class = "GLFW30".into();
        let mut tool = win(4, 40, "javaw.exe", "Minecraft profile editor");
        tool.window_class = "UtilityWindow".into();
        assert!(!matches_known_pair(&launcher, &tool));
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
    fn failed_process_lookup_keeps_game_and_its_audio_until_the_limit() {
        let t = Instant::now();
        let client = win(100, 1000, "LeagueClientUx.exe", "League of Legends");
        let game = win(
            200,
            2000,
            "League of Legends.exe",
            "League of Legends (TM) Client",
        );
        let other_match = win(
            300,
            3000,
            "League of Legends.exe",
            "League of Legends (TM) Client",
        );
        let mut follower = GameFollower::new(client.clone(), base(&[&client]));
        assert!(
            follower
                .evaluate(std::slice::from_ref(&game), true, t)
                .is_some()
        );
        follower.settle(true, t, base(&[&client, &game]));
        let mut gate = LivenessGate::default();
        let exe = game.exe_name.as_str();
        let windows = [client.clone(), other_match.clone()];
        // Lookups fail well past RETURN_GRACE: neither the launcher nor
        // another League process takes over capture and per-app audio.
        for secs in [0, 1, 3, 10, 29] {
            let now = t + Duration::from_secs(secs);
            let alive = gate.resolve(game.pid, exe, Liveness::Unknown, now);
            assert!(alive, "unknown lookup at {secs}s");
            assert_eq!(follower.evaluate(&windows, alive, now), None);
        }
        // A successful lookup restarts the allowance.
        let now = t + Duration::from_secs(30);
        assert!(gate.resolve(game.pid, exe, Liveness::Alive, now));
        assert!(gate.resolve(
            game.pid,
            exe,
            Liveness::Unknown,
            now + Duration::from_secs(29)
        ));
        // Persistent failure ends in the normal exit path.
        let late = now + Duration::from_secs(29) + UNKNOWN_LIVENESS_LIMIT;
        assert!(!gate.resolve(game.pid, exe, Liveness::Unknown, late));
        // Exited is believed at once; a new game starts a new allowance.
        assert!(!gate.resolve(game.pid, exe, Liveness::Exited, late));
        assert!(gate.resolve(game.pid, exe, Liveness::Unknown, late));
        assert!(gate.resolve(
            other_match.pid,
            exe,
            Liveness::Unknown,
            late + UNKNOWN_LIVENESS_LIMIT
        ));
        gate.reset();
        assert!(gate.resolve(
            other_match.pid,
            exe,
            Liveness::Unknown,
            late + UNKNOWN_LIVENESS_LIMIT * 3
        ));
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

    fn win_ext(
        hwnd: isize,
        pid: u32,
        exe: &str,
        title: &str,
        window_class: &str,
        ancestors: &[(u32, &str)],
        area: u64,
    ) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid,
            exe_name: exe.to_ascii_lowercase(),
            title: title.to_owned(),
            window_class: window_class.to_owned(),
            ancestors: ancestors
                .iter()
                .map(|(p, e)| (*p, e.to_ascii_lowercase()))
                .collect(),
            area,
        }
    }

    #[test]
    fn lol_started_already_in_game_switches_to_client_then_next_match() {
        let match1 = win(200, 2000, "League of Legends.exe", "League of Legends (TM) Client");
        let riot = win(50, 500, "RiotClientUx.exe", "Riot Client");
        let render = win_ext(
            101,
            1001,
            "LeagueClientUxRender.exe",
            "League of Legends",
            "Chrome_WidgetWin_1",
            &[(1000, "leagueclientux.exe")],
            1920 * 1080,
        );
        let client = win_ext(
            100,
            1000,
            "LeagueClientUx.exe",
            "League of Legends",
            "RCLIENT",
            &[(900, "leagueclient.exe")],
            1280 * 720,
        );
        let t0 = Instant::now();
        assert!(is_followable_game("league of legends.exe"));
        assert!(!is_followable_game("javaw.exe"));
        assert!(!is_followable_game("wow.exe"));

        let mut follower =
            GameFollower::from_game(match1.clone(), base(&[&match1, &riot])).expect("LoL follower");
        assert!(follower.is_on_game());
        assert_eq!(
            follower.watching_game(),
            Some((200, 2000, "league of legends.exe"))
        );

        // Match ends: Riot Client alone must NEVER hijack an in-game share.
        let t1 = t0 + Duration::from_secs(60);
        follower.mark_source_closed();
        assert!(follower.is_source_closed());
        assert_eq!(follower.evaluate(std::slice::from_ref(&riot), false, t1), None);
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&riot), false, t1 + RETURN_GRACE),
            None
        );

        // League client appears alongside its renderer window: prefer LeagueClientUx.exe
        // even though the renderer appears earlier with a larger area.
        let t2 = t1 + RETURN_GRACE + Duration::from_secs(1);
        assert_eq!(
            follower.evaluate(&[riot.clone(), render, client.clone()], false, t2),
            Some(FollowDecision::SwitchToOrigin(client.clone()))
        );
        assert_eq!(follower.settle(true, t2, base(&[&riot, &client])), Some(false));
        assert!(!follower.is_on_game());
        assert!(!follower.is_source_closed());

        // Next match launches from the client: follow client -> game, then game -> client again.
        let match2 = win_ext(
            300,
            3000,
            "League of Legends.exe",
            "League of Legends (TM) Client",
            "RiotWindowClass",
            &[(900, "leagueclient.exe")],
            2560 * 1440,
        );
        assert_eq!(
            follower.evaluate(&[riot.clone(), client.clone(), match2.clone()], false, t2),
            Some(FollowDecision::SwitchToGame(match2.clone()))
        );
        assert_eq!(follower.settle(true, t2, base(&[&riot, &client, &match2])), Some(true));
        assert!(follower.is_on_game());

        let t3 = t2 + Duration::from_secs(90);
        assert_eq!(follower.evaluate(std::slice::from_ref(&client), false, t3), None);
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&client), false, t3 + RETURN_GRACE),
            Some(FollowDecision::SwitchToOrigin(client))
        );
    }

    #[test]
    fn lol_same_pid_replacement_reattaches_even_if_hwnd_was_precreated_in_baseline() {
        let loading = win(200, 2000, "League of Legends.exe", "League of Legends (TM) Client");
        let hidden_main = win(201, 2000, "League of Legends.exe", "League of Legends (TM) Client");
        let t0 = Instant::now();
        let mut follower =
            GameFollower::from_game(loading.clone(), base(&[&loading, &hidden_main])).unwrap();
        follower.mark_source_closed();
        assert_eq!(
            follower.evaluate(std::slice::from_ref(&hidden_main), true, t0),
            Some(FollowDecision::SwitchToGame(hidden_main))
        );
    }

    #[test]
    fn modded_minecraft_requires_launcher_lineage_and_never_guesses_from_glfw_alone() {
        let prism = win(10, 100, "PrismLauncher.exe", "Prism Launcher 9.2");
        let multimc = win(11, 101, "MultiMC.exe", "MultiMC");
        let modrinth = win(12, 102, "Modrinth App.exe", "Modrinth App");
        let hmcl_java = win_ext(13, 103, "javaw.exe", "HMCL 3.5.8 - Minecraft", "GlassWndClass-GlassWindowClass-2", &[], 1000 * 600);
        assert!(is_known_launcher("polymc.exe"));
        assert!(is_known_launcher("ftb app.exe"));
        assert!(is_known_launcher("gdlauncher-carbon.exe"));
        assert!(is_known_launcher("lunar client.exe"));
        assert!(is_known_launcher("badlion client.exe"));
        assert!(is_known_launcher("feather launcher.exe"));
        assert!(is_known_launcher("xmcl.exe"));
        assert!(is_known_launcher_window(&hmcl_java));

        // Custom modpack title with GLFW30 + proven Prism Launcher ancestor -> matches.
        let atm10 = win_ext(
            20,
            200,
            "javaw.exe",
            "All the Mods 10 - 1.21.1",
            "GLFW30",
            &[(100, "prismlauncher.exe")],
            1920 * 1080,
        );
        assert!(matches_known_pair(&prism, &atm10));
        assert!(is_minecraft_game_window(&atm10.exe_name, &atm10.window_class, &atm10.title, &atm10.ancestors));

        // 1.7.10 LWJGL modpack with MultiMC ancestor -> matches.
        let gtnh = win_ext(
            21,
            201,
            "javaw.exe",
            "GT: New Horizons 2.7.0",
            "LWJGL",
            &[(101, "multimc.exe")],
            1920 * 1080,
        );
        assert!(matches_known_pair(&multimc, &gtnh));

        // Arbitrary GLFW30 Java app with no Minecraft launcher ancestor and no Minecraft title -> NEVER matches.
        let dev_glfw = win_ext(
            22,
            202,
            "javaw.exe",
            "OpenGL Shader Sandbox",
            "GLFW30",
            &[(50, "idea64.exe")],
            1280 * 720,
        );
        assert!(!matches_known_pair(&prism, &dev_glfw));
        assert!(!matches_known_pair(&modrinth, &dev_glfw));
        assert!(!is_minecraft_game_window(&dev_glfw.exe_name, &dev_glfw.window_class, &dev_glfw.title, &dev_glfw.ancestors));

        // Java launcher UI titled with "Minecraft" (GlassWndClass / SunAwtFrame) -> NEVER matched as game.
        assert!(!matches_known_pair(&prism, &hmcl_java));
        assert!(!is_minecraft_game_window(&hmcl_java.exe_name, &hmcl_java.window_class, &hmcl_java.title, &hmcl_java.ancestors));

        // Java-hosted launcher (HMCL) spawns modded Minecraft -> matches via origin PID lineage.
        let hmcl_mc = win_ext(
            23,
            203,
            "javaw.exe",
            "Prominence II [RPG]",
            "GLFW30",
            &[(103, "javaw.exe")],
            1920 * 1080,
        );
        assert!(matches_known_pair(&hmcl_java, &hmcl_mc));
        let now = Instant::now();
        let mut follower = GameFollower::new(hmcl_java.clone(), base(&[&hmcl_java]));
        assert_eq!(
            follower.evaluate(&[hmcl_java.clone(), hmcl_mc.clone()], false, now),
            Some(FollowDecision::SwitchToGame(hmcl_mc.clone()))
        );
        follower.settle(true, now, base(&[&hmcl_java, &hmcl_mc]));
        let new_surface = WindowInfo { hwnd: 24, ..hmcl_mc };
        assert_eq!(
            follower.evaluate(&[hmcl_java, new_surface.clone()], true, now + Duration::from_secs(1)),
            Some(FollowDecision::SwitchToGame(new_surface))
        );
    }

    #[test]
    fn multi_instance_minecraft_follows_only_own_launcher_and_fails_safely_on_ambiguity() {
        let prism1 = win(10, 100, "PrismLauncher.exe", "Prism Launcher - Main");
        let prism2 = win(11, 200, "PrismLauncher.exe", "Prism Launcher - Alt");
        let t0 = Instant::now();

        // Both Prism instances exist at start; user shares prism1.
        let mut follower = GameFollower::new(prism1.clone(), base(&[&prism1, &prism2]));

        // Prism #2 launches a modded instance (even while Prism #2 is minimized / absent from `windows`):
        // must NOT hijack prism1's share.
        let mc_from_prism2 = win_ext(
            30,
            300,
            "javaw.exe",
            "Minecraft* 1.21.4",
            "GLFW30",
            &[(200, "prismlauncher.exe")],
            1920 * 1080,
        );
        assert_eq!(
            follower.evaluate(&[prism1.clone(), mc_from_prism2.clone()], false, t0),
            None
        );

        // Prism #1 launches its own custom-titled modpack -> Tier 3 match wins cleanly!
        let mc_from_prism1 = win_ext(
            31,
            301,
            "javaw.exe",
            "All the Mods 10",
            "GLFW30",
            &[(100, "prismlauncher.exe")],
            1920 * 1080,
        );
        assert_eq!(
            follower.evaluate(&[prism1.clone(), mc_from_prism2, mc_from_prism1.clone()], false, t0),
            Some(FollowDecision::SwitchToGame(mc_from_prism1))
        );

        // Ambiguity test: two distinct new Minecraft PIDs with NO lineage to origin tie at Tier 1 ->
        // must fail safely (return None) rather than guessing.
        let mut amb = GameFollower::new(prism1.clone(), base(&[&prism1]));
        let orphan_a = win_ext(40, 400, "javaw.exe", "Minecraft* 1.21.4", "GLFW30", &[], 1920 * 1080);
        let orphan_b = win_ext(41, 401, "javaw.exe", "Minecraft* 1.20.1", "GLFW30", &[], 1920 * 1080);
        assert_eq!(
            amb.evaluate(&[prism1.clone(), orphan_a, orphan_b], false, t0),
            None
        );

        // CurseForge -> newly launched Minecraft.exe (not in baseline) -> modded javaw.exe follows.
        let curse = win(50, 500, "CurseForge.exe", "CurseForge");
        let mc_launcher_helper = win_ext(51, 510, "Minecraft.exe", "Minecraft Launcher", "", &[(500, "curseforge.exe")], 1000 * 600);
        let cf_modpack = win_ext(
            52,
            520,
            "javaw.exe",
            "RLCraft 2.9.3",
            "LWJGL",
            &[(510, "minecraft.exe"), (500, "curseforge.exe")],
            1920 * 1080,
        );
        let mut cf_follower = GameFollower::new(curse.clone(), base(&[&curse]));
        assert_eq!(
            cf_follower.evaluate(&[curse, mc_launcher_helper, cf_modpack.clone()], false, t0),
            Some(FollowDecision::SwitchToGame(cf_modpack))
        );
    }
}
