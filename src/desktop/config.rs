//! Persistent configuration, server bookmarks, legacy profile migration, and
//! Windows startup registry integration for the Noise Rust desktop shell.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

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

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            minimize_to_tray: true,
            launch_on_startup: false,
            global_hotkeys: true,
            ptt_enabled: false,
            ptt_vk: default_ptt_vk(),
            ptt_label: default_ptt_label(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConfig {
    #[serde(default)]
    pub servers: Vec<SavedServer>,
    #[serde(default)]
    pub last_server: Option<String>,
    #[serde(default)]
    pub prefs: DesktopPrefs,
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

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Normalize a user-supplied server host, URL, or invite link into a valid
/// Noise web client URL (`https://<host>/client/` + optional `#pin.invite`).
pub fn normalize_server_url(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let with_scheme = if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_owned()
    } else if trimmed.starts_with("127.0.0.1") || trimmed.starts_with("localhost") {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };

    let (before_frag, fragment) = match with_scheme.split_once('#') {
        Some((l, r)) => (l, Some(r)),
        None => (with_scheme.as_str(), None),
    };
    let (scheme, rest) = before_frag.split_once("://")?;
    let scheme_l = scheme.to_ascii_lowercase();
    if scheme_l != "https" && scheme_l != "http" {
        return None;
    }
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return None;
    }
    let (host_only, port_opt) = match authority.split_once(':') {
        Some((h, p)) => (h.to_ascii_lowercase(), Some(p)),
        None => (authority.to_ascii_lowercase(), None),
    };
    if host_only.is_empty()
        || !host_only
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    if let Some(p) = port_opt
        && p.parse::<u16>().is_err()
    {
        return None;
    }
    if scheme_l == "http" && host_only != "127.0.0.1" && host_only != "localhost" {
        return None;
    }
    let client_path = if path.is_empty() || path == "/" {
        "/client/".to_owned()
    } else if path == "/client" {
        "/client/".to_owned()
    } else {
        path
    };
    let mut url = format!("{scheme_l}://{authority}{client_path}");
    if let Some(frag) = fragment
        && !frag.is_empty()
    {
        url.push('#');
        url.push_str(frag);
    }
    Some((url, authority.to_owned()))
}

/// Extract origin (`scheme://authority`) from a URL for trust checks.
pub fn url_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    Some(format!("{}://{}", scheme.to_ascii_lowercase(), authority.to_ascii_lowercase()))
}

impl DesktopConfig {
    pub fn load() -> Self {
        let path = config_path();
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(mut cfg) = serde_json::from_str::<DesktopConfig>(&raw)
        {
            cfg.prefs.launch_on_startup = is_launch_on_startup_enabled();
            return cfg;
        }
        let mut cfg = DesktopConfig::default();
        cfg.prefs.launch_on_startup = is_launch_on_startup_enabled();
        cfg.migrate_legacy_servers(&app_data_dir());
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &path)
    }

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
        self.servers.sort_by(|a, b| b.last_used.cmp(&a.last_used));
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

    pub fn is_trusted_origin(&self, page_url: &str) -> bool {
        let Some(origin) = url_origin(page_url) else {
            return false;
        };
        if origin == "http://noise.localhost"
            || origin == "https://noise.localhost"
            || origin.starts_with("http://127.0.0.1:")
            || origin.starts_with("http://localhost:")
        {
            return true;
        }
        self.servers
            .iter()
            .any(|s| url_origin(&s.url).as_deref() == Some(origin.as_str()))
    }

    /// Best-effort migration of server hostnames from legacy WinForms v1.3.x profiles.
    fn migrate_legacy_servers(&mut self, dir: &Path) {
        let profiles = dir.join("profiles");
        let Ok(entries) = fs::read_dir(&profiles) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let Some(server) = val
                .get("server")
                .and_then(|v| v.as_str())
                .or_else(|| val.get("host").and_then(|v| v.as_str()))
            else {
                continue;
            };
            // Legacy QUIC host strings look like `noise.example.com:47990`; web runs on HTTPS 443.
            let host_only = server.split(':').next().unwrap_or(server).trim();
            if host_only.is_empty()
                || host_only == "127.0.0.1"
                || host_only == "localhost"
                || host_only.parse::<std::net::IpAddr>().is_ok()
            {
                continue;
            }
            if let Some((url, name)) = normalize_server_url(host_only) {
                self.upsert_server(url, Some(name));
            }
        }
    }
}

#[cfg(windows)]
pub fn is_launch_on_startup_enabled() -> bool {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::w;
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(hkey, w!("Noise"), None, None, None, Some(&mut size)).is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

#[cfg(not(windows))]
pub fn is_launch_on_startup_enabled() -> bool {
    false
}

#[cfg(windows)]
pub fn set_launch_on_startup(enable: bool) {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
        RegSetValueExW,
    };
    use windows::core::w;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return;
        }
        if enable {
            let quoted = format!("\"{}\"", exe.display());
            let wide: Vec<u16> = quoted.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let _ = RegSetValueExW(hkey, w!("Noise"), Some(0), REG_SZ, Some(bytes));
        } else {
            let _ = RegDeleteValueW(hkey, w!("Noise"));
        }
        let _ = RegCloseKey(hkey);
    }
}

#[cfg(not(windows))]
pub fn set_launch_on_startup(_enable: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn trusted_origin_checks_saved_servers_and_launcher() {
        let mut cfg = DesktopConfig::default();
        assert!(cfg.is_trusted_origin("http://noise.localhost/"));
        assert!(!cfg.is_trusted_origin("https://noise.example.com/client/"));
        cfg.upsert_server(
            "https://noise.example.com/client/#pin.inv".into(),
            Some("My Server".into()),
        );
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].url, "https://noise.example.com/client/");
        assert!(cfg.is_trusted_origin("https://noise.example.com/client/"));
        assert!(!cfg.is_trusted_origin("https://other.example.com/client/"));
    }
}
