use super::*;

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Operator {
    Account(accounts::AdminCommand),
    Host(HostCommand),
}

pub(super) fn deserialize_double_option<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum HostCommand {
    Status,
    Stop,
    SetStorage {
        max_file_bytes: Option<u64>,
        max_total_bytes: Option<u64>,
        #[serde(default, deserialize_with = "deserialize_double_option")]
        retention_secs: Option<Option<u64>>,
    },
}

pub(super) fn admin_key(directory: &Path) -> Result<String> {
    let bytes = std::fs::read(directory.join("private.der"))?;
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &bytes);
    Ok(URL_SAFE_NO_PAD.encode(ring::hmac::sign(&key, b"Noise local operator v1").as_ref()))
}

pub fn host_running(directory: &Path) -> Result<bool> {
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(directory.join("host.lock"));
    let lock = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    match lock.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// How long an operator command waits for a starting host's `admin.port`:
/// a host that holds `host.lock` writes it once its store is open, which may
/// wait [`STARTUP_DB_BUSY_WAIT`] for a straggler of the last host.
pub(super) const ADMIN_PORT_WAIT: Duration = Duration::from_secs(15);

/// One operator connect attempt, at most; the last one gets only what is
/// left of [`ADMIN_PORT_WAIT`]. A failed one (the port it read may be the
/// last host's, read before a restarting host removed it) is retried against
/// the port read again while the host runs.
pub(super) const ADMIN_CONNECT_ATTEMPT: Duration = Duration::from_secs(2);

/// Remove the last host's `admin.port` (its port is dead). Called with
/// `host.lock` held, before the slow part of startup.
pub(super) fn remove_stale_admin_port(directory: &Path) -> Result<()> {
    let path = directory.join("admin.port");
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(meta) if meta.is_file() => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
        Ok(_) => Err(anyhow!("{} is not a file", path.display())),
    }
}

/// Publish this host's operator port atomically.
pub(super) fn write_admin_port(directory: &Path, port: u16) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    std::io::Write::write_all(&mut file, port.to_string().as_bytes())?;
    file.persist(directory.join("admin.port"))?;
    Ok(())
}

/// The operator port `admin.port` names now, if any.
pub(super) fn read_admin_port(directory: &Path) -> Result<Option<u16>> {
    match std::fs::read_to_string(directory.join("admin.port")) {
        Ok(text) => Ok(text.trim().parse().ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("start the Noise host before using admin"),
    }
}

/// Connect to the operator port once, within `limit`.
pub(super) async fn connect_admin(
    directory: &Path,
    port: u16,
    limit: Duration,
) -> Result<(Endpoint, quinn::Connection)> {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let loopback = crate::transport::NativeTransport::Udp;
    let endpoint = loopback.client(
        address,
        crate::identity::pinned_client_config_for(
            crate::identity::fingerprint(&directory.join("client"))?,
            loopback,
        )?,
    )?;
    let conn = timeout(
        limit,
        endpoint.connect(address, crate::identity::SERVER_NAME)?,
    )
    .await
    .map_err(|_| anyhow!("the Noise host did not answer on port {port}"))??;
    Ok((endpoint, conn))
}

/// Send an operator command to the running host. A host that holds
/// `host.lock` but has not published its port yet (it is starting), or names
/// a port that does not answer (the last host's, read before this one removed
/// it), is waited for: port polling and connecting share one deadline,
/// [`ADMIN_PORT_WAIT`], and the last connect gets only what is left of it
/// (WP14 round 3). A host that is not running is an error at once.
pub async fn local_admin(directory: &Path, command: Value) -> Result<Value> {
    let deadline = Instant::now() + ADMIN_PORT_WAIT;
    let mut failed: Option<anyhow::Error> = None;
    // Only the connect is retried: no command has been sent before it.
    let (endpoint, conn) = loop {
        if !host_running(directory)? {
            return Err(failed.unwrap_or_else(|| anyhow!("start the Noise host before using admin")));
        }
        if let Some(port) = read_admin_port(directory)? {
            let left = deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                match connect_admin(directory, port, left.min(ADMIN_CONNECT_ATTEMPT)).await {
                    Ok(connected) => break connected,
                    Err(e) => failed = Some(e),
                }
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(failed.unwrap_or_else(|| anyhow!("the Noise host is still starting; try again")));
        }
        tokio::time::sleep(left.min(Duration::from_millis(50))).await;
    };
    let payload =
        json!({"session":admin_key(directory)?, "request":{"area":"admin","command":command}});
    let response = request(&conn, &serde_json::to_vec(&payload)?).await?;
    endpoint.close(0u8.into(), b"done");
    Ok(serde_json::from_slice(&response)?)
}
