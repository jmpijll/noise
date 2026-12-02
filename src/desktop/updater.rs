//! Lightweight pure-Rust GitHub Releases update checker using `webpki-roots` + `rustls` + `hyper`.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::Serialize;
use serde_json::Value;
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::TlsConnector;

const GITHUB_HOST: &str = "api.github.com";
const GITHUB_PATH: &str = "/repos/jmpijll/noise/releases/latest";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
    pub url: String,
    pub notes: String,
}

fn parse_semver(tag: &str) -> (u32, u32, u32) {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = clean.split('.').map(|p| {
        p.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(0)
    });
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

pub fn check_latest_release_blocking() -> Result<UpdateStatus> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(check_latest_release())
}

async fn check_latest_release() -> Result<UpdateStatus> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .context("invalid rustls protocol versions")?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tls = TlsConnector::from(Arc::new(config));

    let work = async {
        let tcp = TcpStream::connect((GITHUB_HOST, 443))
            .await
            .context("could not reach api.github.com")?;
        let server_name = ServerName::try_from(GITHUB_HOST.to_owned())
            .map_err(|_| anyhow::anyhow!("invalid GitHub TLS name"))?;
        let stream = tls
            .connect(server_name, tcp)
            .await
            .context("GitHub TLS handshake failed")?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .context("GitHub HTTP handshake failed")?;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let req = Request::builder()
            .method("GET")
            .uri(GITHUB_PATH)
            .header("Host", GITHUB_HOST)
            .header("Accept", "application/vnd.github+json")
            .header("Accept-Encoding", "identity")
            .header("Connection", "close")
            .header("User-Agent", concat!("Noise-Desktop/", env!("CARGO_PKG_VERSION")))
            .body(Empty::<Bytes>::new())
            .context("failed to build update request")?;

        let resp = sender
            .send_request(req)
            .await
            .context("update request failed")?;
        let status = resp.status();
        let mut body = resp.into_body();
        let mut buf = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.context("failed reading update body")?;
            if let Some(chunk) = frame.data_ref() {
                if buf.len() + chunk.len() > 256 * 1024 {
                    bail!("update response too large");
                }
                buf.extend_from_slice(chunk);
            }
        }
        if status != StatusCode::OK {
            bail!("GitHub returned HTTP {}", status.as_u16());
        }
        let val: Value = serde_json::from_slice(&buf).context("invalid GitHub release JSON")?;
        let current = env!("CARGO_PKG_VERSION").to_owned();
        let tag = val
            .get("tag_name")
            .and_then(Value::as_str)
            .unwrap_or(&current)
            .trim()
            .to_owned();
        let latest = tag.trim_start_matches(['v', 'V']).to_owned();
        let url = val
            .get("html_url")
            .and_then(Value::as_str)
            .filter(|u| u.starts_with("https://"))
            .unwrap_or("https://github.com/jmpijll/noise/releases")
            .to_owned();
        let notes = val
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(160)
            .collect();
        let update_available = parse_semver(&latest) > parse_semver(&current);
        Ok(UpdateStatus {
            current,
            latest,
            update_available,
            url,
            notes,
        })
    };

    timeout(Duration::from_secs(8), work)
        .await
        .map_err(|_| anyhow::anyhow!("update check timed out"))?
}
