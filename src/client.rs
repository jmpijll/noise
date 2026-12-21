//! Pin and saved membership used by the native command-line clients.
pub mod playback;
pub mod publish;
pub mod uplink;

use std::{io::Read, path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use quinn::{Connection, ConnectionError, Endpoint};
use serde::{Deserialize, Serialize};

use crate::{identity, transport};

#[derive(Clone, Deserialize, Serialize)]
pub struct Login {
    pub address: String,
    pub pin: String,
    #[serde(default)]
    pub invite_hash: String,
    pub session: String,
    #[serde(default)]
    pub transport: transport::NativeTransport,
}

impl Login {
    pub fn load(path: &Path) -> Result<Self> {
        Ok(serde_json::from_reader(
            std::fs::File::open(path)?.take(4096),
        )?)
    }
}

pub async fn connect(address: &str, pin: identity::Fingerprint) -> Result<(Endpoint, Connection)> {
    connect_with(address, pin, transport::NativeTransport::configured()?).await
}

pub async fn connect_with(
    address: &str,
    pin: identity::Fingerprint,
    mode: transport::NativeTransport,
) -> Result<(Endpoint, Connection)> {
    connect_pinned(address, pin, mode, false).await
}

/// Connect a frame publisher with ordered equal-priority TCP-carried streams.
pub async fn connect_video_publisher(
    address: &str,
    pin: identity::Fingerprint,
    mode: transport::NativeTransport,
) -> Result<(Endpoint, Connection)> {
    connect_pinned(address, pin, mode, true).await
}

pub(crate) const HELPER_ORIGIN: &str = "NOISE_DESKTOP_HELPER_ORIGIN";

fn permitted_destination(addr: std::net::SocketAddr, origin: Option<&std::ffi::OsStr>) -> bool {
    // Standalone CLI callers supply their own destination. Desktop helpers
    // receive a relay host from the server, so check every resolved address.
    origin.is_none_or(|value| crate::health::probe::unsafe_target(addr, value == "local").is_none())
}

#[test]
fn desktop_relay_policy_follows_the_origin_for_each_resolved_address() {
    for raw in ["127.0.0.1:5000", "[::1]:5000", "[::ffff:127.0.0.1]:5000"] {
        let addr = raw.parse().unwrap();
        assert!(permitted_destination(addr, None));
        assert!(permitted_destination(addr, Some("local".as_ref())));
        assert!(!permitted_destination(addr, Some("remote".as_ref())));
    }
    for scope in ["local", "remote"] {
        assert!(!permitted_destination("0.0.0.0:5000".parse().unwrap(), Some(scope.as_ref())));
        assert!(permitted_destination("192.0.2.1:5000".parse().unwrap(), Some(scope.as_ref())));
    }
}

async fn connect_pinned(
    address: &str,
    pin: identity::Fingerprint,
    mode: transport::NativeTransport,
    ordered_video: bool,
) -> Result<(Endpoint, Connection)> {
    let config = identity::pinned_config(pin, mode, ordered_video)?;
    let origin = std::env::var_os(HELPER_ORIGIN);
    for addr in tokio::net::lookup_host(address).await? {
        if !permitted_destination(addr, origin.as_deref()) {
            continue;
        }
        let endpoint = mode.client(addr, config.clone())?;
        let handshake = endpoint.connect(addr, identity::SERVER_NAME)?;
        match tokio::time::timeout(Duration::from_secs(5), handshake).await {
            Ok(Ok(conn)) => return Ok((endpoint, conn)),
            Ok(Err(ConnectionError::TimedOut)) | Err(_) => continue,
            Ok(Err(e)) => return Err(e).context("connecting to the pinned Noise server"),
        }
    }
    bail!("server unreachable")
}

#[cfg(feature = "opus-audio")]
pub mod audio;
