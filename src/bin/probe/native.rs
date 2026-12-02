use std::{io::Write, path::Path, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use noise_relay::{
    client::{self, Login},
    identity,
    invite::{self, Invite},
    product, transport,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

fn prepare(path: &Path, invite: &Invite<'_>) -> Result<Login> {
    let digest = URL_SAFE_NO_PAD.encode(ring::digest::digest(
        &ring::digest::SHA256,
        invite.token.as_bytes(),
    ));
    let pin = invite::format_pin(&invite.pin);
    if !path.exists() {
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow!("random generator unavailable"))?;
        let login = Login {
            address: invite.address.into(),
            pin: pin.clone(),
            invite_hash: digest.clone(),
            session: URL_SAFE_NO_PAD.encode(bytes),
            transport: invite.transport,
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut temp, &login)?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(path) {
            Ok(_) => {
                #[cfg(unix)]
                std::fs::File::open(parent)?.sync_all()?;
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    let login = Login::load(path)?;
    ensure!(
        login.pin == pin && login.invite_hash == digest && login.transport == invite.transport,
        "this credential file belongs to another invite"
    );
    Ok(login)
}

async fn rpc(
    address: &str,
    pin: identity::Fingerprint,
    mode: transport::NativeTransport,
    msg: Value,
) -> Result<Value> {
    let payload = serde_json::to_vec(&msg)?;
    let (endpoint, conn) = client::connect_with(address, pin, mode).await?;
    let response = product::request(&conn, &payload).await?;
    let value: Value = serde_json::from_slice(&response)?;
    endpoint.close(0u8.into(), b"request complete");
    endpoint.wait_idle().await;
    ensure!(
        value["ok"] == true,
        "{}",
        value["error"].as_str().unwrap_or("request failed")
    );
    Ok(value["result"].clone())
}

pub async fn join(file: &Path, name: &str) -> Result<()> {
    let bytes = product::read_request(std::io::stdin().lock())?;
    let invite = Invite::parse(std::str::from_utf8(&bytes)?)?;
    let login = prepare(file, &invite)?;
    let result = rpc(
        invite.address,
        invite.pin,
        invite.transport,
        json!({"request":{"area":"account","command":{
        "op":"join","display_name":name,"join_secret":login.session,"invite":invite.token}}}),
    )
    .await?;
    println!("{result}");
    Ok(())
}

/// Sign in using a known pinned server address and create a fresh device credential.
pub async fn sign_in(server: &Path, destination: &Path, username: &str) -> Result<()> {
    ensure!(
        !destination.try_exists()?,
        "new credential file already exists"
    );
    let mut login = Login::load(server)?;
    let pin = invite::parse_pin(&login.pin)?;
    let mode = login.transport.with_env_override()?;
    let dir = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut output = tempfile::NamedTempFile::new_in(dir)?;
    let input = product::read_request(std::io::stdin().lock())?;
    let password = std::str::from_utf8(&input)?.trim_end_matches(['\r', '\n']);
    let mut result = rpc(&login.address,pin,mode,json!({"request":{"area":"account","command":{"op":"sign_in","username":username,"password":password}}})).await?;
    login.session = result["token"]
        .take()
        .as_str()
        .context("missing sign-in token")?
        .to_owned();
    login.invite_hash.clear();
    login.transport = mode;
    let saved = (|| -> Result<()> {
        serde_json::to_writer(&mut output, &login)?;
        output.flush()?;
        output.as_file().sync_all()?;
        output.persist_noclobber(destination)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if saved.is_err() {
        let _=rpc(&login.address,pin,mode,json!({"session":login.session,"request":{"area":"account","command":{"op":"sign_out"}}})).await;
    }
    saved?;
    println!(
        "{}",
        json!({"member_id":result["member_id"],"username":result["username"]})
    );
    Ok(())
}

pub(super) fn clear_saved_session(file: &Path, login: &Login) -> Result<()> {
    let mut saved = Login::load(file)?;
    ensure!(
        saved.pin == login.pin && saved.session == login.session,
        "credential changed during sign-out"
    );
    saved.session.clear();
    let parent = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut tmp, &saved)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(file)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub async fn call(file: &Path, address: Option<&str>) -> Result<()> {
    let login = Login::load(file)?;
    let mode = login.transport.with_env_override()?;
    let address = address.unwrap_or(&login.address);
    ensure!(invite::valid_address(address), "expected a host and port");
    let pin = invite::parse_pin(&login.pin)?;
    let bytes = product::read_request(std::io::stdin().lock())?;
    let request: Value =
        serde_json::from_slice(&bytes).context("expected a request with area and command")?;
    let mut result = rpc(
        address,
        pin,
        mode,
        json!({"session":login.session,"request":request}),
    )
    .await?;
    if let Some(token) = result["invite"].as_str() {
        result["url"] = Invite::new(address, pin, token)?
            .with_transport(mode)
            .link()
            .into();
    }
    println!("{result}");
    Ok(())
}

/// Persistent multiplexed RPC worker over one pinned QUIC/TCP connection.
/// Reads compact NDJSON requests `{"id":N,"request":{"area":...,"command":...}}` from stdin
/// and emits `{"id":N,"ok":true,"result":...}` or `{"id":N,"ok":false,"error":"..."}` on stdout.
pub async fn session(file: &Path, address: Option<&str>) -> Result<()> {
    let login = Login::load(file)?;
    let mode = login.transport.with_env_override()?;
    let address = address.unwrap_or(&login.address).to_owned();
    ensure!(invite::valid_address(&address), "expected a host and port");
    let pin = invite::parse_pin(&login.pin)?;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(64);
    std::thread::spawn(move || {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let trimmed = line.trim_start_matches('\u{feff}').trim();
            if trimmed.is_empty() {
                continue;
            }
            if tx.blocking_send(trimmed.to_owned()).is_err() {
                break;
            }
        }
    });

    let mut link: Option<(quinn::Endpoint, quinn::Connection)> = None;
    let mut stdout = std::io::stdout().lock();

    while let Some(line) = rx.recv().await {
        let parsed: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                writeln!(stdout, "{}", json!({"id":0,"ok":false,"error":format!("invalid request: {e}")}))?;
                stdout.flush()?;
                continue;
            }
        };
        let id = parsed["id"].as_u64().unwrap_or(0);
        let request = parsed["request"].clone();
        let envelope = json!({"session": login.session, "request": request});
        let payload = match serde_json::to_vec(&envelope) {
            Ok(p) => p,
            Err(e) => {
                writeln!(stdout, "{}", json!({"id":id,"ok":false,"error":e.to_string()}))?;
                stdout.flush()?;
                continue;
            }
        };

        let mut response: Option<Result<Vec<u8>>> = None;
        for attempt in 0..2 {
            let need_connect = link
                .as_ref()
                .is_none_or(|(_, c)| c.close_reason().is_some());
            if need_connect {
                if let Some((ep, _)) = link.take() {
                    ep.close(0u8.into(), b"reconnect");
                }
                match client::connect_with(&address, pin, mode).await {
                    Ok(pair) => link = Some(pair),
                    Err(e) => {
                        response = Some(Err(e));
                        break;
                    }
                }
            }
            let Some((_, conn)) = link.as_ref() else {
                break;
            };
            match product::request(conn, &payload).await {
                Ok(bytes) => {
                    response = Some(Ok(bytes));
                    break;
                }
                Err(e) => {
                    if let Some((ep, _)) = link.take() {
                        ep.close(0u8.into(), b"reset");
                    }
                    response = Some(Err(e));
                    if attempt == 0 && !need_connect {
                        continue;
                    }
                    break;
                }
            }
        }

        let out = match response {
            Some(Ok(bytes)) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(mut value) if value["ok"] == true => {
                    if let Some(token) = value["result"]["invite"].as_str()
                        && let Ok(inv) = Invite::new(&address, pin, token)
                    {
                        value["result"]["url"] = inv.with_transport(mode).link().into();
                    }
                    json!({"id": id, "ok": true, "result": value["result"]})
                }
                Ok(value) => json!({
                    "id": id,
                    "ok": false,
                    "error": value["error"].as_str().unwrap_or("request failed"),
                }),
                Err(e) => json!({"id": id, "ok": false, "error": e.to_string()}),
            },
            Some(Err(e)) => json!({"id": id, "ok": false, "error": e.to_string()}),
            None => json!({"id": id, "ok": false, "error": "connection unavailable"}),
        };
        writeln!(stdout, "{out}")?;
        stdout.flush()?;
    }

    if let Some((ep, _)) = link.take() {
        ep.close(0u8.into(), b"session closed");
        ep.wait_idle().await;
    }
    Ok(())
}

pub async fn media(
    file: &Path,
    channel: i64,
    rate: u32,
    seconds: u32,
    download: Option<(i64, &str)>,
) -> Result<()> {
    ensure!(
        matches!(rate, 25 | 50 | 100) && (1..=120).contains(&seconds),
        "expected 25, 50 or 100 Mbps and 1 through 120 seconds"
    );
    let login = Login::load(file)?;
    let mode = login.transport.with_env_override()?;
    let address = tokio::net::lookup_host(&login.address)
        .await?
        .next()
        .context("server address unavailable")?;
    let config = identity::pinned_client_config_for(invite::parse_pin(&login.pin)?, mode)?;
    let endpoint = mode.client(address, config.clone())?;
    let access = super::load::Access::Member {
        session: &login.session,
        transport: mode,
        channel,
    };
    let load = super::load::run(
        &endpoint,
        config.clone(),
        address,
        access,
        rate,
        seconds,
        true,
    );
    let measured = async {
        if let Some((channel, id)) = download {
            let background = mode.client(address, config)?;
            let conn = background.connect(address, identity::SERVER_NAME)?.await?;
            let mut total = 0u64;
            let mut files = 0u64;
            let mut offset = 0u64;
            let worker = async {
                use base64::engine::general_purpose::STANDARD;
                loop {
                    let msg = json!({"session":login.session,"request":{"area":"history","command":{
                        "op":"download_chunk","channel_id":channel,"attachment_id":id,"offset":offset}}});
                    let bytes = product::request(&conn, &serde_json::to_vec(&msg)?).await?;
                    let reply: Value = serde_json::from_slice(&bytes)?;
                    ensure!(
                        reply["ok"] == true,
                        "background download failed: {}",
                        reply["error"]
                    );
                    let data = &reply["result"];
                    let chunk =
                        STANDARD.decode(data["data_b64"].as_str().context("missing file data")?)?;
                    ensure!(
                        !chunk.is_empty() && data["offset"] == offset,
                        "expected nonempty sequential attachment"
                    );
                    total += chunk.len() as u64;
                    offset += chunk.len() as u64;
                    if data["eof"] == true {
                        files += 1;
                        offset = 0;
                    }
                }
            };
            let result: Result<()> =
                tokio::select! { result = load => result, result = worker => result };
            result?;
            println!(
                "backfill_raw_bytes={total} complete_downloads={files} partial_file_bytes={offset}"
            );
        } else {
            load.await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let result =
        tokio::time::timeout(Duration::from_secs(u64::from(seconds) + 25), measured).await?;
    endpoint.close(0u8.into(), b"probe complete");
    result
}
