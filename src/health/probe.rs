//! Outside reachability probes, run by a member's Windows app after the
//! member accepted the owner's request (owner decision 5).
//!
//! Every target comes from the server the app has open, and from that
//! server's own configuration: the app itself sends `accept_reachability`
//! to the open server's origin with the member's session ([`accept`], HTTPS,
//! or plain HTTP only on this machine) and probes what the server answers,
//! never addresses a page passes in. The native target is the server's
//! public native endpoint (`NOISE_NATIVE_PUBLIC_ADDR`, else the server's
//! host name on the Windows app's port); the WebRTC target is the gateway's
//! advertised address (`NOISE_RTC_PUBLIC_ADDR`); the HTTPS target is the
//! open origin. A target that fails a safety check (an unspecified,
//! multicast or broadcast address, port 0, or loopback while the server is
//! not on this machine) is not contacted and reports as untested, with the
//! reason; so is a native endpoint the server reports as invalid. The
//! native probe tries every address the host name resolves to, within its
//! time budget. The native probe carries the request's token over the
//! pinned connection; the WebRTC datagram carries only a proof of it (see
//! [`super::PROBE_MAGIC`]). Neither carries anything about the member; the
//! host sees the probe's source address only to classify it as inside or
//! outside its network, and does not store it.
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{identity::Fingerprint, transport::NativeTransport};

const STEP: Duration = Duration::from_secs(5);
const ACCEPT_LIMIT: usize = 64 * 1024;

/// What the app was asked to test.
#[derive(Clone)]
pub struct Plan {
    /// Host name (or address) of the open server, from its origin.
    pub host: String,
    /// `https://host[:port]` of the open server, when it uses HTTPS.
    pub https_origin: Option<String>,
    /// The server's public native endpoint, or why the server has none to
    /// test (an invalid `NOISE_NATIVE_PUBLIC_ADDR`).
    pub native: Result<(String, u16), String>,
    pub transport: NativeTransport,
    pub pin: Fingerprint,
    pub webrtc: Option<SocketAddr>,
    pub token: [u8; 16],
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("host", &self.host)
            .field("https_origin", &self.https_origin)
            .field("native", &self.native)
            .field("transport", &self.transport)
            .field("webrtc", &self.webrtc)
            // The token is a bearer secret for the probe: never printed.
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    /// Not sent: the target failed the safety check (`detail` says why).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cert_not_after_ms: Option<i64>,
    /// The HTTPS leg: the exact origin tested (the open server's). The host
    /// files the result under it, and only if it is one of its origins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl Outcome {
    fn from(result: Result<Option<i64>>) -> Self {
        match result {
            Ok(cert) => Self {
                ok: true,
                cert_not_after_ms: cert,
                ..Self::default()
            },
            Err(error) => Self {
                detail: Some(short(&error.to_string())),
                ..Self::default()
            },
        }
    }

    /// A native result whose every address was refused by the safety check.
    fn or_skipped(self) -> Self {
        match self.detail.as_deref().and_then(|d| d.strip_prefix(SKIPPED)) {
            Some(why) => Self::skipped(&format!("not tested: the Windows app endpoint is {why}")),
            None => self,
        }
    }

    fn skipped(why: &str) -> Self {
        Self {
            skipped: true,
            detail: Some(short(why)),
            ..Self::default()
        }
    }
}

fn short(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect()
}

/// Why the app must not send a probe to `addr`, if it must not. A loopback
/// target is allowed only when the open server is itself on this machine.
pub fn unsafe_target(addr: SocketAddr, server_is_local: bool) -> Option<&'static str> {
    let ip = addr.ip().to_canonical();
    if addr.port() == 0 {
        Some("port 0")
    } else if ip.is_unspecified() {
        Some("an unspecified address")
    } else if ip.is_multicast() {
        Some("a multicast address")
    } else if matches!(ip, IpAddr::V4(v4) if v4.is_broadcast()) {
        Some("a broadcast address")
    } else if ip.is_loopback() && !server_is_local {
        Some("a loopback address while the server is elsewhere")
    } else {
        None
    }
}

/// Ask the open server (`origin`) to accept reachability request
/// `request_id` for the member signed in with `session`, and return its
/// reply: the token and the server's own endpoints to probe.
pub async fn accept(origin: &str, request_id: i64, session: &str) -> Result<Value> {
    let body = serde_json::to_vec(&json!({"session": session, "request": {"area": "health",
        "command": {"op": "accept_reachability", "request_id": request_id}}}))?;
    let url = format!("{}{}", origin.trim_end_matches('/'), crate::web::API_PATH);
    let (status, data) = super::exchange(&url, Some(body), "application/json", ACCEPT_LIMIT)
        .await
        .map_err(|e| anyhow::anyhow!("could not reach the server ({})", short(&e.to_string())))?;
    let reply: Value = serde_json::from_slice(&data)
        .map_err(|_| anyhow::anyhow!("the server answered HTTP {status}"))?;
    if reply["ok"] != true {
        bail!(
            "the server refused the test ({})",
            short(reply["error"].as_str().unwrap_or("unknown error"))
        );
    }
    Ok(reply["result"].clone())
}

/// Build a plan from the host's reply to `accept_reachability` and the open
/// server's origin. Refuses a reply that does not fit.
pub fn plan(origin: &str, accepted: &Value) -> Result<Plan> {
    let url = url::Url::parse(origin).context("invalid server origin")?;
    let host = url.host_str().context("server origin has no host")?.to_owned();
    let https_origin = (url.scheme() == "https").then(|| url.origin().ascii_serialization());
    let token = accepted["token"]
        .as_str()
        .and_then(super::unhex16)
        .context("missing probe token")?;
    let pin = crate::invite::parse_pin(accepted["pin"].as_str().unwrap_or_default())?;
    let native = if let Some(why) = accepted["native"]["untested"].as_str() {
        Err(short(why))
    } else {
        let native_port = accepted["native"]["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0)
            .context("missing native port")?;
        let native_host = match accepted["native"]["host"].as_str() {
            None => host.trim_start_matches('[').trim_end_matches(']').to_owned(),
            Some(name) => {
                let bare = name.trim_start_matches('[').trim_end_matches(']');
                ensure!(
                    bare.parse::<IpAddr>().is_ok() || crate::invite::valid_address(&format!("{bare}:{native_port}")),
                    "invalid native host"
                );
                bare.to_owned()
            }
        };
        Ok((native_host, native_port))
    };
    let transport = match accepted["native"]["transport"].as_str() {
        Some("tcp") => NativeTransport::Tcp,
        Some("udp") => NativeTransport::Udp,
        _ => bail!("unknown native transport"),
    };
    let webrtc = match accepted["webrtc"].as_str() {
        Some(addr) => Some(addr.parse().context("invalid WebRTC address")?),
        None => None,
    };
    Ok(Plan {
        host,
        https_origin,
        native,
        transport,
        pin,
        webrtc,
        token,
    })
}

/// Run every probe of `plan` and return the report for
/// `report_reachability` (`{native, webrtc, https}`).
pub async fn run(plan: &Plan, roots: Option<rustls::RootCertStore>) -> Value {
    let local = super::loopback_host(&plan.host);
    let native = match &plan.native {
        Err(why) => Outcome::skipped(&format!("not tested: {why}")),
        Ok((host, port)) => {
            let resolved: Vec<SocketAddr> =
                tokio::time::timeout(STEP, tokio::net::lookup_host((host.as_str(), *port)))
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .map(Iterator::collect)
                    .unwrap_or_default();
            if resolved.is_empty() {
                Outcome::from(Err(anyhow::anyhow!("could not resolve {host}")))
            } else {
                Outcome::from(
                    native_any(&resolved, local, STEP * 2, |addr| native(addr, plan.transport, plan.pin, &plan.token))
                        .await
                        .map(|()| None),
                )
                .or_skipped()
            }
        }
    };
    let webrtc = match plan.webrtc {
        None => None,
        Some(addr) => Some(match unsafe_target(addr, local) {
            Some(why) => Outcome::skipped(&format!("not tested: the WebRTC address is {why}")),
            None => Outcome::from(webrtc(addr, &plan.token).await.map(|()| None)),
        }),
    };
    let https = match &plan.https_origin {
        None => None,
        Some(origin) => Some(Outcome {
            origin: Some(origin.clone()),
            ..Outcome::from(https(origin, roots).await.map(Some))
        }),
    };
    json!({"native": native, "webrtc": webrtc, "https": https})
}

const SKIPPED: &str = "unsafe target: ";

/// Try `probe` on each address a host name resolved to, in order, until one
/// succeeds, within `budget` overall: each try gets an equal share of what
/// is left, so a dead first address cannot use up the time of a good one.
/// Addresses that fail [`unsafe_target`] are never contacted; when none is
/// left the error starts with [`SKIPPED`]. The last failure is returned.
pub async fn native_any<F, Fut>(addrs: &[SocketAddr], server_is_local: bool, budget: Duration, mut probe: F) -> Result<()>
where
    F: FnMut(SocketAddr) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let mut eligible = Vec::new();
    let mut refused = None;
    for &addr in addrs {
        match unsafe_target(addr, server_is_local) {
            Some(why) => refused = refused.or(Some(why)),
            None if !eligible.contains(&addr) => eligible.push(addr),
            None => {}
        }
    }
    if eligible.is_empty() {
        bail!("{SKIPPED}{}", refused.unwrap_or("no address"));
    }
    let deadline = tokio::time::Instant::now() + budget;
    let mut last = None;
    for (i, &addr) in eligible.iter().enumerate() {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let share = left / (eligible.len() - i) as u32;
        match tokio::time::timeout(share, probe(addr)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => last = Some(error),
            Err(_) => last = Some(anyhow::anyhow!("no reply from {addr}")),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no reply")))
}

/// A pinned native connection to `addr` and the host's `probe` request with
/// the token. The host records it with the source address's vantage.
pub async fn native(
    addr: SocketAddr,
    transport: NativeTransport,
    pin: Fingerprint,
    token: &[u8; 16],
) -> Result<()> {
    let endpoint = transport.client(
        addr,
        crate::identity::pinned_client_config_for(pin, transport)?,
    )?;
    let result = async {
        let conn = tokio::time::timeout(STEP, endpoint.connect(addr, crate::identity::SERVER_NAME)?)
            .await
            .map_err(|_| anyhow::anyhow!("no reply from {addr}"))??;
        let request = json!({"session": null, "request": {"area": "health",
            "command": {"op": "probe", "token": super::hex(token)}}});
        let reply = crate::product::request(&conn, &serde_json::to_vec(&request)?).await?;
        conn.close(0u8.into(), b"probe done");
        let reply: Value = serde_json::from_slice(&reply)?;
        ensure!(reply["ok"] == true, "the server did not recognise the probe");
        Ok(())
    }
    .await;
    endpoint.close(0u8.into(), b"probe done");
    result
}

/// A probe datagram to the WebRTC port, proving the token with a fresh
/// nonce; the gateway answers a valid proof while the token is live, with
/// a reply only the token holder can make. Three tries, each its own nonce.
pub async fn webrtc(addr: SocketAddr, token: &[u8; 16]) -> Result<()> {
    let bind: SocketAddr = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }.parse()?;
    let socket = tokio::net::UdpSocket::bind(bind).await?;
    socket.connect(addr).await?;
    let random = ring::rand::SystemRandom::new();
    let mut reply = [0u8; 64];
    let mut expected = Vec::new();
    for _ in 0..3 {
        let nonce: [u8; 16] = ring::rand::generate(&random)
            .map_err(|_| anyhow::anyhow!("no random numbers"))?
            .expose();
        socket.send(&super::probe_datagram(token, &nonce)).await?;
        expected.push(super::probe_reply(token, &nonce));
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        // A late reply to an earlier try counts too; anything else is
        // skipped until this try's time is up.
        while let Ok(Ok(n)) = tokio::time::timeout_at(deadline, socket.recv(&mut reply)).await {
            if expected.iter().any(|e| reply[..n] == e[..]) {
                return Ok(());
            }
        }
    }
    bail!("no reply from {addr}/udp")
}

/// A TLS handshake with the public origin, verified against the web roots
/// (or `roots`, for tests). Returns the leaf certificate's expiry.
pub async fn https(origin: &str, roots: Option<rustls::RootCertStore>) -> Result<i64> {
    use x509_cert::{Certificate, der::Decode};
    let url = url::Url::parse(origin)?;
    ensure!(url.scheme() == "https", "not an HTTPS origin");
    let host = url.host_str().context("no host")?.to_owned();
    let dial = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    let port = url.port_or_known_default().unwrap_or(443);
    let tls = match roots {
        Some(roots) => {
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
            tokio_rustls::TlsConnector::from(Arc::new(config))
        }
        None => super::web_tls()?,
    };
    let name = rustls::pki_types::ServerName::try_from(dial.clone())?;
    let work = async {
        let tcp = tokio::net::TcpStream::connect((dial.as_str(), port))
            .await
            .with_context(|| format!("no reply from {host}:{port}"))?;
        let tls = tls
            .connect(name, tcp)
            .await
            .context("TLS handshake failed")?;
        let (_, session) = tls.get_ref();
        let leaf = session
            .peer_certificates()
            .and_then(|c| c.first())
            .context("no certificate")?;
        let cert = Certificate::from_der(leaf).context("unreadable certificate")?;
        let until = cert
            .tbs_certificate()
            .validity()
            .not_after
            .to_unix_duration()
            .as_millis() as i64;
        Ok::<_, anyhow::Error>(until)
    };
    tokio::time::timeout(STEP * 2, work)
        .await
        .map_err(|_| anyhow::anyhow!("no reply from {host}:{port}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probe_accept_enforces_user_agent_and_body_cap() {
        assert_eq!(ACCEPT_LIMIT, 64 * 1024);
        assert_eq!(STEP * 2, Duration::from_secs(10));

        let (port, server) = super::super::test_serve_ok_and_oversize(
            super::super::NOISE_USER_AGENT.to_owned(),
            Some("application/json"),
            r#"{"ok":true,"result":{"token":"00112233445566778899aabbccddeeff"}}"#,
            ACCEPT_LIMIT,
        )
        .await;
        let origin = format!("http://127.0.0.1:{port}");
        let accepted = accept(&origin, 1, "sess").await.unwrap();
        assert_eq!(accepted["token"], "00112233445566778899aabbccddeeff");
        let err = accept(&origin, 1, "sess").await.unwrap_err();
        assert!(err.to_string().contains("response too large"), "{err}");
        server.await.unwrap();
    }
}
