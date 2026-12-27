//! Native Rust + Microsoft Edge WebView2 desktop shell for Noise on Windows.
//!
//! Replaces the legacy C# 5 WinForms client with a single-codebase GPU-composited
//! UI (`src/browser/`), native Win32 global Push-to-Talk (including Mouse 4/5) and
//! Mute/Deafen hooks, Windows system tray, dark DWM titlebar, single-instance lock,
//! persistent WebView2 profile, and pure-Rust GitHub Releases update checks.

pub mod caption;
mod caption_window;
pub mod context_menu;
pub mod ducking;
pub mod host_state;
mod frames;
mod fullscreen;
mod gateway;
pub mod config;
mod dialog;
pub mod game_follow;
pub mod hotkeys;
pub mod icon;
pub mod identity_backup;
pub mod identity_signer;
pub mod lifecycle;
pub mod log;
mod native_share;
mod native_watch;
mod notify;
mod offline_shell;
mod overlay;
mod placement;
mod session_store;
pub mod reachability;
mod servers;
mod share_sources;
mod streaming;
mod taskbar;
pub mod text;
pub mod tray;
mod tray_devices;
pub mod updater;
mod watchdog;
pub mod zoom;
#[cfg(test)]
mod webview_graphics;

use std::{
    borrow::Cow,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use serde::Deserialize;
use serde_json::{Value, json};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    platform::windows::WindowExtWindows,
    window::{Icon as WindowIcon, Window, WindowBuilder},
};
use tray_icon::{
    Icon as TrayIconImage, MouseButton, MouseButtonState, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};
use wry::{
    NewWindowResponse, PageLoadEvent, PermissionKind, PermissionResponse, WebContext,
    WebViewBuilder, WebViewBuilderExtWindows, http,
};

use crate::desktop::{
    config::{DesktopConfig, DesktopPrefs, normalize_server_url, webview_data_dir},
    hotkeys::HotkeyEvent,
    icon::{TrayStatus, Voice, render_noise_icon_rgba},
};

/// Noise for Windows' version: a release candidate says so (2.0.0-rc.3;
/// `[package.metadata.noise] desktop_prerelease` in Cargo.toml).
pub const VERSION: &str = env!("NOISE_DESKTOP_VERSION");

const LAUNCHER_URL: &str = "http://noise.localhost/";
const LAUNCHER_HTML: &str = include_str!("launcher.html");
/// Every page keeps running while hidden (an open server stays online, in
/// voice too): no timer throttling, backgrounding or occlusion.
const BROWSER_ARGS: &str = "--disable-background-timer-throttling --disable-renderer-backgrounding --disable-features=CalculateNativeWinOcclusion,IntensiveWakeUpThrottling --autoplay-policy=no-user-gesture-required";

fn browser_args(adapter: Option<(i32, u32)>) -> String {
    match adapter {
        Some((hi, lo)) => format!("{BROWSER_ARGS} --use-angle=d3d11 --use-adapter-luid={hi},{lo}"),
        None => BROWSER_ARGS.to_owned(),
    }
}

// A cold Windows process launch alone can take 1.5 s. Start in parallel
// with window creation and bound total waiting, including helper launch.
const ADAPTER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

const BRIDGE_JS: &str = r#"(function () {
  if (window.__noiseDesktop) return;
  let nextId = 1;
  const docToken = Math.random().toString(36).slice(2) + '-' + Date.now().toString(36);
  let browserShare = { active: false };
  const browserShareSending = () => !!browserShare.active && !(browserShare.canPause && browserShare.paused);
  const pending = new Map();
  function invoke(cmd, payload) {
    return new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      try {
        window.ipc.postMessage(JSON.stringify({ id, doc: docToken, cmd, payload: payload || {} }));
      } catch (err) {
        pending.delete(id);
        reject(err);
      }
    });
  }
  // Sensitive native actions (source picker, global key capture, opening an
  // external browser link) require a click or key press in the top-level page
  // (the app checks the page's origin, document and window state again).
  function gesture(cmd, payload, why) {
    if (window !== window.top || !(navigator.userActivation && navigator.userActivation.isActive)) {
      return Promise.reject(new Error(why || 'Open the picker from a click'));
    }
    return invoke(cmd, payload);
  }
  function topOnly(cmd, payload) {
    if (window !== window.top) {
      return Promise.reject(new Error('Inactive server'));
    }
    return invoke(cmd, payload);
  }
  window.__noiseDesktop = {
    platform: 'windows',
    gatewayRetry: true,
    // W199 / N1b I9: starts false and is flipped to true by WebView2 only
    // after `ContextMenuRequested` is actually registered on this WebView.
    systemTextMenu: false,
    invoke,
    getState: () => invoke('getState'),
    nativeWatchCodecs: () => invoke('nativeWatchCodecs'),
    startNativeWatch: (opts) => invoke('startNativeWatch', opts),
    placeNativeWatch: (opts) => invoke('placeNativeWatch', opts),
    stopNativeWatch: (opts) => invoke('stopNativeWatch', opts),
    startNativeShare: (opts) => invoke('startNativeShare', opts),
    stopNativeShare: (opts) => invoke('stopNativeShare', opts),
    resumeNativeShare: (opts) => gesture('resumeNativeShare', opts || {}, 'Resume sharing from a click'),
    openSharePicker: (opts) => gesture('openSharePicker', opts || {}),
    listShareSources: (pickerId) => invoke('listShareSources', { pickerId }),
    selectShareSource: (pickerId, id) => gesture('selectShareSource', { pickerId, id }),
    closeSharePicker: (pickerId) => invoke('closeSharePicker', { pickerId }),
    updateNativeShare: (opts) => invoke('updateNativeShare', opts),
    cancelShareUpdate: (opts) => invoke('cancelShareUpdate', opts),
    // The page's session ended in place (sign-out, a lost room): the app
    // retires its pickers, handles, frame operations and share, or only the
    // selections when the named share (`keepShareId`) stays live.
    retireShares: (opts) => invoke('retireNativeShares', opts),
    setPrefs: (prefs) => invoke('setPrefs', prefs),
    setStartAtLogin: enabled => gesture('setPrefs', { launchOnStartup: enabled }, 'Change Start at login from a click')
      .then(prefs => prefs.launchOnStartup),
    // The page's sign-in for this server, kept across restarts (DPAPI).
    saveSession: (session) => invoke('saveSession', {
      session: JSON.stringify(session || {}),
      build: window.document?.querySelector('meta[name="noise-build"]')?.content,
    }),
    cacheOfflineClient: (build) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'cacheOfflineClient', payload: { build } })); } catch {}
    },
    loadSession: () => invoke('loadSession').then((s) => (s ? JSON.parse(s) : null)),
    clearSession: () => invoke('clearSession'),
    // Removes only the kept session, and only if its token is `token` (an
    // expired sign-in); the Noise ID link stays. Resolves whether it went.
    discardExpiredSession: (token) => invoke('discardExpiredSession', { token: typeof token === 'string' ? token : '' }),
    // Trusted native Noise ID signer (focused current trusted server page only).
    getIdentityStatus: (opts) => topOnly('getIdentityStatus', opts || {}),
    signIdentityBind: (req) => gesture('signIdentityBind', req || {}, 'Link your Noise ID from a click'),
    commitIdentityBinding: (proof) => topOnly('commitIdentityBinding', proof || {}),
    signDmRoute: (req) => gesture('signDmRoute', req || {}, 'Confirm DM home from a click'),
    clearIdentityBinding: () => topOnly('clearIdentityBinding', {}),
    openLauncher: () => invoke('openLauncher'),
    openServer: (url, name) => invoke('openServer', { url, name }),
    removeServer: (url) => invoke('removeServer', { url }),
    capturePttKey: () => gesture('capturePttKey', {}, 'Start key capture from a click'),
    // Whether the app's push to talk key is physically down now (the app
    // also brings its own held state in line).
    pttKeyDown: () => invoke('pttKeyState'),
    // A global mute or deafen combination ({ vk, mods, label }); rejects
    // "Cancelled" on Escape. `setPrefs` takes it as muteVk/muteMods or
    // deafenVk/deafenMods and rejects a binding the app refuses.
    captureHotkey: (opts) => gesture('captureHotkey', opts || {}, 'Start key capture from a click'),
    cancelCaptureHotkey: () => invoke('cancelCapturePttKey'),
    checkUpdates: () => invoke('checkUpdates'),
    prepareUpdate: (version) => gesture('prepareUpdate', { version }, 'Update Noise from a click'),
    installUpdate: (version) => invoke('installUpdate', { version }),
    openExternal: (url) => gesture('openExternal', { url }, 'Open links from a click'),
    // WebView2 asks again for this server's microphone and clipboard.
    resetSitePermissions: () => gesture('resetSitePermissions', {}, 'Reset permissions from a click'),
    reachabilityProbe: (accepted) => invoke('reachabilityProbe', accepted),
    reportGameOverlay: (payload) => {
      if (window !== window.top) return;
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'reportGameOverlay', payload })); } catch {}
    },
    reportVoiceState: (state) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'reportVoiceState', payload: state || {} })); } catch {}
    },
    reportBrowserShare: (info) => {
      if (window !== window.top) return;
      const payload = info && typeof info === 'object'
        ? { active: !!info.active, screen: info.screen === true, canPause: info.canPause === true, paused: info.paused === true }
        : { active: !!info };
      browserShare = payload;
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'reportBrowserShare', payload })); } catch {}
    },
    // WebView2 can evaluate this even while the latest IPC is still in flight.
    __browserShareSending: browserShareSending,
    // The original lock handler may have run while this script was queued.
    __retryBrowserShare() {
      if (window !== window.top) return;
      if (!browserShareSending()) {
        window.__noiseDesktop.reportBrowserShare(browserShare);
        return;
      }
      window.dispatchEvent(new CustomEvent('noise-desktop-action', { detail: { action: 'stop-browser-share' } }));
    },
    // The app's push to talk ({ ptt: pressed }), mute or deafen key
    // ({ action: 'toggle-mute' | 'toggle-deafen' }) pressed in this page
    // while another open server is in voice: the app's hook does not see
    // keys while Noise is in front, so the page hands them on.
    voiceKey: (key) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'voiceKey', payload: key || {} })); } catch {}
    },
    // The page's unread counts ({ dms, mentions }), for the server rail of
    // the other open servers (`noise-desktop-servers`).
    reportUnread: (counts) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'reportUnread', payload: counts || {} })); } catch {}
    },
    // A Noise-branded Windows notification ({ title, body, channelId }); a
    // click shows Noise and fires `noise-desktop-notification` with channelId.
    notify: (note) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'notify', payload: note || {} })); } catch {}
    },
    setRemoteSpeech: (active) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'setRemoteSpeech', payload: { active: active === true } })); } catch {}
    },
    __resolve(id, ok, value, doc) {
      if (doc !== undefined && doc !== docToken) return;
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (ok) entry.resolve(value);
      else entry.reject(new Error(typeof value === 'string' ? value : 'Desktop command failed'));
    },
  };
  // A page can replace a live WebRTC track well before its next share
  // report. Observe the actual picker in the top-level WebView, including
  // older pages. A pick is a privacy hold only, never a new live share.
  const devices = navigator.mediaDevices;
  if (window === window.top && typeof devices?.getDisplayMedia === 'function') {
    const pick = devices.getDisplayMedia;
    let holds = 0;
    function privacy(held) {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'browserCapturePrivacy', payload: { held } })); } catch {}
    }
    devices.getDisplayMedia = async function (...args) {
      if (++holds === 1) privacy(true);
      let held = true;
      const release = () => {
        if (!held) return;
        held = false;
        if (--holds === 0) privacy(false);
      };
      try {
        // Preserve the original user activation. There is no await before pick.
        const stream = await pick.apply(this, args);
        const [track] = stream.getVideoTracks();
        const kind = track?.getSettings?.().displaySurface;
        if (!track || track.readyState === 'ended' || kind === 'window' || kind === 'browser') {
          release();
        } else {
          // A monitor or unknown kind stays protected through replaceTrack
          // and rollback. Programmatic stop does not fire the ended event.
          track.addEventListener('ended', release, { once: true });
          const stop = track.stop;
          track.stop = function (...args) {
            const result = stop.apply(this, args);
            if (this === track) release();
            return result;
          };
        }
        return stream;
      } catch (error) {
        release();
        throw error;
      }
    };
  }
  // Local encrypted Noise ID backup/restore is strictly launcher-only.
  if (location.origin === 'http://noise.localhost' || location.origin === 'https://noise.localhost') {
    window.__noiseDesktop.backupNoiseId = (passphrase) => gesture('backupNoiseId', { passphrase }, 'Back up from a click');
    window.__noiseDesktop.chooseNoiseIdBackup = () => gesture('chooseNoiseIdBackup', {}, 'Choose a file from a click');
    window.__noiseDesktop.restoreNoiseId = (opts) => topOnly('restoreNoiseId', opts || {});
    window.__noiseDesktop.cancelNoiseIdRestore = (token) => topOnly('cancelNoiseIdRestore', { token });
    window.__noiseDesktop.getLocalIdentity = () => topOnly('launcherIdentityInfo', {});
  }
  // A blocking script dialog stops the page's script, and with it the
  // app's liveness check: the app hears when one opens and closes.
  for (const name of ['alert', 'confirm', 'prompt']) {
    const real = window[name];
    if (typeof real !== 'function') continue;
    const note = (open) => {
      try { window.ipc.postMessage(JSON.stringify({ id: 0, cmd: 'scriptDialog', payload: { open } })); } catch {}
    };
    window[name] = function (...args) {
      note(true);
      try { return real.apply(this, args); } finally { note(false); }
    };
  }
})();"#;

#[derive(Debug)]
enum UserEvent {
    TaskbarChanged,
    WatchReleased(u64),
    WatchUpdate { doc_gen: u64, token: u64, value: Value },
    /// A message from page `page` (`servers.rs`: an open server, or the
    /// launcher).
    Ipc { page: u64, origin_url: String, body: String },
    IpcReply { id: u64, doc_gen: u64, doc_token: Option<String>, ok: bool, value: Value },
    /// v1 streaming bridge (WP8): a line from a share's helper, its exit,
    /// a host write's outcome, a finished catalogue listing, and the
    /// encoder capability probe.
    ShareHelper { token: u64, line: crate::share_bridge::HelperLine },
    ShareHelperExit(u64),
    /// A write to a v1 helper's stdin failed (WP14 item 26).
    ShareHelperWriteFailed(u64),
    ShareWrite { token: u64, update: Option<u64>, outcome: crate::share_bridge::WriteOutcome },
    ShareSources {
        doc: crate::share_bridge::Document,
        sources: Vec<crate::share_bridge::NativeSource<share_sources::SourceKey>>,
    },
    /// A direct child frame of the top-level page was created, posted a
    /// message from its document `doc`, or lost that document (navigation,
    /// or the frame was destroyed). See `frames.rs`.
    FrameCreated { key: u64 },
    FrameMessage { key: u64, doc: u64, source: String, body: String },
    FrameGone { key: u64, doc: u64, destroyed: bool },
    ShareCaps(Option<crate::share_bridge::Caps>),
    /// The host presence probe for a v1 start: streaming v1 advertised,
    /// and the host's native endpoint.
    ShareHost { token: u64, streaming: bool, endpoint: native_share::NativeEndpoint },
    /// Periodic game-follow scan trigger while a native window share is live.
    ShareFollowTick,
    /// Finished background window/process scan for game-follow.
    ShareFollowScanned {
        token: u64,
        windows: Vec<game_follow::WindowInfo>,
        game_alive: bool,
    },
    /// W170: catalogue-selected shared window was minimised or restored.
    ShareMinimized { token: u64, minimized: bool },
    /// OS power transition (`WM_POWERBROADCAST`: sleep/wake, Item 3 / A03).
    PowerEvent(lifecycle::PowerEvent),
    /// OS session lock/unlock (`WM_WTSSESSION_CHANGE`, Item 4 / B1 / W193).
    SessionChange { locked: bool },
    /// N1b I2: retry a failed `WTSRegisterSessionNotification` at 1s/5s/30s.
    RetryWtsRegistration(usize),
    CheckBrowserShares,
    BrowserShareChecked { check: lifecycle::BrowserShareCheck, sending: bool },
    /// N1b I8: 3 s reload fallback if a server stayed in voice after tray Leave call.
    TrayLeaveCallCheck { page: u64, doc_gen: u64, call_epoch: u64 },
    Hotkey(HotkeyEvent),
    TrayShow,
    WindowsUpdateAvailable { version: String, busy_at_check: bool },
    SetupVerified {
        /// Only a native reminder has no page to reply to.
        request: Option<SetupRequest>,
        verified: Option<Box<updater::install::Verified>>,
        _guard: UpdateCheckGuard,
    },
    TrayToggleMute,
    TrayDevice(MenuId),
    TrayToggleDeafen,
    TrayLeaveCall,
    TrayResumeSharing,
    TrayStopSharing,
    TraySwitchServer,
    TrayExit,
    /// A top-level navigation started (WebView2 NavigationStarting) or the
    /// new document committed (ContentLoading): the native titlebar returns
    /// until the page asks for custom chrome (`captionStyle`). Pages that
    /// never ask (the launcher, older Noise servers) keep the native titlebar.
    NavigationStarted(u64),
    /// A top-level navigation finished (WebView2 NavigationCompleted). A page
    /// that survived a cancelled navigation is asked to resend its style.
    NavigationFinished(u64),
    /// The page entered or left element fullscreen (WebView2
    /// ContainsFullScreenElementChanged).
    FullScreenElement { page: u64, full: bool },
    /// Alt+Space in the page (first press, Noise in front).
    SystemMenu,
    /// Ctrl+1..9 in the page (first press, Noise in front): switch to saved
    /// server slot `0..=8` (C20).
    SwitchServerSlot(usize),
    /// Ctrl+`/`+`/`-`/`0` page zoom action (W198).
    Zoom(zoom::ZoomAction),
    /// WebView2 `ZoomFactorChanged` (e.g. from Ctrl+mouse wheel, W198).
    ZoomFactorObserved { page: u64, factor: f64 },
    /// A link in the visible foreground page targeting another saved server
    /// (Item 10 / D05).
    OpenSavedServerLink { page: u64, url: String },
    /// A URL passed by a second launch of Noise (Item 10 / C19).
    ExternalLaunchUrl(String),
    /// Fit the fullscreen window to its monitor again (after a move, resize
    /// or DPI change; queued so it runs after tao's own handling).
    RefitFullscreen,
    /// The display resolution or layout changed (WM_DISPLAYCHANGE), which
    /// can come without a move, resize or DPI event.
    DisplayChanged,
    /// A WebView2 process failed; only browser / main-renderer failures clear
    /// remote speech (`WebViewFailureKind::clears_remote_speech`).
    WebViewProcessFailed { page: u64, kind: ducking::WebViewFailureKind },
    /// A Noise notification was clicked (F-10), carrying its per-notification target.
    NotificationClicked(Option<notify::Target>),
    /// The WebView liveness check is due (`watchdog::TICK`); sent then.
    WatchdogTick(std::time::Instant),
    /// A spaced-out recovery reload of `page` is due (its number; a newer
    /// navigation or reload of that page makes it stale).
    DelayedReload { page: u64, generation: u64 },
    /// The person chose to restart Noise after it gave up restarting itself.
    RestartRequested,
    /// A server page's main document finished loading (WebView2
    /// NavigationCompleted): its HTTP status (0 without one), IsSuccess and
    /// WebErrorStatus (`gateway::classify`).
    MainDocumentLoaded { page: u64, status: Option<u16>, success: bool, web_error: i32 },
    SavedClient { page: u64, epoch: u64, plan: gateway::Plan, saved: Option<offline_shell::Saved> },
    /// The check that Noise started in `page`'s document `generation`
    /// (`gateway::APP_PROBE`).
    AppProbed { page: u64, generation: u64, started: Option<bool> },
    /// An automatic retry of `page`'s failed load is due (stale once the
    /// page navigated).
    GatewayRetry { page: u64, generation: u64 },
    /// The page answered liveness beat `seq`.
    WatchdogAnswered { page: u64, seq: u64 },
    /// Voice moved away from `page` (its document `doc_gen`) a while ago:
    /// it should have left its call by now.
    LeaveVoiceCheck { page: u64, doc_gen: u64, call_epoch: u64 },
    /// The audio ducking worker acknowledged (or rejected) an in-flight
    /// `setPrefs({ duckPercent })` apply.
    PrefsDuckApplied {
        id: u64,
        doc_gen: u64,
        result: Result<(), String>,
    },
}

#[derive(Deserialize)]
struct IpcMessage {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    doc: Option<String>,
    cmd: String,
    #[serde(default)]
    payload: Value,
}

fn uninstall_requested(args: &[String], cleanup: impl FnOnce()) -> bool {
    if !args.iter().any(|arg| arg == notify::UNREGISTER_ARG) {
        return false;
    }
    cleanup();
    true
}

pub fn run() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let after_update = args.as_slice() == [updater::install::AFTER_UPDATE];
    if after_update {
        // Never start a desktop session with the installer's elevated token.
        if updater::install::elevated() {
            return;
        }
        args.clear();
    }
    // A restart after a stalled WebView (F-04): the old instance may still be
    // shutting down and holding the single-instance lock.
    let relaunched = match args.iter().position(|a| a == "--relaunch-after") {
        Some(at) => {
            args.drain(at..(at + 2).min(args.len()));
            true
        }
        None => false,
    };
    // Automatic restarts so far (Unix seconds), for the restart cap.
    let restarts = match args.iter().position(|a| a == "--restart-history") {
        Some(at) => {
            let raw = args.get(at + 1).cloned().unwrap_or_default();
            args.drain(at..(at + 2).min(args.len()));
            watchdog::parse_history(&raw)
        }
        None => Vec::new(),
    };
    // The build's self-check (desktop/build.ps1). Read-only: it never
    // creates, repairs or replaces the settings file (RC9 audit 6), and a
    // file that cannot be read or is damaged fails the check.
    if args.iter().any(|a| a == "--check-config") {
        let rgba = render_noise_icon_rgba(32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert!(normalize_server_url("noise.example.com").is_some());
        let path = config::config_path();
        let (settings, servers) = match DesktopConfig::read_from(&path) {
            Ok(cfg) => ("ok", cfg.servers.len()),
            Err(config::ReadError::Missing) => ("missing", 0),
            Err(config::ReadError::Unreadable(e)) => {
                eprintln!("noise-desktop settings unreadable: {}: {e}", path.display());
                std::process::exit(2);
            }
            Err(config::ReadError::Malformed { error, .. }) => {
                eprintln!("noise-desktop settings damaged: {}: {error}", path.display());
                std::process::exit(2);
            }
        };
        println!("noise-desktop ok version={VERSION} servers={servers} settings={settings}");
        return;
    }

    if uninstall_requested(&args, || {
        let _ = config::remove_startup_if_owned();
        let _ = notify::unregister_if_owned();
    }) {
        return;
    }

    // Parse any CLI server/invite URL before the single-instance lock so a
    // second launch can hand it to the running window (C19).
    let cli_url = args
        .iter()
        .filter(|a| *a != notify::TOAST_ACTIVATED_ARG && !a.eq_ignore_ascii_case("-Embedding"))
        .find_map(|a| normalize_server_url(a))
        .map(|(url, _)| url);

    // Opened before the lock and held by the running instance, so a show
    // request left by a later launch outlives that launch.
    let show_pending = ShowPending::open();
    let mut lock = acquire_single_instance();
    if relaunched || after_update {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while lock.is_none() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(250));
            lock = acquire_single_instance();
        }
    }
    let _instance_guard = match lock {
        Some(g) => g,
        None => {
            if !after_update {
                focus_existing_window(show_pending.as_ref(), cli_url.as_deref());
            }
            return;
        }
    };

    notify::init_process_identity();
    cleanup_stale_pending_launch_files(&config::app_data_dir());
    updater::install::cleanup(&config::app_data_dir().join("updates"));
    let config = DesktopConfig::load();
    let mut initial_prefill: Option<String> = None;
    let initial_open: Option<String> = match cli_url.as_deref() {
        Some(url) => match external_launch_plan(&config, url) {
            ExternalLaunchPlan::OpenSaved { url } => Some(url),
            ExternalLaunchPlan::PrefillLauncher { url } => {
                initial_prefill = Some(url);
                None
            }
            ExternalLaunchPlan::ShowOnly => config.last_server.clone(),
        },
        None => config.last_server.clone(),
    };

    let shared_cfg = Arc::new(Mutex::new(config.clone()));
    let pending_capture = Mutex::new(None::<PendingCapture>);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    // What this GPU can encode, for `getState().streaming` (an NVENC
    // session test in the hidden helper; no capture).
    let adapter_start = std::time::Instant::now();
    let (adapter_tx, adapter_rx) = std::sync::mpsc::channel();
    {
        let proxy_caps = proxy.clone();
        std::thread::spawn(move || {
            let _ = proxy_caps.send_event(UserEvent::ShareCaps(native_share::probe_caps(adapter_tx)));
        });
    }
    // The WebView liveness check (F-04).
    {
        let proxy_beat = proxy.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(watchdog::TICK);
                if proxy_beat.send_event(UserEvent::WatchdogTick(std::time::Instant::now())).is_err() {
                    break;
                }
            }
        });
    }
    // Start low-level Win32 keyboard + mouse hook thread for instant global PTT & hotkeys.
    hotkeys::update_settings(&config.prefs);
    {
        let proxy_hk = proxy.clone();
        hotkeys::start(move |ev| {
            let _ = proxy_hk.send_event(UserEvent::Hotkey(ev));
        });
    }

    let rgba64 = render_noise_icon_rgba(64);
    let win_icon = WindowIcon::from_rgba(rgba64, 64, 64).ok();
    let minimize_restart = after_update && updater::install::keep_game_in_front();
    let window = WindowBuilder::new()
        .with_visible(!minimize_restart)
        .with_focused(!minimize_restart)
        .with_title("Noise")
        .with_inner_size(LogicalSize::new(1240.0, 800.0))
        .with_min_inner_size(LogicalSize::new(820.0, 560.0))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .expect("failed to create Noise desktop window");
    // Where it was last time, if that is still on a monitor (F-15).
    if minimize_restart {
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, ShowWindow};
        // SAFETY: this is our own newly created, still hidden window. Normal
        // placement restoration would first make it visible and activate it.
        unsafe { let _ = ShowWindow(native_hwnd(window.hwnd()), SW_SHOWMINNOACTIVE); }
    } else if let Some(saved) = config.window
        && placement::restore(native_hwnd(window.hwnd()), &saved)
    {
        window.set_maximized(true);
    }
    // Before anything pumps messages (WebView2 setup does): a second launch
    // during startup asks this window to show itself; display changes refit
    // a fullscreen window; key capture only accepts input while this window is
    // in the foreground.
    hotkeys::set_capture_window(window.hwnd());
    let mut wts_registered = install_window_hook(window.hwnd(), proxy.clone());
    if !wts_registered {
        schedule_wts_retry(0, proxy.clone());
    }
    // A launch that gave up waiting for this window left a show request.
    if show_pending.as_ref().is_some_and(ShowPending::take) {
        let _ = proxy.send_event(UserEvent::TrayShow);
    }

    enable_dark_titlebar(window.hwnd());
    // Without decorations the window keeps its shadow and the invisible
    // left/right/bottom resize borders; `caption_window` adds native caption
    // buttons and a top resize strip above the WebView.
    window.set_undecorated_shadow(true);

    // System tray menu & icon (Items 11, 26, N06, N15, N16, W164–W166, W172)
    let tray_menu = Menu::new();
    let item_status = MenuItem::new("Not in a call", false, None);
    let item_mute = MenuItem::new("", true, None);
    let item_deafen = MenuItem::new("", true, None);
    let item_leave = MenuItem::new("Leave call", false, None);
    let item_resume = MenuItem::new("Resume sharing", false, None);
    let item_stop_share = MenuItem::new("Not sharing", false, None);
    let item_switch = MenuItem::new("Switch server…", true, None);
    let item_show = MenuItem::new("Open Noise", true, None);
    let item_exit = MenuItem::new("Quit Noise", true, None);
    let _ = tray_menu.append_items(&[
        &item_status,
        &PredefinedMenuItem::separator(),
        &item_mute,
        &item_deafen,
        &item_leave,
        &PredefinedMenuItem::separator(),
        &item_stop_share,
        &PredefinedMenuItem::separator(),
        &item_switch,
        &item_show,
        &PredefinedMenuItem::separator(),
        &item_exit,
    ]);

    let id_show: MenuId = item_show.id().clone();
    let id_mute: MenuId = item_mute.id().clone();
    let id_deafen: MenuId = item_deafen.id().clone();
    let id_leave: MenuId = item_leave.id().clone();
    let id_resume: MenuId = item_resume.id().clone();
    let id_stop_share: MenuId = item_stop_share.id().clone();
    let id_switch: MenuId = item_switch.id().clone();
    let id_exit: MenuId = item_exit.id().clone();
    TRAY_ITEMS.with(|t| {
        *t.borrow_mut() = Some(TrayHandles {
            menu: tray_menu.clone(),
            status: item_status.clone(),
            mute: item_mute.clone(),
            deafen: item_deafen.clone(),
            leave: item_leave.clone(),
            devices: None,
            resume: item_resume.clone(),
            resume_inserted: false,
            stop_share: item_stop_share.clone(),
        });
    });
    refresh_tray(&config.prefs, Some(servers::VoiceState::default()), Some(None));

    let rgba32 = render_noise_icon_rgba(32);
    let tray_icon = TrayIconImage::from_rgba(rgba32, 32, 32)
        .ok()
        .and_then(|img| notify::create_icon(img, tray_menu).ok());

    {
        let proxy_note = proxy.clone();
        notify::install(tray_icon.as_ref().map(|t| t.window_handle() as isize), move |target| {
            let _ = proxy_note.send_event(UserEvent::NotificationClicked(target));
        });
    }
    {
        let proxy_menu = proxy.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
            if ev.id == id_show {
                let _ = proxy_menu.send_event(UserEvent::TrayShow);
            } else if ev.id == id_mute {
                let _ = proxy_menu.send_event(UserEvent::TrayToggleMute);
            } else if ev.id == id_deafen {
                let _ = proxy_menu.send_event(UserEvent::TrayToggleDeafen);
            } else if ev.id == id_leave {
                let _ = proxy_menu.send_event(UserEvent::TrayLeaveCall);
            } else if ev.id == id_resume {
                let _ = proxy_menu.send_event(UserEvent::TrayResumeSharing);
            } else if ev.id == id_stop_share {
                let _ = proxy_menu.send_event(UserEvent::TrayStopSharing);
            } else if ev.id == id_switch {
                let _ = proxy_menu.send_event(UserEvent::TraySwitchServer);
            } else if ev.id == id_exit {
                let _ = proxy_menu.send_event(UserEvent::TrayExit);
            } else {
                let _ = proxy_menu.send_event(UserEvent::TrayDevice(ev.id));
            }
        })));
    }
    {
        let proxy_tray = proxy.clone();
        TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = ev
            {
                let _ = proxy_tray.send_event(UserEvent::TrayShow);
            }
        }));
    }

    let data_dir = webview_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);

    let mut chrome = Chrome::new();
    let mut really_exit = false;
    let mut streaming = streaming::Streaming::new();
    // Every open server keeps its own WebView (P8-M, `servers.rs`); the
    // last server opened comes back first, or else the launcher.
    // The environment is shared by all pages. A slow or crashed helper
    // must not hold up the UI for the full encoder timeout.
    let adapter = adapter_rx
        .recv_timeout(ADAPTER_TIMEOUT.saturating_sub(adapter_start.elapsed()))
        .ok()
        .flatten();
    if adapter.is_some() {
        log::line("probe", "Default D3D11 device unavailable. Trying alternate hardware for WebView2.");
    }
    let mut pages = Pages::new(
        WebContext::new(Some(data_dir)),
        Arc::clone(&shared_cfg),
        streaming.ancestor(),
        browser_args(adapter),
    );
    pages.launcher_prefill = initial_prefill;
    let first = match initial_open.as_deref() {
        Some(url) => pages.servers.open(url),
        None => pages.servers.show(servers::LAUNCHER),
    };
    pages.apply(first, &window, &mut chrome, &mut streaming, &proxy);
    pages.retarget(&mut streaming, &proxy);
    update_window_title(&window, &pages, &shared_cfg);
    let mut ducking = ducking::win::DuckingController::start(config.prefs.duck_percent, pages.excluded_roots());
    let mut prefs_queue = PrefsQueue::default();
    // `getState` calls waiting for the encoder probe.
    let mut caps_waiting: Vec<CapsWait> = Vec::new();
    let mut recovery = Recovery { restarts };
    let mut update_reminder = updater::install::Reminder::default();
    let mut lifecycle_tracker = lifecycle::LifecycleTracker::default();
    let mut browser_share_guard = lifecycle::BrowserShareGuard::default();
    let mut badge = taskbar::Badge::default();

    event_loop.run(move |event, _, control_flow| {
        browser_share_guard.queue_due(std::time::Instant::now(), || {
            proxy.send_event(UserEvent::CheckBrowserShares).is_ok()
        });
        // Pages to open, show or close, or a page's voice or unread counts
        // changed: settled after the event.
        let mut steps: Option<Vec<servers::Step>> = None;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                let min_tray = shared_cfg.lock().unwrap().prefs.minimize_to_tray;
                if !really_exit && min_tray && let Some(tray) = &tray_icon {
                    save_placement(&window, &shared_cfg);
                    cancel_capture(&pending_capture, &pages, None);
                    window.set_visible(false);
                    hide_if_still_visible(&window);
                    drive(&window, &mut chrome, host_state::Event::Hidden);
                    let voice_detail = pages.servers.voice_detail();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    let in_call = voice_detail.connected;
                    let show_notice = {
                        let cfg = shared_cfg.lock().unwrap();
                        should_show_tray_notice(in_call, cfg.tray_notice_shown, cfg.call_tray_notice_shown)
                    };
                    if show_notice {
                        let notice = tray::close_notice(&voice_detail, share_info);
                        // Clicking this notice restores Noise without changing conversations,
                        // and never clobbers pending DM/invite notification targets.
                        let delivery = notify::show(
                            Some(tray.window_handle() as isize),
                            &notify::Request {
                                title: "Noise is still running",
                                body: &notice,
                                silent: false,
                                target: None,
                            },
                        );
                        if delivery.delivered() {
                            let mut cfg = shared_cfg.lock().unwrap();
                            cfg.tray_notice_shown = true;
                            if in_call {
                                cfg.call_tray_notice_shown = true;
                            }
                            if let Err(e) = cfg.save() {
                                log::line("config", &format!("could not save the tray notice setting: {e}"));
                            }
                        }
                    }
                } else {
                    *control_flow = ControlFlow::Exit;
                }
            }
            // Size, DPI or position changed: the pages fill the window, the
            // state machine sees minimised / restored, the caption windows
            // are placed again, a fullscreen window refits to its (possibly
            // new) monitor after tao is done.
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                pages.fit(&window);
                geometry_changed(&window, &mut chrome, &proxy);
            }
            Event::WindowEvent {
                event: WindowEvent::ScaleFactorChanged { .. },
                ..
            } => {
                pages.fit(&window);
                geometry_changed(&window, &mut chrome, &proxy);
                let zoom_percent = shared_cfg.lock().unwrap().zoom_percent;
                notify_pages_zoom(&pages, zoom_percent, window.scale_factor());
            }
            Event::WindowEvent {
                event: WindowEvent::Moved(_),
                ..
            } => geometry_changed(&window, &mut chrome, &proxy),
            // The caption buttons dim while the window is inactive, and any
            // armed key capture cancels when focus leaves Noise.
            Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                ..
            } => {
                if !focused {
                    cancel_capture(&pending_capture, &pages, None);
                }
                // The hook may have missed the push to talk key's press or
                // release while Noise was in front (F-02).
                hotkeys::resync_ptt();
                caption_window::invalidate();
            }
            Event::UserEvent(user_ev) => match user_ev {
                // A page's document epoch moves at NavigationStarting and
                // again when the new document commits: its pickers, handles,
                // pending calls, key captures and native shares are retired,
                // and its call is gone.
                UserEvent::NavigationStarted(page) => {
                    browser_share_guard.clear_page(page);
                    let Some(view) = pages.views.get_mut(&page) else { return };
                    view.watchdog.navigation_started(std::time::Instant::now());
                    view.load.navigation_started();
                    view.custom = false;
                    view.zoom_aware = false;
                    let old_doc = view.doc_gen;
                    // A reload of this page still waiting is not needed
                    // after its navigation; other pages' reloads stay.
                    view.reloads.navigated();
                    cancel_capture(&pending_capture, &pages, Some(old_doc));
                    pages.new_doc(page);
                    if pages.share_page == Some(page)
                        && let Some(ctx) = pages.share_ctx(&proxy)
                    {
                        streaming.retire(&ctx);
                    }
                    pages.servers.navigated(page);
                    if pages.servers.shown() == page {
                        drive(&window, &mut chrome, host_state::Event::Navigation);
                    }
                    steps = Some(Vec::new());
                }
                UserEvent::NavigationFinished(page) => {
                    if let Some(view) = pages.views.get_mut(&page) {
                        view.watchdog.navigation_finished();
                        dispatch_window_event(&view.webview, "noise-desktop-chrome", &json!({}));
                    }
                    if page == servers::LAUNCHER
                        && let Some(url) = pages.launcher_prefill.take()
                        && let Some(view) = pages.views.get(&page)
                    {
                        dispatch_window_event(&view.webview, "noise-desktop-prefill", &json!({ "url": url }));
                    }
                    ducking.set_excluded_roots(pages.excluded_roots());
                }
                UserEvent::WebViewProcessFailed { page, kind } => {
                    browser_share_guard.clear_page(page);
                    apply_webview_process_failed(kind, || {
                        if let Some(doc) = pages.views.get(&page).map(|v| v.doc_gen) {
                            cancel_capture(&pending_capture, &pages, Some(doc));
                            pages.new_doc(page);
                        }
                        ducking.set_remote_speech(false);
                        if matches!(
                            kind,
                            ducking::WebViewFailureKind::BrowserProcessExited
                                | ducking::WebViewFailureKind::RenderProcessExited
                        ) {
                            if pages.share_page == Some(page)
                                && let Some(ctx) = pages.share_ctx(&proxy)
                            {
                                streaming.retire(&ctx);
                            }
                            pages.servers.navigated(page);
                        }
                    });
                    steps = Some(Vec::new());
                    ducking.set_excluded_roots(pages.excluded_roots());
                    log::line("webview", &format!("process failed: {kind:?}"));
                    match kind {
                        // The WebView is gone with its browser process; only
                        // a new one (a new Noise) can show the page again.
                        ducking::WebViewFailureKind::BrowserProcessExited => {
                            recovery.relaunch(control_flow, &mut really_exit, &proxy);
                        }
                        ducking::WebViewFailureKind::RenderProcessExited
                        | ducking::WebViewFailureKind::RenderProcessUnresponsive => {
                            if let Some(view) = pages.views.get_mut(&page) {
                                recovery.reload(page, view, control_flow, &mut really_exit, &proxy);
                            }
                        }
                        _ => {}
                    }
                }
                UserEvent::DelayedReload { page, generation } => {
                    if !really_exit
                        && let Some(view) = pages.views.get_mut(&page)
                        && view.reloads.due(generation)
                    {
                        let _ = view.webview.reload();
                    }
                }
                UserEvent::RestartRequested => {
                    recovery.restarts.clear();
                    recovery.relaunch(control_flow, &mut really_exit, &proxy);
                }
                // A server page that did not load (RC9 audit 5): its own
                // bounded retries, apart from the watchdog's.
                UserEvent::MainDocumentLoaded { page, status, success, web_error } => {
                    let Some(view) = pages.views.get_mut(&page) else { return };
                    let plan = view.load.finished(status, success, web_error);
                    steps = Some(pages.load_plan(page, plan, &proxy));
                }
                UserEvent::AppProbed { page, generation, started } => {
                    let Some(view) = pages.views.get_mut(&page) else { return };
                    let plan = view.load.probed(generation, started, std::time::Instant::now());
                    steps = Some(pages.load_plan(page, plan, &proxy));
                }
                UserEvent::SavedClient { page, epoch, plan, saved } => {
                    let Some(view) = pages.views.get(&page) else { return };
                    if really_exit || view.nav_epoch.load(Ordering::SeqCst) != epoch || view.load.retrying() {
                        return;
                    }
                    if let Some(saved) = saved
                        && shared_cfg.lock().unwrap().is_saved_server_origin(&view.url)
                        && view.offline.arm(saved)
                    {
                        if view.retry_document() {
                            return;
                        }
                        view.offline.cancel();
                    }
                    // No complete matching build. Keep the original Retry
                    // and launcher behaviour for this server alone.
                    steps = Some(pages.load_plan(page, plan, &proxy));
                }
                UserEvent::GatewayRetry { page, generation } => {
                    if !really_exit
                        && let Some(view) = pages.views.get_mut(&page)
                        && view.load.due(generation)
                    {
                        log::line("servers", "retrying a server that did not load");
                        view.retry_document();
                        pages.notify_launcher();
                    }
                }
                // Every open page is checked, shown or not: a hidden server
                // that stalls would drop offline (and out of voice) unseen.
                UserEvent::WatchdogTick(sent) => {
                    let now = std::time::Instant::now();
                    let ids: Vec<u64> = pages.views.keys().copied().collect();
                    for page in ids {
                        let Some(view) = pages.views.get_mut(&page) else { continue };
                        // Backoff and terminal HTTP errors belong to the
                        // page-specific retry plan, not the hang watchdog.
                        if view.load.failure().is_some() && !view.load.retrying() {
                            continue;
                        }
                        match view.watchdog.tick(sent, now, watchdog::modal_epoch()) {
                            watchdog::Action::Wait => {}
                            watchdog::Action::Beat(seq) => {
                                let proxy_beat = proxy.clone();
                                let _ = view.webview.evaluate_script_with_callback("1", move |_| {
                                    let _ = proxy_beat.send_event(UserEvent::WatchdogAnswered { page, seq });
                                });
                            }
                            watchdog::Action::Reload => {
                                log::line("webview", "the page stopped answering; reloading");
                                recovery.reload(page, view, control_flow, &mut really_exit, &proxy);
                            }
                            watchdog::Action::Relaunch => {
                                log::line("webview", "the page did not come back after a reload; restarting Noise");
                                recovery.relaunch(control_flow, &mut really_exit, &proxy);
                            }
                        }
                    }
                }
                UserEvent::WatchdogAnswered { page, seq } => {
                    if pages.views.get_mut(&page).is_some_and(|v| v.watchdog.answered(seq)) {
                        log::line("webview", "the page answers again");
                    }
                }
                UserEvent::PrefsDuckApplied {
                    id,
                    doc_gen: req_doc_gen,
                    result,
                } => {
                    let outcomes = {
                        let mut cfg = shared_cfg.lock().unwrap();
                        let save = config::save_prefs(cfg.prefs.launch_on_startup);
                        prefs_queue.finish_duck_apply(
                            id,
                            req_doc_gen,
                            result,
                            &mut cfg,
                            &hotkeys::keyboard_hook(),
                            ducking.is_available(),
                            save,
                            |req_id, next_doc_gen, pct| {
                                let proxy_ack = proxy.clone();
                                ducking.set_duck_percent_async(pct, move |res| {
                                    let _ = proxy_ack.send_event(UserEvent::PrefsDuckApplied {
                                        id: req_id,
                                        doc_gen: next_doc_gen,
                                        result: res,
                                    });
                                });
                            },
                            |prev_pct| ducking.set_duck_percent_fire_and_forget(prev_pct),
                        )
                    };
                    deliver_prefs_outcomes(&mut pages, outcomes);
                }
                // A stream shown fullscreen fills its monitor, with the
                // caption buttons and resize strip out of its way (the shown
                // page's; a hidden page's applies when it is shown).
                UserEvent::FullScreenElement { page, full } => {
                    if let Some(view) = pages.views.get_mut(&page) {
                        view.fullscreen = full;
                    }
                    if pages.servers.shown() == page {
                        drive(&window, &mut chrome, host_state::Event::FullscreenElement(full));
                    }
                }
                UserEvent::RefitFullscreen => {
                    chrome.refit_queued = false;
                    sync(&window, &mut chrome);
                    let (visible, iconic) = native_visibility(&window);
                    if chrome.host.fullscreen() && visible && !iconic {
                        let _ = fullscreen::reassert(native_hwnd(window.hwnd()));
                    }
                }
                UserEvent::TaskbarChanged => {
                    badge = taskbar::Badge::default();
                    badge.update(native_hwnd(window.hwnd()), pages.servers.badge_count());
                }
                UserEvent::DisplayChanged => {
                    pages.fit(&window);
                    geometry_changed(&window, &mut chrome, &proxy);
                }
                UserEvent::SystemMenu => open_system_menu(&window),
                UserEvent::SwitchServerSlot(slot) => {
                    if pending_capture.lock().unwrap().is_none()
                        && let Some(url) = shared_cfg.lock().unwrap().servers.get(slot).map(|s| s.url.clone())
                    {
                        pages.return_to = None;
                        steps = Some(pages.servers.open(&url));
                    }
                }
                UserEvent::Zoom(action) => {
                    if pending_capture.lock().unwrap().is_none() {
                        let current = shared_cfg.lock().unwrap().zoom_percent;
                        let next = zoom::step(current, action);
                        apply_zoom_percent(next, &window, &pages, &shared_cfg, None);
                    }
                }
                UserEvent::ZoomFactorObserved { page, factor } => {
                    let clamped = zoom::from_factor(factor);
                    let clamped_factor = zoom::to_factor(clamped);
                    let needs_clamp = !factor.is_finite() || (factor - clamped_factor).abs() > 0.005;
                    let saved = shared_cfg.lock().unwrap().zoom_percent;
                    if clamped != saved {
                        apply_zoom_percent(
                            clamped,
                            &window,
                            &pages,
                            &shared_cfg,
                            (!needs_clamp).then_some(page),
                        );
                    } else if needs_clamp
                        && let Some(view) = pages.views.get(&page)
                    {
                        let _ = view.webview.zoom(clamped_factor);
                    }
                }
                UserEvent::OpenSavedServerLink { page, url } => {
                    if pages.servers.shown() == page && is_foreground_window(&window) {
                        let verified = {
                            let cfg = shared_cfg.lock().unwrap();
                            saved_server_client_url(&cfg, &url)
                        };
                        if let Some(target_url) = verified {
                            pages.return_to = None;
                            steps = Some(pages.servers.open(&target_url));
                        }
                    }
                }
                UserEvent::ExternalLaunchUrl(raw) => {
                    window.set_visible(true);
                    window.set_minimized(false);
                    drive(&window, &mut chrome, host_state::Event::Shown);
                    reassert_fullscreen(&window, &chrome);
                    bring_to_front(&window);
                    let plan = {
                        let cfg = shared_cfg.lock().unwrap();
                        external_launch_plan(&cfg, &raw)
                    };
                    match plan {
                        ExternalLaunchPlan::OpenSaved { url } => {
                            pages.return_to = None;
                            steps = Some(pages.servers.open(&url));
                        }
                        ExternalLaunchPlan::PrefillLauncher { url } => {
                            pages.return_to = None;
                            cancel_capture(&pending_capture, &pages, None);
                            if let Some(view) = pages.views.get(&servers::LAUNCHER) {
                                dispatch_window_event(&view.webview, "noise-desktop-prefill", &json!({ "url": url }));
                            } else {
                                pages.launcher_prefill = Some(url);
                            }
                            steps = Some(pages.servers.show(servers::LAUNCHER));
                        }
                        ExternalLaunchPlan::ShowOnly => {}
                    }
                }
                // Shown first, then the state machine (a deferred fullscreen
                // enter or exit must not run on a hidden or minimised window).
                UserEvent::TrayShow => {
                    window.set_visible(true);
                    window.set_minimized(false);
                    drive(&window, &mut chrome, host_state::Event::Shown);
                    reassert_fullscreen(&window, &chrome);
                    bring_to_front(&window);
                }
                UserEvent::NotificationClicked(target) => {
                    window.set_visible(true);
                    window.set_minimized(false);
                    drive(&window, &mut chrome, host_state::Event::Shown);
                    reassert_fullscreen(&window, &chrome);
                    bring_to_front(&window);
                    // Item 21 (C32): route open servers directly, open closed
                    // saved servers on the notified channel, and only raise the
                    // window for unknown or removed servers.
                    let plan = {
                        let cfg = shared_cfg.lock().unwrap();
                        notification_click_plan(&pages.servers, &cfg, target)
                    };
                    match plan {
                        NotificationClickPlan::ShowOpen { page, origin, channel } => {
                            let show = pages.servers.show(page);
                            settle(&mut pages, show, &window, &mut chrome, &mut streaming, &ducking, tray_icon.as_ref(), &shared_cfg, &proxy);
                            if let Some(view) = pages.views.get(&page) {
                                dispatch_window_event_for_origin(
                                    &view.webview,
                                    &origin,
                                    "noise-desktop-notification",
                                    &json!({ "channelId": channel }),
                                );
                            }
                        }
                        NotificationClickPlan::OpenSaved { url } => {
                            pages.return_to = None;
                            let open = pages.servers.open(&url);
                            settle(&mut pages, open, &window, &mut chrome, &mut streaming, &ducking, tray_icon.as_ref(), &shared_cfg, &proxy);
                        }
                        NotificationClickPlan::ReviewUpdate { version } => {
                            let busy = pages.servers.blocks_update() || streaming.blocks_update();
                            let result = try_begin_update_check()
                                .ok_or("An update check is already running.")
                                .and_then(|guard| review_update_reminder(
                                    &version, busy, updater::install::elevated(),
                                    |v| confirm_windows_update(native_hwnd(window.hwnd()), v),
                                    || verify_setup(&proxy, guard, version.clone(), None),
                                ));
                            if let Err(message) = result {
                                update_notice(tray_icon.as_ref().map(|t| t.window_handle() as isize), message);
                            }
                        }
                        NotificationClickPlan::RaiseOnly => {}
                    }
                }
                UserEvent::TrayDevice(id) => {
                    if let Some((page, detail)) = tray_devices::action(&pages, &id) {
                        if detail["action"] == "open-audio-settings" {
                            window.set_visible(true);
                            window.set_minimized(false);
                            drive(&window, &mut chrome, host_state::Event::Shown);
                            reassert_fullscreen(&window, &chrome);
                            bring_to_front(&window);
                            let show = pages.servers.show(page);
                            settle(&mut pages, show, &window, &mut chrome, &mut streaming, &ducking, tray_icon.as_ref(), &shared_cfg, &proxy);
                        }
                        if let Some(view) = pages.views.get(&page)
                            && let Some(server) = pages.servers.get(page)
                        {
                            dispatch_window_event_for_origin(&view.webview, &server.origin, "noise-desktop-tray", &detail);
                        }
                    }
                }
                // The tray and the global keys act on the server in voice
                // (or else the shown one).
                UserEvent::TrayToggleMute => {
                    let v = pages.servers.voice_detail();
                    if !(v.connected && (v.server_muted || v.deafened))
                        && let Some(view) = pages.target_view()
                    {
                        dispatch_window_event(&view.webview, "noise-desktop-action", &json!({ "action": "toggle-mute" }));
                    }
                }
                UserEvent::TrayToggleDeafen => {
                    if let Some(view) = pages.target_view() {
                        dispatch_window_event(&view.webview, "noise-desktop-action", &json!({ "action": "toggle-deafen" }));
                    }
                }
                UserEvent::TrayLeaveCall => {
                    if let Some(id) = pages.servers.voice()
                        && let Some(view) = pages.views.get(&id)
                        && let Some(call_epoch) = pages.servers.call_epoch(id)
                    {
                        // N1b I8: use the existing `leave-voice` action that both
                        // old and new pages handle, with a 3 s reload fallback.
                        dispatch_window_event(
                            &view.webview,
                            "noise-desktop-action",
                            &json!({ "action": "leave-voice" }),
                        );
                        let (proxy_leave, doc_gen) = (proxy.clone(), view.doc_gen);
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_secs(3));
                            let _ = proxy_leave.send_event(UserEvent::TrayLeaveCallCheck {
                                page: id,
                                doc_gen,
                                call_epoch,
                            });
                        });
                    }
                }
                UserEvent::TrayLeaveCallCheck { page, doc_gen, call_epoch } => {
                    if let Some(view) = pages.views.get(&page)
                        && view.doc_gen == doc_gen
                        && pages.servers.call_epoch(page) == Some(call_epoch)
                    {
                        log::line("servers", "a server stayed in its call after tray Leave call; reloading it");
                        let _ = view.webview.reload();
                    }
                }
                UserEvent::TrayResumeSharing => {
                    // N1b I2: query real Windows session lock state before resuming.
                    reconcile_session_state(
                        &mut lifecycle_tracker,
                        &mut browser_share_guard,
                        &pending_capture,
                        &pages,
                        &mut streaming,
                        &shared_cfg,
                        tray_icon.as_ref(),
                        &proxy,
                    );
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        let _ = streaming.resume_active_tray(&ctx);
                    }
                    let prefs = shared_cfg.lock().unwrap().prefs.clone();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
                    refresh_tray_status(tray_icon.as_ref(), &pages.servers, share_info);
                }
                UserEvent::TrayStopSharing => {
                    if streaming.active_share_title().is_none() {
                        if let Some(view) = pages.servers.browser_share().and_then(|id| pages.views.get(&id)) {
                            dispatch_window_event(&view.webview, "noise-desktop-action", &json!({ "action": "stop-browser-share" }));
                        }
                    } else if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.stop_active(&ctx);
                    }
                    let prefs = shared_cfg.lock().unwrap().prefs.clone();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
                    refresh_tray_status(tray_icon.as_ref(), &pages.servers, share_info);
                }
                // The launcher, as Add server: every open server stays.
                UserEvent::TraySwitchServer => {
                    pages.return_to = None;
                    window.set_visible(true);
                    window.set_minimized(false);
                    drive(&window, &mut chrome, host_state::Event::Shown);
                    reassert_fullscreen(&window, &chrome);
                    bring_to_front(&window);
                    cancel_capture(&pending_capture, &pages, None);
                    steps = Some(pages.servers.show(servers::LAUNCHER));
                }
                UserEvent::TrayExit => {
                    really_exit = true;
                    *control_flow = ControlFlow::Exit;
                }
                UserEvent::Hotkey(hk) => match hk {
                    HotkeyEvent::PttChanged(pressed) => {
                        if let Some(view) = pages.target_view() {
                            dispatch_window_event(&view.webview, "noise-desktop-ptt", &json!({ "pressed": pressed }));
                        }
                    }
                    HotkeyEvent::ToggleMute => {
                        if let Some(view) = pages.target_view() {
                            dispatch_window_event(&view.webview, "noise-desktop-action", &json!({ "action": "toggle-mute" }));
                        }
                    }
                    HotkeyEvent::ToggleDeafen => {
                        if let Some(view) = pages.target_view() {
                            dispatch_window_event(&view.webview, "noise-desktop-action", &json!({ "action": "toggle-deafen" }));
                        }
                    }
                    HotkeyEvent::CapturedPttKey { vk, label } => {
                        if let Some(cap) = pending_capture.lock().unwrap().take()
                            && let Some(view) = pages.by_doc(cap.doc_gen)
                        {
                            resolve_ipc_doc(
                                &view.webview,
                                cap.id,
                                cap.doc_token.as_deref(),
                                true,
                                &json!({ "vk": vk, "label": label }),
                            );
                        }
                    }
                    HotkeyEvent::CapturedHotkey { vk, mods, label } => {
                        if let Some(cap) = pending_capture.lock().unwrap().take()
                            && let Some(view) = pages.by_doc(cap.doc_gen)
                        {
                            resolve_ipc_doc(
                                &view.webview,
                                cap.id,
                                cap.doc_token.as_deref(),
                                true,
                                &json!({ "vk": vk, "mods": mods, "label": label }),
                            );
                        }
                    }
                    HotkeyEvent::CaptureCancelled => {
                        if let Some(cap) = pending_capture.lock().unwrap().take()
                            && let Some(view) = pages.by_doc(cap.doc_gen)
                        {
                            resolve_ipc_doc(
                                &view.webview,
                                cap.id,
                                cap.doc_token.as_deref(),
                                false,
                                &json!("Cancelled"),
                            );
                        }
                    }
                },
                UserEvent::WindowsUpdateAvailable { version, busy_at_check } => {
                    update_reminder.offer(version, busy_at_check || pages.servers.blocks_update() || streaming.blocks_update());
                }
                UserEvent::SetupVerified { request, verified, _guard } => {
                    let reply = if let Some(request) = request {
                        let Some(view) = pages.views.get(&request.page).filter(|v| v.doc_gen == request.doc_gen) else {
                            return;
                        };
                        Some((request, view))
                    } else {
                        None
                    };
                    let foreground = is_foreground_window(&window)
                        && reply.as_ref().is_none_or(|(r, _)| pages.servers.shown() == r.page);
                    let busy = pages.servers.blocks_update() || streaming.blocks_update();
                    let ok = foreground && verified.is_some_and(|setup| setup.launch(busy).is_ok());
                    let failure = if busy {
                        "Finish your call or share before updating."
                    } else if !foreground {
                        "Return to this Noise window and try the update again."
                    } else {
                        "Couldn’t verify or start Setup. Try again."
                    };
                    if let Some((request, view)) = reply {
                        let value = if ok { json!(true) } else { json!(failure) };
                        resolve_ipc_doc(&view.webview, request.id, Some(&request.doc_token), ok, &value);
                    } else if !ok {
                        update_notice(tray_icon.as_ref().map(|t| t.window_handle() as isize), failure);
                    }
                    if ok {
                        let _ = proxy.send_event(UserEvent::TrayExit);
                    }
                }

                // Replies go to the document that asked, if it is still there.
                UserEvent::IpcReply {
                    id,
                    doc_gen: reply_doc_gen,
                    doc_token,
                    ok,
                    value,
                } => {
                    if let Some(view) = pages.by_doc(reply_doc_gen) {
                        resolve_ipc_doc(&view.webview, id, doc_token.as_deref(), ok, &value);
                    }
                }
                UserEvent::WatchReleased(token) => native_watch::released(token),
                UserEvent::WatchUpdate { doc_gen, token, value } => {
                    if let Some(view) = pages.views.values_mut().find(|v| v.doc_gen == doc_gen)
                        && let Some(update) = view.watches.update(token, value)
                        && let Some(origin) = config::url_origin(&view.url)
                    {
                        dispatch_window_event_for_origin(&view.webview, &origin, "noise-native-watch", &update);
                    }
                }
                // Native sharing runs in the page it is bound to
                // (`Pages::share_page`).
                UserEvent::ShareHelper { token, line } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.helper_line(&ctx, token, line);
                    }
                    let prefs = shared_cfg.lock().unwrap().prefs.clone();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
                    refresh_tray_status(tray_icon.as_ref(), &pages.servers, share_info);
                }
                UserEvent::ShareHelperExit(token) => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.helper_exit(&ctx, token);
                    }
                    let prefs = shared_cfg.lock().unwrap().prefs.clone();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
                    refresh_tray_status(tray_icon.as_ref(), &pages.servers, share_info);
                }
                UserEvent::ShareHelperWriteFailed(token) => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.helper_write_failed(&ctx, token);
                    }
                    let prefs = shared_cfg.lock().unwrap().prefs.clone();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
                    refresh_tray_status(tray_icon.as_ref(), &pages.servers, share_info);
                }
                UserEvent::ShareWrite { token, update, outcome } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.write_done(&ctx, token, update, outcome);
                    }
                    let prefs = shared_cfg.lock().unwrap().prefs.clone();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
                    refresh_tray_status(tray_icon.as_ref(), &pages.servers, share_info);
                }
                UserEvent::ShareSources { doc, sources } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.sources(&ctx, doc, sources);
                    }
                }
                UserEvent::ShareHost { token, streaming: advertised, endpoint } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.host_probed(&ctx, token, advertised, &endpoint);
                    }
                }
                UserEvent::ShareFollowTick => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.poll_follow(&ctx);
                    }
                }
                UserEvent::ShareFollowScanned { token, windows, game_alive } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.follow_scanned(&ctx, token, windows, game_alive);
                    }
                }
                UserEvent::ShareMinimized { token, minimized } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.on_minimized(&ctx, token, minimized);
                    }
                    let prefs = shared_cfg.lock().unwrap().prefs.clone();
                    let share_info = active_tray_share(&pages.servers, &streaming);
                    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
                    refresh_tray_status(tray_icon.as_ref(), &pages.servers, share_info);
                }
                UserEvent::CheckBrowserShares => pump_browser_share_guard(&mut browser_share_guard, &pages, &proxy),
                UserEvent::BrowserShareChecked { check, sending } => {
                    browser_share_guard.renderer_answer(check, sending, std::time::Instant::now());
                }
                UserEvent::PowerEvent(power) => {
                    for ev in lifecycle_tracker.on_power(power) {
                        handle_lifecycle_event(
                            ev,
                            lifecycle_tracker.is_blocked(),
                            &mut browser_share_guard,
                            &pending_capture,
                            &pages,
                            &mut streaming,
                            &shared_cfg,
                            tray_icon.as_ref(),
                            &proxy,
                        );
                        if ev == lifecycle::LifecycleEvent::Wake {
                            // N1b I2: reconcile real Windows session lock state on wake.
                            reconcile_session_state(
                                &mut lifecycle_tracker,
                                &mut browser_share_guard,
                                &pending_capture,
                                &pages,
                                &mut streaming,
                                &shared_cfg,
                                tray_icon.as_ref(),
                                &proxy,
                            );
                        }
                    }
                }
                UserEvent::SessionChange { locked } => {
                    if let Some(ev) = lifecycle_tracker.on_session(locked) {
                        handle_lifecycle_event(
                            ev,
                            lifecycle_tracker.is_blocked(),
                            &mut browser_share_guard,
                            &pending_capture,
                            &pages,
                            &mut streaming,
                            &shared_cfg,
                            tray_icon.as_ref(),
                            &proxy,
                        );
                    }
                }
                UserEvent::RetryWtsRegistration(attempt) => {
                    if !wts_registered
                        && !retry_wts_registration(
                            || try_register_wts(window.hwnd(), &mut wts_registered),
                            || reconcile_session_state(
                                &mut lifecycle_tracker,
                                &mut browser_share_guard,
                                &pending_capture,
                                &pages,
                                &mut streaming,
                                &shared_cfg,
                                tray_icon.as_ref(),
                                &proxy,
                            ),
                        )
                    {
                        schedule_wts_retry(attempt + 1, proxy.clone());
                    }
                }
                UserEvent::FrameCreated { key } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.frame_created(&ctx, key);
                    }
                }
                UserEvent::FrameMessage { key, doc, source, body } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.frame_message(&ctx, key, doc, &source, &body);
                    }
                }
                UserEvent::FrameGone { key, doc, destroyed } => {
                    if let Some(ctx) = pages.share_ctx(&proxy) {
                        streaming.frame_gone(&ctx, key, doc, destroyed);
                    }
                }
                UserEvent::ShareCaps(caps) => {
                    streaming.set_caps(caps);
                    let cfg = shared_cfg.lock().unwrap().clone();
                    for wait in caps_waiting.drain(..) {
                        let Some(view) = pages.by_doc(wait.doc_gen) else { continue };
                        let class = streaming::Streaming::classify(&wait.origin_url, &view.url);
                        let streaming_state = streaming.state(class).ok().flatten();
                        let mut state = state_json(&cfg, &view.url, streaming_state, ducking.is_available(), pages.servers.status());
                        state["systemTextMenu"] = json!(view.system_text_menu);
                        state["captionReserve"] = json!(zoom::caption_reserve_css(cfg.zoom_percent, window.scale_factor()));
                        state["loadProblems"] = pages.load_problems(&cfg);
                        resolve_ipc_doc(&view.webview, wait.id, wait.doc_token.as_deref(), true, &state);
                    }
                }
                // A page that kept its call after voice moved (an older
                // server's client without `leave-voice`): reloading it ends
                // the call; the page comes back online.
                UserEvent::LeaveVoiceCheck { page, doc_gen, call_epoch } => {
                    if let Some(view) = pages.views.get(&page)
                        && view.doc_gen == doc_gen
                        && pages.servers.call_epoch(page) == Some(call_epoch)
                        && pages.servers.voice() != Some(page)
                    {
                        log::line("servers", "a server kept its call after voice moved; reloading it");
                        let _ = view.webview.reload();
                    }
                }
                UserEvent::Ipc { page, origin_url, body } => {
                    let Ok(msg) = serde_json::from_str::<IpcMessage>(&body) else {
                        return;
                    };
                    let Some(view) = pages.views.get_mut(&page) else { return };
                    // Any page (the launcher too) may block on a script dialog.
                    if msg.cmd == "scriptDialog" {
                        view.watchdog.script_dialog(msg.payload.get("open").and_then(Value::as_bool) == Some(true));
                        return;
                    }
                    // Each page only ever trusts the server it was opened for.
                    let trusted = shared_cfg.lock().unwrap().is_active_trusted_origin(&origin_url, &view.url);
                    if !trusted {
                        if msg.id > 0 {
                            resolve_ipc_doc(
                                &view.webview,
                                msg.id,
                                msg.doc.as_deref(),
                                false,
                                &json!("Untrusted origin"),
                            );
                        }
                        return;
                    }
                    // Repainting a speaking ring must not rebuild the tray,
                    // retarget sharing or settle every server.
                    if msg.cmd == "reportGameOverlay" {
                        if pages.servers.voice() == Some(page) {
                            pages.overlay.report(&msg.payload);
                            *control_flow = pages.overlay.pump().into_iter()
                                .chain(browser_share_guard.next_deadline()).min()
                                .map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
                        }
                        return;
                    }
                    steps = Some(handle_ipc(
                        &msg,
                        page,
                        &origin_url,
                        &window,
                        &tray_icon,
                        &shared_cfg,
                        &pending_capture,
                        &mut pages,
                        &mut chrome,
                        &mut streaming,
                        &ducking,
                        &mut prefs_queue,
                        &mut caps_waiting,
                        &mut lifecycle_tracker,
                        &mut browser_share_guard,
                        &mut wts_registered,
                        &proxy,
                    ));
                }
            },
            Event::LoopDestroyed => {
                identity_backup::clear_pending_restores(None);
                identity_signer::clear_pending_binds(None);
                notify::shutdown();
                pages.overlay.clear();
                hotkeys::stop();
                caption_window::shutdown();
                ducking.shutdown();
                streaming.shutdown();
            }
            _ => {}
        }
        // Helper commits, exits and tray Stop can arrive without a page
        // change. Publish the owner flag and rebind after the last stop.
        let owner = pages.share_page.filter(|_| streaming.active_share_title().is_some());
        if pages.servers.set_sharing(owner) {
            steps.get_or_insert_with(Vec::new);
        }
        if let Some(steps) = steps {
            settle(&mut pages, steps, &window, &mut chrome, &mut streaming, &ducking, tray_icon.as_ref(), &shared_cfg, &proxy);
            badge.update(native_hwnd(window.hwnd()), pages.servers.badge_count());
        }
        if *control_flow != ControlFlow::Exit {
            if let Some(version) = update_reminder.take_if_idle(
                pages.servers.blocks_update() || streaming.blocks_update(),
            ) {
                notify::show(tray_icon.as_ref().map(|t| t.window_handle() as isize), &notify::Request {
                    title: "Windows update ready",
                    body: &format!("Review the update to Noise {version}."),
                    silent: true,
                    target: Some(notify::Target::ReviewUpdate { version }),
                });
            }
            let next_wake = match (pages.overlay.pump(), browser_share_guard.next_deadline()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            *control_flow = next_wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
        }
        if *control_flow == ControlFlow::Exit {
            identity_backup::clear_pending_restores(None);
            identity_signer::clear_pending_binds(None);
            notify::shutdown();
            for view in pages.views.values_mut() { view.watches.clear(); }
            save_placement(&window, &shared_cfg);
            hotkeys::stop();
            caption_window::shutdown();
            ducking.shutdown();
            streaming.shutdown();
        }
    });
}

/// A `getState` call waiting for the encoder probe.
struct CapsWait {
    doc_gen: u64,
    id: u64,
    doc_token: Option<String>,
    origin_url: String,
}

/// How long a page asked to leave voice may take before it is reloaded.
const LEAVE_GRACE: std::time::Duration = std::time::Duration::from_secs(4);

/// One page's WebView: an open server's, or the launcher's.
struct View {
    watches: native_watch::Watches,
    webview: wry::WebView,
    /// The URL it was opened at, without an invite's fragment: the only
    /// origin trusted in it.
    url: String,
    /// Its current document's number, unique across pages: a reply is
    /// delivered only to the document that asked (`Pages::by_doc`).
    doc_gen: u64,
    /// Synchronously incremented by WebView2 navigation/load/process-failed
    /// callbacks even while a modal dialog pumps messages inside `handle_ipc`.
    nav_epoch: Arc<AtomicU64>,
    watchdog: watchdog::Watchdog,
    /// Its automatic reloads, apart from the other pages'.
    reloads: watchdog::PageReloads,
    /// Its main document's loads and their retries (RC9 audit 5).
    load: gateway::PageLoad,
    offline: offline_shell::Page,
    /// The current document asked for custom chrome (`captionStyle`).
    custom: bool,
    /// The current document opts in to dynamic `--caption-reserve` on zoom (W198).
    zoom_aware: bool,
    /// True only when WebView2 `ContextMenuRequested` really registered (N1b I9).
    system_text_menu: bool,
    /// The current document holds an element fullscreen.
    fullscreen: bool,
}

impl View {
    fn retry_document(&self) -> bool {
        let target = self.load.retry_url(&self.url);
        // Navigating to the same fragment can be a same-document navigation
        // in WebView2, leaving the failed gateway response on the screen.
        if self.webview.url().is_ok_and(|current| current == target) {
            self.webview.reload().is_ok()
        } else {
            self.webview.load_url(target).is_ok()
        }
    }
}

/// The open pages (`servers.rs` decides which; this carries it out on the
/// WebViews), sharing one WebView2 environment, so one browser process.
struct Pages {
    servers: servers::Servers,
    views: std::collections::HashMap<u64, View>,
    context: WebContext,
    browser_args: String,
    env: Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment>,
    cfg: Arc<Mutex<DesktopConfig>>,
    /// Every page's child frames (`frames.rs`).
    frames: frames::SharedFrames,
    /// The origin that may embed the bundled frames: the share page's.
    ancestor: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// Whether this runtime serves the bundled frames (known with the first page).
    serving: Option<bool>,
    next_doc: u64,
    /// The page native sharing is bound to: the target when last settled.
    share_page: Option<u64>,
    /// The voice page and open-server status the pages last heard of.
    voice_seen: Option<u64>,
    overlay: overlay::Overlay,
    status_seen: Value,
    /// The server page the launcher stands in for while it fails to load:
    /// shown again once Noise starts in it, unless the person went
    /// elsewhere meanwhile.
    return_to: Option<u64>,
    /// Unsaved server/invite URL handed off from a CLI launch to prefill in
    /// the launcher once it finishes loading (never auto-connected).
    launcher_prefill: Option<String>,
}

impl Pages {
    fn new(
        context: WebContext,
        cfg: Arc<Mutex<DesktopConfig>>,
        ancestor: std::rc::Rc<std::cell::RefCell<Option<String>>>,
        browser_args: String,
    ) -> Self {
        let overlay = overlay::Overlay::new(cfg.lock().unwrap().prefs.game_overlay);
        Self {
            servers: servers::Servers::default(),
            overlay,
            views: std::collections::HashMap::new(),
            context,
            browser_args,
            env: None,
            cfg,
            frames: frames::SharedFrames::default(),
            ancestor,
            serving: None,
            next_doc: 0,
            share_page: None,
            voice_seen: None,
            status_seen: Value::Null,
            return_to: None,
            launcher_prefill: None,
        }
    }

    /// Page `page` has a new document.
    fn new_doc(&mut self, page: u64) {
        self.next_doc += 1;
        if let Some(view) = self.views.get_mut(&page) {
            identity_signer::clear_pending_binds(Some(view.doc_gen));
            if page == servers::LAUNCHER {
                identity_backup::clear_pending_restores(Some(view.doc_gen));
            }
            view.watches.clear();
            view.doc_gen = self.next_doc;
        }
    }

    /// The page whose current document is `doc_gen`.
    fn by_doc(&self, doc_gen: u64) -> Option<&View> {
        self.views.values().find(|v| v.doc_gen == doc_gen)
    }

    /// The server the tray and the global keys act on.
    fn target_view(&self) -> Option<&View> {
        let target = self.servers.target();
        (target != servers::LAUNCHER).then(|| self.views.get(&target)).flatten()
    }

    fn share_ctx<'a>(&'a self, proxy: &'a EventLoopProxy<UserEvent>) -> Option<streaming::Context<'a>> {
        let view = self.views.get(&self.share_page?)?;
        Some(streaming::Context { webview: &view.webview, active_url: &view.url, proxy })
    }

    /// Noise's own processes, for audio ducking: every page shares one
    /// WebView2 browser process.
    fn excluded_roots(&self) -> Vec<u32> {
        self.views
            .values()
            .next()
            .map_or_else(|| vec![std::process::id()], |v| noise_excluded_roots(&v.webview))
    }

    /// Every page fills the window's client area.
    fn fit(&self, window: &Window) {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        for view in self.views.values() {
            let _ = view.webview.set_bounds(page_bounds(window));
        }
    }

    fn create(
        &mut self,
        id: u64,
        url: &str,
        window: &Window,
        streaming: &mut streaming::Streaming,
        proxy: &EventLoopProxy<UserEvent>,
    ) -> wry::Result<()> {
        use wry::WebViewExtWindows;
        let (proxy_ipc, proxy_load, proxy_nav) = (proxy.clone(), proxy.clone(), proxy.clone());
        let nav_cfg = Arc::clone(&self.cfg);
        let new_win_cfg = Arc::clone(&self.cfg);
        let proxy_new_win = proxy.clone();
        let nav_epoch = Arc::new(AtomicU64::new(0));
        let nav_epoch_load = Arc::clone(&nav_epoch);
        let nav_epoch_nav = Arc::clone(&nav_epoch);
        let nav_epoch_hooks = Arc::clone(&nav_epoch);
        let page_url = url.to_owned();
        let mut offline = offline_shell::Page::new(url);
        let offline_nav = offline.clone();
        let parent_hwnd = window.hwnd();
        let mut builder = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_bounds(page_bounds(window))
            .with_focused(!window.is_minimized())
            .with_visible(false)
            .with_background_color((20, 21, 24, 255))
            .with_additional_browser_args(&self.browser_args)
            .with_initialization_script(BRIDGE_JS)
            .with_on_page_load_handler(move |event, _url| {
                if matches!(event, PageLoadEvent::Started) {
                    nav_epoch_load.fetch_add(1, Ordering::SeqCst);
                }
                let _ = proxy_load.send_event(match event {
                    PageLoadEvent::Started => UserEvent::NavigationStarted(id),
                    PageLoadEvent::Finished => UserEvent::NavigationFinished(id),
                });
            })
            .with_navigation_handler(move |target| {
                let allowed = page_may_navigate(&nav_cfg.lock().unwrap(), &page_url, &target);
                if allowed {
                    offline_nav.navigation(&target);
                    nav_epoch_nav.fetch_add(1, Ordering::SeqCst);
                    let _ = proxy_nav.send_event(UserEvent::NavigationStarted(id));
                }
                allowed
            })
            .with_permission_handler(desktop_permission)
            // W199: let WebView2 fire `ContextMenuRequested` so editable fields
            // keep Windows' filtered text & spell-check menu, while our handler
            // suppresses WebView2's page menu everywhere else.
            .with_default_context_menus(true)
            // A link opened in a new window goes to the app when it targets a
            // saved server's client URL (D05), or else the default browser —
            // from the shown page of a Noise window in front only: a server in
            // the background cannot open pages on this PC.
            .with_new_window_req_handler(move |url, _features| {
                if foreground().page_in_front(id, hwnd_in_front(parent_hwnd)) {
                    let in_app = saved_server_client_url(&new_win_cfg.lock().unwrap(), &url);
                    if let Some(saved_url) = in_app {
                        let _ = proxy_new_win.send_event(UserEvent::OpenSavedServerLink {
                            page: id,
                            url: saved_url,
                        });
                    } else if let Some(clean) = validate_external_url(&url) {
                        open_external_url(&clean);
                    }
                }
                NewWindowResponse::Deny
            })
            // W198: allow Ctrl+wheel zoom (clamped to 80-200 % and remembered);
            // keyboard Ctrl+`/`+`/`-`/`0` is stepped in AcceleratorKeyPressed.
            .with_hotkeys_zoom(true)
            .with_ipc_handler(move |req: http::Request<String>| {
                let origin_url = req.uri().to_string();
                let body = req.into_body();
                let _ = proxy_ipc.send_event(UserEvent::Ipc { page: id, origin_url, body });
            });
        if id == servers::LAUNCHER {
            // The launcher shares the app's base controls and type, even offline.
            builder = builder.with_custom_protocol("noise".into(), |_id, req| {
                let (mime, bytes): (&str, &[u8]) = match req.uri().path() {
                    "/tokens.css" => ("text/css", include_bytes!("../browser/tokens.css")),
                    "/client.css" => ("text/css", include_bytes!("../browser/client.css")),
                    "/Figtree-Variable.woff2" => ("font/woff2", include_bytes!("../../assets/fonts/figtree/Figtree-Variable.woff2")),
                    "/JetBrainsMono-Regular.woff2" => ("font/woff2", include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Regular.woff2")),
                    "/JetBrainsMono-Medium.woff2" => ("font/woff2", include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Medium.woff2")),
                    "/JetBrainsMono-SemiBold.woff2" => ("font/woff2", include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-SemiBold.woff2")),
                    _ => ("text/html; charset=utf-8", LAUNCHER_HTML.as_bytes()),
                };
                http::Response::builder()
                    .status(200)
                    .header(http::header::CONTENT_TYPE, mime)
                    .body(Cow::Borrowed(bytes))
                    .unwrap()
            });
        }
        if let Some(env) = &self.env {
            builder = builder.with_environment(env.clone());
        }
        let webview = builder.build_as_child(window)?;
        let zoom_percent = self.cfg.lock().unwrap().zoom_percent;
        let _ = webview.zoom(zoom::to_factor(zoom_percent));
        // Alt+Space, Ctrl+1..9, zoom, context menu filtering, element
        // fullscreen and process failures come from the WebView2 controller.
        let system_text_menu =
            install_webview_hooks(&webview, window.hwnd(), proxy.clone(), id, nav_epoch_hooks);
        let serving = frames::install(&webview, id, proxy.clone(), self.ancestor.clone(), &self.frames);
        if !offline.install(&webview) {
            offline = offline_shell::Page::default();
        }
        // Observe the first navigation, including immediate local failures.
        webview.load_url(url)?;
        if self.serving.is_none() {
            self.serving = Some(serving);
            streaming.set_frames(self.frames.clone(), serving);
        }
        if self.env.is_none() {
            self.env = Some(webview.environment());
        }
        self.next_doc += 1;
        self.views.insert(
            id,
            View {
                watches: native_watch::Watches::default(),
                webview,
                url: servers::without_fragment(url).to_owned(),
                doc_gen: self.next_doc,
                nav_epoch,
                watchdog: watchdog::Watchdog::default(),
                reloads: watchdog::PageReloads::default(),
                load: gateway::PageLoad::opening(url),
                offline,
                custom: false,
                zoom_aware: false,
                system_text_menu,
                fullscreen: false,
            },
        );
        // The caption windows stay above the new page's host window.
        caption_window::relayout();
        Ok(())
    }

    /// Carry out `steps` (`servers.rs`) on the WebViews.
    fn apply(
        &mut self,
        steps: Vec<servers::Step>,
        window: &Window,
        chrome: &mut Chrome,
        streaming: &mut streaming::Streaming,
        proxy: &EventLoopProxy<UserEvent>,
    ) {
        use servers::Step;
        let mut queue: std::collections::VecDeque<Step> = steps.into();
        while let Some(step) = queue.pop_front() {
            // Before the step's WebView work: creating a page pumps messages
            // and showing one focuses it, so a permission request or new
            // window raised meanwhile already sees the page now shown.
            self.sync_foreground();
            match step {
                Step::Create { id, url } => {
                    if let Err(error) = self.create(id, &url, window, streaming, proxy) {
                        self.creation_failed(&error);
                        if let Some(origin) = config::url_origin(&url) {
                            queue.extend(self.servers.close(&origin));
                        }
                    }
                }
                Step::Navigate { id, url } => {
                    if let Some(view) = self.views.get_mut(&id) {
                        view.load.replace_request(&url);
                        view.url = servers::without_fragment(&url).to_owned();
                        if view.load.failure().is_some() {
                            view.retry_document();
                        } else if url.contains('#')
                            && view.webview.url().ok().as_deref() == Some(url.as_str())
                        {
                            // Same-URL fragment link (e.g. jumping back to a
                            // previously linked channel/message): fire hashchange.
                            if let Some(origin) = config::url_origin(&url) {
                                let origin_json = serde_json::to_string(&origin).unwrap_or_else(|_| "\"\"".into());
                                let _ = view.webview.evaluate_script(&format!(
                                    "location.origin === {origin_json} && window.dispatchEvent(new HashChangeEvent('hashchange'));"
                                ));
                            }
                        } else {
                            let _ = view.webview.load_url(&url);
                        }
                    }
                }
                Step::Show(id) => {
                    if id != servers::LAUNCHER {
                        self.return_to = None;
                    }
                    if id == servers::LAUNCHER
                        && !self.views.contains_key(&id)
                        && let Err(error) = self.create(id, LAUNCHER_URL, window, streaming, proxy)
                    {
                        self.creation_failed(&error);
                    }
                    let Some(view) = self.views.get(&id) else { continue };
                    // Shown before the others hide: no empty frame between.
                    let _ = view.webview.set_visible(true);
                    if !window.is_minimized() {
                        let _ = view.webview.focus();
                    }
                    let (custom, zoom_aware, fullscreen) = (view.custom, view.zoom_aware, view.fullscreen);
                    let zoom_percent = self.cfg.lock().unwrap().zoom_percent;
                    caption_window::set_zoom(zoom::to_factor(zoom_percent), zoom_aware);
                    // It sends its header and colours again.
                    dispatch_window_event(&view.webview, "noise-desktop-chrome", &json!({}));
                    for (other, view) in &self.views {
                        view.watches.show(*other == id);
                        if *other != id {
                            let _ = view.webview.set_visible(false);
                        }
                    }
                    // The launcher is made again when next asked for.
                    if id != servers::LAUNCHER {
                        self.remove_view(servers::LAUNCHER);
                    }
                    let chrome_event = if custom { host_state::Event::CustomChrome(true) } else { host_state::Event::Navigation };
                    drive(window, chrome, chrome_event);
                    drive(window, chrome, host_state::Event::FullscreenElement(fullscreen));
                    caption_window::relayout();
                }
                Step::Close(id) => {
                    if self.share_page == Some(id)
                        && let Some(ctx) = self.share_ctx(proxy)
                    {
                        streaming.retire(&ctx);
                    }
                    self.remove_view(id);
                }
                Step::LeaveVoice(id) => {
                    if let Some(view) = self.views.get(&id)
                        && let Some(call_epoch) = self.servers.call_epoch(id)
                    {
                        dispatch_window_event(&view.webview, "noise-desktop-action", &json!({ "action": "leave-voice" }));
                        let (proxy, doc_gen) = (proxy.clone(), view.doc_gen);
                        std::thread::spawn(move || {
                            std::thread::sleep(LEAVE_GRACE);
                            let _ = proxy.send_event(UserEvent::LeaveVoiceCheck { page: id, doc_gen, call_epoch });
                        });
                    }
                }
                Step::VoiceMoved { id, from } => {
                    let name = server_name(&self.cfg.lock().unwrap(), &from);
                    if let Some(view) = self.views.get(&id) {
                        dispatch_window_event(&view.webview, "noise-desktop-voice-moved", &json!({ "from": name }));
                    }
                }
            }
        }
        // Again after the steps: a page that failed to be made was closed.
        self.sync_foreground();
    }

    fn sync_foreground(&self) {
        foreground().update(
            self.servers.shown(),
            self.servers.voice(),
            self.servers.rejoin(),
            std::time::Instant::now(),
        );
    }

    /// Carry out `gateway`'s plan for page `page`'s load; returns the page
    /// changes it needs. A failed page that is shown gives way to the
    /// launcher (Retry, or another server), which gives way back once it
    /// starts. Other pages, and their calls, are left alone.
    fn load_plan(&mut self, page: u64, plan: gateway::Plan, proxy: &EventLoopProxy<UserEvent>) -> Vec<servers::Step> {
        let Some(view) = self.views.get_mut(&page) else { return Vec::new() };
        let origin = config::url_origin(&view.url).unwrap_or_default();
        match plan {
            gateway::Plan::Nothing => Vec::new(),
            // The answer, or "unknown" after `PROBE_TIMEOUT` (a page that
            // cannot run script, such as WebView2's own error page, may
            // never answer); whichever comes second changes nothing.
            gateway::Plan::Probe(generation) => {
                let proxy_answer = proxy.clone();
                let _ = view.webview.evaluate_script_with_callback(gateway::APP_PROBE, move |result| {
                    let started = gateway::parse_probe(&result);
                    let _ = proxy_answer.send_event(UserEvent::AppProbed { page, generation, started });
                });
                let proxy_timeout = proxy.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(gateway::PROBE_TIMEOUT);
                    let _ = proxy_timeout.send_event(UserEvent::AppProbed { page, generation, started: None });
                });
                Vec::new()
            }
            gateway::Plan::Failed { retry } => {
                if view.load.take_offline() && view.offline.eligible()
                    && view.url == format!("{origin}/client/")
                    && self.cfg.lock().unwrap().is_saved_server_origin(&view.url)
                {
                    let epoch = view.nav_epoch.load(Ordering::SeqCst);
                    let server = origin.clone();
                    let proxy = proxy.clone();
                    if std::thread::Builder::new().name("offline-start".into()).spawn(move || {
                        let saved = offline_shell::restore(&server);
                        let _ = proxy.send_event(UserEvent::SavedClient { page, epoch, plan, saved });
                    }).is_ok() {
                        return Vec::new();
                    }
                }
                let why = view.load.failure().map(gateway::Failure::message).unwrap_or_default();
                match retry {
                    Some((wait, generation)) => {
                        log::line("servers", &format!("{origin} did not load; retrying in {} s: {why}", wait.as_secs()));
                        let proxy = proxy.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(wait);
                            let _ = proxy.send_event(UserEvent::GatewayRetry { page, generation });
                        });
                    }
                    None => log::line("servers", &format!("{origin} did not load; waiting for Retry: {why}")),
                }
                self.notify_launcher();
                if self.servers.shown() == page {
                    self.return_to = Some(page);
                    return self.servers.show(servers::LAUNCHER);
                }
                Vec::new()
            }
            gateway::Plan::Recovered => {
                log::line("servers", &format!("{origin} loaded again"));
                self.notify_launcher();
                if self.return_to == Some(page) && self.servers.shown() == servers::LAUNCHER {
                    self.return_to = None;
                    return self.servers.show(page);
                }
                Vec::new()
            }
        }
    }

    /// The person chose Retry for server page `page` (the launcher stays
    /// until it starts, then shows it).
    fn manual_retry(&mut self, page: u64) {
        if let Some(view) = self.views.get_mut(&page) {
            view.load.manual_retry();
            log::line("servers", "retrying a server that did not load, as asked");
            view.retry_document();
            self.return_to = Some(page);
        }
        self.notify_launcher();
    }

    /// The launcher, if open, reads the servers' state again.
    fn notify_launcher(&self) {
        if let Some(view) = self.views.get(&servers::LAUNCHER) {
            dispatch_window_event(&view.webview, "noise-desktop-servers", &json!({ "openServers": self.servers.status() }));
        }
    }

    /// Open servers whose page did not load, for the launcher.
    fn load_problems(&self, cfg: &DesktopConfig) -> Value {
        let now = std::time::Instant::now();
        let mut problems: Vec<(u64, Value)> = self
            .views
            .iter()
            .filter(|(id, _)| **id != servers::LAUNCHER)
            .filter_map(|(id, view)| {
                let failure = view.load.failure()?;
                let origin = config::url_origin(&view.url).unwrap_or_default();
                Some((
                    *id,
                    json!({
                        "url": view.url,
                        "name": server_name(cfg, &origin),
                        "message": failure.message(),
                        "retryIn": view.load.retry_in(now).map(|d| d.as_secs()),
                        "automatic": failure.transient(),
                        "retrying": view.load.retrying(),
                    }),
                ))
            })
            .collect();
        problems.sort_by_key(|(id, _)| *id);
        Value::Array(problems.into_iter().map(|(_, v)| v).collect())
    }

    /// Close page `id`'s WebView, forgetting its frames.
    fn remove_view(&mut self, id: u64) {
        if id == servers::LAUNCHER {
            identity_backup::clear_pending_restores(None);
        }
        if let Some(view) = self.views.remove(&id) {
            identity_signer::clear_pending_binds(Some(view.doc_gen));
            self.frames.borrow_mut().forget_page(id);
        }
    }

    /// The first page cannot be made: there is no WebView2 to show anything.
    fn creation_failed(&self, error: &wry::Error) {
        if self.env.is_none() {
            let detail = error.to_string();
            log::line("webview", &format!("failed to initialize Edge WebView2: {detail}"));
            eprintln!("failed to initialize Edge WebView2: {detail}");
            if should_show_startup_dialog() {
                show_startup_error(&webview2_startup_error_message(&detail));
            }
            std::process::exit(1);
        }
        log::line("servers", &format!("could not open a page: {error}"));
    }

    /// A live helper stays with its original page. Only unused picker
    /// state follows navigation. Closing the owner still stops capture.
    fn retarget(&mut self, streaming: &mut streaming::Streaming, proxy: &EventLoopProxy<UserEvent>) {
        let target = self.servers.share_target();
        if self.share_page == Some(target) {
            return;
        }
        if let Some(ctx) = self.share_ctx(proxy) {
            streaming.retire(&ctx);
        }
        self.share_page = Some(target);
        *self.ancestor.borrow_mut() = self.views.get(&target).and_then(|v| frames::ancestor_for(&v.url));
    }
}

/// The window's client area, for a page.
fn page_bounds(window: &Window) -> wry::Rect {
    let size = window.inner_size();
    wry::Rect {
        position: wry::dpi::PhysicalPosition::new(0, 0).into(),
        size: wry::dpi::PhysicalSize::new(size.width, size.height).into(),
    }
}

/// A page stays on the origin it was opened for (`about:blank`, and its own
/// `blob:` URLs, aside): another server opens in its own page.
fn page_may_navigate(cfg: &DesktopConfig, page_url: &str, target: &str) -> bool {
    let inner = target.strip_prefix("blob:").unwrap_or(target);
    cfg.is_allowed_navigation(target)
        && (target == "about:blank" || config::url_origin(inner).is_some_and(|o| Some(o) == config::url_origin(page_url)))
}

/// The saved name of the server at `origin`, or its host.
fn server_name(cfg: &DesktopConfig, origin: &str) -> String {
    cfg.servers
        .iter()
        .find(|s| config::url_origin(&s.url).as_deref() == Some(origin))
        .map(|s| s.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| url::Url::parse(origin).ok().and_then(|u| u.host_str().map(str::to_owned)))
        .unwrap_or_else(|| origin.to_owned())
}

/// After a change to the open pages, their voice or unread counts: carry
/// out `steps`, bind native sharing to the target page, tell every page the
/// servers' status when it changed, and bring the tray in line.
#[allow(clippy::too_many_arguments)]
fn settle(
    pages: &mut Pages,
    steps: Vec<servers::Step>,
    window: &Window,
    chrome: &mut Chrome,
    streaming: &mut streaming::Streaming,
    ducking: &ducking::win::DuckingController,
    tray: Option<&tray_icon::TrayIcon>,
    shared_cfg: &Arc<Mutex<DesktopConfig>>,
    proxy: &EventLoopProxy<UserEvent>,
) {
    pages.apply(steps, window, chrome, streaming, proxy);
    pages.retarget(streaming, proxy);
    tray_devices::refresh(pages);
    let voice = pages.servers.voice();
    if voice != pages.voice_seen {
        pages.overlay.clear();
        pages.voice_seen = voice;
        ducking.set_remote_speech(false);
    }
    let status = pages.servers.status();
    if status != pages.status_seen {
        for view in pages.views.values() {
            dispatch_window_event(&view.webview, "noise-desktop-servers", &json!({ "openServers": status }));
        }
        pages.status_seen = status;
    }
    let prefs = shared_cfg.lock().unwrap().prefs.clone();
    update_window_title(window, pages, shared_cfg);
    let share_info = active_tray_share(&pages.servers, streaming);
    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
    refresh_tray_status(tray, &pages.servers, share_info);
}

fn active_tray_share<'a>(
    servers: &servers::Servers,
    streaming: &'a streaming::Streaming,
) -> Option<tray::TrayShare<'a>> {
    if let Some(title) = streaming.active_share_title() {
        let (paused, can_resume) = streaming.active_pause_info();
        Some(tray::TrayShare {
            title,
            paused,
            can_resume,
        })
    } else if servers.browser_share().is_some() {
        Some(tray::TrayShare {
            title: "",
            paused: false,
            can_resume: false,
        })
    } else {
        None
    }
}

const WTS_RETRY_DELAYS: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(1),
    std::time::Duration::from_secs(5),
    std::time::Duration::from_secs(30),
];

fn schedule_wts_retry(attempt: usize, proxy: EventLoopProxy<UserEvent>) {
    let Some(&delay) = WTS_RETRY_DELAYS.get(attempt) else {
        return;
    };
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        let _ = proxy.send_event(UserEvent::RetryWtsRegistration(attempt));
    });
}

/// Session changes missed before registration are not replayed by WTS.
fn retry_wts_registration(register: impl FnOnce() -> bool, reconcile: impl FnOnce()) -> bool {
    if !register() {
        return false;
    }
    reconcile();
    true
}

fn try_register_wts(hwnd: isize, registered: &mut bool) -> bool {
    use windows::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
    };
    if *registered {
        return true;
    }
    // SAFETY: registering session notifications on our own top-level HWND on its UI thread.
    let ok = unsafe { WTSRegisterSessionNotification(native_hwnd(hwnd), NOTIFY_FOR_THIS_SESSION).is_ok() };
    if ok {
        *registered = true;
    }
    ok
}

/// N1b I2: query Windows directly for whether the current session is locked.
fn query_windows_session_locked() -> Option<bool> {
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOEXW,
        WTSQuerySessionInformationW, WTSSessionInfoEx,
    };
    use windows::core::PWSTR;
    let mut buf = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: Win32 allocates `buf` on success; freed unconditionally with WTSFreeMemory.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        )
        .is_ok()
    };
    if !ok || buf.is_null() {
        return None;
    }
    let result = if (bytes as usize) >= size_of::<WTSINFOEXW>() {
        // SAFETY: `bytes >= size_of::<WTSINFOEXW>()` and `buf` was allocated by WTS.
        let info = unsafe { *(buf.0 as *const WTSINFOEXW) };
        let flags = unsafe { info.Data.WTSInfoExLevel1.SessionFlags };
        lifecycle::parse_wts_session_flags(info.Level, flags)
    } else {
        None
    };
    // SAFETY: paired with successful WTSQuerySessionInformationW.
    unsafe { WTSFreeMemory(buf.0 as *mut core::ffi::c_void) };
    result
}

/// N1b I2: ask Windows for the real session lock state, reconcile cached state
/// in both directions, and dispatch any missing `Lock` or `Unlock` event.
#[allow(clippy::too_many_arguments)]
fn reconcile_session_state(
    lifecycle_tracker: &mut lifecycle::LifecycleTracker,
    browser_share_guard: &mut lifecycle::BrowserShareGuard,
    pending_capture: &Mutex<Option<PendingCapture>>,
    pages: &Pages,
    streaming: &mut streaming::Streaming,
    shared_cfg: &Arc<Mutex<DesktopConfig>>,
    tray: Option<&tray_icon::TrayIcon>,
    proxy: &EventLoopProxy<UserEvent>,
) {
    let Some(real_locked) = query_windows_session_locked() else {
        return;
    };
    if let Some(ev) = lifecycle_tracker.reconcile_session(real_locked) {
        log::line(
            "lifecycle",
            &format!("reconciled session state with Windows: {}", ev.as_str()),
        );
        handle_lifecycle_event(
            ev,
            lifecycle_tracker.is_blocked(),
            browser_share_guard,
            pending_capture,
            pages,
            streaming,
            shared_cfg,
            tray,
            proxy,
        );
    }
}

const BROWSER_SHARE_PROBE: &str = "window.__noiseDesktop.__browserShareSending()";

fn browser_share_callback(
    check: lifecycle::BrowserShareCheck,
    post: impl Fn(UserEvent) + Send + 'static,
) -> impl Fn(String) + Send + 'static {
    move |result| {
        // WebView2 returns JSON. An exception, null or any other malformed
        // reply still leaves the one-second fallback armed.
        if let Ok(sending) = serde_json::from_str::<bool>(&result) {
            post(UserEvent::BrowserShareChecked { check, sending });
        }
    }
}

/// Retry at +5 s and ask the renderer directly after another 3 s. Both a
/// positive reply and the no-answer fallback recheck the document and IPC.
fn pump_browser_share_guard(
    guard: &mut lifecycle::BrowserShareGuard,
    pages: &Pages,
    proxy: &EventLoopProxy<UserEvent>,
) {
    guard.enforce(
        std::time::Instant::now(),
        |page, doc_gen| {
            pages.views.get(&page).is_some_and(|view| view.doc_gen == doc_gen)
                && pages.servers.browser_share_sending(page)
        },
        |action| match action {
            lifecycle::BrowserShareEnforcement::AskAgain { page, .. } => pages.views[&page]
                .webview.evaluate_script("window.__noiseDesktop.__retryBrowserShare()").is_ok(),
            lifecycle::BrowserShareEnforcement::Check(check) => {
                let proxy = proxy.clone();
                let callback = browser_share_callback(check, move |event| {
                    let _ = proxy.send_event(event);
                });
                pages.views[&check.page].webview.evaluate_script_with_callback(
                    BROWSER_SHARE_PROBE, callback,
                ).is_ok()
            }
            lifecycle::BrowserShareEnforcement::Reload { page, .. } => {
                let accepted = pages.views[&page].webview.reload().is_ok();
                log::line("lifecycle", if accepted {
                    "browser share did not confirm stop or pause after lock/sleep, reloading page"
                } else {
                    "browser share reload refused, will retry"
                });
                accepted
            }
        },
    );
}

/// Broadcast `noise-desktop-lifecycle` (`{ type }`) to every open server page,
/// pause active native shares on lock/sleep (W193), enforce browser-share stop
/// or pause confirmation (N1b B2), and update `canResume` on unlock/wake
/// without auto-resuming.
#[allow(clippy::too_many_arguments)]
fn handle_lifecycle_event(
    ev: lifecycle::LifecycleEvent,
    still_blocked: bool,
    browser_share_guard: &mut lifecycle::BrowserShareGuard,
    pending_capture: &Mutex<Option<PendingCapture>>,
    pages: &Pages,
    streaming: &mut streaming::Streaming,
    shared_cfg: &Arc<Mutex<DesktopConfig>>,
    tray: Option<&tray_icon::TrayIcon>,
    proxy: &EventLoopProxy<UserEvent>,
) {
    if matches!(ev, lifecycle::LifecycleEvent::Sleep | lifecycle::LifecycleEvent::Lock) {
        let reason = if ev == lifecycle::LifecycleEvent::Sleep {
            lifecycle::PauseReason::Sleep
        } else {
            lifecycle::PauseReason::Lock
        };
        streaming.on_lock_or_sleep(pages.share_ctx(proxy).as_ref(), proxy, reason);
    }
    let detail = json!({ "type": ev.as_str() });
    for (&page_id, view) in &pages.views {
        if page_id == servers::LAUNCHER {
            continue;
        }
        dispatch_window_event(&view.webview, "noise-desktop-lifecycle", &detail);
    }
    match ev {
        lifecycle::LifecycleEvent::Sleep | lifecycle::LifecycleEvent::Lock => {
            cancel_capture(pending_capture, pages, None);
            // N1b B2: every page with an active browser share must confirm it
            // stopped (or paused if `canPause: true`); otherwise ask once more
            // at +5 s and reload after +3 s.
            let now = std::time::Instant::now();
            for (page_id, can_pause) in pages.servers.active_browser_share_pages() {
                if let Some(view) = pages.views.get(&page_id) {
                    if !can_pause {
                        dispatch_window_event(
                            &view.webview,
                            "noise-desktop-action",
                            &json!({ "action": "stop-browser-share" }),
                        );
                    }
                    browser_share_guard.arm(page_id, view.doc_gen, now);
                }
            }
        }
        lifecycle::LifecycleEvent::Wake | lifecycle::LifecycleEvent::Unlock => {
            hotkeys::resync_ptt();
            streaming.on_unlock_or_wake(pages.share_ctx(proxy).as_ref(), still_blocked);
        }
    }
    let prefs = shared_cfg.lock().unwrap().prefs.clone();
    let share_info = active_tray_share(&pages.servers, streaming);
    refresh_tray(&prefs, Some(pages.servers.voice_detail()), Some(share_info));
    refresh_tray_status(tray, &pages.servers, share_info);
}

fn update_window_title(window: &Window, pages: &Pages, shared_cfg: &Arc<Mutex<DesktopConfig>>) {
    let shown = pages.servers.shown();
    let name = if shown == servers::LAUNCHER {
        None
    } else {
        pages.servers.get(shown).map(|s| {
            let cfg = shared_cfg.lock().unwrap();
            server_name(&cfg, &s.origin)
        })
    };
    window.set_title(&text::window_title(name.as_deref()));
}

/// Apply a clamped zoom percentage (W198) across all open WebViews, persist it
/// to `DesktopConfig`, relayout custom caption buttons, and notify open pages.
fn apply_zoom_percent(
    percent: u16,
    window: &Window,
    pages: &Pages,
    shared_cfg: &Arc<Mutex<DesktopConfig>>,
    already_set_on: Option<u64>,
) {
    let clamped = zoom::clamp_percent(percent);
    let factor = zoom::to_factor(clamped);
    let changed = {
        let mut cfg = shared_cfg.lock().unwrap();
        if cfg.zoom_percent == clamped {
            false
        } else {
            cfg.zoom_percent = clamped;
            if let Err(e) = cfg.save() {
                log::line("config", &format!("could not save zoom level: {e}"));
            }
            true
        }
    };
    for (&page_id, view) in &pages.views {
        if already_set_on != Some(page_id) {
            let _ = view.webview.zoom(factor);
        }
    }
    let zoom_aware = pages
        .views
        .get(&pages.servers.shown())
        .is_some_and(|v| v.zoom_aware);
    caption_window::set_zoom(factor, zoom_aware);
    if changed {
        notify_pages_zoom(pages, clamped, window.scale_factor());
    }
}

fn notify_pages_zoom(pages: &Pages, zoom_percent: u16, dpi_scale: f64) {
    let detail = json!({
        "zoom": zoom::to_factor(zoom_percent),
        "captionReserve": zoom::caption_reserve_css(zoom_percent, dpi_scale),
    });
    for view in pages.views.values() {
        dispatch_window_event(&view.webview, "noise-desktop-zoom", &detail);
    }
}

/// A20 / W106: show the close-to-tray explanation on the first close ever AND
/// again on the first close during an active call (if the earlier one happened
/// while idle).
fn should_show_tray_notice(in_call: bool, tray_notice_shown: bool, call_tray_notice_shown: bool) -> bool {
    if in_call {
        !call_tray_notice_shown
    } else {
        !tray_notice_shown
    }
}

/// Ctrl+1..9 switches to saved server slot `0..=8` (C20, matching Mac Cmd+1..9).
fn shortcut_server_slot(vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool, repeat: bool) -> Option<usize> {
    if ctrl && !alt && !shift && !win && !repeat && (0x31..=0x39).contains(&vk) {
        Some((vk - 0x31) as usize)
    } else {
        None
    }
}

/// How to route a notification click (Item 21 / C32).
#[derive(Clone, Debug, PartialEq, Eq)]
enum NotificationClickPlan {
    ShowOpen {
        page: u64,
        origin: String,
        channel: Option<u64>,
    },
    OpenSaved {
        url: String,
    },
    ReviewUpdate {
        version: String,
    },
    RaiseOnly,
}

fn notification_click_plan(
    servers: &servers::Servers,
    cfg: &DesktopConfig,
    target: Option<notify::Target>,
) -> NotificationClickPlan {
    let (origin, channel) = match target {
        Some(notify::Target::ReviewUpdate { version }) => {
            return NotificationClickPlan::ReviewUpdate { version };
        }
        Some(notify::Target::Channel { origin, channel }) => (origin, channel),
        None => return NotificationClickPlan::RaiseOnly,
    };
    if let Some(page) = servers.by_origin(&origin) {
        return NotificationClickPlan::ShowOpen { page, origin, channel };
    }
    let Some(saved) = cfg
        .servers
        .iter()
        .find(|s| config::url_origin(&s.url).as_deref() == Some(origin.as_str()))
    else {
        return NotificationClickPlan::RaiseOnly;
    };
    let base = servers::without_fragment(&saved.url);
    let url = match channel {
        Some(ch) => format!("{base}#c={ch}"),
        None => base.to_owned(),
    };
    NotificationClickPlan::OpenSaved { url }
}

/// Item 25 (C08 / W176): suppress DM and voice invite banners from any open
/// server while any native or browser share shows a whole display. Mentions
/// in channels (`other` or omitted by an older page) still show.
fn should_suppress_notification(kind: Option<&str>, sharing_display: bool) -> bool {
    sharing_display && matches!(kind, Some("dm" | "invite"))
}

/// Answer page `page`'s command; returns the page changes it asks for.
#[allow(clippy::too_many_arguments)]
fn handle_ipc(
    msg: &IpcMessage,
    page: u64,
    origin_url: &str,
    window: &Window,
    tray_icon: &Option<tray_icon::TrayIcon>,
    shared_cfg: &Arc<Mutex<DesktopConfig>>,
    pending_capture: &Mutex<Option<PendingCapture>>,
    pages: &mut Pages,
    chrome: &mut Chrome,
    streaming: &mut streaming::Streaming,
    ducking: &ducking::win::DuckingController,
    prefs_queue: &mut PrefsQueue,
    caps_waiting: &mut Vec<CapsWait>,
    lifecycle_tracker: &mut lifecycle::LifecycleTracker,
    browser_share_guard: &mut lifecycle::BrowserShareGuard,
    wts_registered: &mut bool,
    proxy: &EventLoopProxy<UserEvent>,
) -> Vec<servers::Step> {
    let Some(view) = pages.views.get(&page) else { return Vec::new() };
    let (doc_gen, page_url) = (view.doc_gen, view.url.clone());
    let doc = msg.doc.as_deref();
    let reply = |pages: &Pages, ok: bool, value: &Value| {
        if let Some(view) = pages.views.get(&page) {
            resolve_ipc_doc(&view.webview, msg.id, doc, ok, value);
        }
    };
    let class = streaming::Streaming::classify(origin_url, &page_url);
    if matches!(msg.cmd.as_str(), "nativeWatchCodecs" | "startNativeWatch" | "placeNativeWatch" | "stopNativeWatch") {
        let origin = config::url_origin(&page_url);
        if class != Some(crate::share_bridge::DocumentClass::Host) || origin.is_none()
            || view.webview.url().ok().and_then(|u| config::url_origin(&u)) != origin
        {
            reply(pages, false, &json!("Inactive server"));
        } else if msg.cmd == "nativeWatchCodecs" {
            native_watch::capabilities(msg, doc_gen, proxy.clone());
        } else {
            let shown = pages.servers.shown() == page;
            let ok = pages.views.get_mut(&page).is_some_and(|view| {
                view.watches.command(msg, native_hwnd(window.hwnd()), shown, origin.unwrap_or_default(), doc_gen, proxy.clone()).is_ok()
            });
            reply(pages, ok, &if ok { json!(true) } else { json!("Native viewer unavailable") });
        }
        return Vec::new();
    }
    // v1 streaming (WP8): picker, start/stop with a startId, updates; only
    // in the page sharing is bound to. The tray can always stop it.
    if streaming::COMMANDS.contains(&msg.cmd.as_str()) {
        if pages.share_page != Some(page) {
            match msg.cmd.as_str() {
                // Already so: nothing of this page's is shared or picked.
                "retireNativeShares" | "stopNativeShare" | "closeSharePicker" | "cancelShareUpdate" => {
                    reply(pages, true, &json!(true));
                }
                _ => reply(pages, false, &json!("Inactive server")),
            }
            return Vec::new();
        }
        if msg.cmd == "startNativeShare" {
            // N1b I2: retry failed WTS registration and reconcile real Windows
            // session lock state before starting a share.
            try_register_wts(window.hwnd(), wts_registered);
            reconcile_session_state(
                lifecycle_tracker,
                browser_share_guard,
                pending_capture,
                pages,
                streaming,
                shared_cfg,
                tray_icon.as_ref(),
                proxy,
            );
        }
        let Some(view) = pages.views.get(&page) else { return Vec::new() };
        let ctx = streaming::Context { webview: &view.webview, active_url: &page_url, proxy };
        streaming.ipc(&ctx, msg, class, origin_url);
        return Vec::new();
    }
    let access = page_access(&msg.cmd);
    if !page_may(
        access,
        pages.servers.shown() == page,
        is_foreground_window(window),
        pages.servers.voice() == Some(page),
    ) {
        match msg.cmd.as_str() {
            // Read as up: only the shown page or the call's own page learns
            // whether the push-to-talk key is held.
            "pttKeyState" => reply(pages, true, &json!(false)),
            _ if msg.id > 0 => reply(pages, false, &json!("Inactive server")),
            _ => {}
        }
        return Vec::new();
    }
    match msg.cmd.as_str() {
        "getState" => match streaming.state(class) {
            Ok(streaming_state) => {
                let cfg = shared_cfg.lock().unwrap().clone();
                let mut state = state_json(&cfg, &page_url, streaming_state, ducking.is_available(), pages.servers.status());
                state["systemTextMenu"] = json!(view.system_text_menu);
                state["captionReserve"] = json!(zoom::caption_reserve_css(cfg.zoom_percent, window.scale_factor()));
                state["loadProblems"] = pages.load_problems(&cfg);
                reply(pages, true, &state);
            }
            // Answered when the encoder probe has finished.
            Err(()) => caps_waiting.push(CapsWait {
                doc_gen,
                id: msg.id,
                doc_token: msg.doc.clone(),
                origin_url: origin_url.to_owned(),
            }),
        },
        "setPrefs" => {
            if msg.payload.get("launchOnStartup").is_some() && !is_foreground_window(window) {
                reply(pages, false, &json!("Return to Noise to change Start at login."));
                return Vec::new();
            }
            let outcomes = {
                let mut cfg = shared_cfg.lock().unwrap();
                let save = config::save_prefs(cfg.prefs.launch_on_startup);
                prefs_queue.enqueue_and_pump(
                    msg.id,
                    doc_gen,
                    msg.doc.clone(),
                    msg.payload.clone(),
                    &mut cfg,
                    &hotkeys::keyboard_hook(),
                    ducking.is_available(),
                    save,
                    |req_id, req_doc_gen, pct| {
                        let proxy_ack = proxy.clone();
                        ducking.set_duck_percent_async(pct, move |res| {
                            let _ = proxy_ack.send_event(UserEvent::PrefsDuckApplied {
                                id: req_id,
                                doc_gen: req_doc_gen,
                                result: res,
                            });
                        });
                    },
                )
            };
            deliver_prefs_outcomes(pages, outcomes);
        }
        // Add server: the launcher is shown; every open server stays.
        "openLauncher" => {
            pages.return_to = None;
            cancel_capture(pending_capture, pages, None);
            reply(pages, true, &json!(true));
            return pages.servers.show(servers::LAUNCHER);
        }
        // Shown, opened if it is not open yet (another page).
        "openServer" => {
            let raw = msg
                .payload
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = msg
                .payload
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match normalize_server_url(raw) {
                Some((url, default_name)) => {
                    let mut cfg = shared_cfg.lock().unwrap();
                    if let Err(reason) = check_open_server_allowed(&cfg, origin_url, &url) {
                        drop(cfg);
                        reply(pages, false, &json!(reason));
                        return Vec::new();
                    }
                    // Kept in memory even when it cannot be saved: the
                    // server is trusted for this run, and the launcher
                    // says the list was not saved (`settingsProblem`).
                    let name = open_server_name(
                        &cfg,
                        config::is_launcher_origin(origin_url),
                        &url,
                        name,
                        default_name,
                    );
                    cfg.upsert_server(url.clone(), Some(name));
                    let saved = cfg.save().inspect_err(|e| log::line("config", &format!("could not save the server list: {e}"))).is_ok();
                    drop(cfg);
                    cancel_capture(pending_capture, pages, None);
                    // A server whose page failed to load is retried; the
                    // launcher stays until it starts (RC9 audit 5).
                    if !url.contains('#')
                        && let Some(id) = config::url_origin(&url).and_then(|o| pages.servers.by_origin(&o))
                        && pages.views.get(&id).is_some_and(|v| v.load.failure().is_some())
                    {
                        reply(pages, true, &json!({ "url": url, "saved": saved, "retrying": true }));
                        pages.manual_retry(id);
                        if pages.servers.shown() != servers::LAUNCHER {
                            return pages.servers.show(servers::LAUNCHER);
                        }
                        return Vec::new();
                    }
                    reply(pages, true, &json!({ "url": url, "saved": saved }));
                    pages.return_to = None;
                    return pages.servers.open(&url);
                }
                None => {
                    reply(pages, false, &json!("Enter a valid HTTPS server domain, URL, or invite link."));
                }
            }
        }
        // F-11: a server's own page only; per origin.
        "saveSession" | "cacheOfflineClient" | "loadSession" | "clearSession" | "discardExpiredSession" => {
            let origin = config::url_origin(origin_url)
                .filter(|o| Some(o) == config::url_origin(&page_url).as_ref() && !config::is_launcher_origin(origin_url));
            let Some(origin) = origin else {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            };
            // Replies go only to the document that asked, and only while
            // its WebView still shows this origin.
            let prepare = || {
                if let Some(build) = msg.payload.get("build").and_then(Value::as_str)
                    && shared_cfg.lock().unwrap().is_saved_server_origin(&origin)
                {
                    offline_shell::prepare(&origin, build);
                }
            };
            match msg.cmd.as_str() {
                "cacheOfflineClient" => prepare(),
                "saveSession" => {
                    let session = msg.payload.get("session").and_then(Value::as_str).unwrap_or("");
                    // The session (and its pin) is the page's content, not
                    // native trust: a pin it changes never moves a Noise ID
                    // link. A staged link for the old pin is dropped; the
                    // committed one stays inert until a native relink.
                    let before = identity_signer::load_stored_pin(&origin);
                    let ok = serde_json::from_str::<Value>(session)
                        .is_ok_and(|v| v["token"].is_string() && v["pin"].is_string())
                        && session_store::save(&origin, session);
                    if ok && session_store::pin_changed(before.as_ref(), session) {
                        offline_shell::forget(&origin);
                        view.offline.cancel();
                        identity_signer::session_pin_changed(&origin);
                        log::line("identity", "a server page saved a session with a different server pin; its Noise ID link needs a native relink");
                    }
                    if ok {
                        prepare();
                    }
                    resolve_ipc_for_origin(&view.webview, &origin, msg.id, doc, ok, &json!(ok));
                }
                "loadSession" => {
                    resolve_ipc_for_origin(&view.webview, &origin, msg.id, doc, true, &json!(session_store::load(&origin)));
                }
                // An expired sign-in: unlike `clearSession` (sign-out), the
                // Noise ID link and native viewers are left alone, and a
                // newer session saved meanwhile is kept.
                "discardExpiredSession" => {
                    let token = msg
                        .payload
                        .get("token")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let removed = session_store::discard_expired(&origin, token);
                    if removed {
                        offline_shell::forget(&origin);
                        view.offline.cancel();
                    }
                    resolve_ipc_for_origin(
                        &view.webview,
                        &origin,
                        msg.id,
                        doc,
                        true,
                        &json!(removed),
                    );
                }
                _ => {
                    session_store::clear(&origin);
                    offline_shell::forget(&origin);
                    view.offline.cancel();
                    identity_signer::clear_origin_binding(&origin);
                    resolve_ipc_for_origin(&view.webview, &origin, msg.id, doc, true, &json!(true));
                    if let Some(view) = pages.views.get_mut(&page) {
                        view.watches.clear();
                    }
                }
            }
        }
        // The launcher's Retry for a server whose page did not load.
        "retryServer" => {
            if !config::is_launcher_origin(origin_url) {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            }
            let target = msg
                .payload
                .get("url")
                .and_then(Value::as_str)
                .and_then(config::url_origin)
                .and_then(|origin| pages.servers.by_origin(&origin));
            match target {
                Some(id) => {
                    pages.manual_retry(id);
                    reply(pages, true, &json!(true));
                }
                None => reply(pages, false, &json!("That server is not open.")),
            }
        }
        "removeServer" => {
            let url = msg
                .payload
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let nav_before = view.nav_epoch.load(Ordering::SeqCst);
            let live = || view.webview.url().ok().and_then(|u| config::url_origin(&u));
            let allowed = allow_server_removal(
                page == servers::LAUNCHER, origin_url, &page_url, live().as_deref(), url,
                |caller, target| {
                    // A remote rail can request removal, but only the local user
                    // can authorize changing another server's saved credentials.
                    pages.servers.shown() == page && is_foreground_window(window)
                        && confirm_server_removal(native_hwnd(window.hwnd()), caller, target)
                        && reverify_modal_state(
                            is_foreground_window(window), pages.servers.shown() == page,
                            view.doc_gen == doc_gen, view.nav_epoch.load(Ordering::SeqCst),
                            nav_before, live().as_deref(), caller,
                        )
                },
            );
            if !allowed {
                reply(pages, false, &json!("Server kept"));
                return Vec::new();
            }
            // Removed only once the shorter list is saved: otherwise the
            // server stays, in memory as on disk, and the launcher says so.
            let mut cfg = shared_cfg.lock().unwrap();
            let before = cfg.clone();
            cfg.remove_server(url);
            if let Err(e) = cfg.save() {
                *cfg = before;
                drop(cfg);
                log::line("config", &format!("could not save the server list: {e}"));
                reply(pages, false, &json!(format!("Couldn’t save the server list ({e}). Your server is still saved.")));
                return Vec::new();
            }
            drop(cfg);
            reply(pages, true, &json!(true));
            // Its kept sign-in goes with it (F-11), and its page if open
            // (not the page asking: a server that removed this member
            // keeps showing why).
            if let Some(origin) = config::url_origin(url) {
                session_store::clear(&origin);
                offline_shell::forget(&origin);
                if let Some(target) = pages.servers.by_origin(&origin).and_then(|id| pages.views.get(&id)) {
                    target.offline.cancel();
                }
                identity_signer::clear_origin_binding(&origin);
                if pages.servers.by_origin(&origin).is_some_and(|id| id != page) {
                    return pages.servers.close(&origin);
                }
            }
        }
        "pttKeyState" => {
            reply(pages, true, &json!(hotkeys::resync_ptt()));
        }
        "capturePttKey" | "captureHotkey" => {
            if config::is_launcher_origin(origin_url) {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            }
            let (request, hook) = if msg.cmd == "capturePttKey" {
                (CaptureRequest::Ptt, hotkeys::ptt_capture_hook())
            } else {
                let allow_modifiers = msg.payload.get("allowModifiers").and_then(Value::as_bool).unwrap_or(true);
                (CaptureRequest::Hotkey { allow_modifiers }, hotkeys::keyboard_hook())
            };
            let cap = PendingCapture {
                id: msg.id,
                doc_gen,
                doc_token: msg.doc.clone(),
            };
            match begin_capture(pending_capture, cap, request, hook, is_foreground_window(window)) {
                Ok(Some(prev)) => {
                    if let Some(prev_view) = pages.by_doc(prev.doc_gen) {
                        resolve_ipc_doc(&prev_view.webview, prev.id, prev.doc_token.as_deref(), false, &json!("Cancelled"));
                    }
                }
                Ok(None) => {}
                Err(reason) => reply(pages, false, &json!(reason)),
            }
        }
        // Cancels both `capturePttKey` and `captureHotkey` (`CAPTURE_MODE` = NONE).
        // Only the capture this document armed.
        "cancelCapturePttKey" => {
            cancel_capture(pending_capture, pages, Some(doc_gen));
            if msg.id > 0 {
                reply(pages, true, &json!(true));
            }
        }
        "prepareUpdate" | "installUpdate" => {
            let version = msg.payload.get("version").and_then(Value::as_str).unwrap_or("");
            let server_origin = update_host(&shared_cfg.lock().unwrap(), &page_url);
            let launcher = page == servers::LAUNCHER && config::is_launcher_origin(&page_url);
            if pages.servers.shown() != page || !is_foreground_window(window) {
                reply(pages, false, &json!("Return to this Noise window and try the update again."));
                return Vec::new();
            }
            if (!launcher && (server_origin.is_none() || config::is_launcher_origin(&page_url)))
                || config::url_origin(origin_url) != config::url_origin(&page_url)
                || doc.is_none_or(str::is_empty) || !updater::install::allowed(version, VERSION)
            {
                reply(pages, false, &json!("Open Noise to update to a newer Windows version."));
                return Vec::new();
            }
            if pages.servers.blocks_update() || streaming.blocks_update() {
                reply(pages, false, &json!("Finish your call or share before updating."));
                return Vec::new();
            }
            let Some(guard) = try_begin_update_check() else {
                reply(pages, false, &json!("An update check is already running."));
                return Vec::new();
            };
            if updater::install::elevated() {
                reply(pages, false, &json!("Restart Noise without administrator rights to update."));
                return Vec::new();
            }
            if msg.cmd == "installUpdate" {
                // Hashing Setup can take long enough for a hidden page to start
                // joining a call. Keep processing reports until the final gate.
                let request = SetupRequest { page, id: msg.id, doc_gen, doc_token: doc.unwrap_or_default().into() };
                if !verify_setup(proxy, guard, version.to_owned(), Some(request)) {
                    reply(pages, false, &json!("Couldn’t start the update. Try again."));
                }
                return Vec::new();
            }
            // Web content cannot authorize an executable. Ask in a native
            // dialog and bind that one approval to this version and document.
            if updater::install::ready(version, doc_gen, doc.unwrap_or_default()) {
                reply(pages, true, &json!(true));
                return Vec::new();
            }
            if !confirm_windows_update(native_hwnd(window.hwnd()), version) {
                reply(pages, true, &json!(false));
                return Vec::new();
            }
            let id = msg.id;
            let version = version.to_owned();
            let doc_token = msg.doc.clone();
            let proxy_bg = proxy.clone();
            let spawned = std::thread::Builder::new().name("noise-update-download".into()).spawn(move || {
                let ok = updater::install::prepare(version, server_origin.as_deref(), doc_gen, doc_token.clone().unwrap_or_default()).is_ok();
                let value = if ok { json!(true) } else { json!("Couldn’t download or verify the update. Check Settings for other downloads.") };
                drop(guard);
                let _ = proxy_bg.send_event(UserEvent::IpcReply { id, doc_gen, doc_token, ok, value });
            });
            if spawned.is_err() {
                reply(pages, false, &json!("Couldn’t start the update. Try again."));
            }
        }
        "checkUpdates" => {
            let Some(guard) = try_begin_update_check() else {
                reply(pages, false, &json!("An update check is already running."));
                return Vec::new();
            };
            let id = msg.id;
            let doc_token = msg.doc.clone();
            let proxy_bg = proxy.clone();
            // The server this page is for (or, from the launcher, the one
            // opened last) may offer an installer GitHub does not list (a
            // release candidate): only a saved server's origin is asked.
            let busy_at_check = pages.servers.blocks_update() || streaming.blocks_update();
            let host_origin = update_host(&shared_cfg.lock().unwrap(), &page_url);
            let spawned = std::thread::Builder::new()
                .name("noise-update-check".into())
                .spawn(move || {
                    let _guard = guard;
                    let (ok, value) = match updater::check_updates_blocking(host_origin) {
                        Ok(status) => {
                            let offer = status.for_page();
                            if offer["canInstall"] == true {
                                let _ = proxy_bg.send_event(UserEvent::WindowsUpdateAvailable {
                                    version: status.latest, busy_at_check,
                                });
                            }
                            (true, offer)
                        }
                        Err(err) => (false, json!(err.to_string())),
                    };
                    let _ = proxy_bg.send_event(UserEvent::IpcReply { id, doc_gen, doc_token, ok, value });
                });
            if let Err(err) = spawned {
                reply(pages, false, &json!(err.to_string()));
            }
        }
        // Owner health page: the outside reachability test, after the
        // member accepted the owner's request in the page (`health.mjs`).
        "reachabilityProbe" => {
            if config::url_origin(origin_url) != config::url_origin(&page_url) {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            }
            let id = msg.id;
            let doc_token = msg.doc.clone();
            let proxy_bg = proxy.clone();
            let started = reachability::start(&page_url, &msg.payload, move |result| {
                let (ok, value) = match result {
                    Ok(report) => (true, report),
                    Err(error) => (false, json!(error)),
                };
                let _ = proxy_bg.send_event(UserEvent::IpcReply { id, doc_gen, doc_token, ok, value });
            });
            if let Err(error) = started {
                reply(pages, false, &json!(error));
            }
        }
        "openExternal" => {
            let raw = msg.payload.get("url").and_then(Value::as_str).unwrap_or("");
            // Item 10 (D05): a link to another saved server's client opens in
            // the app on the linked channel or message; other URLs (including
            // /download/ or unsaved servers) still go to the external browser.
            let in_app = {
                let cfg = shared_cfg.lock().unwrap();
                saved_server_client_url(&cfg, raw)
            };
            if let Some(saved_url) = in_app {
                if msg.id > 0 {
                    reply(pages, true, &json!(true));
                }
                pages.return_to = None;
                return pages.servers.open(&saved_url);
            }
            match validate_external_url(raw) {
                Some(clean) => {
                    open_external_url(&clean);
                    if msg.id > 0 {
                        reply(pages, true, &json!(true));
                    }
                }
                None => {
                    if msg.id > 0 {
                        reply(pages, false, &json!("Invalid URL"));
                    }
                }
            }
        }
        // Custom chrome (mockup `winctl`): the page reserves the top right of
        // its header and sends presentation data only, the header height and
        // theme colours, both validated and clamped. The buttons themselves
        // are native (`caption_window`); no page message can minimise,
        // maximise or close the window. A hidden page's request is kept for
        // when it is shown (it sends its style again then).
        "captionStyle" => {
            if config::url_origin(origin_url) != config::url_origin(&page_url) {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            }
            let enabled = msg.payload.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            let zoom_aware = msg.payload.get("zoomAware").and_then(Value::as_bool).unwrap_or(false);
            let zoom_percent = shared_cfg.lock().unwrap().zoom_percent;
            let zoom_factor = zoom::to_factor(zoom_percent);
            let caption_reserve = zoom::caption_reserve_css(zoom_percent, window.scale_factor());
            if let Some(view) = pages.views.get_mut(&page) {
                view.custom = enabled;
                view.zoom_aware = zoom_aware;
            }
            if pages.servers.shown() != page {
                reply(
                    pages,
                    true,
                    &json!({ "custom": enabled, "zoom": zoom_factor, "captionReserve": caption_reserve }),
                );
                return Vec::new();
            }
            caption_window::set_zoom(zoom_factor, zoom_aware);
            if enabled {
                let height = msg.payload.get("height").and_then(Value::as_f64).unwrap_or(f64::NAN);
                let colors = caption::Colors::from_json(msg.payload.get("colors").unwrap_or(&Value::Null));
                chrome.style = (caption::clamp_header(height), colors);
                caption_window::set_style(chrome.style.0, chrome.style.1);
            }
            // Applied now, or when fullscreen ends (host_state).
            drive(window, chrome, host_state::Event::CustomChrome(enabled));
            let custom = enabled && chrome.host.custom_accepted();
            reply(
                pages,
                custom || !enabled,
                &json!({ "custom": custom, "zoom": zoom_factor, "captionReserve": caption_reserve }),
            );
        }
        // Any open server's page notifies, shown or not; a click shows it.
        "notify" => {
            let text = |key: &str, max: usize| {
                let raw = msg.payload.get(key).and_then(Value::as_str).unwrap_or("");
                text::sanitize_line(raw, max)
            };
            let (title, body) = (text("title", 120), text("body", 400));
            let kind = msg.payload.get("kind").and_then(Value::as_str);
            let sharing_display =
                streaming.is_sharing_display() || pages.servers.is_browser_sharing_display();
            if should_suppress_notification(kind, sharing_display) {
                return Vec::new();
            }
            if !body.is_empty()
                && !config::is_launcher_origin(origin_url)
                && let Some(origin) = config::url_origin(origin_url)
                && config::url_origin(&page_url).as_deref() == Some(origin.as_str())
            {
                let channel = msg.payload.get("channelId").and_then(Value::as_u64);
                let silent = msg.payload.get("silent").and_then(Value::as_bool).unwrap_or(false);
                let title = if title.is_empty() { "Noise".to_owned() } else { title };
                let delivery = notify::show(
                    tray_icon.as_ref().map(|t| t.window_handle() as isize),
                    &notify::Request {
                        title: &title,
                        body: &body,
                        silent,
                        target: Some(notify::Target::Channel { origin, channel }),
                    },
                );
                if delivery == notify::Delivery::Failed {
                    log::line("notify", "failed to deliver desktop notification");
                }
            }
        }
        // A page in a call takes voice; the server that had it leaves.
        "reportVoiceState" => {
            let flag = |key: &str| msg.payload.get(key).and_then(Value::as_bool).unwrap_or(false);
            let (connected, muted, deafened) = (flag("connected"), flag("muted"), flag("deafened"));
            // Items 11 & 26: accept optional listening, serverMuted and room;
            // missing fields are treated as an older page.
            let listening = flag("listening");
            let server_muted = flag("serverMuted");
            let room = msg
                .payload
                .get("room")
                .and_then(Value::as_str)
                .map(|r| text::sanitize_line(r, 64))
                .unwrap_or_default();
            // Older servers only report mute and deafen.
            let mic_on = msg
                .payload
                .get("micOn")
                .and_then(Value::as_bool)
                .unwrap_or(!muted && !deafened && !listening && !server_muted);
            let state = connected.then_some(servers::VoiceState {
                connected: true,
                muted,
                deafened,
                mic_on,
                listening,
                server_muted,
                room,
                devices: tray_devices::Devices::parse(&msg.payload),
            });
            let may_take = pages.servers.shown() == page || foreground().may_take_voice(page, std::time::Instant::now());
            let steps = pages.servers.report_voice_state(
                page, state, msg.payload.get("callId"), flag("busy"), may_take,
            );
            if deafened && pages.servers.voice() == Some(page) {
                ducking.set_remote_speech(false);
            }
            return steps;
        }
        "browserCapturePrivacy" => {
            pages.servers.browser_capture_privacy(page, msg.payload["held"] == true);
        }
        // A WebView2 fallback uses getDisplayMedia, not the native helper.
        "reportBrowserShare" => {
            let active = msg.payload["active"] == true;
            let screen = msg.payload["screen"] == true;
            let can_pause = msg.payload["canPause"] == true;
            let paused = msg.payload["paused"] == true;
            pages
                .servers
                .report_browser_share_state(page, active, screen, can_pause, paused);
            browser_share_guard.confirm(page, active, can_pause, paused);
            if active && !(can_pause && paused) {
                // N1b I2: retry WTS registration and query real session state
                // when a browser share reports active.
                try_register_wts(window.hwnd(), wts_registered);
                reconcile_session_state(
                    lifecycle_tracker,
                    browser_share_guard,
                    pending_capture,
                    pages,
                    streaming,
                    shared_cfg,
                    tray_icon.as_ref(),
                    proxy,
                );
                // N1b B2: a share reported active while locked or asleep is
                // stopped/paused at once under the same confirmation rule.
                if lifecycle_tracker.is_blocked()
                    && let Some(view) = pages.views.get(&page)
                {
                    if can_pause {
                        if let Some(reason) = lifecycle_tracker.current_pause_reason() {
                            dispatch_window_event(
                                &view.webview,
                                "noise-desktop-lifecycle",
                                &json!({ "type": reason.as_str() }),
                            );
                        }
                    } else {
                        dispatch_window_event(
                            &view.webview,
                            "noise-desktop-action",
                            &json!({ "action": "stop-browser-share" }),
                        );
                    }
                    browser_share_guard.arm(page, view.doc_gen, std::time::Instant::now());
                }
            }
        }
        // The page's unread counts, for the other pages' server rail.
        "reportUnread" => {
            let count = |key: &str| {
                msg.payload.get(key).and_then(Value::as_u64).map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
            };
            pages.servers.report_unread(page, count("dms"), count("mentions"), msg.payload["unread"] == true);
        }
        // A voice key pressed in the shown page goes to the server in
        // voice: only from the shown page of a window in front, and a press
        // only while that key is physically down (another server's page
        // cannot key this one's microphone).
        "voiceKey" => {
            let Some(voice) = pages.servers.voice().filter(|v| *v != page) else { return Vec::new() };
            if pages.servers.shown() != page || !is_foreground_window(window) {
                return Vec::new();
            }
            let prefs = shared_cfg.lock().unwrap().prefs.clone();
            let event = match (msg.payload.get("ptt").and_then(Value::as_bool), msg.payload.get("action").and_then(Value::as_str)) {
                (Some(false), _) => Some(("noise-desktop-ptt", json!({ "pressed": false }))),
                (Some(true), _) if hotkeys::resync_ptt() => Some(("noise-desktop-ptt", json!({ "pressed": true }))),
                (None, Some(action @ ("toggle-mute" | "toggle-deafen"))) => {
                    let vk = if action == "toggle-mute" { prefs.mute_vk } else { prefs.deafen_vk };
                    (prefs.global_hotkeys && hotkeys::key_down(vk))
                        .then(|| ("noise-desktop-action", json!({ "action": action, "from": "page" })))
                }
                _ => None,
            };
            if let (Some((name, detail)), Some(view)) = (event, pages.views.get(&voice)) {
                dispatch_window_event(&view.webview, name, &detail);
            }
        }
        "getIdentityStatus" | "signIdentityBind" | "commitIdentityBinding" | "signDmRoute" | "clearIdentityBinding" => {
            let live_url = view.webview.url().ok();
            let nav_before = view.nav_epoch.load(Ordering::SeqCst);
            let (is_trusted_origin, srv_name) = {
                let cfg = shared_cfg.lock().unwrap();
                let trusted = cfg.is_active_trusted_origin(origin_url, &page_url);
                let name = config::url_origin(origin_url).map(|o| server_name(&cfg, &o));
                (trusted, name)
            };
            let ctx = identity_signer::ServerPageContext {
                is_launcher: page == servers::LAUNCHER,
                is_shown: pages.servers.shown() == page,
                window_focused: is_foreground_window(window),
                doc_token_present: doc.is_some_and(|d| !d.is_empty()),
                ipc_origin_url: origin_url,
                page_url: &page_url,
                live_webview_url: live_url.as_deref(),
                server_name: srv_name.as_deref(),
                is_trusted_origin,
            };
            let hwnd = native_hwnd(window.hwnd());
            let reverify = |expected_origin: &str| {
                pages.views.get(&page).is_some_and(|v| {
                    let live_origin = v.webview.url().ok().and_then(|u| config::url_origin(&u));
                    reverify_modal_state(
                        is_foreground_window(window),
                        pages.servers.shown() == page,
                        v.doc_gen == doc_gen,
                        v.nav_epoch.load(Ordering::SeqCst),
                        nav_before,
                        live_origin.as_deref(),
                        expected_origin,
                    )
                })
            };
            let result = match msg.cmd.as_str() {
                "getIdentityStatus" => identity_signer::handle_get_identity_status(&ctx, &msg.payload),
                "signIdentityBind" => identity_signer::handle_sign_identity_bind(&ctx, doc_gen, &msg.payload, hwnd, reverify),
                "commitIdentityBinding" => identity_signer::handle_commit_identity_binding(&ctx, doc_gen, &msg.payload),
                "signDmRoute" => identity_signer::handle_sign_dm_route(&ctx, &msg.payload, hwnd, reverify),
                _ => identity_signer::handle_clear_identity_binding(&ctx),
            };
            let reply_origin = config::url_origin(origin_url);
            if let (Some(reply_origin), Some(v)) = (reply_origin, pages.views.get(&page))
                && v.doc_gen == doc_gen
                && v.nav_epoch.load(Ordering::SeqCst) == nav_before
            {
                match result {
                    Ok(val) => resolve_ipc_for_origin(&v.webview, &reply_origin, msg.id, doc, true, &val),
                    Err(err) => resolve_ipc_for_origin(&v.webview, &reply_origin, msg.id, doc, false, &json!(err)),
                }
            } else {
                match result {
                    Ok(val) => reply(pages, true, &val),
                    Err(err) => reply(pages, false, &json!(err)),
                }
            }
        }
        "cancelNoiseIdRestore" => {
            if page != servers::LAUNCHER
                || !config::is_launcher_origin(origin_url)
                || !config::is_launcher_origin(&page_url)
            {
                reply(pages, false, &json!("Noise ID backup is only available in the Noise launcher."));
                return Vec::new();
            }
            let token = msg.payload.get("token").and_then(Value::as_str);
            identity_backup::cancel_noise_id_restore(doc_gen, token);
            reply(pages, true, &json!(true));
        }
        "launcherIdentityInfo" | "backupNoiseId" | "chooseNoiseIdBackup" | "restoreNoiseId" => {
            let live_url = view.webview.url().ok();
            if let Err(err) = validate_launcher_identity_caller(
                page,
                origin_url,
                &page_url,
                live_url.as_deref(),
                pages.servers.shown(),
                is_foreground_window(window),
                doc,
            ) {
                reply(pages, false, &json!(err));
                return Vec::new();
            }
            let id = msg.id;
            let doc_token = msg.doc.clone();
            let hwnd_raw = window.hwnd();
            let proxy_bg = proxy.clone();
            match msg.cmd.as_str() {
                "launcherIdentityInfo" => match identity_signer::local_identity_info() {
                    Ok(Some(info)) => reply(
                        pages,
                        true,
                        &json!({
                            "exists": true,
                            "publicKey": info.public_key,
                            "fingerprint": info.fingerprint,
                        }),
                    ),
                    Ok(None) => reply(pages, true, &json!({ "exists": false })),
                    Err(err) => reply(pages, false, &json!(err.to_string())),
                },
                "backupNoiseId" => {
                    let passphrase = msg
                        .payload
                        .get("passphrase")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let spawned = std::thread::Builder::new()
                        .name("noise-identity-backup".into())
                        .spawn(move || {
                            let (ok, value) = match identity_backup::backup_noise_id(hwnd_raw, passphrase) {
                                Ok(v) => (true, v),
                                Err(e) => (false, json!(e)),
                            };
                            let _ = proxy_bg.send_event(UserEvent::IpcReply { id, doc_gen, doc_token, ok, value });
                        });
                    if spawned.is_err() {
                        reply(pages, false, &json!("Couldn’t start the Noise ID backup. Try again."));
                    }
                }
                "chooseNoiseIdBackup" => {
                    let spawned = std::thread::Builder::new()
                        .name("noise-identity-choose".into())
                        .spawn(move || {
                            let (ok, value) = match identity_backup::choose_noise_id_backup(hwnd_raw, doc_gen) {
                                Ok(v) => (true, v),
                                Err(e) => (false, json!(e)),
                            };
                            let _ = proxy_bg.send_event(UserEvent::IpcReply { id, doc_gen, doc_token, ok, value });
                        });
                    if spawned.is_err() {
                        reply(pages, false, &json!("Couldn’t open the file picker. Try again."));
                    }
                }
                _ => {
                    let token = msg
                        .payload
                        .get("token")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let passphrase = msg
                        .payload
                        .get("passphrase")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let replace = msg
                        .payload
                        .get("replace")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let spawned = std::thread::Builder::new()
                        .name("noise-identity-restore".into())
                        .spawn(move || {
                            let (ok, value) = match identity_backup::restore_noise_id(hwnd_raw, doc_gen, token, passphrase, replace) {
                                Ok(v) => (true, v),
                                Err(e) => (false, json!(e)),
                            };
                            let _ = proxy_bg.send_event(UserEvent::IpcReply { id, doc_gen, doc_token, ok, value });
                        });
                    if spawned.is_err() {
                        reply(pages, false, &json!("Couldn’t start restoring your Noise ID. Try again."));
                    }
                }
            }
        }
        // Explicit Resume for a paused native share (W170 / W172 / W193 / N1b B3 / I2).
        "resumeNativeShare" => {
            if pages.share_page != Some(page) {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            }
            let Some(share_id) = msg
                .payload
                .get("shareId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                reply(pages, false, &json!("Missing share ID."));
                return Vec::new();
            };
            // N1b I2: check Windows' real session lock state before Resume.
            reconcile_session_state(
                lifecycle_tracker,
                browser_share_guard,
                pending_capture,
                pages,
                streaming,
                shared_cfg,
                tray_icon.as_ref(),
                proxy,
            );
            let Some(view) = pages.views.get(&page) else {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            };
            let ctx = streaming::Context { webview: &view.webview, active_url: &page_url, proxy };
            match streaming.resume_active_ipc(&ctx, share_id) {
                Ok(()) => reply(pages, true, &json!(true)),
                Err(why) => reply(pages, false, &json!(why)),
            }
        }
        // A server's own page, shown and in front, from a click: forget the
        // microphone and clipboard answers saved for its origin so WebView2
        // asks again (a remembered "Block" otherwise has no way back).
        "resetSitePermissions" => {
            let live = view.webview.url().ok().and_then(|u| config::url_origin(&u));
            let origin = config::url_origin(origin_url).filter(|o| {
                Some(o) == config::url_origin(&page_url).as_ref()
                    && live.as_ref() == Some(o)
                    && !config::is_launcher_origin(origin_url)
                    && doc.is_some_and(|d| !d.is_empty())
            });
            let Some(origin) = origin else {
                reply(pages, false, &json!("Inactive server"));
                return Vec::new();
            };
            // Answered once WebView2 has finished both resets, so the page
            // can ask for the microphone straight after.
            let (id, doc_token, proxy_done) = (msg.id, msg.doc.clone(), proxy.clone());
            let started = reset_site_permissions(&view.webview, &origin, move |ok| {
                let value = if ok { json!(true) } else { json!(RESET_FAILED) };
                let _ = proxy_done.send_event(UserEvent::IpcReply {
                    id,
                    doc_gen,
                    doc_token,
                    ok,
                    value,
                });
            });
            if let Err(e) = started {
                log::line(
                    "permissions",
                    &format!("could not reset a server's permissions: {e}"),
                );
                reply(pages, false, &json!(RESET_FAILED));
            }
        }
        "setRemoteSpeech" => {
            if pages.servers.voice() == Some(page) {
                ducking.set_remote_speech_held(parse_remote_speech(&msg.payload));
            }
        }
        _ => {
            if msg.id > 0 {
                reply(pages, false, &json!("Unknown desktop command"));
            }
        }
    }
    Vec::new()
}

/// `getState()` for the page opened at `page_url`. `streaming` is the v1
/// capability, present only for a server's page when the helper and an
/// encoder are there; `open_servers` is `Servers::status`.
fn state_json(
    cfg: &DesktopConfig,
    page_url: &str,
    streaming: Option<Value>,
    ducking_available: bool,
    open_servers: Value,
) -> Value {
    let mut state = json!({
        "version": VERSION,
        "servers": servers_for_page(cfg, page_url),
        "openServers": open_servers,
        "activeUrl": page_url,
        "nativeShareAvailable": native_share::helper().is_some(),
        "duckingAvailable": ducking_available,
        "systemTextMenu": false,
        "zoom": zoom::to_factor(cfg.zoom_percent),
        "captionReserve": zoom::caption_reserve_css(cfg.zoom_percent, 1.0),
        "nativeUpdateConfirmation": true,
        "startAtLogin": cfg.prefs.launch_on_startup,
        "prefs": cfg.prefs,
        // RC9 audit 6: settings that could not be read or saved.
        "settingsProblem": config::problem(),
    });
    if let Some(streaming) = streaming {
        state["streaming"] = streaming;
    }
    // Local Noise ID summary is strictly launcher-only; remote server pages
    // never learn whether a local key exists or its fingerprint before opt-in.
    if config::is_launcher_origin(page_url) {
        state["noiseId"] = identity_backup::launcher_noise_id_state();
    }
    state
}

/// The saved servers a page may read: the launcher gets the full list; a
/// server's page gets each server's URL and name for its rail, not when
/// each was last used.
fn servers_for_page(cfg: &DesktopConfig, page_url: &str) -> Value {
    if config::is_launcher_origin(page_url) {
        return json!(cfg.servers);
    }
    Value::Array(
        cfg.servers
            .iter()
            .map(|s| json!({ "url": s.url, "name": s.name }))
            .collect(),
    )
}

/// The name kept for a server `openServer` opens. The launcher names it;
/// a server's rail only switches to a saved server and keeps its name, so
/// one server cannot rename another (or itself) in the launcher.
fn open_server_name(
    cfg: &DesktopConfig,
    from_launcher: bool,
    url: &str,
    requested: Option<String>,
    default_name: String,
) -> String {
    let requested = requested
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    if from_launcher {
        return requested.unwrap_or(default_name);
    }
    let origin = config::url_origin(url);
    cfg.servers
        .iter()
        .find(|s| config::url_origin(&s.url) == origin)
        .map(|s| s.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or(default_name)
}

/// What a page needs to be for an app-wide command (whole-repository review,
/// isolation). Calls, unread counts, notifications, sessions and committed
/// shares carry on from the background; changing Noise's settings or the
/// shown server, starting update checks or probes, opening the browser,
/// capturing keys or resetting permissions takes the page the person is
/// looking at. Commands with their own checks (`removeServer`, updates,
/// voice keys, Noise ID, sharing) keep them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageAccess {
    Any,
    Shown,
    ShownInFront,
    ShownOrVoice,
}

fn page_access(cmd: &str) -> PageAccess {
    match cmd {
        // Key capture also needs Noise in front; `begin_capture` checks that
        // and says "Focus Noise", the person's own server being shown.
        "setPrefs" | "openLauncher" | "openServer" | "checkUpdates" | "reachabilityProbe"
        | "capturePttKey" | "captureHotkey" => PageAccess::Shown,
        "openExternal" | "resetSitePermissions" | "resumeNativeShare" => PageAccess::ShownInFront,
        "pttKeyState" => PageAccess::ShownOrVoice,
        _ => PageAccess::Any,
    }
}

fn page_may(access: PageAccess, shown: bool, in_front: bool, voice: bool) -> bool {
    match access {
        PageAccess::Any => true,
        PageAccess::Shown => shown,
        PageAccess::ShownInFront => shown && in_front,
        PageAccess::ShownOrVoice => shown || voice,
    }
}

/// How long a page hidden by a switch still counts as the one the person
/// used: a call joined there may connect just after they moved on.
const HIDDEN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
/// How long the server whose call dropped may take voice back, and ask for
/// the microphone, from the background.
const REJOIN_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

/// The pages as the WebView2 event handlers see them (they run outside the
/// event loop's state): the shown page, the call's page, the page hidden
/// last and the page that may rejoin its dropped call.
#[derive(Clone, Copy, Debug)]
struct Foreground {
    shown: u64,
    voice: Option<u64>,
    hidden: Option<(u64, std::time::Instant)>,
    rejoin: Option<(u64, std::time::Instant)>,
}

/// Whether a page may let WebView2 ask (or use a saved answer), or is denied
/// for now without the answer being saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PermissionGate {
    Ask,
    DenyOnce,
}

impl Foreground {
    const fn new() -> Self {
        Self {
            shown: servers::LAUNCHER,
            voice: None,
            hidden: None,
            rejoin: None,
        }
    }

    fn update(
        &mut self,
        shown: u64,
        voice: Option<u64>,
        rejoin: Option<u64>,
        now: std::time::Instant,
    ) {
        if shown != self.shown {
            self.hidden = Some((self.shown, now));
            self.shown = shown;
        }
        self.voice = voice;
        self.rejoin = match (rejoin, self.rejoin) {
            (Some(id), Some((was, since))) if id == was => Some((id, since)),
            (Some(id), _) => Some((id, now)),
            (None, _) => None,
        };
    }

    fn recently_hidden(&self, page: u64, now: std::time::Instant) -> bool {
        page != self.shown
            && self.hidden.is_some_and(|(id, at)| {
                id == page && now.saturating_duration_since(at) <= HIDDEN_GRACE
            })
    }

    fn may_rejoin(&self, page: u64, now: std::time::Instant) -> bool {
        self.voice.is_none()
            && self.rejoin.is_some_and(|(id, at)| {
                id == page && now.saturating_duration_since(at) <= REJOIN_GRACE
            })
    }

    /// Whether a page that is not shown may take voice (`servers.rs`).
    fn may_take_voice(&self, page: u64, now: std::time::Instant) -> bool {
        page == self.shown || self.recently_hidden(page, now) || self.may_rejoin(page, now)
    }

    /// The shown page of a Noise window in front.
    fn page_in_front(&self, page: u64, window_in_front: bool) -> bool {
        window_in_front && page == self.shown
    }

    /// A WebView2 permission request (not notifications or autoplay, which
    /// are allowed). The microphone: the shown page, the call's page and a
    /// page rejoining or just switched away from. Clipboard reads and the
    /// rest: the shown page of a window in front.
    fn permission(
        &self,
        page: u64,
        microphone: bool,
        window_in_front: bool,
        now: std::time::Instant,
    ) -> PermissionGate {
        let ok = if microphone {
            page == self.shown
                || self.voice == Some(page)
                || self.recently_hidden(page, now)
                || self.may_rejoin(page, now)
        } else {
            self.page_in_front(page, window_in_front)
        };
        if ok {
            PermissionGate::Ask
        } else {
            PermissionGate::DenyOnce
        }
    }
}

static FOREGROUND: Mutex<Foreground> = Mutex::new(Foreground::new());

fn foreground() -> std::sync::MutexGuard<'static, Foreground> {
    FOREGROUND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether top-level window `hwnd` (raw) is the foreground window.
fn hwnd_in_front(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: a query; the handle is only compared.
    unsafe { GetForegroundWindow() == native_hwnd(hwnd) }
}

/// Return the microphone and clipboard-read answers saved for `origin` in
/// the shared WebView2 profile to "ask".
const RESET_FAILED: &str = "Couldn’t reset this server’s permissions. Try again.";

/// Several asynchronous steps that end in one answer: whether all succeeded,
/// given once, when the last one has finished.
#[derive(Debug)]
struct Countdown {
    left: usize,
    failed: bool,
}

impl Countdown {
    fn new(steps: usize) -> Self {
        Self {
            left: steps,
            failed: false,
        }
    }

    /// One step finished; `Some(all_ok)` when it was the last.
    fn finish(&mut self, ok: bool) -> Option<bool> {
        if self.left == 0 {
            return None;
        }
        self.failed |= !ok;
        self.left -= 1;
        (self.left == 0).then_some(!self.failed)
    }
}

/// Return the microphone and clipboard-read answers saved for `origin` in
/// the shared WebView2 profile to "ask". `done(all_ok)` runs once, on the
/// UI thread, after WebView2 has completed (or refused) both; an `Err`
/// means nothing was started and `done` never runs.
fn reset_site_permissions(
    webview: &wry::WebView,
    origin: &str,
    done: impl FnOnce(bool) + 'static,
) -> windows::core::Result<()> {
    use std::{cell::RefCell, rc::Rc};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ, COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        COREWEBVIEW2_PERMISSION_STATE_DEFAULT, ICoreWebView2_13, ICoreWebView2Profile4,
    };
    use webview2_com::SetPermissionStateCompletedHandler;
    use windows::core::{HSTRING, Interface};
    use wry::WebViewExtWindows;
    const KINDS: [webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_KIND; 2] = [
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
    ];
    let origin = HSTRING::from(origin);
    // SAFETY: COM calls on wry's live core webview, on the UI thread.
    let profile = unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_13>()?
            .Profile()?
            .cast::<ICoreWebView2Profile4>()?
    };
    type Done = Box<dyn FnOnce(bool)>;
    let state: Rc<RefCell<(Countdown, Option<Done>)>> = Rc::new(RefCell::new((
        Countdown::new(KINDS.len()),
        Some(Box::new(done)),
    )));
    let finish = |state: &Rc<RefCell<(Countdown, Option<Done>)>>, ok: bool| {
        let callback = {
            let mut s = state.borrow_mut();
            match s.0.finish(ok) {
                Some(all_ok) => s.1.take().map(|f| (f, all_ok)),
                None => None,
            }
        };
        if let Some((f, all_ok)) = callback {
            f(all_ok);
        }
    };
    for kind in KINDS {
        let state_cb = Rc::clone(&state);
        let completed = SetPermissionStateCompletedHandler::create(Box::new(move |result| {
            if result.is_err() {
                log::line("permissions", "WebView2 did not reset a saved permission");
            }
            finish(&state_cb, result.is_ok());
            Ok(())
        }));
        // SAFETY: as above; the handler lives until WebView2 calls it.
        if unsafe {
            profile.SetPermissionState(
                kind,
                &origin,
                COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
                &completed,
            )
        }
        .is_err()
        {
            log::line(
                "permissions",
                "WebView2 refused to reset a saved permission",
            );
            finish(&state, false);
        }
    }
    Ok(())
}

fn reverify_modal_state(
    window_focused: bool,
    page_shown: bool,
    doc_gen_matches: bool,
    nav_epoch_now: u64,
    nav_epoch_before: u64,
    live_origin: Option<&str>,
    expected_origin: &str,
) -> bool {
    window_focused
        && page_shown
        && doc_gen_matches
        && nav_epoch_now == nav_epoch_before
        && live_origin == Some(expected_origin)
}

fn validate_launcher_identity_caller(
    page: u64,
    origin_url: &str,
    page_url: &str,
    live_url: Option<&str>,
    shown_page: u64,
    window_focused: bool,
    doc_token: Option<&str>,
) -> Result<(), &'static str> {
    if page != servers::LAUNCHER
        || !config::is_launcher_origin(origin_url)
        || !config::is_launcher_origin(page_url)
        || doc_token.is_none_or(str::is_empty)
    {
        return Err("Noise ID backup is only available in the Noise launcher.");
    }
    if shown_page != servers::LAUNCHER {
        return Err("Open the Noise launcher to back up or restore your Noise ID.");
    }
    if !window_focused {
        return Err("Focus Noise to back up or restore your Noise ID.");
    }
    let ipc_origin = config::url_origin(origin_url);
    let live_origin = live_url.and_then(config::url_origin);
    if ipc_origin.is_none() || ipc_origin != live_origin {
        return Err("Noise ID backup is only available in the Noise launcher.");
    }
    Ok(())
}

fn parse_remote_speech(payload: &Value) -> bool {
    payload
        .as_bool()
        .or_else(|| payload.get("active").and_then(Value::as_bool))
        .unwrap_or(false)
}

#[cfg(test)]
fn should_deliver_reply(reply_doc_gen: u64, current_doc_gen: u64) -> bool {
    reply_doc_gen == current_doc_gen
}

/// Committed prefs go to every page; each reply only to the document that
/// asked, if it is still there.
fn deliver_prefs_outcomes(pages: &mut Pages, outcomes: Vec<PrefsOutcome>) {
    for outcome in outcomes {
        match outcome {
            PrefsOutcome::Committed {
                id,
                doc_gen,
                doc_token,
                prefs,
            } => {
                pages.overlay.configure(prefs.game_overlay);
                hotkeys::update_settings(&prefs);
                refresh_tray(&prefs, None, None);
                for view in pages.views.values() {
                    dispatch_window_event(&view.webview, "noise-desktop-prefs", &json!(prefs));
                }
                // Fix B: drop stale replies belonging to a prior document so
                // page A's delayed id=1 never settles page B's id=1.
                if let Some(view) = pages.by_doc(doc_gen) {
                    resolve_ipc_doc(&view.webview, id, doc_token.as_deref(), true, &json!(prefs));
                }
            }
            PrefsOutcome::Rejected {
                id,
                doc_gen,
                doc_token,
                error,
            } => {
                if let Some(view) = pages.by_doc(doc_gen) {
                    resolve_ipc_doc(&view.webview, id, doc_token.as_deref(), false, &json!(error));
                }
            }
        }
    }
}

struct QueuedPrefs {
    id: u64,
    doc_gen: u64,
    doc_token: Option<String>,
    patch: Value,
}

struct InFlightPrefs {
    id: u64,
    doc_gen: u64,
    doc_token: Option<String>,
    /// Only the candidate prefs (NEVER a stale `DesktopConfig` snapshot!) so
    /// concurrent server-list edits are preserved at commit time (Fix A).
    next_prefs: DesktopPrefs,
    prev_duck_percent: u8,
}

#[derive(Debug)]
enum PrefsOutcome {
    Committed {
        id: u64,
        doc_gen: u64,
        doc_token: Option<String>,
        prefs: DesktopPrefs,
    },
    Rejected {
        id: u64,
        doc_gen: u64,
        doc_token: Option<String>,
        error: String,
    },
}

/// Maximum queued `setPrefs` updates waiting behind an in-flight ducking apply.
const MAX_QUEUED_PREFS: usize = 64;

/// Serializes `setPrefs` writes in invocation order and ensures any patch that
/// sets `duckPercent` does not persist, commit, or resolve until the audio
/// ducking worker acknowledges applying it.
#[derive(Default)]
struct PrefsQueue {
    in_flight: Option<InFlightPrefs>,
    queued: std::collections::VecDeque<QueuedPrefs>,
}

impl PrefsQueue {
    #[allow(clippy::too_many_arguments)]
    fn enqueue_and_pump<FSave, FDispatch>(
        &mut self,
        id: u64,
        doc_gen: u64,
        doc_token: Option<String>,
        patch: Value,
        cfg: &mut DesktopConfig,
        hook: &Result<(), String>,
        ducking_available: bool,
        mut save: FSave,
        mut dispatch_duck: FDispatch,
    ) -> Vec<PrefsOutcome>
    where
        FSave: FnMut(&DesktopConfig) -> std::io::Result<()>,
        FDispatch: FnMut(u64, u64, u8),
    {
        if self.queued.len() >= MAX_QUEUED_PREFS {
            return vec![PrefsOutcome::Rejected {
                id,
                doc_gen,
                doc_token,
                error: "Too many pending preference updates.".to_owned(),
            }];
        }
        self.queued.push_back(QueuedPrefs {
            id,
            doc_gen,
            doc_token,
            patch,
        });
        let mut outcomes = Vec::new();
        self.pump(
            cfg,
            hook,
            ducking_available,
            &mut save,
            &mut dispatch_duck,
            &mut outcomes,
        );
        outcomes
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_duck_apply<FSave, FDispatch, FRollback>(
        &mut self,
        id: u64,
        doc_gen: u64,
        result: Result<(), String>,
        cfg: &mut DesktopConfig,
        hook: &Result<(), String>,
        ducking_available: bool,
        mut save: FSave,
        mut dispatch_duck: FDispatch,
        mut rollback_duck: FRollback,
    ) -> Vec<PrefsOutcome>
    where
        FSave: FnMut(&DesktopConfig) -> std::io::Result<()>,
        FDispatch: FnMut(u64, u64, u8),
        FRollback: FnMut(u8),
    {
        let mut outcomes = Vec::new();
        if let Some(in_flight) = self.in_flight.take() {
            if in_flight.id != id || in_flight.doc_gen != doc_gen {
                self.in_flight = Some(in_flight);
                return outcomes;
            }
            match result {
                Ok(()) => {
                    // Fix A: merge into the CURRENT `cfg` at commit time so
                    // server-list edits made while waiting for the worker ack
                    // are never overwritten by a stale config snapshot.
                    let mut merged = cfg.clone();
                    merged.prefs = in_flight.next_prefs.clone();
                    match save(&merged) {
                        Ok(()) => {
                            cfg.prefs = merged.prefs.clone();
                            outcomes.push(PrefsOutcome::Committed {
                                id: in_flight.id,
                                doc_gen: in_flight.doc_gen,
                                doc_token: in_flight.doc_token,
                                prefs: merged.prefs,
                            });
                        }
                        Err(_) => {
                            rollback_duck(in_flight.prev_duck_percent);
                            outcomes.push(PrefsOutcome::Rejected {
                                id: in_flight.id,
                                doc_gen: in_flight.doc_gen,
                                doc_token: in_flight.doc_token,
                                error: "Couldn’t save this setting. Try again.".to_owned(),
                            });
                        }
                    }
                }
                Err(error) => {
                    outcomes.push(PrefsOutcome::Rejected {
                        id: in_flight.id,
                        doc_gen: in_flight.doc_gen,
                        doc_token: in_flight.doc_token,
                        error,
                    });
                }
            }
        }
        self.pump(
            cfg,
            hook,
            ducking_available,
            &mut save,
            &mut dispatch_duck,
            &mut outcomes,
        );
        outcomes
    }

    fn pump<FSave, FDispatch>(
        &mut self,
        cfg: &mut DesktopConfig,
        hook: &Result<(), String>,
        ducking_available: bool,
        save: &mut FSave,
        dispatch_duck: &mut FDispatch,
        outcomes: &mut Vec<PrefsOutcome>,
    ) where
        FSave: FnMut(&DesktopConfig) -> std::io::Result<()>,
        FDispatch: FnMut(u64, u64, u8),
    {
        while self.in_flight.is_none()
            && let Some(req) = self.queued.pop_front()
        {
            let mut next_prefs = cfg.prefs.clone();
            if let Err(error) =
                apply_partial_prefs(&mut next_prefs, &req.patch, hook.clone(), ducking_available)
            {
                outcomes.push(PrefsOutcome::Rejected {
                    id: req.id,
                    doc_gen: req.doc_gen,
                    doc_token: req.doc_token,
                    error,
                });
                continue;
            }
            if req.patch.get("duckPercent").is_some() {
                let pct = next_prefs.duck_percent;
                let prev = cfg.prefs.duck_percent;
                let req_id = req.id;
                let req_doc_gen = req.doc_gen;
                self.in_flight = Some(InFlightPrefs {
                    id: req_id,
                    doc_gen: req_doc_gen,
                    doc_token: req.doc_token,
                    next_prefs,
                    prev_duck_percent: prev,
                });
                dispatch_duck(req_id, req_doc_gen, pct);
                break;
            }
            let mut merged = cfg.clone();
            merged.prefs = next_prefs.clone();
            match save(&merged) {
                Ok(()) => {
                    cfg.prefs = next_prefs.clone();
                    outcomes.push(PrefsOutcome::Committed {
                        id: req.id,
                        doc_gen: req.doc_gen,
                        doc_token: req.doc_token,
                        prefs: next_prefs,
                    });
                }
                Err(_) => {
                    outcomes.push(PrefsOutcome::Rejected {
                        id: req.id,
                        doc_gen: req.doc_gen,
                        doc_token: req.doc_token,
                        error: "Couldn’t save this setting. Try again.".to_owned(),
                    });
                }
            }
        }
    }
}

/// Validates a `setPrefs` patch, atomically persists via `save`, and commits
/// to `cfg` only if validation and persistence both succeed.
#[cfg(test)]
fn commit_prefs_patch<F>(
    cfg: &mut DesktopConfig,
    patch: &Value,
    hook: Result<(), String>,
    ducking_available: bool,
    save: F,
) -> Result<DesktopPrefs, String>
where
    F: FnOnce(&DesktopConfig) -> std::io::Result<()>,
{
    let mut next_cfg = cfg.clone();
    apply_partial_prefs(&mut next_cfg.prefs, patch, hook, ducking_available)?;
    save(&next_cfg).map_err(|_| "Couldn’t save this setting. Try again.".to_owned())?;
    cfg.prefs = next_cfg.prefs.clone();
    Ok(next_cfg.prefs)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum CaptureRequest {
    Ptt,
    Hotkey { allow_modifiers: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingCapture {
    id: u64,
    doc_gen: u64,
    doc_token: Option<String>,
}

#[derive(Debug)]
struct SetupRequest {
    page: u64,
    id: u64,
    doc_gen: u64,
    doc_token: String,
}

static UPDATE_CHECK_RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
struct UpdateCheckGuard;

impl Drop for UpdateCheckGuard {
    fn drop(&mut self) {
        UPDATE_CHECK_RUNNING.store(false, Ordering::SeqCst);
    }
}

// Checking and preparing use the same optional saved mirror. The built-in
// launcher can also update from the official release alone before first login.
fn update_host(cfg: &DesktopConfig, page_url: &str) -> Option<String> {
    let url = if config::is_launcher_origin(page_url) { cfg.last_server.as_deref()? } else { page_url };
    config::url_origin(url).filter(|_| cfg.is_saved_server_origin(url) && !config::is_launcher_origin(url))
}

fn allow_server_removal(
    launcher: bool,
    caller_url: &str,
    page_url: &str,
    live: Option<&str>,
    target_url: &str,
    confirm: impl FnOnce(&str, &str) -> bool,
) -> bool {
    let (Some(caller), Some(target)) = (config::url_origin(caller_url), config::url_origin(target_url)) else {
        return false;
    };
    if config::url_origin(page_url).as_ref() != Some(&caller)
        || live != Some(caller.as_str()) || config::is_launcher_origin(&target)
        || launcher != config::is_launcher_origin(&caller)
    {
        return false;
    }
    // The local launcher already confirms. A server may also remove its own
    // saved shortcut after a kick or ban, including while it is in the background.
    launcher || caller == target || confirm(&caller, &target)
}

fn confirm_server_removal(hwnd: windows::Win32::Foundation::HWND, caller: &str, target: &str) -> bool {
    dialog::confirm(
        Some(hwnd),
        &format!("Remove {target} from this PC?"),
        &format!("This closes the server and removes its saved sign-in and local Noise ID link.\n\nRequested by {caller}."),
        "Remove",
    )
}

fn update_notice(tray: Option<isize>, body: &str) {
    notify::show(tray, &notify::Request {
        title: "Couldn’t update Noise",
        body,
        silent: true,
        target: None,
    });
}

fn review_update_reminder(
    version: &str,
    busy: bool,
    elevated: bool,
    confirm: impl FnOnce(&str) -> bool,
    start: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    if !updater::install::allowed(version, VERSION) {
        return Err("Check for a newer Windows version.");
    }
    if busy {
        return Err("Finish your call or share before updating.");
    }
    if elevated {
        return Err("Restart Noise without administrator rights to update.");
    }
    if confirm(version) && !start() {
        return Err("Couldn’t start the update. Try again.");
    }
    Ok(())
}

fn verify_setup(
    proxy: &EventLoopProxy<UserEvent>,
    guard: UpdateCheckGuard,
    version: String,
    request: Option<SetupRequest>,
) -> bool {
    let proxy = proxy.clone();
    std::thread::Builder::new().name("noise-update-verify".into()).spawn(move || {
        let result = match &request {
            Some(page) => updater::install::verify(&version, page.doc_gen, &page.doc_token),
            None => updater::install::prepare_reminder(&version),
        };
        let verified = result.ok().map(Box::new);
        let _ = proxy.send_event(UserEvent::SetupVerified { request, verified, _guard: guard });
    }).is_ok()
}

fn confirm_windows_update(hwnd: windows::Win32::Foundation::HWND, version: &str) -> bool {
    dialog::confirm(
        Some(hwnd),
        &format!("Update Noise to {version}?"),
        "Noise will verify the download, close and reopen after the update.",
        "Update and restart",
    )
}

fn try_begin_update_check() -> Option<UpdateCheckGuard> {
    if UPDATE_CHECK_RUNNING.swap(true, Ordering::SeqCst) {
        None
    } else {
        Some(UpdateCheckGuard)
    }
}

/// Only the launcher may enroll a brand-new server origin into `cfg.servers`.
/// An active server page (the server rail in `shell.js`) may only switch to a
/// server that is already saved.
fn check_open_server_allowed(
    cfg: &DesktopConfig,
    origin_url: &str,
    target_url: &str,
) -> Result<(), &'static str> {
    if config::is_launcher_origin(origin_url) || cfg.is_saved_server_origin(target_url) {
        Ok(())
    } else {
        Err("Add new servers from the Noise launcher.")
    }
}

/// Validate an external HTTP(S) URL before handing it to `ShellExecuteW`.
fn validate_external_url(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 2048 || raw.chars().any(char::is_control) {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    let normalized = parsed.as_str();
    if normalized.len() > 2048 || normalized.chars().any(char::is_control) {
        return None;
    }
    Some(normalized.to_owned())
}

/// True when `fragment` (without leading `#`) is a recognised Noise client
/// route or invite fragment.
fn is_client_fragment(fragment: &str) -> bool {
    if fragment == "dms" {
        return true;
    }
    if let Some(ch) = fragment.strip_prefix("c=") {
        return !ch.is_empty() && ch.len() <= 15 && ch.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(msg) = fragment.strip_prefix("m=") {
        let mut parts = msg.split('.');
        let ok_num = |s: &str| !s.is_empty() && s.len() <= 15 && s.bytes().all(|b| b.is_ascii_digit());
        return matches!(
            (parts.next(), parts.next(), parts.next(), parts.next()),
            (Some(c), Some(m), None, None) if ok_num(c) && ok_num(m)
        ) || matches!(
            msg.split('.').collect::<Vec<_>>().as_slice(),
            [c, m, r] if ok_num(c) && ok_num(m) && ok_num(r)
        );
    }
    if let Some(rest) = fragment.strip_prefix("dm-home=") {
        let parts: Vec<&str> = rest.split('.').collect();
        return matches!(
            parts.as_slice(),
            [pin, ch, agreement]
                if pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit())
                    && !ch.is_empty() && ch.len() <= 15 && ch.bytes().all(|b| b.is_ascii_digit())
                    && agreement.len() == 64 && agreement.bytes().all(|b| b.is_ascii_hexdigit())
        );
    }
    // Invite fragment: <64-hex-pin>.<token>[~<room>]
    if let Some((pin, rest)) = fragment.split_once('.') {
        let token = rest.split_once('~').map_or(rest, |(t, _)| t);
        return pin.len() == 64
            && pin.bytes().all(|b| b.is_ascii_hexdigit())
            && (43..=128).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    }
    false
}

/// If `raw` is a Noise client URL (path `/`, `/client`, or `/client/`, empty
/// query, optional valid client fragment) belonging to an ALREADY SAVED server,
/// return its normalized URL so it opens inside the app (Item 10 / D05).
/// Unsaved servers and non-client paths (like `/download/...`) return `None`.
fn saved_server_client_url(cfg: &DesktopConfig, raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 2048 || raw.chars().any(char::is_control) {
        return None;
    }
    let mut parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port() == Some(0)
        || parsed.query().is_some()
    {
        return None;
    }
    let is_loopback = match parsed.host()? {
        url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    if parsed.scheme() == "http" && !is_loopback {
        return None;
    }
    if !matches!(parsed.path(), "" | "/" | "/client" | "/client/") {
        return None;
    }
    if !cfg.is_saved_server_origin(parsed.as_str()) {
        return None;
    }
    if let Some(frag) = parsed.fragment() {
        if frag.is_empty() {
            parsed.set_fragment(None);
        } else if !is_client_fragment(frag) {
            return None;
        }
    }
    parsed.set_path("/client/");
    Some(parsed.to_string())
}

/// How to handle a URL passed from a CLI launch or second instance (C19).
#[derive(Clone, Debug, PartialEq, Eq)]
enum ExternalLaunchPlan {
    OpenSaved { url: String },
    PrefillLauncher { url: String },
    ShowOnly,
}

fn external_launch_plan(cfg: &DesktopConfig, raw: &str) -> ExternalLaunchPlan {
    if let Some(url) = saved_server_client_url(cfg, raw) {
        return ExternalLaunchPlan::OpenSaved { url };
    }
    if let Some((url, _)) = normalize_server_url(raw) {
        return ExternalLaunchPlan::PrefillLauncher { url };
    }
    ExternalLaunchPlan::ShowOnly
}

fn is_foreground_window(window: &Window) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let hwnd = native_hwnd(window.hwnd());
    let (visible, iconic) = native_visibility(window);
    // SAFETY: query on our own top-level window handle.
    visible && !iconic && unsafe { GetForegroundWindow() == hwnd }
}

/// Cancel the armed key capture (`of`: only if document `of` armed it); the
/// document that asked hears "Cancelled" if it is still there.
fn cancel_capture(pending_capture: &Mutex<Option<PendingCapture>>, pages: &Pages, of: Option<u64>) {
    let mut slot = pending_capture.lock().unwrap();
    if let (Some(doc), Some(cap)) = (of, slot.as_ref())
        && cap.doc_gen != doc
    {
        return;
    }
    hotkeys::cancel_capture_ptt();
    if let Some(prev) = slot.take()
        && let Some(view) = pages.by_doc(prev.doc_gen)
    {
        resolve_ipc_doc(&view.webview, prev.id, prev.doc_token.as_deref(), false, &json!("Cancelled"));
    }
}

/// Start a native key capture when Noise is in the foreground and the required
/// hook is installed, or refuse at once without starting capture or touching an
/// already-pending capture.
fn begin_capture(
    pending_capture: &Mutex<Option<PendingCapture>>,
    request_cap: PendingCapture,
    request: CaptureRequest,
    hook: Result<(), String>,
    window_focused: bool,
) -> Result<Option<PendingCapture>, String> {
    if !window_focused {
        return Err("Focus Noise to set a global key.".to_owned());
    }
    hook?;
    let prev = pending_capture.lock().unwrap().replace(request_cap);
    match request {
        CaptureRequest::Ptt => hotkeys::begin_capture_ptt(),
        CaptureRequest::Hotkey { allow_modifiers } => hotkeys::begin_capture_hotkey(allow_modifiers),
    }
    Ok(prev)
}

/// Apply a `setPrefs` patch, all of it or none. It is refused with the
/// reason, and nothing changes, when a known field has the wrong type or
/// range, when a global mute or deafen binding is one the app cannot use
/// (`hotkeys::check_bindings`), when a rebind cannot activate because
/// global keys do not work (`hook`: `hotkeys::keyboard_hook()`), or when
/// `duckPercent` is invalid or native ducking is unavailable.
fn apply_partial_prefs(
    prefs: &mut DesktopPrefs,
    patch: &Value,
    hook: Result<(), String>,
    ducking_available: bool,
) -> Result<(), String> {
    let fields = patch.as_object().ok_or("Invalid preferences")?;
    for (key, value) in fields {
        match key.as_str() {
            "minimizeToTray" | "launchOnStartup" | "globalHotkeys" | "pttEnabled" => {
                if !value.is_boolean() {
                    return Err(format!("Invalid {key}"));
                }
            }
            "pttVk" | "muteVk" | "muteMods" | "deafenVk" | "deafenMods" => {
                if value.as_u64().is_none_or(|v| u32::try_from(v).is_err()) {
                    return Err(format!("Invalid {key}"));
                }
            }
            "pttLabel" => {
                if !value.is_string() {
                    return Err(format!("Invalid {key}"));
                }
            }
            "gameOverlay" => {
                serde_json::from_value::<overlay::Corner>(value.clone())
                    .map_err(|_| "Invalid overlay position".to_owned())?;
            }
            "duckPercent" => {
                if !ducking_available {
                    return Err("This version of Noise can’t lower the volume of other apps.".to_owned());
                }
                let ok = value
                    .as_u64()
                    .and_then(|v| u8::try_from(v).ok())
                    .is_some_and(ducking::is_valid_duck_percent);
                if !ok {
                    return Err("duckPercent must be 0, 20 or 50.".to_owned());
                }
            }
            _ => {}
        }
    }
    let mut next = prefs.clone();
    apply_prefs_patch(&mut next, patch);
    if ["muteVk", "muteMods", "deafenVk", "deafenMods"].into_iter().any(|key| fields.contains_key(key)) {
        let ptt = next.ptt_enabled.then_some(next.ptt_vk);
        hotkeys::check_bindings((next.mute_vk, next.mute_mods), (next.deafen_vk, next.deafen_mods), ptt)?;
        hook?;
    }
    *prefs = next;
    Ok(())
}

fn apply_prefs_patch(prefs: &mut DesktopPrefs, patch: &Value) {
    let number = |key: &str| patch.get(key).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    if let Some(vk) = number("muteVk") {
        prefs.mute_vk = vk;
    }
    if let Some(mods) = number("muteMods") {
        prefs.mute_mods = mods;
    }
    if let Some(vk) = number("deafenVk") {
        prefs.deafen_vk = vk;
    }
    if let Some(mods) = number("deafenMods") {
        prefs.deafen_mods = mods;
    }
    prefs.mute_label = hotkeys::combo_label((prefs.mute_vk, prefs.mute_mods));
    prefs.deafen_label = hotkeys::combo_label((prefs.deafen_vk, prefs.deafen_mods));
    if let Some(corner) = patch.get("gameOverlay")
        && let Ok(value) = serde_json::from_value(corner.clone())
    {
        prefs.game_overlay = value;
    }
    if let Some(v) = patch.get("minimizeToTray").and_then(Value::as_bool) {
        prefs.minimize_to_tray = v;
    }
    if let Some(v) = patch.get("launchOnStartup").and_then(Value::as_bool) {
        prefs.launch_on_startup = v;
    }
    if let Some(v) = patch.get("globalHotkeys").and_then(Value::as_bool) {
        prefs.global_hotkeys = v;
    }
    if let Some(v) = patch.get("pttEnabled").and_then(Value::as_bool) {
        prefs.ptt_enabled = v;
    }
    if let Some(v) = patch.get("pttVk").and_then(Value::as_u64) {
        prefs.ptt_vk = v as u32;
        if patch.get("pttLabel").is_none() {
            prefs.ptt_label = hotkeys::vk_label(prefs.ptt_vk);
        }
    }
    if let Some(v) = patch.get("pttLabel").and_then(Value::as_str)
        && !v.trim().is_empty()
    {
        prefs.ptt_label = v.trim().chars().take(40).collect();
    }
    if let Some(v) = patch
        .get("duckPercent")
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
    {
        prefs.duck_percent = v;
    }
}

/// A reply holding `origin`'s secrets (its kept session): evaluated only
/// while the WebView's page is that origin, and guarded in the script
/// itself too (the page may change between the check and the evaluation).
fn resolve_ipc_for_origin(
    webview: &wry::WebView,
    origin: &str,
    id: u64,
    doc_token: Option<&str>,
    ok: bool,
    value: &Value,
) {
    if id == 0 || webview.url().ok().and_then(|u| config::url_origin(&u)).as_deref() != Some(origin) {
        return;
    }
    let origin_json = serde_json::to_string(origin).unwrap_or_else(|_| "\"\"".into());
    let _ = webview.evaluate_script(&format!(
        "location.origin === {origin_json} && {}",
        resolve_script(id, doc_token, ok, value)
    ));
}

fn resolve_ipc_doc(
    webview: &wry::WebView,
    id: u64,
    doc_token: Option<&str>,
    ok: bool,
    value: &Value,
) {
    if id == 0 {
        return;
    }
    let _ = webview.evaluate_script(&resolve_script(id, doc_token, ok, value));
}

fn resolve_script(id: u64, doc_token: Option<&str>, ok: bool, value: &Value) -> String {
    let val_json = serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    match doc_token {
        Some(tok) => {
            let tok_json = serde_json::to_string(tok).unwrap_or_else(|_| "\"\"".into());
            format!(
                "window.__noiseDesktop && window.__noiseDesktop.__resolve({id}, {ok}, {val_json}, {tok_json});"
            )
        }
        None => format!(
            "window.__noiseDesktop && window.__noiseDesktop.__resolve({id}, {ok}, {val_json});"
        ),
    }
}

fn dispatch_window_event(webview: &wry::WebView, name: &str, detail: &Value) {
    let detail_json = serde_json::to_string(detail).unwrap_or_else(|_| "{}".into());
    let script = format!(
        "window.dispatchEvent(new CustomEvent({:?}, {{ detail: {detail_json} }}));",
        name
    );
    let _ = webview.evaluate_script(&script);
}

/// `dispatch_window_event` into a page of `origin` only.
fn dispatch_window_event_for_origin(webview: &wry::WebView, origin: &str, name: &str, detail: &Value) {
    if webview.url().ok().and_then(|u| config::url_origin(&u)).as_deref() != Some(origin) {
        return;
    }
    let detail_json = serde_json::to_string(detail).unwrap_or_else(|_| "{}".into());
    let origin_json = serde_json::to_string(origin).unwrap_or_else(|_| "\"\"".into());
    let script = format!(
        "location.origin === {origin_json} && window.dispatchEvent(new CustomEvent({:?}, {{ detail: {detail_json} }}));",
        name
    );
    let _ = webview.evaluate_script(&script);
}

fn enable_dark_titlebar(hwnd_raw: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let dark: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(hwnd_raw as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// The page's custom chrome and the host window state (`host_state`), and
/// the native steps that follow from them.
struct Chrome {
    host: host_state::Host,
    /// The page's latest header height (CSS px) and colours.
    style: (f64, caption::Colors),
    /// A fullscreen refit is already queued.
    refit_queued: bool,
}

impl Chrome {
    fn new() -> Self {
        Self {
            host: host_state::Host::default(),
            style: (caption::DEFAULT_HEADER, caption::Colors::default()),
            refit_queued: false,
        }
    }
}

/// Feed `event` to the state machine and perform its steps in order; the
/// two steps that can fail report back and the machine continues. The
/// visibility Win32 reports is fed first (see `sync`).
fn drive(window: &Window, chrome: &mut Chrome, event: host_state::Event) {
    sync(window, chrome);
    step_host(window, chrome, event);
}

/// Bring the state machine in line with the window's actual visibility
/// (it can be shown, hidden or restored by paths that bypass tao and the
/// app), performing any steps that follows from it.
fn sync(window: &Window, chrome: &mut Chrome) {
    let (visible, iconic) = native_visibility(window);
    if let Some(event) = chrome.host.observed(visible, iconic) {
        step_host(window, chrome, event);
    }
}

/// Size, position, DPI or display changed: visibility synced, the caption
/// windows placed again, and a fullscreen window refit to its (possibly
/// new) monitor once tao is done.
fn geometry_changed(window: &Window, chrome: &mut Chrome, proxy: &EventLoopProxy<UserEvent>) {
    sync(window, chrome);
    caption_window::relayout();
    if chrome.host.fullscreen() && !chrome.refit_queued {
        chrome.refit_queued = proxy.send_event(UserEvent::RefitFullscreen).is_ok();
    }
}

/// tao skips `ShowWindow` when its cached flags already say hidden, and the
/// cache can be stale; make sure a close to the tray really hides.
fn hide_if_still_visible(window: &Window) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
    if native_visibility(window).0 {
        // SAFETY: hiding our own top-level window.
        unsafe {
            let _ = ShowWindow(native_hwnd(window.hwnd()), SW_HIDE);
        }
    }
}

fn step_host(window: &Window, chrome: &mut Chrome, event: host_state::Event) {
    use host_state::{Effect, Event};
    let hwnd = window.hwnd();
    let mut next = Some(event);
    // Each reply resolves one pending step; a handful is the most a chain
    // can take (create, then enter, then the rest).
    for _ in 0..8 {
        let Some(event) = next.take() else { return };
        for effect in chrome.host.step(event) {
            match effect {
                Effect::CreateCaptions => {
                    let ok = caption_window::create(hwnd).is_ok();
                    if ok {
                        caption_window::set_style(chrome.style.0, chrome.style.1);
                    }
                    next = Some(Event::CaptionsCreated(ok));
                }
                Effect::ShowCaptions => caption_window::set_visible(true),
                Effect::HideCaptions => caption_window::set_visible(false),
                Effect::CustomFrame(custom) => window.set_decorations(!custom),
                Effect::EnterFullscreen => {
                    let ok = fullscreen::enter(native_hwnd(hwnd)).is_ok();
                    next = Some(Event::FullscreenEntered(ok));
                }
                Effect::ExitFullscreen { minimized } => fullscreen::exit(native_hwnd(hwnd), minimized),
            }
        }
    }
}

/// Ask for the foreground once with plain `SetForegroundWindow`; Windows'
/// rules decide and a refusal stands (tao's `set_focus` would inject an Alt
/// press to get round them, and this path can be reached by a message any
/// process can post).
fn bring_to_front(window: &Window) {
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    // SAFETY: our own top-level window.
    unsafe {
        let _ = SetForegroundWindow(native_hwnd(window.hwnd()));
    }
}

/// tao rewrites the whole frame style when its flags change (show, hide,
/// restore); a window that is still fullscreen gets its fullscreen frame
/// back.
fn reassert_fullscreen(window: &Window, chrome: &Chrome) {
    if chrome.host.fullscreen() {
        let _ = fullscreen::reassert(native_hwnd(window.hwnd()));
    }
}

/// Whether the window is visible and whether it is minimised, from Win32.
fn native_visibility(window: &Window) -> (bool, bool) {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let hwnd = native_hwnd(window.hwnd());
    // SAFETY: queries on our own top-level window.
    unsafe { (IsWindowVisible(hwnd).as_bool(), IsIconic(hwnd).as_bool()) }
}

fn native_hwnd(hwnd: isize) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(hwnd as *mut _)
}

fn noise_excluded_roots(webview: &wry::WebView) -> Vec<u32> {
    use wry::WebViewExtWindows;
    let mut roots = vec![std::process::id()];
    let mut browser_pid = 0u32;
    // SAFETY: COM query on wry's live ICoreWebView2 on the UI thread.
    if unsafe { webview.webview().BrowserProcessId(&mut browser_pid) }.is_ok()
        && browser_pid != 0
        && !roots.contains(&browser_pid)
    {
        roots.push(browser_pid);
    }
    roots
}

/// Keep the window's placement for the next start (F-15).
fn save_placement(window: &Window, shared_cfg: &Arc<Mutex<DesktopConfig>>) {
    let Some(now) = placement::capture(native_hwnd(window.hwnd())) else { return };
    let mut cfg = shared_cfg.lock().unwrap();
    if cfg.window != Some(now) {
        cfg.window = Some(now);
        if let Err(e) = cfg.save() {
            log::line("config", &format!("could not save the window placement: {e}"));
        }
    }
}

struct TrayHandles {
    menu: Menu,
    status: MenuItem,
    mute: MenuItem,
    deafen: MenuItem,
    leave: MenuItem,
    devices: Option<tray_devices::DeviceMenu>,
    resume: MenuItem,
    resume_inserted: bool,
    stop_share: MenuItem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedShare {
    title: String,
    paused: bool,
    can_resume: bool,
}

thread_local! {
    /// Live tray menu handles and the last voice/share state reported.
    static TRAY_ITEMS: std::cell::RefCell<Option<TrayHandles>> = const { std::cell::RefCell::new(None) };
    static TRAY_VOICE: std::cell::RefCell<servers::VoiceState> = std::cell::RefCell::new(servers::VoiceState::default());
    static TRAY_SHARE: std::cell::RefCell<Option<CachedShare>> = const { std::cell::RefCell::new(None) };
    static TRAY_STATUS: std::cell::Cell<TrayStatus> = std::cell::Cell::new(TrayStatus::default());
    static TRAY_TOOLTIP: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

#[cfg(test)]
mod tray_tests {
    use super::*;

    #[test]
    fn launcher_uses_only_a_saved_mirror_or_the_official_release() {
        let mut cfg = DesktopConfig::default();
        let launcher = "https://noise.localhost/";
        assert_eq!(update_host(&cfg, launcher), None);
        cfg.upsert_server("https://a.example/client/".into(), None);
        assert_eq!(update_host(&cfg, launcher).as_deref(), Some("https://a.example"));
        assert_eq!(update_host(&cfg, "https://b.example/"), None);
        cfg.last_server = Some("https://b.example/".into());
        assert_eq!(update_host(&cfg, launcher), None);
    }

    #[test]
    fn tray_follows_voice_owner_transmission_and_unread_on_other_servers() {
        let mut servers = servers::Servers::default();
        servers.open("https://a.example/client/");
        servers.open("https://b.example/client/");
        servers.report_voice(1, Some((false, false)), true, true);
        servers.report_unread(2, 0, 0, true);
        let share = Some(tray::TrayShare { title: "Display", paused: false, can_resume: false });
        let live = tray_status(&servers, share);
        assert_eq!(live, TrayStatus { voice: Voice::Live, sharing: true, unread: true });
        assert!(tray::close_notice(&servers.voice_detail(), share).contains("mic is on"));
        assert!(tray::tray_tooltip(live, &servers.voice_detail(), share).contains("Unread · Sharing Display"));
        servers.report_voice(1, Some((false, false)), false, true); // released push-to-talk
        let quiet = tray_status(&servers, None);
        assert_eq!(quiet.voice, Voice::Muted);
        assert!(tray::close_notice(&servers.voice_detail(), None).contains("isn’t sending"));
        servers.report_voice(2, Some((true, true)), true, true);
        servers.report_voice(1, Some((false, false)), true, true); // late report
        assert_eq!(tray_status(&servers, None).voice, Voice::Deafened);
        servers.report_browser_share(2, true);
        servers.show(1);
        assert_eq!(servers.browser_share(), Some(2));
        assert!(tray_status(&servers, None).sharing);
        servers.navigated(2);
        assert_eq!(tray_status(&servers, None), TrayStatus::default());
        servers.report_unread(1, 1, 0, false);
        assert!(servers.has_unread());
        servers.close("https://a.example");
        assert!(!servers.has_unread());
    }

    #[test]
    fn saved_server_links_and_external_launch_handoff_respect_confirmation_rules() {
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server("https://saved.example/client/".into(), Some("Saved".into()));

        // Channel and message deep links on a saved server open in the app (D05).
        assert_eq!(
            saved_server_client_url(&cfg, "https://saved.example/client/#c=12").as_deref(),
            Some("https://saved.example/client/#c=12")
        );
        assert_eq!(
            saved_server_client_url(&cfg, "https://saved.example/client/#m=12.99").as_deref(),
            Some("https://saved.example/client/#m=12.99")
        );
        assert_eq!(
            saved_server_client_url(&cfg, "https://saved.example/client/#m=12.99.50").as_deref(),
            Some("https://saved.example/client/#m=12.99.50")
        );
        assert_eq!(
            saved_server_client_url(&cfg, "https://saved.example/#dms").as_deref(),
            Some("https://saved.example/client/#dms")
        );
        // Non-client paths (downloads, API) and invalid fragments stay external.
        assert_eq!(saved_server_client_url(&cfg, "https://saved.example/download/Noise-Setup.exe"), None);
        assert_eq!(saved_server_client_url(&cfg, "https://saved.example/client/?foo=1"), None);
        assert_eq!(saved_server_client_url(&cfg, "https://saved.example/client/#unknown"), None);
        // Unsaved servers never auto-open via links or second-launch handoff.
        assert_eq!(saved_server_client_url(&cfg, "https://evil.example/client/#c=1"), None);
        assert_eq!(
            external_launch_plan(&cfg, "https://saved.example/client/#m=3.7"),
            ExternalLaunchPlan::OpenSaved {
                url: "https://saved.example/client/#m=3.7".into(),
            }
        );
        assert_eq!(
            external_launch_plan(&cfg, "https://new.example/client/#c=1"),
            ExternalLaunchPlan::PrefillLauncher {
                url: "https://new.example/client/#c=1".into(),
            }
        );
        assert_eq!(
            external_launch_plan(&cfg, "javascript:alert(1)"),
            ExternalLaunchPlan::ShowOnly
        );
    }

    #[test]
    fn update_notification_routes_to_one_native_review_and_cancel_starts_nothing() {
        let version = "99.0.0";
        let target = notify::Target::ReviewUpdate { version: version.into() };
        assert_eq!(
            notification_click_plan(&servers::Servers::default(), &DesktopConfig::default(), Some(target)),
            NotificationClickPlan::ReviewUpdate { version: version.into() }
        );
        let mut reviewed = false;
        review_update_reminder(version, false, false, |v| {
            assert_eq!(v, version);
            reviewed = true;
            false
        }, || panic!("cancelled update started")).unwrap();
        assert!(reviewed);
        for (v, busy, admin) in [(version, true, false), (version, false, true), (VERSION, false, false)] {
            assert!(review_update_reminder(
                v, busy, admin, |_| panic!("unexpected approval"), || panic!("blocked update started")
            ).is_err());
        }
        let mut started = false;
        review_update_reminder(version, false, false, |_| true, || {
            started = true;
            true
        }).unwrap();
        assert!(started);
    }

    #[test]
    fn notification_click_routes_open_closed_saved_and_unknown_servers() {
        let mut servers = servers::Servers::default();
        servers.open("https://open.example/client/");
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server("https://open.example/client/".into(), Some("Open".into()));
        cfg.upsert_server("https://closed.example/client/".into(), Some("Closed".into()));

        assert_eq!(
            notification_click_plan(
                &servers,
                &cfg,
                Some(notify::Target::Channel {
                    origin: "https://open.example".into(),
                    channel: Some(7),
                }),
            ),
            NotificationClickPlan::ShowOpen {
                page: 1,
                origin: "https://open.example".into(),
                channel: Some(7),
            }
        );
        assert_eq!(
            notification_click_plan(
                &servers,
                &cfg,
                Some(notify::Target::Channel {
                    origin: "https://closed.example".into(),
                    channel: Some(42),
                }),
            ),
            NotificationClickPlan::OpenSaved {
                url: "https://closed.example/client/#c=42".into(),
            }
        );
        assert_eq!(
            notification_click_plan(
                &servers,
                &cfg,
                Some(notify::Target::Channel {
                    origin: "https://closed.example".into(),
                    channel: None,
                }),
            ),
            NotificationClickPlan::OpenSaved {
                url: "https://closed.example/client/".into(),
            }
        );
        assert_eq!(
            notification_click_plan(
                &servers,
                &cfg,
                Some(notify::Target::Channel {
                    origin: "https://removed.example".into(),
                    channel: Some(9),
                }),
            ),
            NotificationClickPlan::RaiseOnly
        );
        assert_eq!(
            notification_click_plan(&servers, &cfg, None),
            NotificationClickPlan::RaiseOnly
        );
    }

    #[test]
    fn display_share_suppresses_dm_and_invite_notifications_only() {
        assert!(should_suppress_notification(Some("dm"), true));
        assert!(should_suppress_notification(Some("invite"), true));
        assert!(!should_suppress_notification(Some("other"), true));
        assert!(!should_suppress_notification(None, true));
        assert!(!should_suppress_notification(Some("dm"), false));
        assert!(!should_suppress_notification(Some("invite"), false));
    }

    #[test]
    fn first_close_notice_also_shows_on_first_close_during_a_call() {
        assert!(should_show_tray_notice(false, false, false));
        assert!(!should_show_tray_notice(false, true, false));
        // Closing while idle does not suppress the first close during a call (A20).
        assert!(should_show_tray_notice(true, true, false));
        assert!(!should_show_tray_notice(true, true, true));
        // Closing during a call first satisfies both flags.
        assert!(should_show_tray_notice(true, false, false));
    }

    #[test]
    fn ctrl_1_to_9_maps_to_saved_server_slots() {
        assert_eq!(shortcut_server_slot(0x31, true, false, false, false, false), Some(0));
        assert_eq!(shortcut_server_slot(0x39, true, false, false, false, false), Some(8));
        assert_eq!(shortcut_server_slot(0x30, true, false, false, false, false), None);
        assert_eq!(shortcut_server_slot(0x31, false, false, false, false, false), None);
        assert_eq!(shortcut_server_slot(0x31, true, true, false, false, false), None);
        assert_eq!(shortcut_server_slot(0x31, true, false, true, false, false), None);
        assert_eq!(shortcut_server_slot(0x31, true, false, false, true, false), None);
        assert_eq!(shortcut_server_slot(0x31, true, false, false, false, true), None);
    }

    #[test]
    fn the_tray_names_the_current_keys_and_state() {
        let mut prefs = config::DesktopPrefs { mute_label: "F8".into(), ..Default::default() };
        let v = |connected, muted, deafened| servers::VoiceState {
            connected,
            muted,
            deafened,
            mic_on: connected && !muted && !deafened,
            ..Default::default()
        };
        assert_eq!(tray::tray_model(&prefs, &v(true, true, false), None).mute_text, "Unmute mic (F8)");
        assert_eq!(tray::tray_model(&prefs, &v(true, false, false), None).deafen_text, "Deafen (Ctrl Shift D)");
        assert_eq!(tray::tray_model(&prefs, &v(true, true, true), None).deafen_text, "Undeafen (Ctrl Shift D)");
        assert_eq!(tray::tray_model(&prefs, &v(true, true, true), None).mute_text, "Muted while deafened (F8)");
        assert_eq!(tray::tray_model(&prefs, &v(false, false, false), None).mute_text, "Mute or unmute mic (F8)");
        prefs.global_hotkeys = false;
        assert_eq!(tray::tray_model(&prefs, &v(true, false, false), None).mute_text, "Mute mic");
    }
}

/// Relabel the tray's voice and sharing items; `voice` and `share` update the
/// cached snapshots when supplied (`None` keeps the previous snapshot).
fn refresh_tray(
    prefs: &config::DesktopPrefs,
    voice: Option<servers::VoiceState>,
    share: Option<Option<tray::TrayShare<'_>>>,
) {
    if let Some(v) = voice {
        TRAY_VOICE.with(|c| *c.borrow_mut() = v);
    }
    if let Some(s) = share {
        TRAY_SHARE.with(|c| {
            *c.borrow_mut() = s.map(|s| CachedShare {
                title: s.title.to_owned(),
                paused: s.paused,
                can_resume: s.can_resume,
            });
        });
    }
    let state = TRAY_VOICE.with(|c| c.borrow().clone());
    let cached_share = TRAY_SHARE.with(|c| c.borrow().clone());
    let share_ref = cached_share.as_ref().map(|c| tray::TrayShare {
        title: &c.title,
        paused: c.paused,
        can_resume: c.can_resume,
    });
    let model = tray::tray_model(prefs, &state, share_ref);
    TRAY_ITEMS.with(|t| {
        if let Some(handles) = t.borrow_mut().as_mut() {
            handles.status.set_text(model.status_text);
            handles.mute.set_text(model.mute_text);
            handles.mute.set_enabled(model.mute_enabled);
            handles.deafen.set_text(model.deafen_text);
            handles.deafen.set_enabled(model.deafen_enabled);
            handles.leave.set_enabled(model.leave_enabled);
            // W172: insert "Resume <title>" directly above Stop sharing only
            // while paused and resumable; remove it otherwise.
            match model.resume_text {
                Some(label) => {
                    handles.resume.set_text(label);
                    handles.resume.set_enabled(true);
                    if !handles.resume_inserted {
                        let index = 6 + usize::from(handles.devices.is_some());
                        handles.resume_inserted = handles.menu.insert(&handles.resume, index).is_ok();
                    }
                }
                None => {
                    if handles.resume_inserted {
                        let _ = handles.menu.remove(&handles.resume);
                        handles.resume_inserted = false;
                    }
                }
            }
            handles.stop_share.set_text(model.share_text);
            handles.stop_share.set_enabled(model.share_enabled);
        }
    });
}

fn tray_status(servers: &servers::Servers, share: Option<tray::TrayShare<'_>>) -> TrayStatus {
    let voice = match servers.voice_state() {
        (false, ..) => Voice::Idle,
        (_, _, true) => Voice::Deafened,
        _ if servers.mic_on() => Voice::Live,
        _ => Voice::Muted,
    };
    TrayStatus {
        voice,
        sharing: share.is_some() || servers.browser_share().is_some(),
        unread: servers.has_unread(),
    }
}

fn refresh_tray_status(
    tray: Option<&tray_icon::TrayIcon>,
    servers: &servers::Servers,
    share: Option<tray::TrayShare<'_>>,
) {
    let cached = share.map(|s| CachedShare {
        title: s.title.to_owned(),
        paused: s.paused,
        can_resume: s.can_resume,
    });
    TRAY_SHARE.with(|s| *s.borrow_mut() = cached);
    let Some(tray) = tray else { return };
    let status = tray_status(servers, share);
    let changed = TRAY_STATUS.with(|s| s.get() != status);
    if changed
        && let Ok(image) = TrayIconImage::from_rgba(status.rgba(), 32, 32)
        && tray.set_icon(Some(image)).is_ok()
    {
        TRAY_STATUS.with(|s| s.set(status));
    }
    let voice = servers.voice_detail();
    let tip = tray::tray_tooltip(status, &voice, share);
    let tip_changed = TRAY_TOOLTIP.with(|t| {
        let mut slot = t.borrow_mut();
        if *slot == tip {
            false
        } else {
            *slot = tip.clone();
            true
        }
    });
    if changed || tip_changed {
        let _ = tray.set_tooltip(Some(tip));
    }
}

/// Recovery from a stalled or failed WebView (F-04), bounded: each page's
/// reloads are spaced out and stop after a few (`watchdog::PageReloads`),
/// automatic restarts stop after `watchdog::restart_history` allows no
/// more, and Noise then asks the person instead of restarting in a loop.
#[derive(Default)]
struct Recovery {
    /// Automatic restarts before this instance (`--restart-history`).
    restarts: Vec<u64>,
}

impl Recovery {
    fn reload(
        &mut self,
        page: u64,
        view: &mut View,
        control_flow: &mut ControlFlow,
        really_exit: &mut bool,
        proxy: &EventLoopProxy<UserEvent>,
    ) {
        if *really_exit {
            return;
        }
        let (plan, generation) = view.reloads.plan(std::time::Instant::now());
        match plan {
            watchdog::ReloadPlan::Now => {
                let _ = view.webview.reload();
            }
            watchdog::ReloadPlan::After(wait) => {
                log::line("webview", &format!("reloading in {} s", wait.as_secs()));
                let proxy = proxy.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(wait);
                    let _ = proxy.send_event(UserEvent::DelayedReload { page, generation });
                });
            }
            watchdog::ReloadPlan::Escalate => {
                log::line("webview", "reloading has not helped; restarting Noise");
                self.relaunch(control_flow, really_exit, proxy);
            }
        }
    }

    /// Start a new Noise and end this one: a WebView whose browser process
    /// died or stopped serving cannot be brought back in place. The new
    /// instance waits for this one's single-instance lock; if teardown
    /// hangs on the dead WebView, this process exits anyway after a few
    /// seconds. Once only: an exit already under way is left alone.
    fn relaunch(&mut self, control_flow: &mut ControlFlow, really_exit: &mut bool, proxy: &EventLoopProxy<UserEvent>) {
        if *really_exit {
            return;
        }
        let Some(history) = watchdog::restart_history(&self.restarts, watchdog::unix_now()) else {
            log::line("webview", "Noise restarted itself twice within two minutes; asking before restarting again");
            show_problem(proxy);
            return;
        };
        // The new Noise first: only once it runs is this one's WebView ended.
        let started = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args([
                    "--relaunch-after",
                    &std::process::id().to_string(),
                    "--restart-history",
                    &watchdog::format_history(&history),
                ])
                .spawn()
        });
        match started {
            Ok(_) => {
                // A hung browser process would otherwise be shared by the
                // new Noise's WebView (same profile folder) and hang it too.
                end_webview_processes();
                *really_exit = true;
                *control_flow = ControlFlow::Exit;
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    std::process::exit(0);
                });
            }
            Err(e) => {
                log::line("webview", &format!("restart failed: {e}"));
                show_problem(proxy);
            }
        }
    }
}

fn webview2_startup_error_message(detail: &str) -> String {
    format!(
        "Couldn’t start Microsoft Edge WebView2.\n\n\
         Run Noise-Setup.exe to install or repair the Microsoft Edge WebView2 Runtime, then try again.\n\n\
         Details: {detail}"
    )
}

fn should_show_startup_dialog() -> bool {
    std::env::var_os("NOISE_TEST_DISPOSABLE_GUEST").is_none()
}

fn show_startup_error(message: &str) {
    dialog::dismiss(message);
}

/// "Noise had a problem": asked once at a time, on its own thread so the
/// event loop keeps running. Restart posts `RestartRequested`.
fn show_problem(proxy: &EventLoopProxy<UserEvent>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SHOWN: AtomicBool = AtomicBool::new(false);
    if SHOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    let proxy = proxy.clone();
    std::thread::spawn(move || {
        let restart = dialog::confirm(
            None, "Restart Noise?", "Noise stopped responding.", "Restart",
        );
        SHOWN.store(false, Ordering::SeqCst);
        if restart {
            let _ = proxy.send_event(UserEvent::RestartRequested);
        }
    });
}

/// The WebView2 browser process of this Noise (`BrowserProcessId`), kept
/// for `end_webview_processes`.
static BROWSER_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// End this Noise's own WebView2 browser processes: its direct children
/// named msedgewebview2.exe, and the browser process the WebView reported
/// (which need not be a direct child) if it is still msedgewebview2.exe.
/// Their renderers go with them.
fn end_webview_processes() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    let me = std::process::id();
    let browser = BROWSER_PID.load(std::sync::atomic::Ordering::SeqCst);
    let mut targets = Vec::new();
    // SAFETY: Toolhelp enumeration into a size-initialised entry; the
    // snapshot and process handles are closed here.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            let ours = entry.th32ParentProcessID == me || (browser != 0 && entry.th32ProcessID == browser);
            if ours && name.eq_ignore_ascii_case("msedgewebview2.exe") {
                targets.push(entry.th32ProcessID);
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        targets.sort_unstable();
        targets.dedup();
        for pid in targets {
            if let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(process, 1);
                let _ = CloseHandle(process);
                log::line("webview", &format!("ended browser process {pid}"));
            }
        }
    }
}

fn apply_webview_process_failed(kind: ducking::WebViewFailureKind, clear_speech: impl FnOnce()) {
    if kind.clears_remote_speech() {
        clear_speech();
    }
}

fn map_process_failed_kind(
    raw: webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND,
) -> ducking::WebViewFailureKind {
    use ducking::WebViewFailureKind;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
        COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED,
    };
    match raw {
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => {
            WebViewFailureKind::BrowserProcessExited
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => {
            WebViewFailureKind::RenderProcessExited
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => {
            WebViewFailureKind::RenderProcessUnresponsive
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => {
            WebViewFailureKind::FrameRenderProcessExited
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED => {
            WebViewFailureKind::UtilityProcessExited
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED => {
            WebViewFailureKind::SandboxHelperProcessExited
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED => {
            WebViewFailureKind::GpuProcessExited
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED => {
            WebViewFailureKind::PpapiPluginProcessExited
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED => {
            WebViewFailureKind::PpapiBrokerProcessExited
        }
        _ => WebViewFailureKind::Unknown,
    }
}

/// Each saved server may be independently operated. Let WebView2 mediate
/// microphone and clipboard access, including the text-field Paste action.
fn desktop_permission(kind: PermissionKind) -> PermissionResponse {
    match kind {
        PermissionKind::Notifications | PermissionKind::Autoplay => PermissionResponse::Allow,
        _ => PermissionResponse::Default,
    }
}

/// WebView2 controller hooks:
/// - Alt+Space: WebView2 keeps it from the host window (WebView2Feedback
///   #1703). It arrives here as a system key; the first press with Alt held
///   (not auto-repeat) while Noise is the foreground window is marked
///   handled and reported; `UserEvent::SystemMenu` opens the menu after
///   checking again that Noise is in front. No page message is involved.
/// - Element fullscreen (a stream): reported to the event loop.
/// - WebView2 process failure: reported so native audio ducking restores at once.
///
/// Each is reported for `page`, the open server (or launcher) it belongs to.
fn install_webview_hooks(
    webview: &wry::WebView,
    parent: isize,
    proxy: EventLoopProxy<UserEvent>,
    page: u64,
    nav_epoch: Arc<AtomicU64>,
) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_CHECK_BOX,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_RADIO,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU, COREWEBVIEW2_KEY_EVENT_KIND,
        COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
        COREWEBVIEW2_PHYSICAL_KEY_STATUS, ICoreWebView2_11, ICoreWebView2Settings5,
    };
    use webview2_com::{
        AcceleratorKeyPressedEventHandler, ContainsFullScreenElementChangedEventHandler,
        ContextMenuRequestedEventHandler, NavigationCompletedEventHandler,
        PermissionRequestedEventHandler, ProcessFailedEventHandler, ZoomFactorChangedEventHandler,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    use windows::core::{Interface, PWSTR};
    use wry::WebViewExtWindows;
    const VK_SPACE: u32 = 0x20;

    let parent = native_hwnd(parent);
    let proxy_keys = proxy.clone();
    let keys = AcceleratorKeyPressedEventHandler::create(Box::new(move |_controller, args| {
        let Some(args) = args else { return Ok(()) };
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut key = 0u32;
        let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
        // SAFETY: COM calls on the event's own arguments, on the UI thread.
        unsafe {
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut key)?;
            args.PhysicalKeyStatus(&mut status)?;
            if kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                && key == VK_SPACE
                && status.IsMenuKeyDown.as_bool()
                && GetForegroundWindow() == parent
            {
                args.SetHandled(true)?;
                if !status.WasKeyDown.as_bool() {
                    let _ = proxy_keys.send_event(UserEvent::SystemMenu);
                }
            } else if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                && GetForegroundWindow() == parent
            {
                let ctrl = GetKeyState(i32::from(VK_CONTROL.0)) < 0;
                let alt = status.IsMenuKeyDown.as_bool() || GetKeyState(i32::from(VK_MENU.0)) < 0;
                let shift = GetKeyState(i32::from(VK_SHIFT.0)) < 0;
                let win = GetKeyState(i32::from(VK_LWIN.0)) < 0 || GetKeyState(i32::from(VK_RWIN.0)) < 0;
                let repeat = status.WasKeyDown.as_bool();
                if let Some(slot) = shortcut_server_slot(key, ctrl, alt, shift, win, repeat) {
                    args.SetHandled(true)?;
                    let _ = proxy_keys.send_event(UserEvent::SwitchServerSlot(slot));
                } else if let Some(action) = zoom::shortcut_action(key, ctrl, alt, shift, win, repeat) {
                    args.SetHandled(true)?;
                    let _ = proxy_keys.send_event(UserEvent::Zoom(action));
                }
            }
        }
        Ok(())
    }));
    // W198: observe Ctrl+wheel zoom changes so we clamp them into 80-200 %,
    // sync across open servers, persist, and realign custom caption buttons.
    let proxy_zoom = proxy.clone();
    let zoom_changed = ZoomFactorChangedEventHandler::create(Box::new(move |controller, _| {
        if let Some(controller) = controller {
            let mut factor = 1.0f64;
            // SAFETY: COM query on the sender controller on the UI thread.
            if unsafe { controller.ZoomFactor(&mut factor) }.is_ok() {
                let _ = proxy_zoom.send_event(UserEvent::ZoomFactorObserved { page, factor });
            }
        }
        Ok(())
    }));
    // W199: keep Windows' native text & spell-check menu in editable fields
    // (stripping browser-only items), allow Copy on selected text in the
    // launcher, and suppress WebView2's page menu everywhere else.
    let is_launcher = page == servers::LAUNCHER;
    let context_menu = ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        // SAFETY: COM calls on WebView2 context-menu event args on the UI thread.
        unsafe {
            let Ok(target) = args.ContextMenuTarget() else {
                let _ = args.SetHandled(true);
                return Ok(());
            };
            let mut editable = windows::core::BOOL::default();
            let mut has_sel = windows::core::BOOL::default();
            let _ = target.IsEditable(&mut editable);
            let _ = target.HasSelection(&mut has_sel);
            let Ok(items) = args.MenuItems() else {
                let _ = args.SetHandled(true);
                return Ok(());
            };
            let mut count = 0u32;
            if items.Count(&mut count).is_err() {
                let _ = args.SetHandled(true);
                return Ok(());
            }
            let mut descs = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(item) = items.GetValueAtIndex(i) else { continue };
                let mut raw_kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
                let _ = item.Kind(&mut raw_kind);
                let kind = match raw_kind {
                    k if k == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND => context_menu::MenuItemKind::Command,
                    k if k == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_CHECK_BOX => context_menu::MenuItemKind::CheckBox,
                    k if k == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_RADIO => context_menu::MenuItemKind::Radio,
                    k if k == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR => context_menu::MenuItemKind::Separator,
                    k if k == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU => context_menu::MenuItemKind::Submenu,
                    _ => context_menu::MenuItemKind::Command,
                };
                let mut raw_name = PWSTR::null();
                let name = if item.Name(&mut raw_name).is_ok() {
                    webview2_com::take_pwstr(raw_name)
                } else {
                    String::new()
                };
                descs.push(context_menu::MenuItemDesc { kind, name });
            }
            match context_menu::filter_menu(editable.as_bool(), is_launcher, has_sel.as_bool(), &descs) {
                context_menu::MenuFilterPlan::Suppress => {
                    let _ = args.SetHandled(true);
                }
                context_menu::MenuFilterPlan::KeepAll => {}
                context_menu::MenuFilterPlan::RemoveDescending(indices) => {
                    for idx in indices {
                        if let Ok(i) = u32::try_from(idx) {
                            let _ = items.RemoveValueAtIndex(i);
                        }
                    }
                }
            }
        }
        Ok(())
    }));
    // After wry's handler (`desktop_permission`): a page the person is not
    // looking at is denied for now. The denial is not saved, so the answer
    // the person gives the server when it is shown stays theirs.
    let raw_parent = parent.0 as isize;
    let permission = PermissionRequestedEventHandler::create(Box::new(move |_, args| {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY,
            COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
            COREWEBVIEW2_PERMISSION_STATE_DENY, ICoreWebView2PermissionRequestedEventArgs3,
        };
        use windows::core::Interface;
        let Some(args) = args else { return Ok(()) };
        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
        // SAFETY: COM calls on the event's own arguments, on the UI thread.
        unsafe {
            args.PermissionKind(&mut kind)?;
            if kind == COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS
                || kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY
            {
                return Ok(());
            }
            let microphone = kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE;
            let gate = foreground().permission(
                page,
                microphone,
                hwnd_in_front(raw_parent),
                std::time::Instant::now(),
            );
            if gate == PermissionGate::DenyOnce {
                // Without the unsaved denial (an older runtime) WebView2 asks.
                if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()
                    && args3.SetSavesInProfile(false).is_ok()
                {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                } else {
                    log::line(
                        "permissions",
                        "a background page's request was left to WebView2's prompt",
                    );
                }
            }
        }
        Ok(())
    }));
    let proxy_full = proxy.clone();
    let fullscreen = ContainsFullScreenElementChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(core) = sender {
            let mut full = windows::core::BOOL::default();
            // SAFETY: a COM query on the sender, on the UI thread.
            unsafe { core.ContainsFullScreenElement(&mut full)? };
            let _ = proxy_full.send_event(UserEvent::FullScreenElement { page, full: full.as_bool() });
        }
        Ok(())
    }));
    let proxy_failed = proxy.clone();
    let nav_epoch_failed = nav_epoch;
    let process_failed = ProcessFailedEventHandler::create(Box::new(move |_, args| {
        nav_epoch_failed.fetch_add(1, Ordering::SeqCst);
        use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND;
        let kind = args
            .and_then(|a| {
                let mut raw = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                // SAFETY: COM query on the event args on the UI thread.
                unsafe { a.ProcessFailedKind(&mut raw).ok()? };
                Some(map_process_failed_kind(raw))
            })
            .unwrap_or(ducking::WebViewFailureKind::Unknown);
        let _ = proxy_failed.send_event(UserEvent::WebViewProcessFailed { page, kind });
        Ok(())
    }));
    // A server page's main document: its HTTP status (RC9 audit 5). The
    // launcher is built in and never judged.
    let completed = (page != servers::LAUNCHER).then(|| {
        NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            use webview2_com::Microsoft::Web::WebView2::Win32::{
                COREWEBVIEW2_WEB_ERROR_STATUS, ICoreWebView2NavigationCompletedEventArgs2,
            };
            use windows::core::Interface;
            let Some(args) = args else { return Ok(()) };
            let mut success = windows::core::BOOL::default();
            let mut web_error = COREWEBVIEW2_WEB_ERROR_STATUS::default();
            let mut status = None;
            // SAFETY: COM queries on the event's own arguments, on the UI thread.
            unsafe {
                args.IsSuccess(&mut success)?;
                args.WebErrorStatus(&mut web_error)?;
                if let Ok(args2) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                    let mut code = 0i32;
                    if args2.HttpStatusCode(&mut code).is_ok() {
                        status = u16::try_from(code).ok();
                    }
                }
            }
            let _ = proxy.send_event(UserEvent::MainDocumentLoaded {
                page,
                status,
                success: success.as_bool(),
                web_error: web_error.0,
            });
            Ok(())
        }))
    });
    let mut token = 0i64;
    let mut browser_pid = 0u32;
    // SAFETY: registering handlers on wry's live controller and core webview
    // (they live as long as the webview; the tokens are not needed), and a
    // query of its browser process id.
    let mut system_text_menu = false;
    unsafe {
        if webview.webview().BrowserProcessId(&mut browser_pid).is_ok() {
            BROWSER_PID.store(browser_pid, std::sync::atomic::Ordering::SeqCst);
        }
        // Pinch zoom stays off (W198); keyboard + Ctrl+wheel stay on.
        if let Ok(settings) = webview.webview().Settings()
            && let Ok(settings5) = settings.cast::<ICoreWebView2Settings5>()
        {
            let _ = settings5.SetIsPinchZoomEnabled(false);
        }
        let _ = webview.controller().add_AcceleratorKeyPressed(&keys, &mut token);
        let _ = webview.controller().add_ZoomFactorChanged(&zoom_changed, &mut token);
        // N1b I9: advertise `systemTextMenu = true` ONLY when `ContextMenuRequested`
        // AND its document-init flag script both actually succeed. In every
        // failure case, disable WebView2's default context menu so the page
        // keeps its own text menu and WebView2's page menu never leaks.
        let mut cm_token = 0i64;
        if let Ok(wv11) = webview.webview().cast::<ICoreWebView2_11>()
            && wv11.add_ContextMenuRequested(&context_menu, &mut cm_token).is_ok()
        {
            let flag_script = windows::core::w!(
                "if (window.__noiseDesktop) window.__noiseDesktop.systemTextMenu = true;"
            );
            if webview
                .webview()
                .AddScriptToExecuteOnDocumentCreated(flag_script, None)
                .is_ok()
            {
                system_text_menu = true;
            } else {
                let _ = wv11.remove_ContextMenuRequested(cm_token);
                log::line(
                    "webview",
                    "AddScriptToExecuteOnDocumentCreated failed for systemTextMenu; disabling default context menus",
                );
            }
        } else {
            log::line(
                "webview",
                "ContextMenuRequested unavailable or registration failed; disabling default context menus",
            );
        }
        if !system_text_menu && let Ok(settings) = webview.webview().Settings() {
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
        }
        let _ = webview.webview().add_ContainsFullScreenElementChanged(&fullscreen, &mut token);
        let _ = webview.webview().add_ProcessFailed(&process_failed, &mut token);
        let _ = webview.webview().add_PermissionRequested(&permission, &mut token);
        if let Some(completed) = &completed {
            let _ = webview.webview().add_NavigationCompleted(completed, &mut token);
        }
    }
    system_text_menu
}

/// Open the system menu for Alt+Space, if Noise is still the shown,
/// foreground window now that the request is handled.
fn open_system_menu(window: &Window) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, PostMessageW, SC_KEYMENU, WM_SYSCOMMAND,
    };
    let hwnd = native_hwnd(window.hwnd());
    // SAFETY: a query and a posted message to our own top-level window.
    unsafe {
        let (visible, iconic) = native_visibility(window);
        if GetForegroundWindow() != hwnd || !visible || iconic {
            return;
        }
        let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_KEYMENU as usize), LPARAM(0x20));
    }
}

fn open_external_url(url: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// The registered window message a second launch broadcasts so the running
/// instance shows itself (with the same test-instance suffix as the lock).
fn show_message() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
    let name = format!("NoiseDesktopShow_v1{}", instance_suffix());
    let name = windows::core::HSTRING::from(name);
    // SAFETY: a plain registration with a NUL-terminated name.
    unsafe { RegisterWindowMessageW(windows::core::PCWSTR(name.as_ptr())) }
}

/// Debug builds only: NOISE_DESKTOP_INSTANCE names a separate lock and show
/// message, so a test copy can run next to an installed Noise (with its own
/// LOCALAPPDATA).
fn instance_suffix() -> String {
    #[cfg(debug_assertions)]
    if let Some(s) = std::env::var("NOISE_DESKTOP_INSTANCE").ok().filter(|s| !s.is_empty()) {
        return format!("_{s}");
    }
    String::new()
}

/// The window property that marks the Noise window for a second launch
/// (same test-instance suffix as the lock).
fn window_marker() -> windows::core::HSTRING {
    windows::core::HSTRING::from(format!("NoiseDesktopWindow_v1{}", instance_suffix()))
}

thread_local! {
    static WINDOW_HOOK: std::cell::RefCell<Option<(u32, EventLoopProxy<UserEvent>)>> =
        const { std::cell::RefCell::new(None) };
}

const WINDOW_HOOK_ID: usize = 0x4e53_484f;
/// `WM_COPYDATA` tag identifying a URL handed off by a second Noise launch (C19).
const COPYDATA_OPEN_URL: usize = 0x4E53_5552;
/// Explicit `LRESULT` returned by the primary Noise window when `WM_COPYDATA`
/// verified the sender process and accepted the URL (N1b I6).
const COPYDATA_ACCEPTED: isize = 0x4E53_4F4B;

fn copydata_accepted(sent: isize, result: usize) -> bool {
    sent != 0 && result == COPYDATA_ACCEPTED as usize
}

/// N1b I5: remove any `pending-launch-url*.txt` left on disk by an earlier
/// build so invites never persist in plaintext files.
fn cleanup_stale_pending_launch_files(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with("pending-launch-url") && name.ends_with(".txt") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Subclass the top-level window (tao exposes neither registered messages
/// nor WM_DISPLAYCHANGE): the show message from a second launch becomes
/// `TrayShow`, WM_COPYDATA with `COPYDATA_OPEN_URL` becomes
/// `ExternalLaunchUrl`, and WM_DISPLAYCHANGE becomes `DisplayChanged`. The
/// window is marked with a property so a second launch can find it (and grant
/// the foreground to its process only). Torn down on WM_NCDESTROY.
fn install_window_hook(hwnd: isize, proxy: EventLoopProxy<UserEvent>) -> bool {
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        ChangeWindowMessageFilterEx, MSGFLT_ALLOW, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
        PBT_APMSUSPEND, RemovePropW, SetPropW, WM_COPYDATA, WM_DISPLAYCHANGE, WM_DPICHANGED,
        WM_ENTERMENULOOP, WM_ENTERSIZEMOVE, WM_EXITMENULOOP, WM_EXITSIZEMOVE, WM_NCDESTROY,
        WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    };

    unsafe extern "system" fn hook(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            WINDOW_HOOK.with(|h| h.borrow_mut().take());
            // SAFETY: our subclass, WTS notification and property on the
            // window being destroyed, on its thread.
            unsafe {
                let _ = WTSUnRegisterSessionNotification(hwnd);
                let marker = window_marker();
                let _ = RemovePropW(hwnd, windows::core::PCWSTR(marker.as_ptr()));
                let _ = RemoveWindowSubclass(hwnd, Some(hook), WINDOW_HOOK_ID);
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
        }
        // F-16: tao applies the DPI change first, then the window is fitted
        // to its new monitor.
        match msg {
            // The liveness check pauses in size/move and menu loops (F-04).
            WM_ENTERSIZEMOVE => {
                watchdog::modal_loop(true);
                placement::move_started();
            }
            WM_EXITSIZEMOVE => {
                watchdog::modal_loop(false);
                placement::move_ended(hwnd);
            }
            WM_ENTERMENULOOP => watchdog::modal_loop(true),
            WM_EXITMENULOOP => watchdog::modal_loop(false),
            WM_DPICHANGED => {
                // SAFETY: the default handling first (tao's), then our fit.
                let handled = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
                placement::dpi_changed(hwnd);
                WINDOW_HOOK.with(|h| {
                    if let Some((_, proxy)) = h.borrow().as_ref() {
                        let _ = proxy.send_event(UserEvent::TaskbarChanged);
                    }
                });
                return handled;
            }
            _ => {}
        }
        if msg == WM_COPYDATA && lparam.0 != 0 {
            use windows::Win32::UI::WindowsAndMessaging::IsWindow;
            // The supplied HWND must belong to a process at our path. This
            // filters accidental senders, it cannot authenticate WM_COPYDATA.
            let sender_hwnd = HWND(wparam.0 as *mut core::ffi::c_void);
            let trusted_sender = !sender_hwnd.is_invalid()
                && unsafe { IsWindow(Some(sender_hwnd)).as_bool() }
                && window_pid(sender_hwnd).is_some_and(same_noise_process);
            if !trusted_sender {
                return LRESULT(0);
            }
            // SAFETY: lparam points to a valid COPYDATASTRUCT for the duration
            // of WM_COPYDATA. Validate tag, size, UTF-8 and URL before accepting.
            let url = unsafe {
                let cds = &*(lparam.0 as *const COPYDATASTRUCT);
                if cds.dwData == COPYDATA_OPEN_URL
                    && !cds.lpData.is_null()
                    && (1..=2048).contains(&cds.cbData)
                {
                    let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                    std::str::from_utf8(bytes)
                        .ok()
                        .and_then(|raw| normalize_server_url(raw).map(|(clean, _)| clean))
                } else {
                    None
                }
            };
            if let Some(url) = url {
                let proxy = WINDOW_HOOK.with(|h| h.borrow().as_ref().map(|(_, p)| p.clone()));
                if let Some(proxy) = proxy
                    && proxy.send_event(UserEvent::ExternalLaunchUrl(url)).is_ok()
                {
                    return LRESULT(COPYDATA_ACCEPTED);
                }
            }
            return LRESULT(0);
        }
        let event = WINDOW_HOOK.with(|h| {
            let h = h.borrow();
            let (show, proxy) = h.as_ref()?;
            let event = if msg == *show && *show != 0 {
                UserEvent::TrayShow
            } else if taskbar::button_created(msg) {
                UserEvent::TaskbarChanged
            } else if msg == WM_DISPLAYCHANGE {
                UserEvent::DisplayChanged
            } else if msg == WM_POWERBROADCAST {
                let power = match wparam.0 as u32 {
                    PBT_APMSUSPEND => Some(lifecycle::PowerEvent::Suspend),
                    PBT_APMRESUMEAUTOMATIC => Some(lifecycle::PowerEvent::ResumeAutomatic),
                    PBT_APMRESUMESUSPEND => Some(lifecycle::PowerEvent::ResumeSuspend),
                    _ => None,
                };
                UserEvent::PowerEvent(power?)
            } else if msg == WM_WTSSESSION_CHANGE {
                let locked = match wparam.0 as u32 {
                    WTS_SESSION_LOCK => Some(true),
                    WTS_SESSION_UNLOCK => Some(false),
                    _ => None,
                };
                UserEvent::SessionChange { locked: locked? }
            } else {
                return None;
            };
            Some((event, proxy.clone()))
        });
        match event {
            Some((UserEvent::TrayShow, proxy)) => {
                let _ = proxy.send_event(UserEvent::TrayShow);
                LRESULT(0)
            }
            Some((event, proxy)) => {
                let _ = proxy.send_event(event);
                // SAFETY: the default handling for a message we only observe.
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            // SAFETY: as above.
            None => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
        }
    }

    let show = show_message();
    let hwnd = native_hwnd(hwnd);
    WINDOW_HOOK.with(|h| *h.borrow_mut() = Some((show, proxy)));
    // SAFETY: our own top-level window, on its thread; the subclass and
    // the property are removed on WM_NCDESTROY.
    let mut wts_registered = false;
    unsafe {
        if show != 0 {
            let _ = ChangeWindowMessageFilterEx(hwnd, show, MSGFLT_ALLOW, None);
        }
        if SetWindowSubclass(hwnd, Some(hook), WINDOW_HOOK_ID, 0).as_bool() {
            let marker = window_marker();
            let _ = SetPropW(hwnd, windows::core::PCWSTR(marker.as_ptr()), Some(HANDLE(std::ptr::without_provenance_mut(1))));
            if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_ok() {
                wts_registered = true;
            } else {
                log::line("lifecycle", "WTSRegisterSessionNotification failed; will retry");
            }
        }
    }
    wts_registered
}

fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    unsafe {
        let name = windows::core::HSTRING::from(format!(
            "Local\\NoiseDesktopSingleInstance_v1{}",
            instance_suffix()
        ));
        let handle = CreateMutexW(None, false, windows::core::PCWSTR(name.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

/// A show request left for the running instance by a launch that could not
/// find its window (it was still starting): a named auto-reset event, with
/// the same test-instance suffix as the lock.
struct ShowPending(windows::Win32::Foundation::HANDLE);

impl ShowPending {
    fn open() -> Option<Self> {
        use windows::Win32::System::Threading::CreateEventW;
        let name = windows::core::HSTRING::from(format!(
            "Local\\NoiseDesktopShowPending_v1{}",
            instance_suffix()
        ));
        // SAFETY: creates or opens a named auto-reset event, not signalled.
        unsafe { CreateEventW(None, false, false, windows::core::PCWSTR(name.as_ptr())).ok().map(Self) }
    }

    fn set(&self) {
        // SAFETY: our own event handle.
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(self.0);
        }
    }

    /// Whether a request was left (and clear it).
    fn take(&self) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: a zero-timeout wait on our own event handle.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for ShowPending {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Hidden message-only window created briefly by a second Noise launch so
/// `WM_COPYDATA` passes a real sender `HWND` whose process identity the
/// primary instance can verify (N1b I6). Never visible and never takes focus.
struct MessageOnlyHwnd(windows::Win32::Foundation::HWND);

impl MessageOnlyHwnd {
    fn create() -> Option<Self> {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::{PCWSTR, w};
        // SAFETY: creating a message-only static window owned by this thread.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .ok()
            .map(Self)
        }
    }
}

impl Drop for MessageOnlyHwnd {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        // SAFETY: destroying our own message-only window on its owning thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// Ask the running instance to show itself (and deliver `url` via `WM_COPYDATA`
/// only, waiting up to 15 s for its window to accept). Never writes URLs or
/// invites to disk (N1b I5 + I6): if delivery fails after 15 s, raises the
/// first window and drops the address.
fn focus_existing_window(pending: Option<&ShowPending>, url: Option<&str>) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, PostMessageW};
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(15);
    let show = show_message();
    let url = url.map(str::to_owned);
    let (done, delivered) = std::sync::mpsc::channel();
    // Bound enumeration and peer queries too. This is the outgoing second
    // process, which exits as soon as the handoff or its budget ends.
    std::thread::spawn(move || {
        let sender = url.as_ref().and_then(|_| MessageOnlyHwnd::create());
        while Instant::now() < deadline {
            let marked = noise_windows();
            if !marked.is_empty() {
                let accepted = match &url {
                    Some(url) => sender.as_ref().is_some_and(|sender| {
                        send_url_copydata(&marked, sender.0, url, deadline)
                    }),
                    None => {
                        post_show(show, &marked);
                        true
                    }
                };
                if accepted {
                    let _ = done.send(());
                    return;
                }
            }
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(100)));
        }
    });
    if delivered.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok() {
        return;
    }
    // A racing primary either consumes the event at startup or receives Show.
    // The fallback never carries a URL or waits for another process.
    if let Some(pending) = pending {
        pending.set();
    }
    if show != 0 {
        // SAFETY: registered, data-free message to top-level windows.
        unsafe { let _ = PostMessageW(Some(HWND_BROADCAST), show, WPARAM(0), LPARAM(0)); }
    }
}

fn handoff_timeout_ms(deadline: std::time::Instant, now: std::time::Instant) -> Option<u32> {
    let ms = deadline.saturating_duration_since(now).as_millis().min(2000) as u32;
    (ms > 0).then_some(ms)
}

/// Deliver `url` to a verified primary Noise window via `WM_COPYDATA`.
/// Returns `true` ONLY when a window running the same Noise executable
/// explicitly answers `COPYDATA_ACCEPTED` (N1b I6).
fn send_url_copydata(
    windows: &[windows::Win32::Foundation::HWND],
    sender_hwnd: windows::Win32::Foundation::HWND,
    url: &str,
    deadline: std::time::Instant,
) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA,
    };
    let bytes = url.as_bytes();
    if bytes.is_empty() || bytes.len() > 2048 {
        return false;
    }
    for &hwnd in windows {
        if std::time::Instant::now() >= deadline {
            break;
        }
        // SAFETY: check the peer's executable path before transferring the URL.
        unsafe {
            let Some(pid) = window_pid(hwnd).filter(|&p| same_noise_process(p)) else {
                continue;
            };
            let _ = AllowSetForegroundWindow(pid);
            let cds = COPYDATASTRUCT {
                dwData: COPYDATA_OPEN_URL,
                cbData: bytes.len() as u32,
                lpData: bytes.as_ptr() as *mut core::ffi::c_void,
            };
            let mut result = 0usize;
            let Some(timeout) = handoff_timeout_ms(deadline, std::time::Instant::now()) else {
                break;
            };
            let sent = SendMessageTimeoutW(
                hwnd,
                WM_COPYDATA,
                WPARAM(sender_hwnd.0 as usize),
                LPARAM(&cds as *const COPYDATASTRUCT as isize),
                SMTO_ABORTIFHUNG,
                timeout,
                Some(&mut result),
            );
            if copydata_accepted(sent.0, result) {
                return true;
            }
        }
    }
    false
}

/// Post the show message to marked Noise windows, granting the foreground only
/// to processes running this same executable.
fn post_show(show: u32, windows: &[windows::Win32::Foundation::HWND]) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, PostMessageW};
    if show == 0 {
        return;
    }
    for &hwnd in windows {
        // SAFETY: a grant to one process and a message only Noise windows know.
        unsafe {
            if let Some(pid) = window_pid(hwnd).filter(|&p| same_noise_process(p)) {
                let _ = AllowSetForegroundWindow(pid);
            }
            let _ = PostMessageW(Some(hwnd), show, WPARAM(0), LPARAM(0));
        }
    }
}

/// The top-level windows carrying the current marker.
fn noise_windows() -> Vec<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetPropW};
    struct Search {
        marker: windows::core::HSTRING,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: `data` is the `Search` below, alive for the enumeration.
        unsafe {
            let search = &mut *(data.0 as *mut Search);
            if !GetPropW(hwnd, windows::core::PCWSTR(search.marker.as_ptr())).is_invalid() {
                search.found.push(hwnd);
            }
        }
        true.into()
    }
    let mut search = Search {
        marker: window_marker(),
        found: Vec::new(),
    };
    // SAFETY: the callback runs synchronously, before `search` goes away.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

fn window_pid(hwnd: windows::Win32::Foundation::HWND) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    // SAFETY: a query into a stack out-param.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Filter by process image path only. Reopening the file would identify
/// whatever an updater last put there, and introduces disk IO in the hook.
fn same_noise_process(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: the pseudo-handle needs no closing; the other handle is
    // closed before returning.
    unsafe {
        let Some(own) = process_image_path(GetCurrentProcess()) else {
            return false;
        };
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let other = process_image_path(process);
        let _ = CloseHandle(process);
        other.is_some_and(|other| same_win32_path(&own, &other))
    }
}

fn same_win32_path(a: &[u16], b: &[u16]) -> bool {
    !a.is_empty()
        && a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(&x, &y)| x == y || (x < 128 && y < 128 && (x as u8).eq_ignore_ascii_case(&(y as u8))))
}

/// The full Win32 executable path of a process.
///
/// # Safety
/// `process` must be a valid handle with query access.
unsafe fn process_image_path(process: windows::Win32::Foundation::HANDLE) -> Option<Vec<u16>> {
    use windows::Win32::System::Threading::{PROCESS_NAME_WIN32, QueryFullProcessImageNameW};
    // Long paths included; the UTF-16 path is used as it is.
    let mut path = vec![0u16; 32_768];
    let mut len = (path.len() - 1) as u32;
    // SAFETY: the UTF-16 buffer has room for the requested length.
    unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(path.as_mut_ptr()), &mut len)
            .ok()?;
        path.truncate(len as usize);
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_share_probe_callback_cancels_reload_or_times_out_if_the_page_hangs() {
        use lifecycle::{BrowserShareEnforcement as Action, BrowserShareGuard};
        use std::{sync::mpsc, time::{Duration, Instant}};

        // Skip the initial 5 + 3 seconds. From the renderer query onwards
        // use the actual callback, event delivery and deadline clock.
        for reply in [Some("false"), Some("true"), None] {
            let mut guard = BrowserShareGuard::default();
            let query = Instant::now();
            let retry = query - lifecycle::BROWSER_SHARE_CHECK_AFTER;
            guard.arm(7, 42, retry - lifecycle::BROWSER_SHARE_RETRY_AFTER);
            guard.enforce(retry, |_, _| true, |action| {
                assert!(matches!(action, Action::AskAgain { page: 7, .. }));
                true
            });
            let (post, events) = mpsc::channel();
            let mut callback = None;
            let tx = post.clone();
            guard.enforce(query, |_, _| true, |action| {
                let Action::Check(check) = action else { panic!("premature reload") };
                let tx = tx.clone();
                callback = Some(browser_share_callback(check, move |event| tx.send(event).unwrap()));
                true
            });
            let callback = callback.expect("renderer query");
            let due = guard.next_deadline().unwrap();
            assert_eq!(due - query, Duration::from_secs(1));
            if let Some(result) = reply {
                callback(result.into());
                let UserEvent::BrowserShareChecked { check, sending } = events.try_recv().unwrap() else {
                    panic!("expected renderer result")
                };
                guard.renderer_answer(check, sending, Instant::now());
            } else {
                // Leave the callback outstanding. No IPC and no renderer answer.
                assert!(matches!(
                    events.recv_timeout(due.saturating_duration_since(Instant::now())),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ));
                drop(callback);
            }

            // Even when the latest ordinary IPC is still in transit, an
            // independent compliant answer must have cancelled the reload.
            let now = Instant::now();
            guard.queue_due(now, || post.send(UserEvent::CheckBrowserShares).is_ok());
            let mut reloads = 0;
            if let Ok(UserEvent::CheckBrowserShares) = events.try_recv() {
                guard.enforce(now, |_, _| true, |action| {
                    assert!(matches!(action, Action::Reload { page: 7, doc_gen: 42 }));
                    reloads += 1;
                    true
                });
            }
            assert_eq!(reloads, usize::from(reply != Some("false")));
            assert_eq!(guard.next_deadline(), None);
        }
    }

    #[test]
    fn removing_another_server_requires_local_approval() {
        let a = "https://a.example";
        let b = "https://b.example";
        let launcher = "http://noise.localhost";
        let no_prompt = |_: &str, _: &str| panic!("unexpected confirmation");
        assert!(allow_server_removal(false, a, a, Some(a), "https://a.example:443/client/", no_prompt));
        assert!(allow_server_removal(true, launcher, launcher, Some(launcher), b, no_prompt));
        assert!(!allow_server_removal(false, a, a, Some(a), b, |_, _| false));
        assert!(allow_server_removal(false, a, a, Some(a), b, |from, to| from == a && to == b));
        assert!(!allow_server_removal(false, a, a, Some(b), b, no_prompt));
        assert!(!allow_server_removal(false, launcher, launcher, Some(launcher), b, no_prompt));
        assert!(!allow_server_removal(false, a, a, Some(a), "invalid", no_prompt));
    }

    #[test]
    fn permissions_granted_to_the_page() {
        for kind in [PermissionKind::Notifications, PermissionKind::Autoplay] {
            assert!(matches!(desktop_permission(kind), PermissionResponse::Allow), "{kind:?}");
        }
        for kind in [PermissionKind::Microphone, PermissionKind::ClipboardRead, PermissionKind::Camera, PermissionKind::Geolocation, PermissionKind::FileSystemAccess, PermissionKind::Other] {
            assert!(matches!(desktop_permission(kind), PermissionResponse::Default), "{kind:?}");
        }
    }

    /// Whole-repository review, isolation: app-wide commands need the page
    /// the person is looking at; background work goes on.
    #[test]
    fn app_wide_commands_need_the_shown_page() {
        use PageAccess::*;
        for cmd in [
            "setPrefs",
            "openLauncher",
            "openServer",
            "checkUpdates",
            "reachabilityProbe",
            "capturePttKey",
            "captureHotkey",
        ] {
            assert_eq!(page_access(cmd), Shown, "{cmd}");
        }
        // Key capture keeps its own "Focus Noise" answer (`begin_capture`).
        assert!(page_may(page_access("capturePttKey"), true, false, false));
        for cmd in ["openExternal", "resetSitePermissions"] {
            assert_eq!(page_access(cmd), ShownInFront, "{cmd}");
        }
        assert_eq!(page_access("pttKeyState"), ShownOrVoice);
        // Calls, unread counts, notifications, sessions and the commands with
        // their own checks stay open to background pages here.
        for cmd in [
            "reportVoiceState",
            "reportUnread",
            "notify",
            "saveSession",
            "cacheOfflineClient",
            "loadSession",
            "discardExpiredSession",
            "getState",
            "setRemoteSpeech",
            "captionStyle",
            "cancelCapturePttKey",
            "removeServer",
            "prepareUpdate",
            "voiceKey",
        ] {
            assert_eq!(page_access(cmd), Any, "{cmd}");
        }
        // (shown, in front, voice)
        assert!(page_may(Any, false, false, false));
        assert!(
            !page_may(Shown, false, true, true),
            "a hidden page in a call cannot change settings"
        );
        assert!(
            page_may(Shown, true, false, false),
            "a settings change survives switching windows"
        );
        assert!(
            !page_may(ShownInFront, true, false, false),
            "links open only from a window in front"
        );
        assert!(page_may(ShownInFront, true, true, false));
        assert!(
            page_may(ShownOrVoice, false, false, true),
            "the call's page reads its push-to-talk key"
        );
        assert!(!page_may(ShownOrVoice, false, true, false));
    }

    #[test]
    fn a_server_rail_cannot_rename_servers_or_read_when_they_were_used() {
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server("https://a.example/client/".into(), Some("Alpha".into()));
        cfg.upsert_server("https://b.example/client/".into(), Some("Bravo".into()));
        let b = "https://b.example/client/";
        // The launcher names a server; a server's rail keeps the saved name.
        assert_eq!(
            open_server_name(&cfg, true, b, Some(" Renamed ".into()), "b.example".into()),
            "Renamed"
        );
        assert_eq!(
            open_server_name(&cfg, true, b, None, "b.example".into()),
            "b.example"
        );
        assert_eq!(
            open_server_name(&cfg, false, b, Some("Evil".into()), "b.example".into()),
            "Bravo"
        );
        assert_eq!(
            open_server_name(
                &cfg,
                false,
                "https://b.example/client/#pin.inv",
                None,
                "b.example".into()
            ),
            "Bravo"
        );
        assert_eq!(
            open_server_name(
                &cfg,
                false,
                "https://a.example/",
                Some("Mine".into()),
                "a.example".into()
            ),
            "Alpha"
        );
        assert_eq!(
            open_server_name(
                &cfg,
                false,
                "https://new.example/",
                Some("X".into()),
                "new.example".into()
            ),
            "new.example"
        );
        // Server pages get URLs and names only; the launcher gets it all.
        let page = servers_for_page(&cfg, "https://a.example/client/");
        assert_eq!(page.as_array().unwrap().len(), 2);
        for s in page.as_array().unwrap() {
            let mut keys: Vec<_> = s.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["name", "url"], "{s}");
        }
        assert!(!page.to_string().contains("lastUsed"));
        assert!(servers_for_page(&cfg, LAUNCHER_URL)[0]["lastUsed"].is_u64());
    }

    /// Neon review: the permission reset answers once, after both of
    /// WebView2's resets, and fails if either did.
    #[test]
    fn a_permission_reset_answers_after_every_step() {
        let mut c = Countdown::new(2);
        assert_eq!(c.finish(true), None);
        assert_eq!(c.finish(true), Some(true));
        assert_eq!(c.finish(true), None, "answered once");
        let mut c = Countdown::new(2);
        assert_eq!(c.finish(false), None);
        assert_eq!(c.finish(true), Some(false));
    }

    /// Whole-repository review, isolation: WebView2's microphone and
    /// clipboard prompts, and new windows, follow the page in front; the
    /// call's page keeps its microphone in the background, a dropped call
    /// may come back, and a join just before a switch still connects.
    #[test]
    fn background_pages_are_denied_once_and_calls_keep_their_microphone() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut fg = Foreground::new();
        fg.update(1, None, None, t0);
        assert_eq!(
            fg.permission(1, true, false, t0),
            PermissionGate::Ask,
            "first join on the shown page"
        );
        assert_eq!(
            fg.permission(1, false, true, t0),
            PermissionGate::Ask,
            "Paste in the shown page"
        );
        assert_eq!(
            fg.permission(1, false, false, t0),
            PermissionGate::DenyOnce,
            "clipboard with Noise behind"
        );
        assert!(
            fg.page_in_front(1, true) && !fg.page_in_front(1, false) && !fg.page_in_front(2, true)
        );
        // Join on 1, then switch to 2 at once: 1 connects in the background.
        let t1 = t0 + Duration::from_secs(1);
        fg.update(2, None, None, t1);
        assert!(fg.may_take_voice(1, t1 + Duration::from_secs(5)));
        assert_eq!(fg.permission(1, true, true, t1), PermissionGate::Ask);
        assert_eq!(
            fg.permission(1, false, true, t1),
            PermissionGate::DenyOnce,
            "no clipboard from a hidden page"
        );
        let late = t1 + HIDDEN_GRACE + Duration::from_secs(1);
        assert!(!fg.may_take_voice(1, late));
        assert_eq!(fg.permission(1, true, true, late), PermissionGate::DenyOnce);
        assert_eq!(
            fg.permission(3, true, true, t1),
            PermissionGate::DenyOnce,
            "a background server never asks"
        );
        // 1 holds voice: its microphone survives being hidden (rejoin, device change).
        fg.update(2, Some(1), None, late);
        assert_eq!(fg.permission(1, true, false, late), PermissionGate::Ask);
        assert!(!fg.may_take_voice(3, late));
        // Its call drops: it may come back for a while, unless another takes voice.
        let t2 = late + Duration::from_secs(1);
        fg.update(2, None, Some(1), t2);
        fg.update(2, None, Some(1), t2 + Duration::from_secs(30));
        assert!(
            fg.may_take_voice(1, t2 + Duration::from_secs(60)),
            "the drop time is kept"
        );
        assert_eq!(
            fg.permission(1, true, false, t2 + Duration::from_secs(60)),
            PermissionGate::Ask
        );
        assert!(!fg.may_take_voice(1, t2 + REJOIN_GRACE + Duration::from_secs(1)));
        assert!(!fg.may_take_voice(3, t2));
        fg.update(2, Some(2), None, t2);
        assert!(!fg.may_rejoin(1, t2));
        // Notifications and autoplay never reach this gate (wry allows them).
        assert!(matches!(
            desktop_permission(PermissionKind::Notifications),
            PermissionResponse::Allow
        ));
    }

    /// P8-M: each page stays on its own server; another server opens in its
    /// own page, which only trusts its own origin.
    #[test]
    fn a_page_stays_on_its_own_server() {
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server("https://a.example/client/".into(), Some("Alpha".into()));
        cfg.upsert_server("https://b.example/client/".into(), None);
        let a = "https://a.example/client/";
        assert!(page_may_navigate(&cfg, a, "https://a.example/client/#pin.inv"));
        assert!(page_may_navigate(&cfg, a, "https://a.example/invite/x"));
        assert!(page_may_navigate(&cfg, a, "about:blank"));
        assert!(page_may_navigate(&cfg, a, "blob:https://a.example/uuid"));
        assert!(!page_may_navigate(&cfg, a, "https://b.example/client/"), "B opens in its own page");
        assert!(!page_may_navigate(&cfg, a, "blob:https://b.example/uuid"));
        assert!(!page_may_navigate(&cfg, a, "https://evil.example/"));
        assert!(page_may_navigate(&cfg, LAUNCHER_URL, LAUNCHER_URL));
        assert!(!page_may_navigate(&cfg, LAUNCHER_URL, a));
        // Each page trusts only the server it was opened for.
        assert!(cfg.is_active_trusted_origin(a, a));
        assert!(!cfg.is_active_trusted_origin("https://b.example/client/", a));
        // The voice-moved notice names the server.
        assert_eq!(server_name(&cfg, "https://a.example"), "Alpha");
        assert_eq!(server_name(&cfg, "https://b.example"), "b.example");
        assert_eq!(server_name(&cfg, "https://gone.example:8443"), "gone.example");
        assert!(BRIDGE_JS.contains("reportUnread:"));
        assert!(BROWSER_ARGS.contains("IntensiveWakeUpThrottling"));
    }

    #[test]
    fn overlay_position_defaults_off_persists_and_rejects_bad_patches() {
        let mut prefs = DesktopPrefs::default();
        assert_eq!(json!(prefs)["gameOverlay"], "off");
        apply_partial_prefs_ok(&mut prefs, &json!({"gameOverlay": "bottom-right"})).unwrap();
        let mut prefs: DesktopPrefs = serde_json::from_value(json!(prefs)).unwrap();
        assert_eq!(prefs.game_overlay, overlay::Corner::BottomRight);
        assert!(apply_partial_prefs_ok(&mut prefs, &json!({"gameOverlay": "middle"})).is_err());
        assert_eq!(prefs.game_overlay, overlay::Corner::BottomRight);
    }

    /// WP14 item 34: `setPrefs` rebinds global mute and deafen, reports the
    /// four values and their labels, and refuses a binding the app cannot
    /// use without changing anything.
    fn apply_partial_prefs_ok(prefs: &mut DesktopPrefs, patch: &Value) -> Result<(), String> {
        apply_partial_prefs(prefs, patch, Ok(()), true)
    }

    /// WP14 round 2 (blocker 7). A malformed value refuses the whole patch:
    /// no other field of it applies.
    #[test]
    fn a_malformed_pref_refuses_the_whole_patch() {
        let mut prefs = DesktopPrefs::default();
        let before = serde_json::to_value(&prefs).unwrap();
        for patch in [
            json!({"muteMods": "ctrl", "minimizeToTray": false}),
            json!({"muteVk": 1u64 << 40, "minimizeToTray": false}),
            json!({"deafenVk": -1, "minimizeToTray": false}),
            json!({"muteMods": null, "minimizeToTray": false}),
            json!({"minimizeToTray": "no"}),
            json!({"duckPercent": 33, "minimizeToTray": false}),
            json!({"duckPercent": "20", "minimizeToTray": false}),
            json!({"duckPercent": 20.5, "minimizeToTray": false}),
            json!({"duckPercent": -20, "minimizeToTray": false}),
            json!({"duckPercent": null, "minimizeToTray": false}),
            json!({"duckPercent": true, "minimizeToTray": false}),
            json!(["muteVk"]),
        ] {
            assert!(apply_partial_prefs(&mut prefs, &patch, Ok(()), true).is_err(), "{patch}");
            assert_eq!(serde_json::to_value(&prefs).unwrap(), before, "{patch} changed something");
        }
    }

    /// WP14 item 34 (blocker 1). Without the keyboard hook, native capture
    /// refuses at once with the hook's reason, starts no capture, and leaves
    /// any already-pending capture id untouched. With the hook installed, both
    /// capture modes start capture and replace a prior pending id.
    #[test]
    fn a_capture_without_the_keyboard_hook_is_refused() {
        hotkeys::cancel_capture_ptt();
        let cap = |id: u64| PendingCapture { id, doc_gen: 1, doc_token: Some("doc-1".into()) };
        let pending = Mutex::new(Some(cap(41)));
        let reason = "Couldn’t enable global keys. Restart Noise and try again.";

        for request in [
            CaptureRequest::Ptt,
            CaptureRequest::Hotkey { allow_modifiers: true },
            CaptureRequest::Hotkey { allow_modifiers: false },
        ] {
            // Unfocused window is refused before checking/arming the hook.
            assert!(begin_capture(&pending, cap(42), request, Ok(()), false).is_err());
            assert_eq!(hotkeys::capture_mode(), hotkeys::CAPTURE_NONE);
            assert_eq!(*pending.lock().unwrap(), Some(cap(41)));

            assert_eq!(
                begin_capture(&pending, cap(42), request, Err(reason.to_owned()), true),
                Err(reason.to_owned())
            );
            assert_eq!(hotkeys::capture_mode(), hotkeys::CAPTURE_NONE);
            assert_eq!(*pending.lock().unwrap(), Some(cap(41)));
        }

        assert_eq!(
            begin_capture(&pending, cap(42), CaptureRequest::Ptt, Ok(()), true),
            Ok(Some(cap(41)))
        );
        assert_eq!(hotkeys::capture_mode(), hotkeys::CAPTURE_PTT);
        assert_eq!(*pending.lock().unwrap(), Some(cap(42)));

        assert_eq!(
            begin_capture(&pending, cap(43), CaptureRequest::Hotkey { allow_modifiers: true }, Ok(()), true),
            Ok(Some(cap(42)))
        );
        assert_eq!(hotkeys::capture_mode(), hotkeys::CAPTURE_COMBO);
        assert_eq!(*pending.lock().unwrap(), Some(cap(43)));

        assert_eq!(
            begin_capture(&pending, cap(44), CaptureRequest::Hotkey { allow_modifiers: false }, Ok(()), true),
            Ok(Some(cap(43)))
        );
        assert_eq!(hotkeys::capture_mode(), hotkeys::CAPTURE_KEY);
        assert_eq!(*pending.lock().unwrap(), Some(cap(44)));

        hotkeys::cancel_capture_ptt();
        assert_eq!(hotkeys::capture_mode(), hotkeys::CAPTURE_NONE);

        let fresh = Mutex::new(None);
        assert_eq!(
            begin_capture(&fresh, cap(50), CaptureRequest::Hotkey { allow_modifiers: true }, Ok(()), true),
            Ok(None)
        );
        assert_eq!(hotkeys::capture_mode(), hotkeys::CAPTURE_COMBO);
        assert_eq!(*fresh.lock().unwrap(), Some(cap(50)));

        hotkeys::cancel_capture_ptt();
    }

    #[test]
    fn bridge_security_guards_open_server_external_url_update_check_and_prefs_queue() {
        // 1. Server pages may switch only to already-saved servers; only the
        //    launcher may enroll a new server origin.
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server("https://room-a.example/client/".into(), Some("Room A".into()));
        cfg.upsert_server("https://room-b.example/client/".into(), Some("Room B".into()));
        assert!(check_open_server_allowed(&cfg, "http://noise.localhost/", "https://new.example/client/").is_ok());
        assert!(check_open_server_allowed(&cfg, "https://room-a.example/client/", "https://room-b.example/client/").is_ok());
        assert!(check_open_server_allowed(&cfg, "https://room-a.example/client/", "https://attacker.example/client/").is_err());

        // 2. External URL validation rejects control chars, non-http(s), and oversized strings.
        assert_eq!(
            validate_external_url("https://github.com/jmpijll/noise/releases"),
            Some("https://github.com/jmpijll/noise/releases".to_owned())
        );
        for bad in [
            "",
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "https://example.com/\0evil",
            "https://example.com/\nheader",
            "https://",
            &format!("https://example.com/{}", "a".repeat(2050)),
        ] {
            assert_eq!(validate_external_url(bad), None, "must reject {bad:?}");
        }

        // 3. Only one concurrent update check may run, and drop releases the guard.
        {
            let _first = try_begin_update_check().expect("first update check must acquire");
            assert!(try_begin_update_check().is_none(), "concurrent check must be refused");
        }
        assert!(try_begin_update_check().is_some(), "released after guard drop");

        // 4. PrefsQueue bounds pending requests when a ducking apply is in flight.
        let mut queue = PrefsQueue::default();
        let mut cfg2 = DesktopConfig::default();
        // First request enters in_flight (duckPercent).
        let out0 = queue.enqueue_and_pump(
            1,
            1,
            None,
            json!({"duckPercent": 20}),
            &mut cfg2,
            &Ok(()),
            true,
            |_| Ok(()),
            |_, _, _| {},
        );
        assert!(out0.is_empty());
        for i in 0..MAX_QUEUED_PREFS {
            let out = queue.enqueue_and_pump(
                10 + i as u64,
                1,
                None,
                json!({"minimizeToTray": false}),
                &mut cfg2,
                &Ok(()),
                true,
                |_| Ok(()),
                |_, _, _| {},
            );
            assert!(out.is_empty());
        }
        let overflow = queue.enqueue_and_pump(
            999,
            1,
            None,
            json!({"minimizeToTray": false}),
            &mut cfg2,
            &Ok(()),
            true,
            |_| Ok(()),
            |_, _, _| {},
        );
        assert!(matches!(overflow.as_slice(), [PrefsOutcome::Rejected { id: 999, .. }]));
    }

    /// WP14 round 2 (blocker 13). Without the keyboard hook, a rebind
    /// reports that the binding cannot activate, and nothing is saved;
    /// other prefs still apply.
    #[test]
    fn a_rebind_without_the_keyboard_hook_is_refused() {
        let mut prefs = DesktopPrefs::default();
        let before = serde_json::to_value(&prefs).unwrap();
        let failed = || Err("Couldn’t enable global keys. Restart Noise and try again.".to_owned());
        let refused = apply_partial_prefs(&mut prefs, &json!({"muteVk": 0x75, "muteMods": 4}), failed(), true);
        assert_eq!(refused, failed());
        assert_eq!(serde_json::to_value(&prefs).unwrap(), before);
        apply_partial_prefs(&mut prefs, &json!({"minimizeToTray": false}), failed(), true).unwrap();
        assert!(!prefs.minimize_to_tray);
    }

    #[test]
    fn set_prefs_rebinds_global_mute_and_deafen() {
        let mut prefs = DesktopPrefs::default();
        let reported = serde_json::to_value(&prefs).unwrap();
        assert_eq!(
            (reported["muteVk"].as_u64(), reported["muteMods"].as_u64(), reported["muteLabel"].as_str()),
            (Some(0x4D), Some(3), Some("Ctrl Shift M"))
        );
        assert_eq!(reported["deafenLabel"], "Ctrl Shift D");

        let alt = u64::from(hotkeys::MOD_ALT);
        apply_partial_prefs_ok(&mut prefs, &json!({"muteVk": 0x75, "muteMods": alt})).unwrap();
        let reported = serde_json::to_value(&prefs).unwrap();
        assert_eq!((reported["muteVk"].as_u64(), reported["muteLabel"].as_str()), (Some(0x75), Some("Alt F6")));
        assert_eq!(reported["deafenLabel"], "Ctrl Shift D", "deafen unchanged");

        let before = serde_json::to_value(&prefs).unwrap();
        let refused = apply_partial_prefs_ok(&mut prefs, &json!({"deafenVk": 0x75, "deafenMods": alt, "minimizeToTray": false}));
        assert_eq!(refused, Err("Alt F6 is already the global mute key.".to_owned()));
        assert_eq!(serde_json::to_value(&prefs).unwrap(), before, "a refused patch changes nothing");
        assert!(apply_partial_prefs_ok(&mut prefs, &json!({"deafenMods": 0})).is_err());

        // A saved config from before the change reads the defaults.
        let old: DesktopPrefs = serde_json::from_value(json!({"globalHotkeys": true, "pttVk": 0xA5})).unwrap();
        assert_eq!((old.mute_vk, old.mute_mods, old.deafen_vk), (0x4D, 3, 0x44));
        // Other prefs still apply alone.
        apply_partial_prefs_ok(&mut prefs, &json!({"minimizeToTray": false})).unwrap();
        assert!(!prefs.minimize_to_tray);
    }

    /// Review M1: what server A's page and the launcher learn of server B,
    /// opened by its invite link, holds none of the invite's fragment.
    #[test]
    fn other_pages_never_receive_an_invite_fragment() {
        let invite = "https://b.example.com/client/#0123abcd.secret-token~room";
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server(invite.to_owned(), None);
        let mut open = servers::Servers::default();
        open.open("https://a.example.com/client/");
        open.open(invite);
        open.open("https://b.example.com/client/#0123abcd.other-token");
        for page_url in ["https://a.example.com/client/", LAUNCHER_URL] {
            let state = state_json(&cfg, page_url, None, true, open.status()).to_string();
            assert!(!state.contains("token") && !state.contains("0123abcd"), "{state}");
            assert!(state.contains("https://b.example.com/client/"));
        }
        let event = json!({ "openServers": open.status() }).to_string();
        assert!(!event.contains('#'), "{event}");
    }

    #[test]
    fn normal_launch_never_removes_start_at_login() {
        assert!(!uninstall_requested(&[], || panic!("ordinary launch")));
        assert!(!uninstall_requested(&["--after-update".into()], || panic!("upgrade")));
        let mut cleaned = false;
        assert!(uninstall_requested(&[notify::UNREGISTER_ARG.into()], || cleaned = true));
        assert!(cleaned);
    }

    #[test]
    fn get_state_and_set_prefs_follow_ducking_contract_v2() {
        let mut cfg = DesktopConfig::default();
        // Default on first install is Off (0), and getState reports duckingAvailable + prefs.duckPercent.
        let open = servers::Servers::default().status();
        let initial = state_json(&cfg, "https://noise.example.com/client/", None, true, open.clone());
        assert_eq!(initial["startAtLogin"], json!(false));
        cfg.prefs.launch_on_startup = true;
        assert_eq!(state_json(&cfg, "https://noise.example.com/client/", None, true, open.clone())["startAtLogin"], json!(true));
        cfg.prefs.launch_on_startup = false;
        assert_eq!(initial["duckingAvailable"], json!(true));
        assert_eq!(initial["openServers"], json!([]));
        assert_eq!(initial["prefs"]["duckPercent"], json!(0));
        assert!(BRIDGE_JS.contains("setRemoteSpeech:"));

        // Valid percentages (20, 50, 0) validate, persist, commit, and reflect in getState().
        for pct in [20u8, 50, 0, 50] {
            let committed = commit_prefs_patch(
                &mut cfg,
                &json!({"duckPercent": pct}),
                Ok(()),
                true,
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(committed.duck_percent, pct);
            assert_eq!(serde_json::to_value(&committed).unwrap()["duckPercent"], json!(pct));
            let state = state_json(&cfg, "https://noise.example.com/client/", None, true, open.clone());
            assert_eq!(state["prefs"]["duckPercent"], json!(pct));
        }

        // Invalid value is refused and changes nothing (not even sibling fields).
        let before = serde_json::to_value(&cfg.prefs).unwrap();
        let refused = commit_prefs_patch(
            &mut cfg,
            &json!({"duckPercent": 33, "minimizeToTray": false}),
            Ok(()),
            true,
            |_| panic!("save must not be called on invalid duckPercent"),
        );
        assert_eq!(refused.unwrap_err(), "duckPercent must be 0, 20 or 50.");
        assert_eq!(serde_json::to_value(&cfg.prefs).unwrap(), before);

        // Save failure rolls back without mutating live prefs.
        let save_err = commit_prefs_patch(
            &mut cfg,
            &json!({"duckPercent": 20}),
            Ok(()),
            true,
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "disk full")),
        );
        assert!(save_err.is_err());
        assert_eq!(cfg.prefs.duck_percent, 50);

        // When duckingAvailable is false, duckPercent writes are refused without changing state,
        // while unrelated prefs still apply.
        let unavailable_state = state_json(&cfg, "https://noise.example.com/client/", None, false, open);
        assert_eq!(unavailable_state["duckingAvailable"], json!(false));
        let refused_unavail = commit_prefs_patch(
            &mut cfg,
            &json!({"duckPercent": 20, "minimizeToTray": false}),
            Ok(()),
            false,
            |_| panic!("save must not be called when duckingAvailable is false"),
        );
        assert!(refused_unavail.is_err());
        assert_eq!(cfg.prefs.duck_percent, 50);
        assert!(cfg.prefs.minimize_to_tray);
        commit_prefs_patch(
            &mut cfg,
            &json!({"minimizeToTray": false}),
            Ok(()),
            false,
            |_| Ok(()),
        )
        .unwrap();
        assert!(!cfg.prefs.minimize_to_tray);

        // setRemoteSpeech payload parsing matches `active === true`.
        assert!(parse_remote_speech(&json!({"active": true})));
        assert!(parse_remote_speech(&json!(true)));
        assert!(!parse_remote_speech(&json!({"active": false})));
        assert!(!parse_remote_speech(&json!({"active": 1})));
        assert!(!parse_remote_speech(&json!({})));
    }

    /// The shell's duck dispatch: apply on `worker`, then ack `(id, doc, result)`.
    fn duck_on<'a>(
        worker: &'a ducking::DuckingWorkerHandle<()>,
        ack: &'a std::sync::mpsc::Sender<(u64, u64, Result<(), String>)>,
    ) -> impl FnMut(u64, u64, u8) + 'a {
        move |id, doc, pct| {
            let tx = ack.clone();
            worker.set_duck_percent_async(pct, move |r| {
                let _ = tx.send((id, doc, r));
            });
        }
    }

    /// Blocker 7 & Blocker 10 bridge integration tests through `PrefsQueue`,
    /// real `DuckingWorkerHandle` message queue, temp `desktop.json` persistence,
    /// and `apply_webview_process_failed` / `map_process_failed_kind`.
    #[test]
    fn bridge_prefs_queue_waits_for_worker_ack_rolls_back_and_filters_webview_failures() {
        use std::sync::{Condvar, mpsc};
        use std::time::Duration;
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
        };

        struct Gate(Arc<(Mutex<bool>, Condvar)>);
        impl Gate {
            fn new() -> Self {
                Self(Arc::new((Mutex::new(false), Condvar::new())))
            }
            fn clone_handle(&self) -> Self {
                Self(Arc::clone(&self.0))
            }
            fn pause(&self) {
                *self.0.0.lock().unwrap() = true;
            }
            fn resume(&self) {
                *self.0.0.lock().unwrap() = false;
                self.0.1.notify_all();
            }
            fn wait(&self) {
                let mut p = self.0.0.lock().unwrap();
                while *p {
                    p = self.0.1.wait(p).unwrap();
                }
            }
        }

        struct BridgeFakeMixer {
            vol: Arc<Mutex<f32>>,
            gate: Gate,
        }
        impl ducking::SessionMixer for BridgeFakeMixer {
            type AnnouncedSession = ();
            fn active_endpoint(&mut self) -> Option<String> {
                Some("speakers".into())
            }
            fn sessions(&mut self, _: &str) -> Result<Vec<ducking::SessionInfo>, ducking::MixerError> {
                Ok(vec![ducking::SessionInfo {
                    id: "game".into(),
                    persistent_id: Some("app:game".into()),
                    pid: 500,
                    is_system_sounds: false,
                    expired: false,
                    volume: Some(*self.vol.lock().unwrap()),
                    muted: false,
                }])
            }
            fn adopt_announced_session(&mut self, _: &str, _: ()) -> Result<Option<ducking::SessionInfo>, ducking::MixerError> {
                Ok(None)
            }
            fn get_volume(&mut self, _: &str, _: &str) -> Result<f32, ducking::MixerError> {
                Ok(*self.vol.lock().unwrap())
            }
            fn set_volume(&mut self, _: &str, _: &str, v: f32) -> Result<(), ducking::MixerError> {
                self.gate.wait();
                *self.vol.lock().unwrap() = v;
                Ok(())
            }
            fn is_noise_process(&mut self, _: u32) -> bool {
                false
            }
        }
        struct MemStore(Vec<ducking::RecoveryEntry>);
        impl ducking::RecoveryStore for MemStore {
            fn load(&self) -> Vec<ducking::RecoveryEntry> { self.0.clone() }
            fn save(&mut self, e: &[ducking::RecoveryEntry]) -> Result<(), String> { self.0 = e.to_vec(); Ok(()) }
            fn clear(&mut self) { self.0.clear(); }
        }

        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        cfg.prefs.duck_percent = 50;
        cfg.save_to(&cfg_path).unwrap();

        let vol = Arc::new(Mutex::new(0.8f32));
        let vol_worker = Arc::clone(&vol);
        let gate = Gate::new();
        let gate_worker = gate.clone_handle();

        let mut worker = ducking::DuckingWorkerHandle::<()>::start_with(
            50,
            || Ok(()),
            move |_| {
                Ok(BridgeFakeMixer {
                    vol: vol_worker,
                    gate: gate_worker,
                })
            },
            || MemStore(Vec::new()),
        );
        assert!(worker.is_available());

        // Start speech -> game ducks 0.8 -> 0.4.
        worker.set_remote_speech(true);
        let (ack_tx, ack_rx) = mpsc::channel::<(u64, u64, Result<(), String>)>();

        // Blocker 10: GPU process failure must NOT clear speech; game stays at 0.4.
        let gpu_kind = map_process_failed_kind(COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED);
        apply_webview_process_failed(gpu_kind, || worker.set_remote_speech(false));
        worker.flush_for_test();
        assert!((*vol.lock().unwrap() - 0.4).abs() < 1e-5);

        // Main renderer exit MUST clear speech and restore 0.8.
        let render_kind = map_process_failed_kind(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED);
        apply_webview_process_failed(render_kind, || worker.set_remote_speech(false));
        worker.flush_for_test();
        assert!((*vol.lock().unwrap() - 0.8).abs() < 1e-5);
        assert!(map_process_failed_kind(COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED).clears_remote_speech());

        // Re-enter speech (game back at 0.4), pause worker before write, and
        // send setPrefs({ duckPercent: 0 }) through PrefsQueue (Blocker 7).
        worker.set_remote_speech(true);
        worker.flush_for_test();
        assert!((*vol.lock().unwrap() - 0.4).abs() < 1e-5);

        gate.pause();
        let mut queue = PrefsQueue::default();
        let outcomes = queue.enqueue_and_pump(
            1,
            1,
            Some("doc-1".into()),
            json!({"duckPercent": 0}),
            &mut cfg,
            &Ok(()),
            worker.is_available(),
            |c| c.save_to(&cfg_path),
            duck_on(&worker, &ack_tx),
        );
        // Reply must stay pending until worker finishes applying!
        assert!(outcomes.is_empty());
        assert!(matches!(
            ack_rx.recv_timeout(Duration::from_millis(80)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert_eq!(cfg.prefs.duck_percent, 50);
        assert_eq!(DesktopConfig::load_from(&cfg_path).unwrap().prefs.duck_percent, 50);

        // Resume worker -> restore lands -> ack arrives -> persists & commits 0.
        gate.resume();
        let (ack_id, ack_doc, ack_res) = ack_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((ack_id, ack_doc), (1, 1));
        let outcomes = queue.finish_duck_apply(
            ack_id,
            ack_doc,
            ack_res,
            &mut cfg,
            &Ok(()),
            worker.is_available(),
            |c| c.save_to(&cfg_path),
            |_, _, _| {},
            |_| {},
        );
        assert!(matches!(outcomes.as_slice(), [PrefsOutcome::Committed { id: 1, prefs, .. }] if prefs.duck_percent == 0));
        assert!((*vol.lock().unwrap() - 0.8).abs() < 1e-5);
        assert_eq!(cfg.prefs.duck_percent, 0);
        assert_eq!(DesktopConfig::load_from(&cfg_path).unwrap().prefs.duck_percent, 0);

        // Overlapping writes [20, 0, 50] commit strictly in invocation order.
        let mut ordered_commits = Vec::new();
        for (req_id, pct) in [(10u64, 20u8), (11, 0), (12, 50)] {
            let out = queue.enqueue_and_pump(
                req_id,
                1,
                Some("doc-1".into()),
                json!({"duckPercent": pct}),
                &mut cfg,
                &Ok(()),
                worker.is_available(),
                |c| c.save_to(&cfg_path),
                duck_on(&worker, &ack_tx),
            );
            assert!(out.is_empty());
        }
        while ordered_commits.len() < 3 {
            let (id, doc, res) = ack_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let outs = queue.finish_duck_apply(
                id,
                doc,
                res,
                &mut cfg,
                &Ok(()),
                worker.is_available(),
                |c| c.save_to(&cfg_path),
                duck_on(&worker, &ack_tx),
                |prev| worker.set_duck_percent_fire_and_forget(prev),
            );
            for o in outs {
                if let PrefsOutcome::Committed { prefs, .. } = o {
                    ordered_commits.push(prefs.duck_percent);
                }
            }
        }
        assert_eq!(ordered_commits, vec![20, 0, 50]);
        assert_eq!(cfg.prefs.duck_percent, 50);

        // Fix E: Disk save failure after worker apply MUST roll back worker
        // attenuation to 50 (0.4), verified via pure `flush_for_test()` (NEVER
        // re-applying 50% from the test itself!).
        let _ = queue.enqueue_and_pump(
            13,
            1,
            Some("doc-1".into()),
            json!({"duckPercent": 0}),
            &mut cfg,
            &Ok(()),
            worker.is_available(),
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "disk full")),
            duck_on(&worker, &ack_tx),
        );
        let (id13, doc13, res13) = ack_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let out13 = queue.finish_duck_apply(
            id13,
            doc13,
            res13,
            &mut cfg,
            &Ok(()),
            worker.is_available(),
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "disk full")),
            |_, _, _| {},
            |prev| worker.set_duck_percent_fire_and_forget(prev),
        );
        assert!(matches!(out13.as_slice(), [PrefsOutcome::Rejected { id: 13, .. }]));
        assert_eq!(cfg.prefs.duck_percent, 50);
        worker.flush_for_test();
        assert!((*vol.lock().unwrap() - 0.4).abs() < 1e-5);

        // Return to 0 before closing worker so final assertions check 0 -> refused 20.
        let _ = queue.enqueue_and_pump(
            14,
            1,
            Some("doc-1".into()),
            json!({"duckPercent": 0}),
            &mut cfg,
            &Ok(()),
            worker.is_available(),
            |c| c.save_to(&cfg_path),
            duck_on(&worker, &ack_tx),
        );
        let (id14, doc14, res14) = ack_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let _ = queue.finish_duck_apply(
            id14,
            doc14,
            res14,
            &mut cfg,
            &Ok(()),
            worker.is_available(),
            |c| c.save_to(&cfg_path),
            |_, _, _| {},
            |_| {},
        );
        assert_eq!(cfg.prefs.duck_percent, 0);

        // Close worker -> next setPrefs({ duckPercent: 20 }) MUST reject and leave
        // both persisted and live prefs at 0!
        worker.shutdown();
        let outcomes = queue.enqueue_and_pump(
            2,
            1,
            Some("doc-1".into()),
            json!({"duckPercent": 20}),
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            duck_on(&worker, &ack_tx),
        );
        assert!(outcomes.is_empty());
        let (ack_id2, ack_doc2, ack_res2) = ack_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!((ack_id2, ack_doc2), (2, 1));
        assert!(ack_res2.is_err());
        let outcomes2 = queue.finish_duck_apply(
            ack_id2,
            ack_doc2,
            ack_res2,
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            |_, _, _| {},
            |_| {},
        );
        assert!(matches!(outcomes2.as_slice(), [PrefsOutcome::Rejected { id: 2, .. }]));
        assert_eq!(cfg.prefs.duck_percent, 0);
        assert_eq!(DesktopConfig::load_from(&cfg_path).unwrap().prefs.duck_percent, 0);
    }

    /// Fix A: A delayed `setPrefs` save MUST merge into the CURRENT `DesktopConfig`
    /// so a server removal performed while waiting for the worker ack is never
    /// resurrected on disk.
    #[test]
    fn r3_a_delayed_prefs_commit_does_not_resurrect_removed_server() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server("https://a.example.com/client/".into(), Some("Server A".into()));
        cfg.upsert_server("https://b.example.com/client/".into(), Some("Server B".into()));
        cfg.save_to(&cfg_path).unwrap();

        let mut queue = PrefsQueue::default();
        let mut dispatched = None;
        let out = queue.enqueue_and_pump(
            1,
            1,
            Some("doc-1".into()),
            json!({"duckPercent": 20}),
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            |id, doc, pct| dispatched = Some((id, doc, pct)),
        );
        assert!(out.is_empty());
        assert_eq!(dispatched, Some((1, 1, 20)));

        // While the worker ack is held, user removes Server A and persists it.
        cfg.remove_server("https://a.example.com/client/");
        cfg.save_to(&cfg_path).unwrap();
        assert_eq!(cfg.servers.len(), 1);

        // Release the worker ack -> saves prefs without resurrecting Server A!
        let done = queue.finish_duck_apply(
            1,
            1,
            Ok(()),
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            |_, _, _| {},
            |_| {},
        );
        assert!(matches!(done.as_slice(), [PrefsOutcome::Committed { id: 1, prefs, .. }] if prefs.duck_percent == 20));
        let reloaded = DesktopConfig::load_from(&cfg_path).unwrap();
        assert_eq!(reloaded.prefs.duck_percent, 20);
        assert_eq!(reloaded.servers.len(), 1);
        assert_eq!(reloaded.servers[0].url, "https://b.example.com/client/");
    }

    /// Fix B: A delayed reply from page A (`id = 1`, `doc_gen = 1`) MUST NOT
    /// settle page B's request (`id = 1`, `doc_gen = 2`); page B settles only
    /// with its own reply.
    #[test]
    fn r3_b_delayed_reply_from_old_document_never_settles_new_document_same_id() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        cfg.save_to(&cfg_path).unwrap();

        let mut queue = PrefsQueue::default();
        let mut dispatched = Vec::new();

        // Page A (doc_gen = 1) sends setPrefs({ duckPercent: 20 }) with id = 1.
        let out_a = queue.enqueue_and_pump(
            1,
            1,
            Some("doc-a".into()),
            json!({"duckPercent": 20}),
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            |id, doc, pct| dispatched.push((id, doc, pct)),
        );
        assert!(out_a.is_empty());
        assert_eq!(dispatched, vec![(1, 1, 20)]);

        // Navigation moves the active document generation to 2 (Page B).
        let current_doc_gen = 2u64;

        // Page B (doc_gen = 2) starts its own setPrefs({ duckPercent: 50 }) with the SAME id = 1.
        let out_b = queue.enqueue_and_pump(
            1,
            current_doc_gen,
            Some("doc-b".into()),
            json!({"duckPercent": 50}),
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            |id, doc, pct| dispatched.push((id, doc, pct)),
        );
        assert!(out_b.is_empty());

        // Page A's delayed ack arrives first: router MUST drop delivery to Page B!
        let outcomes_a = queue.finish_duck_apply(
            1,
            1,
            Ok(()),
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            |id, doc, pct| dispatched.push((id, doc, pct)),
            |_| {},
        );
        assert_eq!(outcomes_a.len(), 1);
        let delivered_to_b_from_a: Vec<_> = outcomes_a
            .iter()
            .filter(|o| match o {
                PrefsOutcome::Committed { doc_gen, .. } | PrefsOutcome::Rejected { doc_gen, .. } => {
                    should_deliver_reply(*doc_gen, current_doc_gen)
                }
            })
            .collect();
        assert!(
            delivered_to_b_from_a.is_empty(),
            "Page A's delayed reply must never be delivered to Page B"
        );
        // Queue automatically dispatched Page B's request next.
        assert_eq!(dispatched, vec![(1, 1, 20), (1, 2, 50)]);

        // Now Page B's own ack arrives: router delivers ONLY Page B's reply (50, doc-b)!
        let outcomes_b = queue.finish_duck_apply(
            1,
            2,
            Ok(()),
            &mut cfg,
            &Ok(()),
            true,
            |c| c.save_to(&cfg_path),
            |_, _, _| {},
            |_| {},
        );
        let delivered_to_b: Vec<_> = outcomes_b
            .iter()
            .filter(|o| match o {
                PrefsOutcome::Committed { doc_gen, .. } | PrefsOutcome::Rejected { doc_gen, .. } => {
                    should_deliver_reply(*doc_gen, current_doc_gen)
                }
            })
            .collect();
        assert_eq!(delivered_to_b.len(), 1);
        assert!(matches!(
            delivered_to_b[0],
            PrefsOutcome::Committed {
                id: 1,
                doc_gen: 2,
                doc_token: Some(tok),
                prefs
            } if tok == "doc-b" && prefs.duck_percent == 50
        ));
        assert!(BRIDGE_JS.contains("if (doc !== undefined && doc !== docToken) return;"));
    }

    #[test]
    fn webview2_startup_error_message_points_to_setup_and_preserves_detail() {
        let msg = webview2_startup_error_message("HRESULT 0x80070002");
        assert!(msg.contains("Microsoft Edge WebView2"), "{msg}");
        assert!(msg.contains("Noise-Setup.exe"), "{msg}");
        assert!(msg.contains("HRESULT 0x80070002"), "{msg}");
    }

    #[test]
    fn identity_bridge_and_launcher_gates_are_strictly_bounded() {
        // Launcher gate accepts focused shown launcher with matching origin + doc token.
        assert!(validate_launcher_identity_caller(
            servers::LAUNCHER,
            "http://noise.localhost/",
            "http://noise.localhost/",
            Some("http://noise.localhost/"),
            servers::LAUNCHER,
            true,
            Some("doc-1"),
        )
        .is_ok());
        // Rejects any server page, hidden launcher, unfocused window, navigated URL, or missing doc.
        assert!(validate_launcher_identity_caller(
            1,
            "https://chat.example/client/",
            "https://chat.example/client/",
            Some("https://chat.example/client/"),
            1,
            true,
            Some("doc-1"),
        )
        .is_err());
        assert!(validate_launcher_identity_caller(
            servers::LAUNCHER,
            "http://noise.localhost/",
            "http://noise.localhost/",
            Some("http://noise.localhost/"),
            1,
            true,
            Some("doc-1"),
        )
        .is_err());
        assert!(validate_launcher_identity_caller(
            servers::LAUNCHER,
            "http://noise.localhost/",
            "http://noise.localhost/",
            Some("http://noise.localhost/"),
            servers::LAUNCHER,
            false,
            Some("doc-1"),
        )
        .is_err());
        assert!(validate_launcher_identity_caller(
            servers::LAUNCHER,
            "http://noise.localhost/",
            "http://noise.localhost/",
            Some("https://evil.example/"),
            servers::LAUNCHER,
            true,
            Some("doc-1"),
        )
        .is_err());
        assert!(validate_launcher_identity_caller(
            servers::LAUNCHER,
            "http://noise.localhost/",
            "http://noise.localhost/",
            Some("http://noise.localhost/"),
            servers::LAUNCHER,
            true,
            None,
        )
        .is_err());

        // Server page getState never leaks local Noise ID existence or fingerprint.
        let cfg = DesktopConfig::default();
        let server_state = state_json(&cfg, "https://chat.example/client/", None, false, json!([]));
        assert!(server_state.get("noiseId").is_none());

        // BRIDGE_JS enforces user gesture on signing & file-chooser commands and scopes
        // backup/restore wrappers to noise.localhost only.
        assert!(BRIDGE_JS.contains("signIdentityBind: (req) => gesture('signIdentityBind'"));
        assert!(BRIDGE_JS.contains("commitIdentityBinding: (proof) => topOnly('commitIdentityBinding'"));
        assert!(BRIDGE_JS.contains("signDmRoute: (req) => gesture('signDmRoute'"));
        assert!(BRIDGE_JS.contains("window.__noiseDesktop.backupNoiseId = (passphrase) => gesture('backupNoiseId'"));
        assert!(BRIDGE_JS.contains("window.__noiseDesktop.chooseNoiseIdBackup = () => gesture('chooseNoiseIdBackup'"));

        // Modal post-confirmation reverify catches same-origin navigation (nav_epoch bump),
        // focus loss, hidden tab, doc_gen advance, and origin change.
        assert!(reverify_modal_state(true, true, true, 5, 5, Some("https://chat.example"), "https://chat.example"));
        assert!(!reverify_modal_state(false, true, true, 5, 5, Some("https://chat.example"), "https://chat.example"));
        assert!(!reverify_modal_state(true, false, true, 5, 5, Some("https://chat.example"), "https://chat.example"));
        assert!(!reverify_modal_state(true, true, false, 5, 5, Some("https://chat.example"), "https://chat.example"));
        assert!(!reverify_modal_state(true, true, true, 6, 5, Some("https://chat.example"), "https://chat.example"));
        assert!(!reverify_modal_state(true, true, true, 5, 5, Some("https://other.example"), "https://chat.example"));
    }

    #[test]
    fn late_wts_registration_reconciles_a_lock_missed_during_startup() {
        let mut tracker = lifecycle::LifecycleTracker::default();
        for success in [false, false, true] {
            assert_eq!(retry_wts_registration(|| success, || {
                assert_eq!(
                    tracker.reconcile_session(true),
                    Some(lifecycle::LifecycleEvent::Lock)
                );
            }), success);
            assert_eq!(tracker.is_blocked(), success);
        }
    }

    #[test]
    fn second_launch_each_send_spends_only_the_remaining_budget() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let limit = now + Duration::from_secs(15);
        assert_eq!(handoff_timeout_ms(limit, now), Some(2000));
        assert_eq!(handoff_timeout_ms(limit, now + Duration::from_millis(14997)), Some(3));
        assert_eq!(handoff_timeout_ms(limit, limit - Duration::from_micros(990)), None);
        assert_eq!(handoff_timeout_ms(limit, limit), None);
        assert_eq!(handoff_timeout_ms(limit, limit + Duration::from_secs(1)), None);
        let path: Vec<_> = "C:/Noise.exe".encode_utf16().collect();
        assert!(same_win32_path(&path, &"c:/noise.exe".encode_utf16().collect::<Vec<_>>()));
        assert!(!same_win32_path(&path, &"D:/Noise.exe".encode_utf16().collect::<Vec<_>>()));
    }

    /// N1b I5 + I6: second launch uses copy-data only with an explicit
    /// accepted answer, verifies the process path, and cleans up
    /// stale plaintext `pending-launch-url*.txt` files left by earlier builds.
    #[test]
    fn second_launch_copydata_acceptance_identity_and_stale_file_cleanup() {
        assert!(copydata_accepted(1, COPYDATA_ACCEPTED as usize));
        assert!(!copydata_accepted(0, COPYDATA_ACCEPTED as usize));
        assert!(!copydata_accepted(1, 0));
        assert!(!copydata_accepted(1, 1));
        assert!(same_noise_process(std::process::id()));
        assert!(!same_noise_process(0));

        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("pending-launch-url.txt");
        let f2 = dir.path().join("pending-launch-url-test.txt");
        let keep = dir.path().join("desktop.json");
        std::fs::write(&f1, "https://a.example/#invite").unwrap();
        std::fs::write(&f2, "https://b.example/#invite").unwrap();
        std::fs::write(&keep, "{}").unwrap();
        cleanup_stale_pending_launch_files(dir.path());
        assert!(!f1.exists() && !f2.exists());
        assert!(keep.exists());
    }
}
