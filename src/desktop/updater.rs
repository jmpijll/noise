//! Lightweight pure-Rust GitHub Releases update checker using `webpki-roots` + `rustls` + `hyper`.
//!
//! A release candidate is also often shared only by a server's host
//! (`/download/manifest.json`, NOISE_DOWNLOADS_DIR), which GitHub does not
//! list (RC9 audit 7). The check also reads that manifest from the server
//! the person opened (a saved server's origin, never another source) and
//! says where its answer came from. In-app installs prefer the saved server's copy and independently
//! verify it against the official GitHub release.

pub(super) mod install;

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

const GITHUB_HOST: &str = "api.github.com";
const GITHUB_PATH: &str = "/repos/jmpijll/noise/releases/latest";
/// A release candidate also looks at newer candidates, which `latest` skips.
const GITHUB_LIST_PATH: &str = "/repos/jmpijll/noise/releases?per_page=10";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// A host's download manifest is a few hundred bytes.
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const RELEASES_PAGE: &str = "https://github.com/jmpijll/noise/releases";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
    pub url: String,
    pub notes: String,
    /// Where `latest` and `url` came from: `github`, or `host` (the server's
    /// own download page).
    pub source: &'static str,
    /// What was checked, in a sentence for the launcher.
    pub note: String,
    /// The installer the server's host offers, if it serves one.
    pub host: Option<HostOffer>,
    #[serde(skip)]
    installer_valid: bool,
}

impl UpdateStatus {
    // Both the launcher and the server UI need the installer's exact release
    // rules. A host-only candidate has no authoritative GitHub asset to verify.
    pub(super) fn for_page(&self) -> Value {
        let mut status = serde_json::json!(self);
        status["canInstall"] = Value::Bool(
            self.installer_valid && self.source == "github" && self.update_available
                && install::allowed(&self.latest, &self.current),
        );
        status
    }
}

/// A server's `/download/manifest.json` setup entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostOffer {
    pub origin: String,
    pub version: String,
    /// `<origin>/download/<file>`.
    pub url: String,
    /// The SHA-256 the host lists for it (64 hex digits), or empty.
    pub sha256: String,
    /// Newer than this Noise.
    pub newer: bool,
}

/// A release version for ordering: the numbers, then the prerelease rank
/// (a final release ranks above any of its release candidates, and rc.10
/// above rc.9). Unparseable parts count as 0.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    numbers: (u32, u32, u32),
    /// A final release sorts after every prerelease of the same numbers.
    pre: Rank,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    /// A prerelease: its dot-separated parts, numbers compared as numbers.
    Pre(Vec<Part>),
    Final,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Number(u64),
    Text(String),
}

fn parse_semver(tag: &str) -> Version {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let clean = clean.split('+').next().unwrap_or("");
    let (core, pre) = match clean.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (clean, None),
    };
    let mut parts = core.split('.').map(|p| {
        p.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(0)
    });
    let numbers = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    let pre = match pre.filter(|p| !p.is_empty()) {
        None => Rank::Final,
        Some(pre) => Rank::Pre(
            pre.split('.')
                .map(|p| p.parse::<u64>().map_or_else(|_| Part::Text(p.to_ascii_lowercase()), Part::Number))
                .collect(),
        ),
    };
    Version { numbers, pre }
}

fn is_prerelease(version: &str) -> bool {
    matches!(parse_semver(version).pre, Rank::Pre(_))
}

/// The release to compare against: the single `latest` object, or the newest
/// published entry of a release list (drafts skipped).
fn newest_release(val: &Value) -> Option<&Value> {
    match val {
        Value::Array(list) => list
            .iter()
            .filter(|r| r.get("draft") != Some(&Value::Bool(true)))
            .filter(|r| r.get("tag_name").and_then(Value::as_str).is_some())
            .max_by_key(|r| parse_semver(r["tag_name"].as_str().unwrap_or(""))),
        Value::Object(_) => Some(val),
        _ => None,
    }
}

/// Whether `latest` is a newer release than `current`.
fn is_newer(latest: &str, current: &str) -> bool {
    parse_semver(latest) > parse_semver(current)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn check_latest_release_blocking() -> Result<UpdateStatus> {
    check_updates_blocking(None)
}

/// GitHub's releases, and the installer offered by the server at
/// `host_origin` (a saved server's origin) when given.
pub fn check_updates_blocking(host_origin: Option<String>) -> Result<UpdateStatus> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let host = async {
            let origin = host_origin?;
            host_offer(&origin, REQUEST_TIMEOUT, super::VERSION)
                .await
                .inspect_err(|e| super::log::line("update", &format!("the server's download manifest: {e:#}")))
                .ok()
                .flatten()
        };
        let (github, host) = tokio::join!(check_latest_release(), host);
        combine(super::VERSION, github, host)
    })
}

/// The installer the server at `origin` offers, from its download manifest;
/// `None` when it serves none.
async fn host_offer(origin: &str, timeout: Duration, current: &str) -> Result<Option<HostOffer>> {
    if !host_origin_allowed(origin) {
        bail!("not a server origin");
    }
    let ua = format!("Noise-Desktop/{}", super::VERSION);
    let (status, buf) = crate::health::exchange_opts(
        &format!("{origin}/download/manifest.json"),
        crate::health::ExchangeOpts {
            body: None,
            accept: "application/json",
            user_agent: &ua,
            limit: MAX_MANIFEST_BYTES,
            timeout,
            pin: None,
        },
    )
    .await
    .context("download manifest check failed")?;
    match status {
        200 => {}
        404 => return Ok(None),
        _ => bail!("the server returned HTTP {status}"),
    }
    let manifest: Value = serde_json::from_slice(&buf).context("invalid download manifest")?;
    Ok(parse_host_manifest(origin, &manifest, current))
}

/// An HTTPS origin, or plain HTTP on loopback (a local server), with no path.
fn host_origin_allowed(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else { return false };
    let loopback = match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return false,
    };
    (url.scheme() == "https" || (url.scheme() == "http" && loopback))
        && url.origin().ascii_serialization() == origin
}

/// The setup entry of a host's manifest (`{ version, files: [{ kind:
/// "setup", name, sha256 }] }`), checked as the web client checks it: a
/// plain file name under the host's own `/download/`, and a version that
/// parses.
fn parse_host_manifest(origin: &str, manifest: &Value, current: &str) -> Option<HostOffer> {
    if !host_origin_allowed(origin) {
        return None;
    }
    let version = manifest.get("version")?.as_str()?.trim().trim_start_matches(['v', 'V']);
    let plain_version = !version.is_empty()
        && version.len() <= 64
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    if !plain_version || (!is_prerelease(current) && is_prerelease(version)) {
        return None;
    }
    let file = manifest.get("files")?.as_array()?.iter().find(|f| {
        f.get("kind").and_then(Value::as_str) == Some("setup")
            && f.get("name").and_then(Value::as_str).is_some_and(|n| {
                !n.is_empty()
                    && n.len() <= 128
                    && !n.starts_with('.')
                    && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            })
    })?;
    let name = file.get("name")?.as_str()?;
    let sha256 = file
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or("")
        .to_ascii_lowercase();
    Some(HostOffer {
        origin: origin.to_owned(),
        version: version.to_owned(),
        url: format!("{origin}/download/{name}"),
        sha256,
        newer: is_newer(version, current),
    })
}

/// GitHub's answer and the host's offer, labelled with where the result
/// came from. A host's newer installer wins over GitHub's (a candidate
/// GitHub does not list); with GitHub unreachable, the host's offer alone
/// answers.
fn combine(current: &str, github: Result<UpdateStatus>, host: Option<HostOffer>) -> Result<UpdateStatus> {
    let candidate = is_prerelease(current);
    match github {
        Ok(mut status) => {
            match host.as_ref().filter(|h| h.newer && is_newer(&h.version, &status.latest)) {
                Some(offer) => {
                    status.note = format!(
                        "Your server ({}) offers this update. The latest release on GitHub is v{}.",
                        offer.origin, status.latest
                    );
                    status.latest = offer.version.clone();
                    status.url = offer.url.clone();
                    status.notes = String::new();
                    status.update_available = true;
                    status.source = "host";
                    status.installer_valid = false;
                }
                None => {
                    status.note = if candidate {
                        "Checked GitHub releases, including release candidates. Check your server’s download page for other candidates.".to_owned()
                    } else {
                        "Checked GitHub releases.".to_owned()
                    };
                }
            }
            status.host = host;
            Ok(status)
        }
        Err(error) => {
            let Some(offer) = host else { return Err(error) };
            Ok(UpdateStatus {
                current: current.to_owned(),
                latest: if offer.newer { offer.version.clone() } else { current.to_owned() },
                update_available: offer.newer,
                url: if offer.newer { offer.url.clone() } else { RELEASES_PAGE.to_owned() },
                notes: String::new(),
                source: "host",
                installer_valid: false,
                note: format!("Couldn’t check GitHub ({error:#}). Showing releases from your server ({}).", offer.origin),
                host: Some(offer),
            })
        }
    }
}

async fn check_latest_release() -> Result<UpdateStatus> {
    let path = if is_prerelease(super::VERSION) {
        GITHUB_LIST_PATH
    } else {
        GITHUB_PATH
    };
    let url = format!("https://{GITHUB_HOST}{path}");
    check_release_at(&url, REQUEST_TIMEOUT, MAX_RESPONSE_BYTES).await
}

async fn check_release_at(url: &str, timeout: Duration, limit: usize) -> Result<UpdateStatus> {
    let ua = format!("Noise-Desktop/{}", super::VERSION);
    let (status, buf) = crate::health::exchange_opts(
        url,
        crate::health::ExchangeOpts {
            body: None,
            accept: "application/vnd.github+json",
            user_agent: &ua,
            limit,
            timeout,
            pin: None,
        },
    )
    .await
    .context("update check failed")?;
    if status != 200 {
        bail!("GitHub returned HTTP {status}");
    }
    let all: Value = serde_json::from_slice(&buf).context("invalid GitHub release JSON")?;
    Ok(release_status(&all, super::VERSION))
}

fn release_status(all: &Value, current: &str) -> UpdateStatus {
    let val = newest_release(all).unwrap_or(&Value::Null);
    let tag = val
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or(current)
        .trim()
        .to_owned();
    let latest = tag.trim_start_matches(['v', 'V']).to_owned();
    let url = val
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://"))
        .unwrap_or(RELEASES_PAGE)
        .to_owned();
    let notes = val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(160)
        .collect();
    let update_available = is_newer(&latest, current);
    UpdateStatus {
        installer_valid: install::has_installer(val, &latest),
        current: current.to_owned(),
        latest,
        update_available,
        url,
        notes,
        source: "github",
        note: String::new(),
        host: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc.3 F-06. A release candidate is offered the final release and
    /// later candidates; never an older one.
    #[test]
    fn a_release_candidate_is_older_than_its_release() {
        assert!(is_newer("v2.0.0", "2.0.0-rc.3"));
        assert!(is_newer("2.0.0-rc.4", "2.0.0-rc.3"));
        assert!(is_newer("2.0.0-rc.10", "2.0.0-rc.9"), "numbers, not text");
        assert!(is_newer("2.0.1", "2.0.0"));
        assert!(is_newer("2.1.0-rc.1", "2.0.9"));
        assert!(!is_newer("2.0.0-rc.3", "2.0.0-rc.3"));
        assert!(!is_newer("2.0.0-rc.2", "2.0.0-rc.3"));
        assert!(!is_newer("2.0.0-rc.9", "2.0.0"), "a candidate is older than its release");
        assert!(!is_newer("v2.0.0", "2.0.0"));
        assert!(!is_newer("1.9.9", "2.0.0-rc.1"));
        assert!(is_newer("2.0.0+build.5", "2.0.0-rc.1"), "build metadata is ignored");
        assert!(is_prerelease("2.0.0-rc.3") && !is_prerelease("2.0.0"));
    }

    #[test]
    fn a_candidate_picks_the_newest_published_release() {
        let list = serde_json::json!([
            {"tag_name": "v2.0.0-rc.4", "draft": false},
            {"tag_name": "v2.0.1", "draft": true},
            {"tag_name": "v2.0.0", "draft": false},
            {"tag_name": "v2.0.0-rc.10", "draft": false},
        ]);
        assert_eq!(newest_release(&list).unwrap()["tag_name"], "v2.0.0");
        let one = serde_json::json!({"tag_name": "v2.0.0"});
        assert_eq!(newest_release(&one).unwrap()["tag_name"], "v2.0.0");
    }

    #[tokio::test]
    async fn updater_enforces_user_agent_body_cap_and_timeout() {
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(8));
        assert_eq!(MAX_RESPONSE_BYTES, 1024 * 1024);

        let (port, server) = crate::health::test_serve_ok_and_oversize(
            format!("Noise-Desktop/{}", super::super::VERSION),
            Some("application/vnd.github+json"),
            r#"[{"tag_name":"v9.9.9","html_url":"https://github.com/jmpijll/noise/releases/tag/v9.9.9","name":"Noise 9.9.9"}]"#,
            MAX_RESPONSE_BYTES,
        )
        .await;
        let url = format!("http://127.0.0.1:{port}/releases");
        let status = check_release_at(&url, REQUEST_TIMEOUT, MAX_RESPONSE_BYTES).await.unwrap();
        assert_eq!(status.latest, "9.9.9");
        assert!(status.update_available);
        let err = check_release_at(&url, REQUEST_TIMEOUT, MAX_RESPONSE_BYTES).await.unwrap_err();
        assert!(format!("{err:#}").contains("response too large"), "{err:#}");
        server.await.unwrap();

        let (stall_port, hold) = crate::health::test_serve_stall().await;
        let err = check_release_at(
            &format!("http://127.0.0.1:{stall_port}/slow"),
            Duration::from_millis(80),
            MAX_RESPONSE_BYTES,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("timed out"), "{err:#}");
        hold.abort();
    }

    fn release(version: &str) -> Value {
        serde_json::json!({
            "tag_name": format!("v{version}"),
            "html_url": format!("{RELEASES_PAGE}/tag/v{version}"),
            "name": format!("Noise {version}"),
            "draft": false,
            "prerelease": is_prerelease(version),
            "assets": [{
                "name": "Noise-Setup.exe", "state": "uploaded", "size": 3,
                "digest": format!("sha256:{}", "ab".repeat(32)),
                "browser_download_url": format!("{RELEASES_PAGE}/download/v{version}/Noise-Setup.exe"),
            }]
        })
    }

    fn github(latest: &str, current: &str) -> UpdateStatus {
        release_status(&release(latest), current)
    }

    #[test]
    fn only_a_release_with_the_verified_installer_metadata_can_arm_a_reminder() {
        use serde_json::json;
        let eligible = |release: &Value| release_status(release, "2.0.0").for_page();
        let mut latest = release("3.0.0");
        assert_eq!(eligible(&latest)["canInstall"], true);
        assert!(eligible(&latest).get("installerValid").is_none());
        for (field, invalid) in [
            ("name", json!("noise-setup.exe")),
            ("state", json!("new")),
            ("browser_download_url", json!("https://example.org/Noise-Setup.exe")),
            ("size", json!(0)),
            ("size", json!(134_217_729)),
            ("digest", Value::Null),
            ("digest", json!(format!("sha256:{}", "gg".repeat(32)))),
        ] {
            let mut bad = latest.clone();
            bad["assets"][0][field] = invalid;
            let offer = eligible(&bad);
            assert_eq!(offer["updateAvailable"], true, "{field}");
            assert_eq!(offer["canInstall"], false, "{field}");
        }
        latest["assets"] = json!([]);
        assert_eq!(eligible(&latest)["canInstall"], false);
        let list = json!([release("2.0.1-rc.2"), latest]);
        assert_eq!(release_status(&list, "2.0.1-rc.1").for_page()["canInstall"], false);
        assert_eq!(github("2.0.1-rc.2", "2.0.1-rc.1").for_page()["canInstall"], true);
    }

    fn manifest(version: &str, name: &str) -> Value {
        serde_json::json!({
            "version": version,
            "files": [
                {"kind": "portable", "name": "Noise.zip"},
                {"kind": "setup", "name": name, "sha256": "AB".repeat(32)},
            ],
        })
    }

    /// RC9 audit 7: a candidate shared only by the host is found there, and
    /// the answer says where it came from.
    #[test]
    fn a_host_only_candidate_is_offered_and_labelled() {
        let origin = "https://noise.example.com";
        assert!(parse_host_manifest(origin, &manifest("2.0.0-rc.9", "Noise.exe"), "1.3.0").is_none());
        let offer = parse_host_manifest(origin, &manifest("2.0.0-rc.9", "Noise-Setup-2.0.0-rc.9.exe"), "2.0.0-rc.8").unwrap();
        assert_eq!(offer.url, "https://noise.example.com/download/Noise-Setup-2.0.0-rc.9.exe");
        assert_eq!(offer.sha256, "ab".repeat(32));
        assert!(offer.newer);

        // GitHub's newest is rc.8 (this one): the host's rc.9 wins.
        let status = combine("2.0.0-rc.8", Ok(github("2.0.0-rc.8", "2.0.0-rc.8")), Some(offer.clone())).unwrap();
        assert!(status.update_available);
        assert_eq!((status.source, status.latest.as_str()), ("host", "2.0.0-rc.9"));
        assert_eq!(status.url, offer.url);
        assert_eq!(status.for_page()["canInstall"], false);
        assert!(status.note.contains("noise.example.com") && status.note.contains("2.0.0-rc.8"), "{}", status.note);

        // GitHub has the final release: it wins over the host's candidate.
        let status = combine("2.0.0-rc.8", Ok(github("2.0.0", "2.0.0-rc.8")), Some(offer.clone())).unwrap();
        assert_eq!((status.source, status.latest.as_str()), ("github", "2.0.0"));
        assert_eq!(status.for_page()["canInstall"], true);
        assert_eq!(github("2.0.0-rc.9+ui.2", "2.0.0-rc.8").for_page()["canInstall"], false);
        assert_eq!(github("2.0.1-rc.1", "2.0.0").for_page()["canInstall"], false);
        assert_eq!(status.host.as_ref(), Some(&offer), "the host's offer is still reported");

        // GitHub unreachable: the host's offer answers alone, labelled.
        let status = combine("2.0.0-rc.8", Err(anyhow::anyhow!("offline")), Some(offer)).unwrap();
        assert_eq!((status.source, status.update_available), ("host", true));
        assert!(status.note.contains("Couldn’t check GitHub"), "{}", status.note);
        assert!(combine("2.0.0-rc.8", Err(anyhow::anyhow!("offline")), None).is_err());

        // A candidate checking GitHub alone is told what that does not cover.
        let status = combine("2.0.0-rc.8", Ok(github("2.0.0-rc.8", "2.0.0-rc.8")), None).unwrap();
        assert!(!status.update_available && status.source == "github");
        assert!(status.note.contains("server’s download page"), "{}", status.note);
        let status = combine("2.0.0", Ok(github("2.0.0", "2.0.0")), None).unwrap();
        assert_eq!(status.note, "Checked GitHub releases.");
    }

    #[test]
    fn a_host_manifest_is_only_trusted_for_a_plain_file_on_that_server() {
        let ok = "https://noise.example.com";
        let old = parse_host_manifest(ok, &manifest("v2.0.0-rc.7", "Noise-Setup.exe"), "2.0.0-rc.8").unwrap();
        assert!(!old.newer, "an older installer is not offered");
        assert_eq!(old.version, "2.0.0-rc.7");
        for bad_name in ["../Noise.exe", "a/b.exe", "C:\\x.exe", "%2e%2e.exe", ".hidden", "", "x y.exe", "https://evil.example/x.exe"] {
            assert!(parse_host_manifest(ok, &manifest("2.0.1", bad_name), "2.0.0").is_none(), "{bad_name}");
        }
        let long = "9".repeat(65);
        for bad_version in ["", "latest", "2.0.0<script>", "v", long.as_str()] {
            assert!(parse_host_manifest(ok, &manifest(bad_version, "Noise-Setup.exe"), "2.0.0").is_none(), "{bad_version}");
        }
        assert!(parse_host_manifest(ok, &serde_json::json!({"version": "2.0.1", "files": []}), "2.0.0").is_none());
        // Only an HTTPS origin (or a loopback server) with no path.
        for bad_origin in ["http://noise.example.com", "https://noise.example.com/client", "ftp://noise.example.com", "https://user@noise.example.com", "nonsense"] {
            assert!(parse_host_manifest(bad_origin, &manifest("2.0.1", "Noise-Setup.exe"), "2.0.0").is_none(), "{bad_origin}");
        }
        assert!(parse_host_manifest("http://127.0.0.1:8080", &manifest("2.0.1", "Noise-Setup.exe"), "2.0.0").is_some());
        // A missing or malformed hash is reported as none.
        let mut m = manifest("2.0.1", "Noise-Setup.exe");
        m["files"][1]["sha256"] = serde_json::json!("zz");
        assert_eq!(parse_host_manifest(ok, &m, "2.0.0").unwrap().sha256, "");
    }

    #[tokio::test]
    async fn the_host_manifest_is_fetched_with_a_cap() {
        let body = r#"{"version":"9.9.9","files":[{"kind":"setup","name":"Noise-Setup.exe","sha256":""}]}"#;
        let (port, server) = crate::health::test_serve_ok_and_oversize(
            format!("Noise-Desktop/{}", super::super::VERSION),
            Some("application/json"),
            body,
            MAX_MANIFEST_BYTES,
        )
        .await;
        let origin = format!("http://127.0.0.1:{port}");
        let offer = host_offer(&origin, REQUEST_TIMEOUT, "2.0.0").await.unwrap().unwrap();
        assert_eq!(offer.url, format!("{origin}/download/Noise-Setup.exe"));
        assert!(offer.newer);
        let err = host_offer(&origin, REQUEST_TIMEOUT, "2.0.0").await.unwrap_err();
        assert!(format!("{err:#}").contains("response too large"), "{err:#}");
        server.await.unwrap();
        assert!(host_offer("https://noise.example.com/client", REQUEST_TIMEOUT, "2.0.0").await.is_err());
    }

    /// Live: the real GitHub release check over the shared client. Opt-in
    /// (network): `cargo test --features windows-desktop,windows-audio --lib
    /// desktop::updater -- --ignored`.
    #[test]
    #[ignore = "network: contacts api.github.com"]
    fn live_github_release_check() {
        let status = check_latest_release_blocking().expect("live update check");
        assert_eq!(status.current, super::super::VERSION);
        assert!(!status.latest.is_empty());
        assert!(status.url.starts_with("https://"), "{}", status.url);
    }
}
