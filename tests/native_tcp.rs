use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, ensure};
use noise_relay::{identity, invite::Invite, transport::NativeTransport};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

async fn request(bin: &str, args: &[&str], input: &str, mode: Option<&str>) -> Result<Value> {
    let mut command = Command::new(bin);
    command.env_remove("NOISE_NATIVE_TRANSPORT");
    if let Some(mode) = mode {
        command.env("NOISE_NATIVE_TRANSPORT", mode);
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).await?;
    drop(stdin);
    let output = timeout(Duration::from_secs(15), child.wait_with_output()).await??;
    ensure!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[tokio::test]
async fn tcp_invite_selects_transport_and_persists_it_for_new_processes() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let dir = scratch.path().join("host");
    identity::initialize(&dir)?;
    let path = |p: &Path| p.to_str().unwrap().to_owned();
    let directory = path(&dir);
    let owner = path(&scratch.path().join("owner.json"));
    let member = path(&scratch.path().join("member.json"));
    let server = env!("CARGO_BIN_EXE_noise-server");
    let client = env!("CARGO_BIN_EXE_noise-probe");
    let bootstrap = request(
        server,
        &["bootstrap", &directory, "127.0.0.1:1"],
        "",
        Some("tcp"),
    )
    .await?;
    let owner_link = bootstrap["url"].as_str().context("bootstrap URL")?;
    assert_eq!(Invite::parse(owner_link)?.transport, NativeTransport::Tcp);
    let mut host = Command::new(server)
        .args(["host", &directory, "127.0.0.1:0"])
        .env("NOISE_NATIVE_TRANSPORT", "tcp")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(host.stdout.take().unwrap()).lines();
    let ready = timeout(Duration::from_secs(5), lines.next_line())
        .await??
        .context("host startup")?;
    let address = ready
        .split_whitespace()
        .find(|part| part.starts_with("127.0.0.1:"))
        .context("listen address")?;
    let owner_link = owner_link.replacen("127.0.0.1:1", address, 1);
    request(client, &["join", &owner, "Host"], &owner_link, None).await?;
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs()
        + 600;
    let invite = request(
        client,
        &["call", &owner],
        &json!({"area":"account","command":{
            "op":"create_invite","expires_at":expires,"max_uses":1
        }})
        .to_string(),
        None,
    )
    .await?;
    let member_link = invite["url"].as_str().context("member URL")?;
    assert_eq!(Invite::parse(member_link)?.transport, NativeTransport::Tcp);
    request(client, &["join", &member, "Player"], member_link, None).await?;
    let message = json!({"area":"history","command":{
        "op":"send_message", "channel_id":1, "client_message_id":"a", "body":"game night"
    }});
    let response = request(client, &["call", &member], &message.to_string(), None).await?;
    assert_eq!(response["message"]["body"], "game night");
    let admin = request(
        server,
        &["admin", &directory],
        r#"{"op":"list_members"}"#,
        None,
    )
    .await?;
    assert_eq!(admin["ok"], true);
    assert_eq!(admin["result"]["members"].as_array().unwrap().len(), 2);

    // A transport change on the host must preserve an older session and its history.
    let mut legacy: Value = serde_json::from_reader(std::fs::File::open(&member)?)?;
    legacy.as_object_mut().unwrap().remove("transport");
    let saved = scratch.path().join("returning-member.json");
    std::fs::write(&saved, serde_json::to_vec(&legacy)?)?;
    let account = request(
        client,
        &["call", &path(&saved)],
        r#"{"area":"account","command":{"op":"whoami"}}"#,
        Some("tcp"),
    )
    .await?;
    assert_eq!(account["display_name"], "Player");
    host.kill().await?;
    Ok(())
}

#[test]
fn legacy_invites_and_credentials_select_udp() -> Result<()> {
    let token = "a".repeat(43);
    let original = format!("noise://localhost:47990/join#{}.{}", "01".repeat(32), token);
    let link = Invite::parse(&original)?;
    assert_eq!(link.transport, NativeTransport::Udp);
    assert_eq!(link.link(), original);
    assert!(Invite::parse(&original.replace("/join#", "/join?transport=unknown#")).is_err());
    let login: noise_relay::client::Login = serde_json::from_value(json!({
        "address":"localhost:47990","pin":"01".repeat(32),"invite_hash":"","session":token
    }))?;
    assert_eq!(login.transport, NativeTransport::Udp);
    Ok(())
}
