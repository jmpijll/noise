//! Pinned QUIC host and client plumbing shared by the streaming and
//! voice_preview targets. The including target supplies its own `WAIT`.
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use noise_relay::{
    identity::{self, Fingerprint},
    product, transport,
};
use quinn::{Connection, Endpoint};
use serde_json::{Value, json};
use tokio::{task::JoinHandle, time::timeout};

use super::WAIT;

pub struct Host {
    pub dir: PathBuf,
    pub endpoint: Endpoint,
    pub addr: SocketAddr,
    pub task: JoinHandle<Result<()>>,
}

impl Host {
    pub async fn start(dir: &Path, budget: Option<u32>, hooks: product::PresenceHooks) -> Result<Self> {
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(dir)?)?;
        let addr = endpoint.local_addr()?;
        let owned = dir.to_path_buf();
        let serving = endpoint.clone();
        let task = tokio::spawn(async move {
            product::serve_with_hooks(serving, &owned, budget, hooks).await
        });
        let host = Self {
            dir: dir.to_path_buf(),
            endpoint,
            addr,
            task,
        };
        let probe = Client::connect(&host).await?;
        ensure!(
            product::request(&probe.conn, b"PING").await? == b"PONG",
            "host not ready"
        );
        probe.close();
        Ok(host)
    }

    pub fn fingerprint(&self) -> Fingerprint {
        identity::fingerprint(&self.dir.join("client")).unwrap()
    }

    pub async fn stop(self) -> Result<()> {
        self.endpoint.close(0u8.into(), b"test host stopping");
        timeout(WAIT, self.task)
            .await
            .context("host did not stop")???;
        drop(self.endpoint);
        Ok(())
    }
}

pub struct Client {
    pub endpoint: Endpoint,
    pub conn: Connection,
}

impl Client {
    pub async fn connect(host: &Host) -> Result<Self> {
        let mode = transport::NativeTransport::configured()?;
        let endpoint = mode.client(
            host.addr,
            identity::pinned_client_config_for(host.fingerprint(), mode)?,
        )?;
        let conn = timeout(WAIT, endpoint.connect(host.addr, identity::SERVER_NAME)?)
            .await
            .context("connect timed out")??;
        Ok(Self { endpoint, conn })
    }

    pub async fn call(&self, session: Option<&str>, area: &str, command: Value) -> Result<Value> {
        let envelope = json!({"session": session, "request": {"area": area, "command": command}});
        let bytes = product::request(&self.conn, &serde_json::to_vec(&envelope)?).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn close(&self) {
        self.conn.close(0u8.into(), b"client done");
        self.endpoint.close(0u8.into(), b"client done");
    }
}
