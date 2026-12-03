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

async fn connect_pinned(
    address: &str,
    pin: identity::Fingerprint,
    mode: transport::NativeTransport,
    ordered_video: bool,
) -> Result<(Endpoint, Connection)> {
    let config = identity::pinned_config(pin, mode, ordered_video)?;
    for addr in tokio::net::lookup_host(address).await? {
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
