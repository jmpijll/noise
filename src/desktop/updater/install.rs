//! Windows updates are user initiated. A saved server can mirror Setup.
//! Only the fixed official repository supplies the trusted size and SHA-256.
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde_json::Value;

use super::{
    GITHUB_HOST, MAX_RESPONSE_BYTES, RELEASES_PAGE, REQUEST_TIMEOUT, is_newer, is_prerelease,
};
use crate::health::{ExchangeOpts, exchange_with_location};

const SETUP: &str = "Noise-Setup.exe";
const LIMIT: usize = 128 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(90);

struct Asset {
    url: String,
    size: usize,
    digest: String,
}

struct Prepared {
    version: String,
    doc: u64,
    token: String,
    at: Instant,
    dir: tempfile::TempDir,
    asset: Asset,
}

static READY: Mutex<Option<Prepared>> = Mutex::new(None);

// A foreground or call check may block launch after approval. Reuse that
// approval only for the same document, without extending its lifetime.
pub(crate) fn ready(version: &str, doc: u64, token: &str) -> bool {
    READY.lock().unwrap().as_ref().is_some_and(|p| {
        p.doc == doc && p.token == token && p.version == version && p.at.elapsed() < TTL
    })
}

pub(crate) fn allowed(version: &str, current: &str) -> bool {
    fn number(s: &str) -> bool {
        s.parse::<u16>().is_ok_and(|v| v.to_string() == s)
    }
    let core = if let Some((core, rc)) = version.split_once("-rc.") {
        if !is_prerelease(current) || !number(rc) || rc == "0" || rc.len() > 3 {
            return false;
        }
        core
    } else {
        version
    };
    core.split('.').count() == 3 && core.split('.').all(number) && is_newer(version, current)
}

fn asset(release: &Value, version: &str) -> Result<Asset> {
    ensure!(
        release["tag_name"] == format!("v{version}")
            && release["draft"] == false
            && release["prerelease"] == is_prerelease(version),
        "unexpected release"
    );
    let file = release["assets"]
        .as_array()
        .and_then(|list| list.iter().find(|f| f["name"] == SETUP))
        .ok_or_else(|| anyhow::anyhow!("missing Windows installer"))?;
    let url = format!("{RELEASES_PAGE}/download/v{version}/{SETUP}");
    ensure!(
        file["state"] == "uploaded" && file["browser_download_url"] == url,
        "unexpected installer"
    );
    let size = file["size"].as_u64().unwrap_or_default();
    ensure!((1..=LIMIT as u64).contains(&size), "unexpected size");
    let digest = file["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .unwrap_or("");
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "missing SHA-256"
    );
    Ok(Asset {
        url,
        size: size as usize,
        digest: digest.to_ascii_lowercase(),
    })
}

fn download_location(location: &str) -> bool {
    url::Url::parse(location).is_ok_and(|u| {
        u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && matches!(
                u.host_str(),
                Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
            )
            && u.port().is_none()
            && u.fragment().is_none()
    })
}

impl Asset {
    fn verify(&self, bytes: &[u8]) -> Result<()> {
        ensure!(bytes.len() == self.size, "incorrect download size");
        let sum = ring::digest::digest(&ring::digest::SHA256, bytes);
        ensure!(
            crate::hex_lower(sum.as_ref()) == self.digest,
            "incorrect SHA-256"
        );
        Ok(())
    }
}

// Do not accept an installer URL from the page or follow a mirror redirect.
// A stale mirror is common during a staged rollout. A conflicting digest for
// the exact release, however, must fail before writing anything to disk.
async fn mirror(origin: &str, version: &str, setup: &Asset) -> Result<Option<Vec<u8>>> {
    ensure!(super::host_origin_allowed(origin), "invalid update origin");
    let Ok(Some(offer)) = super::host_offer(origin, REQUEST_TIMEOUT, super::super::VERSION).await
    else {
        return Ok(None);
    };
    if offer.version != version {
        return Ok(None);
    }
    ensure!(
        offer.sha256 == setup.digest,
        "server manifest differs from official release"
    );
    let ua = format!("Noise-Desktop/{}", super::super::VERSION);
    let (status, data, _) = exchange_with_location(
        &offer.url,
        ExchangeOpts {
            body: None,
            accept: "application/octet-stream",
            user_agent: &ua,
            limit: setup.size,
            timeout: Duration::from_secs(120),
            pin: None,
        },
    )
    .await?;
    ensure!(status == 200, "server installer unavailable");
    setup.verify(&data)?;
    Ok(Some(data))
}

async fn download(version: &str, origin: Option<&str>) -> Result<(Asset, Vec<u8>)> {
    let ua = format!("Noise-Desktop/{}", super::super::VERSION);
    let opts = |accept, limit, timeout| ExchangeOpts {
        body: None,
        accept,
        user_agent: &ua,
        limit,
        timeout,
        pin: None,
    };
    let api = format!("https://{GITHUB_HOST}/repos/jmpijll/noise/releases/tags/v{version}");
    let (status, data, _) = exchange_with_location(
        &api,
        opts(
            "application/vnd.github+json",
            MAX_RESPONSE_BYTES,
            REQUEST_TIMEOUT,
        ),
    )
    .await?;
    ensure!(status == 200, "release unavailable");
    let setup = asset(&serde_json::from_slice(&data)?, version)?;
    if let Some(origin) = origin
        && let Some(data) = mirror(origin, version, &setup).await?
    {
        return Ok((setup, data));
    }
    let get = || {
        opts(
            "application/octet-stream",
            setup.size,
            Duration::from_secs(120),
        )
    };
    let (mut status, mut bytes, location) = exchange_with_location(&setup.url, get()).await?;
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        let target = location.unwrap_or_default();
        ensure!(download_location(&target), "unexpected download location");
        (status, bytes, _) = exchange_with_location(&target, get()).await?;
    }
    ensure!(status == 200, "installer unavailable");
    setup.verify(&bytes)?;
    Ok((setup, bytes))
}

// Called only after native approval. Bind it to this page and document.
pub(crate) fn prepare(version: String, origin: Option<&str>, doc: u64, token: String) -> Result<()> {
    ensure!(allowed(&version, super::super::VERSION), "not an upgrade");
    READY.lock().unwrap().take();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (asset, data) = rt.block_on(download(&version, origin))?;
    let root = super::super::config::app_data_dir().join("updates");
    ensure!(root.is_absolute(), "invalid storage path");
    std::fs::create_dir_all(&root)?;
    let dir = tempfile::Builder::new().prefix("setup-").tempdir_in(root)?;
    std::fs::File::create_new(dir.path().join(SETUP))?.write_all(&data)?;
    *READY.lock().unwrap() = Some(Prepared {
        version,
        doc,
        token,
        dir,
        asset,
        at: Instant::now(),
    });
    Ok(())
}

// Burn may reopen its own bundle after CreateProcess returns. Remove the
// installer on the next launch, never while Setup is starting. Only remove
// our fixed file in a real staging directory, never recurse into its contents.
pub(crate) fn cleanup(root: &std::path::Path) {
    use std::os::windows::fs::MetadataExt;
    let Ok(dirs) = std::fs::read_dir(root) else {
        return;
    };
    for entry in dirs.flatten() {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().starts_with("setup-") {
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if meta.is_dir()
            && meta.file_attributes()
                & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
                == 0
        {
            let _ = std::fs::remove_file(path.join(SETUP));
            let _ = std::fs::remove_dir(path);
        }
    }
}

pub(crate) fn launch(version: &str, doc: u64, token: &str) -> Result<()> {
    let update = READY
        .lock()
        .unwrap()
        .take_if(|p| p.doc == doc && p.token == token && p.version == version)
        .ok_or_else(|| anyhow::anyhow!("no matching update"))?;
    ensure!(update.at.elapsed() < TTL, "update expired");
    // Disallow writes and deletion between final verification and CreateProcess.
    let path = update.dir.path().join(SETUP);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)?;
    let mut bytes = Vec::new();
    (&file)
        .take(update.asset.size as u64 + 1)
        .read_to_end(&mut bytes)?;
    update.asset.verify(&bytes)?;
    std::process::Command::new(path)
        .args(["/passive", "/norestart"])
        .current_dir(update.dir.path())
        .spawn()?;
    let _ = update.dir.keep();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_newer_canonical_versions_on_the_current_channel() {
        let current = "2.0.0-rc.11";
        for bad in [
            "2.0.0-rc.11",
            "2.0.0-rc.9",
            "2.0.1-rc.0",
            "2.0.1-dev",
            "3.0.0/../x",
            "3.0",
            "03.0.0",
            "3.0.0?",
        ] {
            assert!(!allowed(bad, current), "{bad}");
        }
        assert!(allowed("2.0.0-rc.12", current));
        assert!(allowed("2.0.0", current));
        assert!(!allowed("2.1.0-rc.12", "2.0.0"));
        assert!(allowed("2.0.1", "2.0.0"));
    }

    #[test]
    fn check_official_asset_and_exact_contents() {
        let release = serde_json::json!({"tag_name":"v3.0.0","draft":false,"prerelease":false,
          "assets":[{"name":SETUP,"state":"uploaded","size":3,
          "browser_download_url":"https://github.com/jmpijll/noise/releases/download/v3.0.0/Noise-Setup.exe",
          "digest":"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}]});
        let a = asset(&release, "3.0.0").unwrap();
        a.verify(b"abc").unwrap();
        for wrong in [b"ab".as_slice(), b"abd", b"abcd"] {
            assert!(a.verify(wrong).is_err());
        }
        assert!(asset(&release, "3.0.1").is_err());
        for key in ["name", "state", "size", "browser_download_url", "digest"] {
            let mut bad = release.clone();
            bad["assets"][0][key] = Value::Null;
            assert!(asset(&bad, "3.0.0").is_err());
        }
        assert!(download_location(
            "https://release-assets.githubusercontent.com/x?a=b"
        ));
        for bad in [
            "http://release-assets.githubusercontent.com/x",
            "https://objects.githubusercontent.com.example/x",
            "https://objects.githubusercontent.com@localhost/x",
            "https://objects.githubusercontent.com:777/x",
        ] {
            assert!(!download_location(bad));
        }
    }

    #[tokio::test]
    async fn server_copy_requires_official_bytes_and_never_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let setup = Asset {
            url: String::new(),
            size: 3,
            digest: crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, b"abc").as_ref()),
        };
        for scenario in ["ok", "stale", "manifest", "corrupt", "redirect"] {
            let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("http://{}", socket.local_addr().unwrap());
            let version = if scenario == "stale" {
                "2.0.0"
            } else {
                "3.0.0"
            };
            let sha = if scenario == "manifest" {
                "0".repeat(64)
            } else {
                setup.digest.clone()
            };
            let manifest=serde_json::json!({"version":version,"files":[{"kind":"setup","name":SETUP,"sha256":sha}]}).to_string();
            let server = tokio::spawn(async move {
                for (file, body) in [
                    ("manifest.json", manifest.as_str()),
                    (SETUP, if scenario == "corrupt" { "bad" } else { "abc" }),
                ] {
                    let (mut stream, _) = socket.accept().await.unwrap();
                    let mut request = vec![0; 2048];
                    let n = stream.read(&mut request).await.unwrap();
                    assert!(
                        request[..n]
                            .starts_with(format!("GET /download/{file} HTTP/1.1").as_bytes())
                    );
                    let status = if scenario == "redirect" && file == SETUP {
                        "302 Found\r\nLocation: https://example.invalid/"
                    } else {
                        "200 OK"
                    };
                    stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                    if matches!(scenario, "stale" | "manifest") {
                        break;
                    }
                }
            });
            let result = mirror(&origin, "3.0.0", &setup).await;
            server.await.unwrap();
            match scenario {
                "ok" => assert_eq!(result.unwrap().unwrap(), b"abc"),
                "stale" => assert!(result.unwrap().is_none()),
                _ => assert!(result.is_err()),
            }
        }
        assert!(
            mirror("https://example.org/path", "3.0.0", &setup)
                .await
                .is_err()
        );
    }

    #[test]
    fn approval_is_scoped_and_staged_bytes_are_rechecked() {
        let root = tempfile::tempdir().unwrap();
        let dir = tempfile::Builder::new()
            .prefix("setup-")
            .tempdir_in(root.path())
            .unwrap();
        let path = dir.path().join(SETUP);
        let digest = crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, b"abc").as_ref());
        std::fs::write(&path, b"bad").unwrap();
        *READY.lock().unwrap() = Some(Prepared {
            doc: 1,
            token: "tab".into(),
            version: "3.0.0".into(),
            dir,
            at: Instant::now(),
            asset: Asset {
                size: 3,
                digest,
                url: String::new(),
            },
        });
        for (v, d, t) in [
            ("3.0.1", 1, "tab"),
            ("3.0.0", 2, "tab"),
            ("3.0.0", 1, "other"),
        ] {
            assert!(!ready(v, d, t));
            assert_eq!(
                launch(v, d, t).unwrap_err().to_string(),
                "no matching update"
            );
        }
        assert!(ready("3.0.0", 1, "tab"));
        READY.lock().unwrap().as_mut().unwrap().at = Instant::now() - TTL;
        assert!(!ready("3.0.0", 1, "tab"));
        READY.lock().unwrap().as_mut().unwrap().at = Instant::now();
        assert_eq!(
            launch("3.0.0", 1, "tab").unwrap_err().to_string(),
            "incorrect SHA-256"
        );
        assert!(!ready("3.0.0", 1, "tab"));
        assert!(!path.exists());
        assert_eq!(
            launch("3.0.0", 1, "tab").unwrap_err().to_string(),
            "no matching update"
        );

        let old = root.path().join("setup-old");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join(SETUP), b"old").unwrap();
        std::fs::write(old.join("keep.txt"), b"keep").unwrap();
        cleanup(root.path());
        assert!(!old.join(SETUP).exists());
        assert!(old.join("keep.txt").exists());
    }

    #[test]
    #[ignore = "network: read-only check of the published RC11 installer, no execution"]
    fn verify_published_setup() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_, data) = rt.block_on(download("2.0.0-rc.11", None)).unwrap();
        assert!(data.starts_with(b"MZ"));
    }
}
