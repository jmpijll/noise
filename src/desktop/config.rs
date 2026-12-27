//! Persistent configuration, server bookmarks, and Windows startup registry
//! integration for the Noise Rust desktop shell.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedServer {
    pub url: String,
    pub name: String,
    pub last_used: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopPrefs {
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub launch_on_startup: bool,
    #[serde(default = "default_true")]
    pub global_hotkeys: bool,
    #[serde(default)]
    pub ptt_enabled: bool,
    #[serde(default = "default_ptt_vk")]
    pub ptt_vk: u32,
    #[serde(default = "default_ptt_label")]
    pub ptt_label: String,
    /// Global mute: a key and `hotkeys::MOD_*` bits (WP9 desktop contract).
    #[serde(default = "default_mute_vk")]
    pub mute_vk: u32,
    #[serde(default = "default_combo_mods")]
    pub mute_mods: u32,
    #[serde(default = "default_mute_label")]
    pub mute_label: String,
    /// Global deafen, as mute.
    #[serde(default = "default_deafen_vk")]
    pub deafen_vk: u32,
    #[serde(default = "default_combo_mods")]
    pub deafen_mods: u32,
    #[serde(default = "default_deafen_label")]
    pub deafen_label: String,
    /// Native audio ducking attenuation while remote speakers talk (0, 20, or 50).
    #[serde(default)]
    pub duck_percent: u8,
    #[serde(default)]
    pub game_overlay: super::overlay::Corner,
}

fn default_true() -> bool {
    true
}

fn default_ptt_vk() -> u32 {
    0xA5 // VK_RMENU (Right Alt)
}

fn default_ptt_label() -> String {
    "Right Alt".to_owned()
}

fn default_mute_vk() -> u32 {
    super::hotkeys::DEFAULT_MUTE.0
}

fn default_deafen_vk() -> u32 {
    super::hotkeys::DEFAULT_DEAFEN.0
}

fn default_combo_mods() -> u32 {
    super::hotkeys::DEFAULT_MUTE.1
}

fn default_mute_label() -> String {
    super::hotkeys::combo_label(super::hotkeys::DEFAULT_MUTE)
}

fn default_deafen_label() -> String {
    super::hotkeys::combo_label(super::hotkeys::DEFAULT_DEAFEN)
}

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            minimize_to_tray: true,
            launch_on_startup: false,
            global_hotkeys: true,
            ptt_enabled: false,
            ptt_vk: default_ptt_vk(),
            ptt_label: default_ptt_label(),
            mute_vk: default_mute_vk(),
            mute_mods: default_combo_mods(),
            mute_label: default_mute_label(),
            deafen_vk: default_deafen_vk(),
            deafen_mods: default_combo_mods(),
            deafen_label: default_deafen_label(),
            duck_percent: 0,
            game_overlay: super::overlay::Corner::Off,
        }
    }
}

fn default_zoom_percent() -> u16 {
    super::zoom::DEFAULT_PERCENT
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConfig {
    #[serde(default)]
    pub servers: Vec<SavedServer>,
    #[serde(default)]
    pub last_server: Option<String>,
    #[serde(default)]
    pub prefs: DesktopPrefs,
    /// Windows accepted the explanation of Close to tray on this installation.
    #[serde(default)]
    pub tray_notice_shown: bool,
    /// Windows accepted the explanation of Close to tray during an active call
    /// (A20 / W106: the first close during a call explains that the call
    /// continues even if the user already closed once while idle).
    #[serde(default)]
    pub call_tray_notice_shown: bool,
    /// Remembered per-device page zoom in percent (W198: 80..=200, default 100).
    #[serde(default = "default_zoom_percent")]
    pub zoom_percent: u16,
    /// Where the window was when Noise last hid or quit (rc.3 F-15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<super::placement::Placement>,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            last_server: None,
            prefs: DesktopPrefs::default(),
            tray_notice_shown: false,
            call_tray_notice_shown: false,
            zoom_percent: default_zoom_percent(),
            window: None,
        }
    }
}

pub fn app_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("Noise");
    }
    std::env::temp_dir().join("Noise")
}

pub fn webview_data_dir() -> PathBuf {
    app_data_dir().join("WebView2")
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("desktop.json")
}

pub fn duck_recovery_path() -> PathBuf {
    app_data_dir().join("duck-recovery.json")
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Normalize a user-supplied server host, URL, or invite link into a valid
/// Noise web client URL (`https://<host>/client/` + optional `#pin.invite`).
/// Uses the WHATWG URL parser so IPv6 literals, port bounds (rejecting `:0`),
/// and userinfo rejections are handled consistently with [`url_origin`].
pub fn normalize_server_url(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let with_scheme = if let Some((scheme, _)) = trimmed.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if lower != "https" && lower != "http" {
            return None;
        }
        trimmed.to_owned()
    } else {
        // Reject non-http(s) scheme-like prefixes (e.g. `javascript:alert(1)`)
        // while allowing bare `host:port` and `[ipv6]:port` inputs.
        let authority_part = trimmed.split(['/', '?', '#']).next().unwrap_or("");
        if let Some(rest) = authority_part.strip_prefix('[') {
            let (addr, after) = rest.split_once(']')?;
            let is_loopback = addr
                .parse::<std::net::Ipv6Addr>()
                .is_ok_and(|ip| ip.is_loopback());
            if !after.is_empty() && !after.starts_with(':') {
                return None;
            }
            if is_loopback {
                format!("http://{trimmed}")
            } else {
                format!("https://{trimmed}")
            }
        } else {
            if let Some((_, after_colon)) = authority_part.split_once(':')
                && (after_colon.is_empty() || !after_colon.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            let host_part = authority_part
                .split_once(':')
                .map_or(authority_part, |(h, _)| h)
                .to_ascii_lowercase();
            let is_loopback = host_part == "localhost"
                || host_part
                    .parse::<std::net::Ipv4Addr>()
                    .is_ok_and(|ip| ip.is_loopback());
            if is_loopback {
                format!("http://{trimmed}")
            } else {
                format!("https://{trimmed}")
            }
        }
    };

    let mut parsed = url::Url::parse(&with_scheme).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.port() == Some(0) {
        return None;
    }
    let host = parsed.host()?;
    let is_loopback = match &host {
        url::Host::Domain(d) => {
            if d.is_empty()
                || !d
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            {
                return None;
            }
            d.eq_ignore_ascii_case("localhost")
        }
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    if parsed.scheme() == "http" && !is_loopback {
        return None;
    }
    let authority = match parsed.port() {
        Some(port) => format!("{}:{port}", parsed.host_str()?),
        None => parsed.host_str()?.to_owned(),
    };
    let path = parsed.path();
    if path.is_empty() || path == "/" || path == "/client" {
        parsed.set_path("/client/");
    }
    parsed.set_query(None);
    if parsed.fragment().is_some_and(str::is_empty) {
        parsed.set_fragment(None);
    }
    Some((parsed.to_string(), authority))
}

/// Extract canonical origin (`scheme://host[:port]`) from an HTTP(S) URL for trust checks.
/// Uses the WHATWG URL parser so userinfo (`http://127.0.0.1:@evil.example/`) and
/// default ports (`:80` / `:443`) cannot spoof or split origins.
pub fn url_origin(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

/// Whether `page_url` is the built-in Noise launcher (`http(s)://noise.localhost`).
pub fn is_launcher_origin(page_url: &str) -> bool {
    matches!(
        url_origin(page_url).as_deref(),
        Some("http://noise.localhost" | "https://noise.localhost")
    )
}

/// Why the saved settings could not be used as they were, or why a change
/// could not be written (rc.9). Shown by the launcher (`getState`:
/// `settingsProblem`) and kept in the desktop log.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConfigProblem {
    /// `missing` (replaced from the last good copy), `unreadable`,
    /// `malformed`, or `save-failed`.
    pub kind: &'static str,
    pub detail: String,
    /// Where the original file was kept, when a copy was made.
    pub preserved: Option<String>,
    /// What the settings in use came from: `backup` (the last good copy),
    /// `partial` (what could be read from the damaged file) or `defaults`.
    pub restored_from: Option<&'static str>,
    /// Nothing is written until Noise starts again: the original could not
    /// be kept, so writing would replace it.
    pub saving_paused: bool,
}

/// Why `desktop.json` could not be read as it is.
#[derive(Debug)]
pub enum ReadError {
    Missing,
    /// It is there but could not be read (permissions, a lock held by
    /// another program, a disk error).
    Unreadable(std::io::Error),
    /// It was read but is not valid settings (cut short, not JSON, or an
    /// unexpected shape). `bytes` is the file as read.
    Malformed { bytes: Vec<u8>, error: String },
}

/// The settings to start with, and what happened (`DesktopConfig::recover_from`).
#[derive(Debug)]
pub struct Loaded {
    pub config: DesktopConfig,
    pub problem: Option<ConfigProblem>,
    /// Write `config` to the settings file: it was missing, or the
    /// damaged original was kept elsewhere first.
    pub write: bool,
}

/// The copy of the last settings file that read back correctly, made before
/// each save replaces it.
pub fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

/// Saving is paused for this run (`ConfigProblem::saving_paused`).
static SAVING_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The settings problem the launcher shows, if any.
static PROBLEM: std::sync::Mutex<Option<ConfigProblem>> = std::sync::Mutex::new(None);

/// The current settings problem, if any.
pub fn problem() -> Option<ConfigProblem> {
    PROBLEM.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_problem(problem: Option<ConfigProblem>) {
    *PROBLEM.lock().unwrap_or_else(|e| e.into_inner()) = problem;
}

// Preserve recovery information even if the next save fails.
fn note_save(result: Option<&std::io::Error>) {
    let mut guard = PROBLEM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(problem) = guard.as_mut().filter(|p| p.kind != "save-failed") {
        const PREFIX: &str = "\nCouldn’t save your latest changes. ";
        if let Some(i) = problem.detail.find(PREFIX) {
            problem.detail.truncate(i);
        }
        if let Some(error) = result {
            problem.detail.push_str(&format!("{PREFIX}{error}"));
        }
    } else {
        *guard = result.map(|error| ConfigProblem {
            kind: "save-failed",
            detail: format!("Couldn’t save your settings ({error})."),
            preserved: None,
            restored_from: None,
            saving_paused: SAVING_PAUSED.load(std::sync::atomic::Ordering::SeqCst),
        });
    }
}

/// Archive the damaged file or pre-recovery backup without overwriting
/// an earlier copy. Verify it before allowing another settings save.
fn preserve_copy(path: &Path, bytes: &[u8], kind: &str, now: u64) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("desktop.json");
    for n in 0..100u32 {
        let suffix = if n == 0 { String::new() } else { format!("-{n}") };
        let copy = path.with_file_name(format!("{name}.{kind}-{now}{suffix}"));
        let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(&copy) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = written {
            let _ = fs::remove_file(&copy);
            return Err(e);
        }
        if fs::read(&copy)? != bytes {
            return Err(std::io::Error::other("the copy of the settings file did not read back"));
        }
        return Ok(copy);
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "too many copies of damaged settings"))
}

/// What can still be read from a settings file of an unexpected shape:
/// each saved server, preference and the window placement that is valid on
/// its own. `None` when it is not a JSON object at all.
fn salvage(bytes: &[u8]) -> Option<DesktopConfig> {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(bytes) else {
        return None;
    };
    let mut cfg = DesktopConfig::default();
    if let Some(Value::Array(list)) = map.get("servers") {
        cfg.servers = list
            .iter()
            .filter_map(|s| serde_json::from_value::<SavedServer>(s.clone()).ok())
            .filter(|s| url_origin(&s.url).is_some())
            .collect();
    }
    // Only a server that was itself read back may be the one reopened (it
    // is trusted for navigation).
    cfg.last_server = map
        .get("lastServer")
        .and_then(Value::as_str)
        .filter(|last| {
            let origin = url_origin(last);
            origin.is_some() && cfg.servers.iter().any(|s| url_origin(&s.url) == origin)
        })
        .map(str::to_owned);
    if let Some(Value::Object(prefs)) = map.get("prefs")
        && let Ok(mut merged) = serde_json::to_value(&cfg.prefs)
    {
        for (key, value) in prefs {
            let mut trial = merged.clone();
            trial[key.as_str()] = value.clone();
            if serde_json::from_value::<DesktopPrefs>(trial.clone()).is_ok() {
                merged = trial;
            }
        }
        cfg.prefs = serde_json::from_value(merged).unwrap_or_default();
    }
    cfg.window = map.get("window").and_then(|w| serde_json::from_value(w.clone()).ok());
    cfg.tray_notice_shown = map.get("trayNoticeShown").and_then(Value::as_bool).unwrap_or_default();
    cfg.call_tray_notice_shown = map.get("callTrayNoticeShown").and_then(Value::as_bool).unwrap_or_default();
    cfg.zoom_percent = map
        .get("zoomPercent")
        .and_then(Value::as_u64)
        .map_or(default_zoom_percent(), |v| {
            super::zoom::clamp_percent(u16::try_from(v).unwrap_or(super::zoom::MAX_PERCENT))
        });
    cfg.prefs.duck_percent = super::ducking::sanitize_duck_percent(cfg.prefs.duck_percent);
    Some(cfg)
}

impl DesktopConfig {
    /// Read the settings file, telling a missing file from one that could
    /// not be read and one that is damaged.
    pub fn read_from(path: &Path) -> Result<Self, ReadError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(ReadError::Missing),
            Err(e) => return Err(ReadError::Unreadable(e)),
        };
        match serde_json::from_slice::<DesktopConfig>(&bytes) {
            Ok(mut cfg) => {
                cfg.prefs.duck_percent = super::ducking::sanitize_duck_percent(cfg.prefs.duck_percent);
                cfg.zoom_percent = super::zoom::clamp_percent(cfg.zoom_percent);
                Ok(cfg)
            }
            Err(error) => Err(ReadError::Malformed {
                bytes,
                error: error.to_string(),
            }),
        }
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        Self::read_from(path).ok()
    }

    /// The settings to start with (rc.9). Only a missing file is replaced
    /// outright. A damaged one is first kept beside it, then Noise starts
    /// with what could be read from it, or the last good copy, or the
    /// defaults. One that cannot be read is left alone and nothing is saved
    /// this run. Reads `path` and its backup; writes nothing but the copy
    /// of a damaged file.
    pub fn recover_from(path: &Path, now: u64) -> Loaded {
        let backup = || Self::read_from(&backup_path(path)).ok();
        match Self::read_from(path) {
            Ok(config) => Loaded { config, problem: None, write: false },
            Err(ReadError::Missing) => match backup() {
                // A replacement cut short, or the file was removed: the last
                // good copy is still there.
                Some(config) => Loaded {
                    config,
                    problem: Some(ConfigProblem {
                        kind: "missing",
                        detail: "Your settings file was missing. Noise restored the last good copy.".to_owned(),
                        preserved: None,
                        restored_from: Some("backup"),
                        saving_paused: false,
                    }),
                    write: true,
                },
                None => Loaded { config: Self::default(), problem: None, write: true },
            },
            Err(ReadError::Unreadable(error)) => {
                let (config, from) = backup().map_or_else(|| (Self::default(), "defaults"), |c| (c, "backup"));
                Loaded {
                    config,
                    problem: Some(ConfigProblem {
                        kind: "unreadable",
                        detail: format!(
                            "Couldn’t read your settings file ({error}). The file is unchanged. Restart Noise to save changes."
                        ),
                        preserved: Some(path.display().to_string()),
                        restored_from: Some(from),
                        saving_paused: true,
                    }),
                    write: false,
                }
            }
            Err(ReadError::Malformed { bytes, error }) => {
                let mut kept = preserve_copy(path, &bytes, "damaged", now);
                let salvaged = salvage(&bytes);
                let (config, from) = match (salvaged, backup()) {
                    // Nothing of the server list survived: the last good
                    // copy has more.
                    (Some(partial), Some(good)) if partial.servers.is_empty() && !good.servers.is_empty() => (good, "backup"),
                    (Some(partial), Some(good)) => {
                        // The next normal save rotates .bak. Archive it first if
                        // it contains servers absent from the damaged list.
                        // Don't re-authorize a possibly removed server.
                        if good.servers.iter().any(|old| !partial.servers.iter().any(|s| s.url == old.url)) {
                            kept = kept.and_then(|damaged| {
                                let previous = fs::read(backup_path(path))?;
                                preserve_copy(path, &previous, "before-recovery", now)?;
                                Ok(damaged)
                            });
                        }
                        (partial, "partial")
                    }
                    (Some(partial), None) => (partial, "partial"),
                    (None, Some(good)) => (good, "backup"),
                    (None, None) => (Self::default(), "defaults"),
                };
                let (preserved, saving_paused, detail) = match &kept {
                    Ok(copy) => (
                        Some(copy.display().to_string()),
                        false,
                        format!("Your settings file was damaged ({error}). Noise kept a copy and restored what it could."),
                    ),
                    Err(copy_error) => (
                        None,
                        true,
                        format!(
                            "Couldn’t keep all copies of your damaged settings file ({error}, {copy_error}). The file is unchanged. Restart Noise to save changes."
                        ),
                    ),
                };
                Loaded {
                    config,
                    problem: Some(ConfigProblem {
                        kind: "malformed",
                        detail,
                        preserved,
                        restored_from: Some(from),
                        saving_paused,
                    }),
                    write: kept.is_ok(),
                }
            }
        }
    }

    // An upgraded RC8 profile may have no backup until its first edit.
    // Seed it without rewriting or normalizing the original settings.
    fn seed_backup(path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let backup = backup_path(path);
        if backup.try_exists()? {
            return Ok(());
        }
        let bytes = fs::read(path)?;
        serde_json::from_slice::<DesktopConfig>(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(backup).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn load() -> Self {
        let path = config_path();
        let loaded = Self::recover_from(&path, now_unix());
        let mut cfg = loaded.config;
        if let Some(problem) = &loaded.problem {
            super::log::line("config", &format!("{} ({:?})", problem.detail, problem.preserved));
            if problem.saving_paused {
                SAVING_PAUSED.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        if loaded.problem.is_none() && !loaded.write
            && let Err(error) = Self::seed_backup(&path)
        {
            super::log::line("config", &format!("could not seed the settings backup: {error}"));
        }
        set_problem(loaded.problem);
        cfg.prefs.launch_on_startup = is_launch_on_startup_enabled();
        if loaded.write
            && let Err(e) = cfg.save()
        {
            super::log::line("config", &format!("could not write the settings file: {e}"));
        }
        cfg
    }

    /// Write the settings atomically (a temporary file, flushed, then
    /// renamed over the old one). The old file is first copied to
    /// `backup_path` when it reads back as valid settings, so a damaged
    /// file never replaces the last good copy.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let write_flushed = |tmp: &Path, bytes: &[u8]| -> std::io::Result<()> {
            let mut file = fs::File::create(tmp)?;
            file.write_all(bytes)?;
            file.sync_all()
        };
        let tmp = path.with_extension("json.tmp");
        let backup_tmp = path.with_extension("json.bak.tmp");
        let result = (|| {
            write_flushed(&tmp, json.as_bytes())?;
            // Never truncate the previous backup in place. If the disk fills
            // while staging it, both existing copies remain available.
            let previous = match fs::read(path) {
                Ok(old) => serde_json::from_slice::<DesktopConfig>(&old).is_ok().then_some(old),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            let backup = backup_path(path);
            if previous.is_some() || !backup.try_exists()? {
                write_flushed(&backup_tmp, previous.as_deref().unwrap_or(json.as_bytes()))?;
                fs::rename(&backup_tmp, backup)?;
            }
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
            let _ = fs::remove_file(backup_tmp);
        }
        result
    }

    /// Save to the settings file, unless saving is paused for this run
    /// (`ConfigProblem::saving_paused`). A failure is shown in the launcher.
    pub fn save(&self) -> std::io::Result<()> {
        let result = if SAVING_PAUSED.load(std::sync::atomic::Ordering::SeqCst) {
            Err(std::io::Error::other(
                "Couldn’t read or keep the settings file. Restart Noise to try again.",
            ))
        } else {
            self.save_to(&config_path())
        };
        note_save(result.as_ref().err());
        result
    }

    #[allow(clippy::needless_pass_by_value)] // Public API signature kept stable.
    pub fn upsert_server(&mut self, url: String, name: Option<String>) -> SavedServer {
        let origin = url_origin(&url).unwrap_or_else(|| url.clone());
        let clean_name = name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                url.split("://")
                    .nth(1)
                    .and_then(|r| r.split(['/', '?', '#']).next())
                    .unwrap_or("Noise Server")
                    .to_owned()
            });
        // Strip single-use invite fragments when bookmarking the persistent server URL.
        let bookmark_url = url.split('#').next().unwrap_or(&url).to_owned();
        let entry = SavedServer {
            url: bookmark_url.clone(),
            name: clean_name,
            last_used: now_unix(),
        };
        if let Some(existing) = self
            .servers
            .iter_mut()
            .find(|s| url_origin(&s.url).as_deref() == Some(origin.as_str()))
        {
            existing.url = entry.url.clone();
            if !entry.name.is_empty() {
                existing.name = entry.name.clone();
            }
            existing.last_used = entry.last_used;
        } else {
            self.servers.push(entry.clone());
        }
        // Keep stable insertion order (C20, matching Mac ServerStore) so the
        // server rail and Ctrl+1..9 never jump when switching servers.
        self.last_server = Some(bookmark_url);
        entry
    }

    pub fn remove_server(&mut self, url: &str) {
        let target_origin = url_origin(url);
        self.servers.retain(|s| {
            s.url != url && (target_origin.is_none() || url_origin(&s.url) != target_origin)
        });
        if self.last_server.as_deref() == Some(url)
            || (target_origin.is_some()
                && self
                    .last_server
                    .as_deref()
                    .and_then(url_origin)
                    == target_origin)
        {
            self.last_server = self.servers.first().map(|s| s.url.clone());
        }
    }

    pub fn is_saved_server_origin(&self, page_url: &str) -> bool {
        let Some(origin) = url_origin(page_url) else {
            return false;
        };
        self.servers
            .iter()
            .any(|s| url_origin(&s.url).as_deref() == Some(origin.as_str()))
    }

    pub fn is_trusted_origin(&self, page_url: &str) -> bool {
        let Ok(url) = url::Url::parse(page_url) else {
            return false;
        };
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return false;
        }
        let origin = url.origin().ascii_serialization();
        if origin == "http://noise.localhost"
            || origin == "https://noise.localhost"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
                && url.port().is_some())
        {
            return true;
        }
        self.servers
            .iter()
            .any(|s| url_origin(&s.url).as_deref() == Some(origin.as_str()))
    }

    /// Whether `page_url` is both trusted AND matches the currently open
    /// target (`active_url`: the launcher when on the launcher, or the active
    /// server's exact origin when a server is open).
    pub fn is_active_trusted_origin(&self, page_url: &str, active_url: &str) -> bool {
        if is_launcher_origin(active_url) {
            return is_launcher_origin(page_url);
        }
        let Some(page_origin) = url_origin(page_url) else {
            return false;
        };
        let Some(active_origin) = url_origin(active_url) else {
            return false;
        };
        page_origin == active_origin && self.is_trusted_origin(page_url)
    }

    /// Whether top-level WebView navigation to `target_url` is permitted:
    /// `about:blank`, a `blob:` URL owned by a trusted origin, any trusted
    /// origin (launcher, loopback dev server, or saved server), or the
    /// configured `last_server` origin.
    pub fn is_allowed_navigation(&self, target_url: &str) -> bool {
        if target_url == "about:blank" {
            return true;
        }
        if let Some(inner) = target_url.strip_prefix("blob:") {
            return self.is_trusted_origin(inner);
        }
        if self.is_trusted_origin(target_url) {
            return true;
        }
        self.last_server
            .as_deref()
            .and_then(url_origin)
            .is_some_and(|last| url_origin(target_url).as_deref() == Some(last.as_str()))
    }
}

// Start at login is per user. Do not remove a portable copy's registration
// when this installation is uninstalled or an unrelated preference is saved.
fn startup_command(exe: &Path) -> std::io::Result<String> {
    let path = exe.to_str().ok_or(std::io::ErrorKind::InvalidInput)?;
    let command = format!("\"{path}\"");
    if path.contains(['"', '\0']) || command.encode_utf16().count() > 260 {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(command)
}

fn owns_startup(existing: Option<&str>, exe: &Path) -> bool {
    startup_command(exe).is_ok_and(|cmd| {
        existing.is_some_and(|registered| registered.eq_ignore_ascii_case(&cmd))
    })
}

const RUN: windows::core::PCWSTR = windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn startup_value() -> std::io::Result<Option<String>> {
    use windows::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
        System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW},
    };
    let mut buffer = [0u16; 512];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: the writable buffer and its length stay alive for the call.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER, RUN, windows::core::w!("Noise"), RRF_RT_REG_SZ,
            None, Some(buffer.as_mut_ptr().cast()), Some(&mut bytes),
        )
    };
    if result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    result.ok().map_err(std::io::Error::other)?;
    let value = &buffer[..bytes as usize / 2];
    let value = value.strip_suffix(&[0]).unwrap_or(value);
    Ok(Some(String::from_utf16(value).map_err(std::io::Error::other)?))
}

fn write_startup(command: Option<&str>) -> std::io::Result<()> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    let name = windows::core::w!("Noise");
    // SAFETY: all strings are terminated, the byte count includes the NUL.
    unsafe {
        if let Some(command) = command {
            let wide: Vec<_> = command.encode_utf16().chain([0]).collect();
            RegSetKeyValueW(
                HKEY_CURRENT_USER, RUN, name, REG_SZ.0,
                Some(wide.as_ptr().cast()), (wide.len() * 2) as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, name)
        }
    }.ok().map_err(std::io::Error::other)
}

pub fn is_launch_on_startup_enabled() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        owns_startup(startup_value().ok().flatten().as_deref(), &exe)
    })
}

pub(super) fn remove_startup_if_owned() -> std::io::Result<()> {
    if owns_startup(startup_value()?.as_deref(), &std::env::current_exe()?) {
        write_startup(None)?;
    }
    Ok(())
}

/// One closure per batch. A failed registry change rejects the preference
/// and a failed settings write puts the old command back.
pub(super) fn save_prefs(mut enabled: bool) -> impl FnMut(&DesktopConfig) -> std::io::Result<()> {
    move |cfg| {
        let next = cfg.prefs.launch_on_startup;
        if enabled == next {
            return cfg.save();
        }
        let old = startup_value()?;
        let exe = std::env::current_exe()?;
        let change = next || owns_startup(old.as_deref(), &exe);
        if change {
            let command = startup_command(&exe)?;
            write_startup(next.then_some(&command))?;
        }
        cfg.save().inspect_err(|_| {
            if change {
                let _ = write_startup(old.as_deref());
            }
        })?;
        enabled = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_at_login_belongs_only_to_the_registered_copy() {
        let exe = Path::new(r"C:\Program Files\Noise\Noise.exe");
        let command = startup_command(exe).unwrap();
        assert!(!DesktopPrefs::default().launch_on_startup);
        assert!(owns_startup(Some(&command), exe));
        assert!(owns_startup(Some(&command.to_uppercase()), exe));
        assert!(!owns_startup(None, exe));
        assert!(!owns_startup(Some(&command), Path::new(r"C:\Portable\Noise.exe")));
        assert!(!owns_startup(Some(&format!("{command} --other")), exe));
        assert!(startup_command(Path::new(&"a".repeat(259))).is_err());
    }

    #[test]
    fn normalizes_hosts_urls_and_invite_links() {
        let (u1, n1) = normalize_server_url("noise.example.com").unwrap();
        assert_eq!(u1, "https://noise.example.com/client/");
        assert_eq!(n1, "noise.example.com");

        let (u2, n2) =
            normalize_server_url("https://noise.example.com/client/#pin123.inv456").unwrap();
        assert_eq!(u2, "https://noise.example.com/client/#pin123.inv456");
        assert_eq!(n2, "noise.example.com");

        let (u3, _) = normalize_server_url("127.0.0.1:8080").unwrap();
        assert_eq!(u3, "http://127.0.0.1:8080/client/");

        // Disallow plaintext HTTP for remote hosts
        assert!(normalize_server_url("http://evil.example.com").is_none());
        assert!(normalize_server_url("javascript:alert(1)").is_none());

        // IPv6 literals (remote HTTPS and loopback HTTP)
        let (u4, n4) = normalize_server_url("https://[2001:db8::1]/client/").unwrap();
        assert_eq!(u4, "https://[2001:db8::1]/client/");
        assert_eq!(n4, "[2001:db8::1]");

        let (u5, n5) = normalize_server_url("[2001:db8::1]:8443").unwrap();
        assert_eq!(u5, "https://[2001:db8::1]:8443/client/");
        assert_eq!(n5, "[2001:db8::1]:8443");

        let (u6, n6) = normalize_server_url("[::1]:8080/#pin.inv").unwrap();
        assert_eq!(u6, "http://[::1]:8080/client/#pin.inv");
        assert_eq!(n6, "[::1]:8080");

        // Reject port 0, userinfo, non-loopback HTTP IPv6, and bad schemes
        for bad in [
            "noise.example.com:0",
            "https://noise.example.com:0/client/",
            "http://127.0.0.1:0",
            "[::1]:0",
            "https://user:pass@noise.example.com/client/",
            "http://[2001:db8::1]:8080/client/",
            "ftp://noise.example.com/client/",
        ] {
            assert!(normalize_server_url(bad).is_none(), "must reject {bad}");
        }
    }

    #[test]
    fn trusted_origin_checks_saved_servers_and_launcher() {
        let mut cfg = DesktopConfig::default();
        assert!(cfg.is_trusted_origin("http://noise.localhost/"));
        assert!(cfg.is_trusted_origin("http://[::1]:8080/client/"));
        assert!(!cfg.is_trusted_origin("https://noise.example.com/client/"));
        cfg.upsert_server(
            "https://noise.example.com/client/#pin.inv".into(),
            Some("My Server".into()),
        );
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].url, "https://noise.example.com/client/");
        assert!(cfg.is_trusted_origin("https://noise.example.com/client/"));
        assert!(cfg.is_trusted_origin("https://noise.example.com:443/client/"));
        assert!(!cfg.is_trusted_origin("https://other.example.com/client/"));

        // Userinfo tricks must never spoof localhost/127.0.0.1 trust.
        for bad in [
            "http://127.0.0.1:@evil.example/",
            "http://127.0.0.1:8080@evil.example/",
            "http://localhost:@evil.example/",
            "http://localhost:80@evil.example/",
            "http://noise.localhost@evil.example/",
            "http://127.0.0.1:notaport/",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            assert!(!cfg.is_trusted_origin(bad), "must reject {bad}");
            assert!(!cfg.is_allowed_navigation(bad), "must block navigation to {bad}");
        }

        // Active-origin enforcement: an inactive saved server or unrelated
        // localhost service must not pass while another server is active.
        cfg.upsert_server("https://second.example.com/client/".into(), None);
        assert!(cfg.is_active_trusted_origin(
            "https://noise.example.com/client/",
            "https://noise.example.com/client/"
        ));
        assert!(!cfg.is_active_trusted_origin(
            "https://second.example.com/client/",
            "https://noise.example.com/client/"
        ));
        assert!(!cfg.is_active_trusted_origin(
            "http://127.0.0.1:9999/",
            "https://noise.example.com/client/"
        ));
        assert!(!cfg.is_active_trusted_origin(
            "http://noise.localhost/",
            "https://noise.example.com/client/"
        ));
        assert!(cfg.is_active_trusted_origin(
            "http://noise.localhost/",
            "http://noise.localhost/"
        ));
        assert!(cfg.is_active_trusted_origin(
            "https://noise.localhost/",
            "http://noise.localhost/"
        ));
        assert!(cfg.is_allowed_navigation("about:blank"));
        assert!(cfg.is_allowed_navigation("blob:https://noise.example.com/uuid"));
        assert!(!cfg.is_allowed_navigation("blob:https://evil.example/uuid"));
    }

    #[test]
    fn tray_notice_is_once_per_install_and_independent_of_exit_preference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        fs::write(&path, r#"{"prefs":{"minimizeToTray":false}}"#).unwrap();
        let mut cfg = DesktopConfig::load_from(&path).unwrap();
        assert!(!cfg.tray_notice_shown);
        assert!(!cfg.call_tray_notice_shown);
        cfg.tray_notice_shown = true;
        cfg.call_tray_notice_shown = true;
        cfg.save_to(&path).unwrap();
        let restored = DesktopConfig::load_from(&path).unwrap();
        assert!(restored.tray_notice_shown);
        assert!(restored.call_tray_notice_shown);
        assert!(!restored.prefs.minimize_to_tray);
    }

    #[test]
    fn upsert_server_keeps_stable_insertion_order() {
        let mut cfg = DesktopConfig::default();
        cfg.upsert_server("https://one.example/client/".into(), Some("One".into()));
        cfg.upsert_server("https://two.example/client/".into(), Some("Two".into()));
        cfg.upsert_server("https://three.example/client/".into(), Some("Three".into()));
        // Reopening an existing server updates last_used without reordering.
        cfg.servers[0].last_used = 10;
        cfg.servers[1].last_used = 20;
        cfg.servers[2].last_used = 30;
        cfg.upsert_server("https://one.example/client/".into(), Some("One".into()));
        let urls: Vec<&str> = cfg.servers.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://one.example/client/",
                "https://two.example/client/",
                "https://three.example/client/",
            ]
        );
    }

    #[test]
    fn duck_percent_defaults_to_off_persists_atomically_and_sanitizes_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");

        let mut cfg = DesktopConfig::default();
        assert_eq!(cfg.prefs.duck_percent, 0);

        cfg.prefs.duck_percent = 50;
        cfg.save_to(&path).unwrap();
        assert!(!path.with_extension("json.tmp").exists());

        let loaded = DesktopConfig::load_from(&path).unwrap();
        assert_eq!(loaded.prefs.duck_percent, 50);

        // Corrupt / unsupported value on disk sanitizes back to Off (0).
        fs::write(&path, r#"{"prefs":{"duckPercent":33}}"#).unwrap();
        let sanitized = DesktopConfig::load_from(&path).unwrap();
        assert_eq!(sanitized.prefs.duck_percent, 0);

        // Legacy config without duckPercent defaults to Off (0).
        fs::write(&path, r#"{"prefs":{"globalHotkeys":true}}"#).unwrap();
        let legacy = DesktopConfig::load_from(&path).unwrap();
        assert_eq!(legacy.prefs.duck_percent, 0);
    }

    fn saved(cfg: &mut DesktopConfig, host: &str) {
        cfg.upsert_server(format!("https://{host}/client/"), Some(host.to_owned()));
    }

    #[test]
    fn first_launch_after_upgrade_keeps_original_profile_and_seeds_backup_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let original = br#"{ "servers": [], "prefs": { "duckPercent": 33 } }"#;
        fs::write(&path, original).unwrap();
        DesktopConfig::seed_backup(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(&path, "{}").unwrap();
        DesktopConfig::seed_backup(&path).unwrap();
        assert_eq!(fs::read(backup_path(&path)).unwrap(), original);
    }

    /// RC9 audit 6: a truncated file is never replaced by defaults. The
    /// original is kept beside it and the last good copy is used.
    #[test]
    fn a_truncated_settings_file_is_kept_and_the_last_good_copy_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        saved(&mut cfg, "one.example");
        cfg.save_to(&path).unwrap();
        saved(&mut cfg, "two.example");
        cfg.save_to(&path).unwrap();
        // The backup is the file as it was before the last save.
        assert_eq!(DesktopConfig::load_from(&backup_path(&path)).unwrap().servers.len(), 1);

        let full = fs::read(&path).unwrap();
        let cut = &full[..full.len() / 2];
        fs::write(&path, cut).unwrap();
        let loaded = DesktopConfig::recover_from(&path, 1234);
        let problem = loaded.problem.expect("reported");
        assert_eq!(problem.kind, "malformed");
        assert_eq!(problem.restored_from, Some("backup"));
        assert!(!problem.saving_paused);
        assert_eq!(loaded.config.servers.len(), 1);
        assert!(loaded.write, "the original was kept, so the restored settings may be written");
        let copy = PathBuf::from(problem.preserved.unwrap());
        assert_eq!(fs::read(&copy).unwrap(), cut, "the damaged original is kept byte for byte");
        assert_eq!(fs::read(&path).unwrap(), cut, "recover_from itself writes nothing over it");

        // A second damaged start keeps a second copy, never replacing the first.
        let again = DesktopConfig::recover_from(&path, 1234);
        let second = PathBuf::from(again.problem.unwrap().preserved.unwrap());
        assert_ne!(second, copy);
        assert_eq!(fs::read(&copy).unwrap(), cut);
    }

    /// RC9 audit 6: an unexpected shape keeps every valid server and pref.
    #[test]
    fn a_settings_file_of_an_unexpected_shape_keeps_what_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let raw = r#"{
            "servers": [
                {"url": "https://keep.example/client/", "name": "Keep", "lastUsed": 5},
                {"url": 42, "name": "Broken"},
                {"url": "https://also.example/client/", "name": "Also", "lastUsed": "soon"},
                {"url": "not a url", "name": "Junk", "lastUsed": 1}
            ],
            "lastServer": "https://keep.example/client/",
            "prefs": {"minimizeToTray": false, "pttVk": "right alt", "duckPercent": 20, "pttLabel": "Mouse 4"},
            "window": "maximised"
        }"#;
        fs::write(&path, raw).unwrap();
        let loaded = DesktopConfig::recover_from(&path, 7);
        let problem = loaded.problem.unwrap();
        assert_eq!((problem.kind, problem.restored_from), ("malformed", Some("partial")));
        let cfg = loaded.config;
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].name, "Keep");
        assert_eq!(cfg.last_server.as_deref(), Some("https://keep.example/client/"));
        assert!(!cfg.prefs.minimize_to_tray);
        assert_eq!(cfg.prefs.ptt_vk, DesktopPrefs::default().ptt_vk, "an invalid key falls back alone");
        assert_eq!(cfg.prefs.ptt_label, "Mouse 4");
        assert_eq!(cfg.prefs.duck_percent, 20);
        assert!(cfg.window.is_none());
        assert_eq!(fs::read_to_string(problem.preserved.unwrap()).unwrap(), raw);

        // A reopened server that was not itself read back is not trusted.
        fs::write(&path, r#"{"servers": "oops", "lastServer": "https://evil.example/client/"}"#).unwrap();
        let cfg = DesktopConfig::recover_from(&path, 8).config;
        assert!(cfg.servers.is_empty() && cfg.last_server.is_none());
        assert!(!cfg.is_allowed_navigation("https://evil.example/client/"));
    }

    #[test]
    fn partial_recovery_keeps_the_complete_backup_through_later_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        saved(&mut cfg, "one.example");
        saved(&mut cfg, "two.example");
        cfg.save_to(&path).unwrap();
        let original = fs::read(backup_path(&path)).unwrap();
        let mut damaged: Value = serde_json::from_slice(&original).unwrap();
        damaged["servers"][1]["url"] = Value::Null;
        fs::write(&path, damaged.to_string()).unwrap();
        let loaded = DesktopConfig::recover_from(&path, 12);
        assert!(loaded.write);
        assert_eq!(loaded.config.servers.len(), 1);
        assert!(!loaded.config.is_allowed_navigation(&cfg.servers[1].url));
        loaded.config.save_to(&path).unwrap();
        loaded.config.save_to(&path).unwrap();
        assert_eq!(fs::read(dir.path().join("desktop.json.before-recovery-12")).unwrap(), original);
    }

    #[test]
    fn a_damaged_file_whose_servers_are_lost_prefers_the_last_good_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        saved(&mut cfg, "one.example");
        cfg.save_to(&path).unwrap();
        cfg.save_to(&path).unwrap();
        fs::write(&path, r#"{"servers": {"bad": true}}"#).unwrap();
        let loaded = DesktopConfig::recover_from(&path, 9);
        assert_eq!(loaded.problem.unwrap().restored_from, Some("backup"));
        assert_eq!(loaded.config.servers.len(), 1);
        // Not even JSON, and no backup: the defaults, the original kept.
        let other = dir.path().join("other.json");
        fs::write(&other, b"\xff\xfe garbage").unwrap();
        let loaded = DesktopConfig::recover_from(&other, 9);
        let problem = loaded.problem.unwrap();
        assert_eq!(problem.restored_from, Some("defaults"));
        assert!(problem.preserved.is_some());
        assert!(loaded.config.servers.is_empty());
    }

    /// Only a missing file is set up afresh; a missing file with a last good
    /// copy (a replacement cut short) gets that copy back.
    #[test]
    fn only_a_missing_file_is_initialised() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let fresh = DesktopConfig::recover_from(&path, 1);
        assert!(fresh.problem.is_none() && fresh.write);
        assert!(!path.exists(), "recover_from writes nothing itself");

        let mut cfg = DesktopConfig::default();
        saved(&mut cfg, "one.example");
        cfg.save_to(&path).unwrap();
        cfg.save_to(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let back = DesktopConfig::recover_from(&path, 2);
        assert_eq!(back.problem.unwrap().restored_from, Some("backup"));
        assert_eq!(back.config.servers.len(), 1);
        assert!(back.write);

        let valid = DesktopConfig::recover_from(&backup_path(&path), 3);
        assert!(valid.problem.is_none() && !valid.write, "a valid file is used as it is");
    }

    /// A settings file that cannot be read is left alone and saving pauses.
    #[test]
    fn an_unreadable_settings_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be: reading it fails, and it
        // is not "missing".
        let path = dir.path().join("desktop.json");
        fs::create_dir(&path).unwrap();
        assert!(matches!(DesktopConfig::read_from(&path), Err(ReadError::Unreadable(_))));
        let loaded = DesktopConfig::recover_from(&path, 1);
        let problem = loaded.problem.unwrap();
        assert_eq!(problem.kind, "unreadable");
        assert!(problem.saving_paused && !loaded.write);
        assert!(path.is_dir());
    }

    /// A save that fails (a read-only file, no room for the temporary file)
    /// leaves the old settings as they were, and no temporary file behind.
    #[test]
    fn a_failed_save_leaves_the_old_settings_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        saved(&mut cfg, "one.example");
        cfg.save_to(&path).unwrap();
        let before = fs::read(&path).unwrap();

        assert_eq!(fs::read(backup_path(&path)).unwrap(), before);
        let blocked = path.with_extension("json.bak.tmp");
        fs::create_dir(&blocked).unwrap();
        assert!(DesktopConfig::default().save_to(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read(backup_path(&path)).unwrap(), before);
        fs::remove_dir(blocked).unwrap();

        // The temporary file cannot be made.
        let tmp = path.with_extension("json.tmp");
        fs::create_dir(&tmp).unwrap();
        saved(&mut cfg, "two.example");
        assert!(cfg.save_to(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir(&tmp).unwrap();

        // The settings file is read-only. Whether or not this Windows
        // replaces it, the file is never left half written: it is either
        // the old settings or the new ones, and no temporary file remains.
        let original = fs::metadata(&path).unwrap().permissions();
        let mut perms = original.clone();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms).unwrap();
        let result = cfg.save_to(&path);
        fs::set_permissions(&path, original).unwrap();
        let now = DesktopConfig::read_from(&path).unwrap();
        match result {
            Ok(()) => assert_eq!(now.servers.len(), 2),
            Err(_) => assert_eq!(fs::read(&path).unwrap(), before),
        }
        assert!(!tmp.exists(), "no temporary file is left behind");

        // An interrupted save (only the temporary file written) changes nothing.
        let count = now.servers.len();
        fs::write(&tmp, b"{\"servers\": [").unwrap();
        assert_eq!(DesktopConfig::read_from(&path).unwrap().servers.len(), count);
        saved(&mut cfg, "three.example");
        cfg.save_to(&path).unwrap();
        assert_eq!(DesktopConfig::read_from(&path).unwrap().servers.len(), 3);
    }

    #[test]
    fn zoom_percent_defaults_round_trips_and_clamps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.json");
        let mut cfg = DesktopConfig::default();
        assert_eq!(cfg.zoom_percent, 100);
        cfg.zoom_percent = 150;
        cfg.save_to(&path).unwrap();
        assert_eq!(DesktopConfig::read_from(&path).unwrap().zoom_percent, 150);

        // Out-of-range values on disk are clamped into 80..=200.
        fs::write(&path, r#"{"zoomPercent": 25}"#).unwrap();
        assert_eq!(DesktopConfig::read_from(&path).unwrap().zoom_percent, 80);
        fs::write(&path, r#"{"zoomPercent": 500}"#).unwrap();
        assert_eq!(DesktopConfig::read_from(&path).unwrap().zoom_percent, 200);
        // Missing field defaults to 100.
        fs::write(&path, r#"{}"#).unwrap();
        assert_eq!(DesktopConfig::read_from(&path).unwrap().zoom_percent, 100);
    }
}
