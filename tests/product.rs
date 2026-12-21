//! End-to-end tests of the native product host: a real pinned QUIC endpoint
//! served by `product::serve`, driven by independent client endpoints.
//!
//! No external network: every endpoint binds 127.0.0.1. Every wait is bounded.
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use noise_relay::{
    accounts, control, frame,
    identity::{self, Fingerprint},
    product,
    relay::{self, Role},
    transport,
};
use quinn::{Connection, ConnectionError, Endpoint, VarInt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(120);
/// A read that must not wait for a held writer: one a stalled read never
/// answers (it would wait for a writer the test releases only afterwards),
/// so the bound only has to tell a slow answer from none, loaded or not.
const PROMPT: Duration = Duration::from_secs(2);
const PASSWORD: &str = "correct horse battery";
/// Close code the host uses when a live media session loses channel access.
const ACCESS_ENDED: u32 = 4;

#[path = "support/host_basics.rs"]
mod host_basics;
use host_basics::{bounded, hour_from_now, random_secret};

/// Operator credential as the host derives it from its private key.
fn operator_key(dir: &Path) -> String {
    let bytes = std::fs::read(dir.join("private.der")).unwrap();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &bytes);
    URL_SAFE_NO_PAD.encode(ring::hmac::sign(&key, b"Noise local operator v1").as_ref())
}

/// A state directory with an identity and a bootstrapped store.
/// Returns the temp dir, the state path and the owner invite.
fn bootstrap() -> Result<(TempDir, PathBuf, String)> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("state");
    identity::initialize(&dir)?;
    let mut db = product::open_store(&dir, true)?;
    let boot = accounts::bootstrap(&mut db)?;
    drop(db);
    let invite = boot["invite"].as_str().context("owner invite")?.to_owned();
    Ok((temp, dir, invite))
}

struct Host {
    dir: PathBuf,
    endpoint: Endpoint,
    addr: SocketAddr,
    task: JoinHandle<Result<()>>,
}

impl Host {
    async fn start(dir: &Path, budget: Option<u32>) -> Result<Self> {
        Self::start_with_hooks(dir, budget, product::PresenceHooks::default()).await
    }

    async fn start_with_hooks(
        dir: &Path,
        budget: Option<u32>,
        hooks: product::PresenceHooks,
    ) -> Result<Self> {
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
        // A PING answer implies admin.port has been written: serve persists it
        // before it starts accepting.
        let probe = Client::connect(&host).await?;
        ensure!(
            product::request(&probe.conn, b"PING").await? == b"PONG",
            "host not ready"
        );
        probe.close();
        Ok(host)
    }

    fn fingerprint(&self) -> Fingerprint {
        identity::fingerprint(&self.dir.join("client")).unwrap()
    }

    async fn stop(self) -> Result<()> {
        self.endpoint.close(0u8.into(), b"test host stopping");
        timeout(WAIT, self.task)
            .await
            .context("host did not stop")???;
        // `serve` already closed and drained `endpoint` (bounded by its shutdown grace).
        drop(self.endpoint);
        Ok(())
    }
}

/// An independent native client: its own UDP endpoint and pinned config.
struct Client {
    endpoint: Endpoint,
    conn: Connection,
}

impl Client {
    async fn connect(host: &Host) -> Result<Self> {
        Self::connect_pinned(host.addr, host.fingerprint()).await
    }

    async fn connect_pinned(addr: SocketAddr, pin: Fingerprint) -> Result<Self> {
        Self::connect_with(addr, pin, transport::NativeTransport::configured()?).await
    }
    async fn connect_with(
        addr: SocketAddr,
        pin: Fingerprint,
        mode: transport::NativeTransport,
    ) -> Result<Self> {
        let endpoint = mode.client(addr, identity::pinned_client_config_for(pin, mode)?)?;
        let conn = timeout(WAIT, endpoint.connect(addr, identity::SERVER_NAME)?)
            .await
            .context("connect timed out")??;
        Ok(Self { endpoint, conn })
    }

    async fn call(&self, session: Option<&str>, area: &str, command: Value) -> Result<Value> {
        call(&self.conn, session, area, command).await
    }

    fn close(&self) {
        self.conn.close(0u8.into(), b"client done");
        self.endpoint.close(0u8.into(), b"client done");
    }
}

async fn call(
    conn: &Connection,
    session: Option<&str>,
    area: &str,
    command: Value,
) -> Result<Value> {
    let envelope = json!({"session": session, "request": {"area": area, "command": command}});
    let bytes = product::request(conn, &serde_json::to_vec(&envelope)?).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn ok(response: Value) -> Value {
    assert_eq!(response["ok"], true, "expected success, got {response}");
    response["result"].clone()
}

/// An account-area command that must succeed; returns its result.
async fn acct(client: &Client, session: &str, cmd: Value) -> Result<Value> {
    Ok(ok(client.call(Some(session), "account", cmd).await?))
}

/// Assert a denial whose wire error carries `code`.
fn denied(response: &Value, code: &str) {
    assert_eq!(
        response["ok"], false,
        "expected denial `{code}`, got {response}"
    );
    let error = response["error"].as_str().unwrap_or_default();
    assert!(
        error.contains(code),
        "expected error `{code}`, got {response}"
    );
}

fn join_command(invite: &str, secret: &str, name: &str) -> Value {
    json!({"op": "join", "invite": invite, "join_secret": secret, "display_name": name})
}

async fn create_invite(client: &Client, session: &str, max_uses: Option<u32>) -> Result<String> {
    let created = ok(client
        .call(
            Some(session),
            "account",
            json!({"op": "create_invite", "expires_at": hour_from_now(), "max_uses": max_uses}),
        )
        .await?);
    Ok(created["invite"]
        .as_str()
        .context("invite token")?
        .to_owned())
}

/// Redeem a fresh invite as a new guest; returns (session, member_id).
async fn new_member(
    host: &Host,
    owner: &Client,
    owner_session: &str,
    name: &str,
) -> Result<(String, i64)> {
    let invite = create_invite(owner, owner_session, Some(1)).await?;
    let guest = Client::connect(host).await?;
    let secret = random_secret();
    let joined = ok(guest
        .call(None, "account", join_command(&invite, &secret, name))
        .await?);
    guest.close();
    Ok((secret, joined["member_id"].as_i64().context("member id")?))
}

/// Owner client and session on a freshly bootstrapped host.
async fn owned_host(budget: Option<u32>) -> Result<(TempDir, Host, Client, String)> {
    let (temp, dir, invite) = bootstrap()?;
    let host = Host::start(&dir, budget).await?;
    let owner = Client::connect(&host).await?;
    let session = random_secret();
    let joined = ok(owner
        .call(None, "account", join_command(&invite, &session, "Host"))
        .await?);
    assert_eq!(joined["rank"], "owner");
    Ok((temp, host, owner, session))
}

fn media_command(channel: i64, role: Value) -> Value {
    json!({"channel": channel, "role": role})
}

/// Open the authenticated media route on a fresh connection. On success the
/// connection becomes a relay session.
async fn join_media(
    host: &Host,
    session: Option<&str>,
    channel: i64,
    role: Value,
) -> Result<(Client, Value)> {
    let client = Client::connect(host).await?;
    let response = client
        .call(session, "media", media_command(channel, role))
        .await?;
    Ok((client, response))
}

async fn media(host: &Host, session: &str, channel: i64, role: Value) -> Result<Client> {
    let (client, response) = join_media(host, Some(session), channel, role).await?;
    assert_eq!(ok(response)["channel"], channel);
    Ok(client)
}

/// Wait (bounded) for the host to end a media session with `code`.
async fn expect_closed(client: &Client, code: u32) {
    let reason = timeout(WAIT, client.conn.closed())
        .await
        .expect("host did not close the revoked media session");
    match reason {
        ConnectionError::ApplicationClosed(close) => {
            assert_eq!(
                close.error_code,
                VarInt::from_u32(code),
                "close reason {close:?}"
            );
        }
        other => panic!("unexpected close reason {other:?}"),
    }
}

/// A media session that is still served answers a control round trip.
async fn assert_live_viewer(client: &Client, tracks: &[u8]) {
    assert!(client.conn.close_reason().is_none(), "viewer was closed");
    control::subscribe(&client.conn, tracks)
        .await
        .expect("viewer still served");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_refuses_to_serve_before_bootstrap() -> Result<()> {
    bounded(async {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(&dir)?)?;
        let result = timeout(WAIT, product::serve(endpoint.clone(), &dir, None)).await?;
        let error = result.expect_err("serve without a store must fail");
        assert!(format!("{error:#}").contains("bootstrap"), "{error:#}");
        endpoint.close(0u8.into(), b"done");
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bootstrap_redeem_history_and_reconnect_after_restart() -> Result<()> {
    bounded(async {
        let (_temp, dir, owner_invite) = bootstrap()?;
        let host = Host::start(&dir, None).await?;

        // Owner redeems the bootstrap invite over the pinned endpoint.
        let owner = Client::connect(&host).await?;
        let preview = ok(owner.call(None, "account", json!({"op": "preview_invite", "invite": owner_invite})).await?);
        assert_eq!(preview["status"], "valid");
        let owner_session = random_secret();
        let joined = ok(owner.call(None, "account", join_command(&owner_invite, &owner_session, "Host")).await?);
        assert_eq!(joined["rank"], "owner");
        assert_eq!(joined["retried"], false);
        let retried = ok(owner.call(None, "account", join_command(&owner_invite, &owner_session, "Host")).await?);
        assert_eq!(retried["retried"], true);
        assert_eq!(retried["member_id"], joined["member_id"]);
        // The single-use owner invite is spent for anyone else.
        let other = Client::connect(&host).await?;
        denied(&other.call(None, "account", join_command(&owner_invite, &random_secret(), "Eve")).await?, "invite_unavailable");

        // The owner turns the guest membership into an account.
        let upgraded = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "upgrade", "username": "host", "password": PASSWORD}))
            .await?);
        assert!(upgraded["recovery_code"].is_string());

        // A guest redeems a one-use invite from an independent client.
        let invite = create_invite(&owner, &owner_session, Some(1)).await?;
        let guest = Client::connect(&host).await?;
        let guest_session = random_secret();
        let guest_member = ok(guest.call(None, "account", join_command(&invite, &guest_session, "Guest")).await?);
        assert_eq!(guest_member["rank"], "member");
        denied(&other.call(None, "account", join_command(&invite, &random_secret(), "Late")).await?, "invite_unavailable");

        // Text history: send from one client, read from the other.
        let sent = ok(owner
            .call(Some(&owner_session), "history", json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "m-1", "body": "hello from the host"}))
            .await?);
        let first_seq = sent["message"]["seq"].as_i64().context("seq")?;
        let replay = ok(owner
            .call(Some(&owner_session), "history", json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "m-1", "body": "hello from the host"}))
            .await?);
        assert_eq!(replay["deduplicated"], true);
        assert_eq!(replay["message"]["message_id"], sent["message"]["message_id"]);

        let synced = ok(guest.call(Some(&guest_session), "history", json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT})).await?);
        let bodies: Vec<_> = synced["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m.get("kind").is_none())
            .map(|m| m["body"].clone())
            .collect();
        assert_eq!(bodies, vec![json!("hello from the host")]);

        ok(guest
            .call(Some(&guest_session), "history", json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "g-1", "body": "hi back"}))
            .await?);
        let newer = ok(owner
            .call(Some(&owner_session), "history", json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT, "after_seq": first_seq}))
            .await?);
        let messages = newer["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{newer}");
        assert_eq!(messages[0]["body"], "hi back");
        assert_eq!(messages[0]["author_id"], guest_member["member_id"]);

        // History requires a valid session and an accessible text or voice channel.
        denied(&guest.call(None, "history", json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT})).await?, "unauthenticated");
        denied(&guest.call(Some(&random_secret()), "history", json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT})).await?, "unauthenticated");
        ok(guest.call(Some(&guest_session), "history", json!({"op": "sync", "channel_id": accounts::GENERAL_VOICE})).await?);
        denied(&guest.call(Some(&guest_session), "history", json!({"op": "sync", "channel_id": 999_999})).await?, "not_found");
        // GIF search status endpoint requires auth and reports disabled when no KLIPY key is configured.
        denied(&guest.call(None, "gifs", json!({"op": "status"})).await?, "unauthenticated");
        let gif_status = ok(guest.call(Some(&guest_session), "gifs", json!({"op": "status"})).await?);
        assert_eq!(gif_status["provider"], "klipy");
        // Unknown envelopes are rejected and the connection stays usable.
        let raw = product::request(&guest.conn, br#"{"session":null,"request":{"area":"nope"}}"#).await?;
        denied(&serde_json::from_slice(&raw)?, "invalid_request");

        // A second host on the same state directory is refused while one runs.
        let second = transport::server("127.0.0.1:0".parse()?, identity::server_config(&dir)?)?;
        let refused = timeout(WAIT, product::serve(second.clone(), &dir, None)).await?;
        assert!(format!("{:#}", refused.expect_err("state directory is locked")).contains("another Noise host"));
        second.close(0u8.into(), b"done");

        for client in [&owner, &guest, &other] {
            client.close();
        }
        host.stop().await?;

        // Restart on the same state; clients reconnect with stored credentials.
        let host = Host::start(&dir, None).await?;
        let owner = Client::connect(&host).await?;
        let guest = Client::connect(&host).await?;
        let me = ok(owner.call(Some(&owner_session), "account", json!({"op": "whoami"})).await?);
        assert_eq!(me["rank"], "owner");
        assert_eq!(me["username"], "host");
        let them = ok(guest.call(Some(&guest_session), "account", json!({"op": "whoami"})).await?);
        assert_eq!(them["member_id"], guest_member["member_id"]);
        let history = ok(guest.call(Some(&guest_session), "history", json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT})).await?);
        let bodies: Vec<_> = history["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m.get("kind").is_none())
            .map(|m| m["body"].clone())
            .collect();
        assert_eq!(bodies, vec![json!("hello from the host"), json!("hi back")]);
        // Account sign-in issues a working token after restart.
        let signed = ok(owner.call(None, "account", json!({"op": "sign_in", "username": "host", "password": PASSWORD})).await?);
        let token = signed["token"].as_str().context("token")?;
        assert_eq!(ok(owner.call(Some(token), "account", json!({"op": "whoami"})).await?)["member_id"], me["member_id"]);
        denied(&owner.call(None, "account", json!({"op": "sign_in", "username": "host", "password": "wrong password"})).await?, "invalid_credentials");

        owner.close();
        guest.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejects_wrong_pin_calibration_room_and_external_admin() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;

        // A client pinned to another key cannot complete the handshake.
        let mut wrong = host.fingerprint();
        wrong[0] ^= 0xff;
        assert!(Client::connect_pinned(host.addr, wrong).await.is_err(), "wrong pin accepted");

        // The calibration room credential does not open a product room.
        let room_key = identity::room_key(&host.dir.join("client"))?;
        let calibration = Client::connect(&host).await?;
        for role in [Role::Watch(vec![1]), Role::WatchFrames(vec![1]), Role::Publish(1), Role::PublishFrames(1)] {
            assert!(relay::join(&calibration.conn, &role, &room_key).await.is_err(), "calibration join accepted");
        }
        let mut handshake = b"NS01".to_vec();
        handshake.extend_from_slice(&room_key);
        handshake.extend_from_slice(&[4, 1]);
        let raw = product::request(&calibration.conn, &handshake).await?;
        denied(&serde_json::from_slice(&raw)?, "invalid_request");
        // The rejected connection is not a relay session.
        assert_eq!(product::request(&calibration.conn, b"PING").await?, b"PONG");

        // Admin requests on the public endpoint are refused, even with the
        // operator credential.
        let operator = operator_key(&host.dir);
        for session in [Some(operator.as_str()), Some(owner_session.as_str()), None] {
            denied(&owner.call(session, "admin", json!({"op": "list_members"})).await?, "forbidden");
        }

        denied(&owner.call(Some(&operator), "admin", json!({"op": "status"})).await?, "forbidden");
        denied(&owner.call(Some(&operator), "admin", json!({"op": "stop"})).await?, "forbidden");
        let status = ok(product::local_admin(&host.dir, json!({"op": "status"})).await?);
        assert_eq!(status["listeners"]["native"], host.addr.to_string());
        assert_eq!(status["listeners"]["native_transport"], "udp");
        assert!(status["listeners"]["https"].is_null());
        assert!(status["https_certificate_valid_now"].is_null());
        assert_eq!(status["storage"]["max_file_bytes"], noise_relay::history::DEFAULT_MAX_FILE_BYTES);

        // The local operator endpoint requires the operator credential.
        let (guest_session, guest_id) = new_member(&host, &owner, &owner_session, "Guest").await?;
        let port: u16 = std::fs::read_to_string(host.dir.join("admin.port"))?.trim().parse()?;
        let local_addr = SocketAddr::from(([127, 0, 0, 1], port));
        let local = Client::connect_with(local_addr, host.fingerprint(), transport::NativeTransport::Udp).await?;
        denied(&local.call(Some(&owner_session), "admin", json!({"op": "list_members"})).await?, "forbidden");
        denied(&local.call(None, "admin", json!({"op": "list_members"})).await?, "forbidden");
        local.close();

        // Owner/operator flow through product::local_admin.
        let listed = product::local_admin(&host.dir, json!({"op": "list_members"})).await?;
        let members = ok(listed)["members"].as_array().cloned().unwrap_or_default();
        assert!(members.iter().any(|m| m["member_id"] == guest_id && m["display_name"] == "Guest"), "{members:?}");
        let issued = ok(product::local_admin(&host.dir, json!({"op": "issue_reset", "member_id": guest_id})).await?);
        let reset_code = issued["reset_code"].as_str().context("reset code")?.to_owned();
        let guest = Client::connect(&host).await?;
        let redeemed = ok(guest
            .call(None, "account", json!({"op": "redeem_reset", "reset_code": reset_code, "new_password": PASSWORD, "username": "guest"}))
            .await?);
        assert_eq!(redeemed["member_id"], guest_id);
        denied(&guest.call(Some(&guest_session), "account", json!({"op": "whoami"})).await?, "unauthenticated");
        let token = redeemed["token"].as_str().context("token")?.to_owned();
        assert_eq!(ok(guest.call(Some(&token), "account", json!({"op": "whoami"})).await?)["username"], "guest");
        // Reset codes are single use.
        denied(
            &guest.call(None, "account", json!({"op": "redeem_reset", "reset_code": reset_code, "new_password": PASSWORD})).await?,
            "invalid_credentials",
        );
        let revoked = ok(product::local_admin(&host.dir, json!({"op": "revoke_sessions", "member_id": guest_id})).await?);
        assert_eq!(revoked["sessions_revoked"], 1);
        denied(&guest.call(Some(&token), "account", json!({"op": "whoami"})).await?, "unauthenticated");

        for client in [&owner, &calibration, &guest] {
            client.close();
        }
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_route_authenticates_channel_access_and_relays() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let (guest_session, _) = new_member(&host, &owner, &owner_session, "Guest").await?;
        let voice = accounts::GENERAL_VOICE;
        let watch = |tracks: &[u8]| json!({"kind": "watch", "tracks": tracks});

        // Denials leave the connection open for further requests.
        let (probe, response) = join_media(&host, None, voice, watch(&[1])).await?;
        denied(&response, "unauthenticated");
        denied(&probe.call(Some(&random_secret()), "media", media_command(voice, watch(&[1]))).await?, "unauthenticated");
        denied(&probe.call(Some(&guest_session), "media", media_command(accounts::GENERAL_TEXT, watch(&[1]))).await?, "not_found");
        denied(&probe.call(Some(&guest_session), "media", media_command(9_999, watch(&[1]))).await?, "not_found");
        let too_many: Vec<u8> = (0..=noise_relay::control::MAX_TRACKS as u8).collect();
        denied(&probe.call(Some(&guest_session), "media", media_command(voice, watch(&too_many))).await?, "invalid_input:tracks");
        let private = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": "backstage", "kind": "voice", "private": true}))
            .await?)["channel_id"]
            .as_i64()
            .context("channel id")?;
        // Private channels deny members without a grant, while the owner always has full access.
        denied(&probe.call(Some(&guest_session), "media", media_command(private, watch(&[1]))).await?, "forbidden");
        denied(&probe.call(Some(&guest_session), "rendition", json!({"channel":private,"source":1,"height":180,"fps":15,"kbps":600})).await?, "forbidden");
        denied(&probe.call(Some(&guest_session), "media", json!({"channel":voice,"role":watch(&[1]),"worker":{"operator":"guest","source":1}})).await?, "forbidden");
        assert_eq!(product::request(&probe.conn, b"PING").await?, b"PONG");
        probe.close();
        let owner_private = media(&host, &owner_session, private, watch(&[1])).await?;
        owner_private.close();

        // Video: a frame published by the owner reaches the guest viewer.
        let viewer = media(&host, &guest_session, voice, watch(&[1, 3])).await?;
        let format = json!({"width":640,"height":360,"fps":30,"color":"sdr"});
        let video = media(&host, &owner_session, voice, json!({"kind": "video", "track": 1, "codec": "av1","format":format})).await?;
        let presence = ok(owner.call(Some(&guest_session), "presence", json!({"channel":voice})).await?);
        assert_eq!(presence["tracks"][0]["codec"], "av1");
        assert_eq!(presence["tracks"][0]["track"], 1);
        assert_eq!(presence["tracks"][0]["format"], format);
        assert!(presence["tracks"][0]["rendition_of"].is_null());
        let (watching, joined) = join_media(&host, Some(&guest_session), voice, watch(&[1])).await?;
        assert_eq!(ok(joined)["tracks"], presence["tracks"]);
        watching.close();
        let (other, empty) = join_media(&host, Some(&guest_session), voice, watch(&[9])).await?;
        assert_eq!(ok(empty)["tracks"], json!([]));
        other.close();
        denied(&owner.call(Some(&guest_session), "presence", json!({"channel":private})).await?, "forbidden");
        // Without a host budget the requested rate is granted.
        assert_eq!(control::video_target(&video.conn, 2_500).await?, 2_500);
        let (_, taken) = join_media(&host, Some(&guest_session), voice, json!({"kind": "video", "track": 1})).await?;
        denied(&taken, "track_busy");

        let picture = Bytes::from_static(b"\x01keyframe-bytes");
        frame::send(&video.conn, picture.clone(), Instant::now() + Duration::from_secs(5)).await?;
        let received = timeout(WAIT, async {
            let mut stream = viewer.conn.accept_uni().await?;
            Ok::<_, anyhow::Error>(stream.read_to_end(frame::MAX_FRAME).await?)
        })
        .await
        .context("no frame relayed")??;
        assert_eq!(received, picture);

        // Audio: datagrams on track 3 reach the same viewer. Datagrams are
        // unreliable, so resend until one arrives (bounded).
        let audio = media(&host, &owner_session, voice, json!({"kind": "audio", "track": 3})).await?;
        let packet = Bytes::from_static(b"\x03opus-packet");
        let sender = {
            let conn = audio.conn.clone();
            let packet = packet.clone();
            tokio::spawn(async move {
                loop {
                    let _ = conn.send_datagram(packet.clone());
                    sleep(Duration::from_millis(20)).await;
                }
            })
        };
        let datagram = timeout(WAIT, viewer.conn.read_datagram()).await.context("no audio relayed");
        sender.abort();
        assert_eq!(datagram??, packet);

        // After the media reply the connection speaks the relay control protocol.
        assert_live_viewer(&viewer, &[1]).await;

        for client in [&owner, &viewer, &video, &audio] {
            client.close();
        }
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn going_live_posts_one_chat_row_and_reconnects_stay_quiet() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let voice = accounts::GENERAL_VOICE;
        let live_rows = || async {
            let page = ok(owner
                .call(Some(&owner_session), "history", json!({"op":"sync","channel_id":accounts::GENERAL_TEXT}))
                .await?);
            Ok::<_, anyhow::Error>(
                page["messages"]
                    .as_array()
                    .context("messages")?
                    .iter()
                    .filter(|m| m["kind"] == "live")
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        };
        let format = json!({"width":1920,"height":1080,"fps":60,"color":"sdr"});
        let video = media(&host, &owner_session, voice, json!({"kind":"video","track":1,"codec":"av1","format":format})).await?;
        let deadline = Instant::now() + WAIT;
        let rows = loop {
            let rows = live_rows().await?;
            if !rows.is_empty() || Instant::now() > deadline {
                break rows;
            }
            sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(rows.len(), 1, "one go-live row in #general");
        assert_eq!(rows[0]["event"]["room_id"], voice);
        assert_eq!(rows[0]["event"]["codec"], "av1");
        assert_eq!(rows[0]["event"]["height"], 1080);
        let first = rows[0]["event"]["generation"].as_u64().context("publication identity")?;
        assert_eq!(rows[0]["event"]["track"], 1);
        // Publishing again (a reconnect) adds no second row; the row follows
        // the replacement once it has settled.
        video.close();
        sleep(Duration::from_millis(200)).await;
        let again = media(&host, &owner_session, voice, json!({"kind":"video","track":1,"codec":"av1"})).await?;
        let deadline = Instant::now() + WAIT;
        let rows = loop {
            let rows = live_rows().await?;
            if rows.len() != 1 || rows[0]["event"]["generation"] != first || Instant::now() > deadline {
                break rows;
            }
            sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(rows.len(), 1, "reconnect stays quiet");
        assert_ne!(rows[0]["event"]["generation"], first, "row describes the replacement");
        assert_eq!(rows[0]["event"]["height"], Value::Null);
        // A start that ends before it settles never posts or rewrites the row.
        let brief = media(&host, &owner_session, voice, json!({"kind":"video","track":2,"codec":"av1"})).await?;
        let replaced = rows[0]["event"]["generation"].clone();
        brief.close();
        sleep(Duration::from_millis(2_000)).await;
        let rows = live_rows().await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["event"]["generation"], replaced, "a failed start changes nothing");
        // Voice alone never posts.
        let audio = media(&host, &owner_session, voice, json!({"kind":"audio","track":3})).await?;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(live_rows().await?.len(), 1);
        for client in [&owner, &again, &audio] {
            client.close();
        }
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_selects_one_games_audio_and_keeps_voice() -> Result<()> {
    use noise_relay::client::playback::PlaybackCatalog;
    use noise_relay::client::{
        Login,
        publish::{Av1Publisher, VideoColor, VideoFormat},
    };
    bounded(async {
        let (_temp, host, owner, owner_token) = owned_host(None).await?;
        let (other_token, _) = new_member(&host, &owner, &owner_token, "Other").await?;
        let channel = accounts::GENERAL_VOICE;
        let game = |track, video| json!({"kind":"audio","track":track,"codec":"opus","audio_source":{"kind":"game","video_track":video}});
        let game_a = media(&host, &owner_token, channel, game(9, 21)).await?;
        let login = Login { address:host.addr.to_string(), pin:noise_relay::invite::format_pin(&host.fingerprint()), invite_hash:String::new(), session:owner_token.clone(), transport:transport::NativeTransport::configured()? };
        let video_a = Av1Publisher::join(&login, channel, 21, VideoFormat{width:640,height:360,fps:30,color:VideoColor::Sdr}, true).await?;
        let video_b = media(&host, &other_token, channel, json!({"kind":"video","track":22})).await?;
        let mic = media(&host, &other_token, channel, json!({"kind":"audio","track":11,"audio_source":{"kind":"microphone"}})).await?;
        let unrelated = media(&host, &owner_token, channel, game(20,22)).await?;
        let legacy = media(&host, &other_token, channel, json!({"kind":"audio","track":15})).await?;
        let presence = || async { serde_json::from_value::<PlaybackCatalog>(
            ok(owner.call(Some(&owner_token), "presence", json!({"channel":channel})).await?))
            .context("media catalog") };
        let catalog = presence().await?;
        assert_eq!(catalog.watch_tracks(&[21,22], &[11], Some(21))?, [9,11,21,22]);
        assert_eq!(catalog.watch_tracks(&[21,22], &[11], Some(22))?, [11,21,22]);
        assert!(catalog.watch_tracks(&[21], &[15], None).is_err());
        assert!(catalog.watch_tracks(&[21], &[], Some(22)).is_err());
        let (_, duplicate) = join_media(&host, Some(&owner_token), channel, game(10,21)).await?;
        denied(&duplicate, "track_busy");
        let (_, invalid) = join_media(&host, Some(&owner_token), channel, game(16,16)).await?;
        denied(&invalid, "invalid_input:audio_source");
        let game_b = media(&host, &other_token, channel, game(12,22)).await?;
        let catalog = presence().await?;
        let (viewer, joined) = join_media(&host, Some(&owner_token), channel,
            json!({"kind":"watch","tracks":catalog.watch_tracks(&[21,22], &[11], Some(21))?})).await?;
        let joined: PlaybackCatalog = serde_json::from_value(ok(joined))?;
        assert_eq!(joined.watch_tracks(&[21,22], &[11], Some(21))?, [9,11,21,22]);
        // Switch while the call and both video subscriptions stay open. Send
        // only after the control acknowledgement to exclude pre-switch packets.
        catalog.subscribe(&viewer.conn, &[21,22], &[11], Some(22)).await?;
        let av1_unit = &include_bytes!("../src/rendition/probe.ivf")[44..];
        video_a.send_frame(1, 3000, true, av1_unit, Instant::now() + WAIT).await?;
        let wire = timeout(WAIT, viewer.conn.accept_uni()).await??.read_to_end(frame::MAX_FRAME).await?;
        assert_eq!(Bytes::from(wire), noise_relay::rtc::media::encode_av1(21,1,3000,true,av1_unit)?);
        for (client,track) in [(&game_a,9),(&unrelated,20),(&game_b,12),(&mic,11)] {
            client.conn.send_datagram(Bytes::from(vec![track, 1]))?;
        }
        let mut heard = Vec::new();
        while heard.len() < 2 {
            heard.push(timeout(WAIT, viewer.conn.read_datagram()).await??[0]);
        }
        heard.sort();
        assert_eq!(heard, [11,12]);
        assert!(timeout(Duration::from_millis(80), viewer.conn.read_datagram()).await.is_err());
        video_a.connection.close(0u8.into(), b"test complete");
        for client in [&viewer,&legacy,&unrelated,&mic,&game_b,&game_a,&video_b,&owner] { client.close(); }
        host.stop().await
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn losing_private_access_or_recovering_password_closes_live_media() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let account = |name: &str| json!({"op": "upgrade", "username": name, "password": PASSWORD});
        let watch = json!({"kind": "watch", "tracks": [1]});

        let channel = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": "crew-voice", "kind": "voice", "private": true}))
            .await?)["channel_id"]
            .as_i64()
            .context("channel id")?;
        let role = |name: &'static str| {
            let owner = &owner;
            let owner_session = owner_session.clone();
            async move {
                let created = ok(owner.call(Some(&owner_session), "account", json!({"op": "create_role", "name": name})).await?);
                let role_id = created["role_id"].as_i64().context("role id")?;
                ok(owner
                    .call(Some(&owner_session), "account", json!({"op": "set_channel_overrides", "channel_id": channel, "target_type": "role", "target_id": role_id, "allow": ["view_channels"], "deny": []}))
                    .await?);
                Ok::<_, anyhow::Error>(role_id)
            }
        };
        let crew = role("crew").await?;
        let stage = role("stage").await?;
        let keys = role("keys").await?;

        let assign = |role_id: i64, member_id: i64| {
            json!({"op": "assign_role", "role_id": role_id, "member_id": member_id})
        };
        let (a_session, a_id) = new_member(&host, &owner, &owner_session, "Alice").await?;
        let (b_session, b_id) = new_member(&host, &owner, &owner_session, "Bob").await?;
        let (c_session, c_id) = new_member(&host, &owner, &owner_session, "Carol").await?;
        let (d_session, d_id) = new_member(&host, &owner, &owner_session, "Dave").await?;
        ok(owner.call(Some(&owner_session), "account", assign(crew, a_id)).await?);
        ok(owner.call(Some(&owner_session), "account", assign(stage, b_id)).await?);
        ok(owner.call(Some(&owner_session), "account", assign(keys, c_id)).await?);
        ok(owner.call(Some(&owner_session), "account", assign(keys, d_id)).await?);
        let recovery = ok(owner.call(Some(&c_session), "account", account("carol")).await?)["recovery_code"]
            .as_str()
            .context("recovery code")?
            .to_owned();

        let alice = media(&host, &a_session, channel, watch.clone()).await?;
        let bob = media(&host, &b_session, channel, watch.clone()).await?;
        let carol = media(&host, &c_session, channel, watch.clone()).await?;
        let dave = media(&host, &d_session, channel, json!({"kind": "audio", "track": 1})).await?;
        let public = media(&host, &a_session, accounts::GENERAL_VOICE, watch.clone()).await?;

        // Role loss: the change is acknowledged only after the session is closed.
        let unassigned = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "unassign_role", "role_id": crew, "member_id": a_id}))
            .await?);
        assert_eq!(unassigned["access_lost"], json!([{"member_id": a_id, "channel_id": channel}]));
        expect_closed(&alice, ACCESS_ENDED).await;
        assert_live_viewer(&bob, &[1]).await;
        assert_live_viewer(&public, &[1]).await;
        // The revoked member cannot rejoin.
        let (_, again) = join_media(&host, Some(&a_session), channel, watch.clone()).await?;
        denied(&again, "forbidden");

        // Permission loss: the role keeps its member but loses the grant.
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "set_channel_overrides", "channel_id": channel, "target_type": "role", "target_id": stage, "allow": [], "deny": []}))
            .await?);
        expect_closed(&bob, ACCESS_ENDED).await;
        assert_live_viewer(&carol, &[1]).await;

        // Password recovery revokes every session, including live media.
        let recovered = ok(owner
            .call(None, "account", json!({"op": "recover", "username": "carol", "recovery_code": recovery, "new_password": "a brand new password"}))
            .await?);
        assert_eq!(recovered["sessions_revoked"], true);
        expect_closed(&carol, ACCESS_ENDED).await;
        assert!(dave.conn.close_reason().is_none(), "unrelated publisher closed");
        // The recovered token opens media again.
        let token = recovered["token"].as_str().context("token")?;
        let carol = media(&host, token, channel, watch.clone()).await?;

        // Deleting the role ends the remaining private sessions (publisher too).
        ok(owner.call(Some(&owner_session), "account", json!({"op": "delete_role", "role_id": keys})).await?);
        expect_closed(&carol, ACCESS_ENDED).await;
        expect_closed(&dave, ACCESS_ENDED).await;

        // A recovery-invalidated session reads as signed out, not removed.
        denied(&owner.call(Some(&c_session), "account", json!({"op": "whoami"})).await?, "unauthenticated");

        // Operator session revocation ends a public-channel session as well.
        ok(product::local_admin(&host.dir, json!({"op": "revoke_sessions", "member_id": a_id})).await?);
        expect_closed(&public, ACCESS_ENDED).await;

        // Removing a member ends their live media and is reported distinctly.
        let (e_session, e_id) = new_member(&host, &owner, &owner_session, "Erin").await?;
        let erin = media(&host, &e_session, accounts::GENERAL_VOICE, watch.clone()).await?;
        ok(owner.call(Some(&owner_session), "account", json!({"op": "kick_member", "member_id": e_id})).await?);
        expect_closed(&erin, ACCESS_ENDED).await;
        denied(&owner.call(Some(&e_session), "account", json!({"op": "whoami"})).await?, "member_removed");
        let (_, rejoin) = join_media(&host, Some(&e_session), accounts::GENERAL_VOICE, watch.clone()).await?;
        denied(&rejoin, "member_removed");

        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn video_budget_is_shared_between_viewers_and_restored() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(Some(75_000)).await?;
        let (guest_session, _) = new_member(&host, &owner, &owner_session, "Guest").await?;
        let voice = accounts::GENERAL_VOICE;
        let watch = json!({"kind": "watch", "tracks": [1]});

        let publisher = media(
            &host,
            &owner_session,
            voice,
            json!({"kind": "video", "track": 1}),
        )
        .await?;
        // Nobody watches yet: nothing to send.
        assert_eq!(control::video_target(&publisher.conn, 50_000).await?, 0);

        let first = media(&host, &owner_session, voice, watch.clone()).await?;
        assert_eq!(
            control::video_target(&publisher.conn, 50_000).await?,
            50_000
        );
        assert_eq!(
            control::video_target(&publisher.conn, 100_000).await?,
            75_000
        );

        // A second viewer of the same rendition halves the per-copy budget.
        let second = media(&host, &guest_session, voice, watch.clone()).await?;
        assert_eq!(
            timeout(
                Duration::from_secs(2),
                control::next_video_update(&publisher.conn, 50_000, 50_000)
            )
            .await??,
            (true, 37_500)
        );

        // Pausing the second viewer restores the requested rate.
        let settings = ok(owner
            .call(Some(&owner_session), "presence", json!({"channel":voice}))
            .await?);
        assert_eq!(
            settings["tracks"][0]["allocation"],
            json!({"requested_kbps":50000,"effective_kbps":37500,"limiting_reason":"server_upload"})
        );
        let guest = ok(owner
            .call(Some(&guest_session), "presence", json!({"channel":voice}))
            .await?);
        assert!(guest["tracks"][0].get("allocation").is_none());
        control::subscribe(&second.conn, &[]).await?;
        assert_eq!(
            control::video_target(&publisher.conn, 50_000).await?,
            50_000
        );
        control::subscribe(&second.conn, &[1]).await?;
        assert_eq!(
            control::video_target(&publisher.conn, 50_000).await?,
            37_500
        );

        // A viewer leaving restores it too. The host learns of the departure
        // asynchronously, so poll with a bound.
        second.close();
        let deadline = Instant::now() + WAIT;
        loop {
            let rate = control::video_target(&publisher.conn, 50_000).await?;
            if rate == 50_000 {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "rate not restored after viewer left: {rate}"
            );
            sleep(Duration::from_millis(50)).await;
        }
        assert_live_viewer(&first, &[1]).await;

        // Two source ceilings, one viewer on both tracks and one viewer on
        // only the first. The shared rendition must have the same final rate
        // whichever viewer subscribed first.
        let other_source = media(
            &host,
            &guest_session,
            voice,
            json!({"kind":"video","track":2}),
        )
        .await?;
        let other_viewer = media(&host, &guest_session, voice, watch).await?;
        let target_pair = || async {
            let a = control::video_target(&publisher.conn, 50_000).await?;
            let b = control::video_target(&other_source.conn, 50_000).await?;
            Ok::<_, anyhow::Error>([a, b])
        };
        for dual_first in [true, false] {
            control::subscribe(&first.conn, &[]).await?;
            control::subscribe(&other_viewer.conn, &[]).await?;
            assert_eq!(target_pair().await?, [0, 0]);
            if dual_first {
                control::subscribe(&first.conn, &[1, 2]).await?;
                assert_eq!(target_pair().await?, [37_500, 37_500]);
                // Consume track 2's subscription IDR, then leave its encoder
                // waiting. Adding a viewer of track 1 changes track 2's rate
                // without requiring another independently decodable picture.
                assert_eq!(
                    control::next_video_update(&other_source.conn, 50_000, 37_500).await?,
                    (true, 37_500)
                );
                let changed = control::next_video_update(&other_source.conn, 50_000, 37_500);
                let join = control::subscribe(&other_viewer.conn, &[1]);
                let (update, ()) = tokio::try_join!(changed, join)?;
                assert_eq!(update, (false, 25_000));
            } else {
                control::subscribe(&other_viewer.conn, &[1]).await?;
                assert_eq!(target_pair().await?, [50_000, 0]);
                control::subscribe(&first.conn, &[1, 2]).await?;
            }
            assert_eq!(target_pair().await?, [25_000, 25_000]);
        }

        for client in [&owner, &publisher, &first, &other_source, &other_viewer] {
            client.close();
        }
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v13_features_end_to_end() -> Result<()> {
    bounded(async {
        let (_temp, dir, owner_invite) = bootstrap()?;
        let host = Host::start(&dir, None).await?;
        let client = Client::connect(&host).await?;

        // Redeem owner invite + two members (Bob and Carol)
        let alice_session = random_secret();
        let owner_boot = ok(client
            .call(None, "account", join_command(&owner_invite, &alice_session, "Alice"))
            .await?);
        let alice_id = owner_boot["member_id"].as_i64().unwrap();

        let (bob_session, bob_id) = new_member(&host, &client, &alice_session, "Bob").await?;
        let (carol_session, _carol_id) = new_member(&host, &client, &alice_session, "Carol").await?;

        // Discover default text and voice channels
        let channels = ok(client
            .call(Some(&alice_session), "account", json!({"op": "list_channels"}))
            .await?);
        let text_ch = channels["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["kind"] == "text")
            .unwrap()["channel_id"]
            .as_i64()
            .unwrap();
        let voice_ch = channels["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["kind"] == "voice")
            .unwrap()["channel_id"]
            .as_i64()
            .unwrap();

        // 1. Voice handoff within one login (two tabs).
        let p1 = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "online_members", "client_id": "alice-desktop", "voice_channel":voice_ch, "voice":{"mode":"mic"}}),
            )
            .await?);
        assert_eq!(p1["superseded"], false);
        assert_eq!(p1["evicted_other"], false);

        // Alice publishes a voice track on device 1
        let alice_media = media(
            &host,
            &alice_session,
            voice_ch,
            json!({"kind": "audio", "track": 1, "codec": "opus", "audio_source": {"kind": "microphone"}, "voice_id":p1["voice_id"]}),
        )
        .await?;

        // Even a legacy startup requesting takeover cannot disconnect voice.
        let p2 = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "online_members", "client_id": "alice-web", "takeover": true}),
            )
            .await?);
        assert_eq!(p2["superseded"], false);
        assert_eq!(p2["evicted_other"], false);
        assert_eq!(p2["voice_elsewhere"]["channel_id"], voice_ch);
        assert_eq!(p2["voice_elsewhere"]["id"], p1["voice_id"]);
        assert!(alice_media.conn.close_reason().is_none());

        let beat = |id: &str, update: Value| json!({
            "op":"online_members","client_id":id,"voice_channel":voice_ch,
            "takeover":false,"voice":update,
        });
        let switch = beat("alice-web", json!({"mode":"listen","transfer_from":p1["voice_id"]}));
        let moved = ok(client.call(Some(&alice_session), "account", switch.clone()).await?);
        assert_eq!(moved["evicted_other"], true);
        assert_ne!(moved["voice_id"], p1["voice_id"]);
        let stale = beat("alice-desktop", json!({"mode":"mic","renew":p1["voice_id"]}));
        let old = ok(client.call(Some(&alice_session), "account", stale.clone()).await?);
        assert_eq!(old["superseded"], true);
        assert_eq!(old["voice_elsewhere"]["id"], moved["voice_id"]);
        assert_eq!(old["voice_elsewhere"]["mode"], "listen");
        let back = beat("alice-desktop", json!({"mode":"listen","transfer_from":moved["voice_id"]}));
        let again = ok(client.call(Some(&alice_session), "account", back).await?);
        assert_eq!(again["evicted_other"], true);
        assert_ne!(again["voice_id"], p1["voice_id"]);
        for request in [switch, stale] {
            let refused = ok(client.call(Some(&alice_session), "account", request).await?);
            assert_eq!(refused["superseded"], true);
            assert_eq!(refused["evicted_other"], false);
        }
        let idle = |id: &str| json!({"op":"online_members","client_id":id,"takeover":false});
        ok(client.call(Some(&alice_session), "account", idle("alice-desktop")).await?);
        let web = ok(client.call(Some(&alice_session), "account", idle("alice-web")).await?);
        assert!(web["voice_elsewhere"].is_null());
        assert_eq!(web["superseded"], false);

        // Device 1's live media connection was closed by eviction
        let deadline = Instant::now() + WAIT;
        while alice_media.conn.close_reason().is_none() {
            ensure!(Instant::now() < deadline, "evicted device media stayed open");
            sleep(Duration::from_millis(20)).await;
        }

        // 2. Direct Messages (1-on-1 private DM)
        let dm = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "open_dm", "member_id": bob_id}),
            )
            .await?);
        let dm_id = dm["channel_id"].as_i64().unwrap();
        assert_eq!(dm["peer_id"], bob_id);

        // Bob opens DM with Alice -> gets the exact same channel_id
        let dm_bob = ok(client
            .call(
                Some(&bob_session),
                "account",
                json!({"op": "open_dm", "member_id": alice_id}),
            )
            .await?);
        assert_eq!(dm_bob["channel_id"].as_i64().unwrap(), dm_id);

        // Bob's list_channels contains the DM in "dms"
        let bob_ch = ok(client
            .call(Some(&bob_session), "account", json!({"op": "list_channels"}))
            .await?);
        assert!(bob_ch["dms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["channel_id"] == dm_id && d["peer_id"] == alice_id));

        // Carol is denied access to Alice & Bob's DM
        let carol_dm = client
            .call(
                Some(&carol_session),
                "history",
                json!({"op": "send_message", "channel_id": dm_id, "client_message_id": "c-dm-1", "body": "spy"}),
            )
            .await?;
        assert_eq!(carol_dm["ok"], false);

        // 3. Rich chat: send, reply, edit, react, moderator delete + events.wait push
        let ev_before = ok(client
            .call(
                Some(&bob_session),
                "events",
                json!({"op": "wait", "since": 0, "timeout_ms": 200}),
            )
            .await?);
        let cursor = ev_before["seq"].as_u64().unwrap();

        let wait_client = Client::connect(&host).await?;
        let wait_task = tokio::spawn({
            let bob_tok = bob_session.clone();
            async move {
                wait_client
                    .call(
                        Some(&bob_tok),
                        "events",
                        json!({"op": "wait", "since": cursor, "timeout_ms": 5000}),
                    )
                    .await
            }
        });
        sleep(Duration::from_millis(50)).await;

        let msg1 = ok(client
            .call(
                Some(&bob_session),
                "history",
                json!({"op": "send_message", "channel_id": text_ch, "client_message_id": "b-1", "body": "hello world"}),
            )
            .await?);
        let seq1 = msg1["message"]["seq"].as_i64().unwrap();
        let msg1_id = msg1["message"]["message_id"].as_i64().unwrap();

        let pushed = ok(wait_task.await??);
        assert!(pushed["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "chat" && e["channel_id"] == text_ch));

        let msg2 = ok(client
            .call(
                Some(&alice_session),
                "history",
                json!({"op": "send_message", "channel_id": text_ch, "client_message_id": "a-reply", "body": "nice!", "reply_to_seq": seq1}),
            )
            .await?);
        assert_eq!(msg2["message"]["reply_to_seq"], seq1);

        let edited = ok(client
            .call(
                Some(&bob_session),
                "history",
                json!({"op": "edit_message", "channel_id": text_ch, "message_id": msg1_id, "body": "hello edited"}),
            )
            .await?);
        assert_eq!(edited["message"]["body"], "hello edited");
        assert!(edited["message"]["edited_at_ms"].as_i64().is_some());

        let reacted = ok(client
            .call(
                Some(&alice_session),
                "history",
                json!({"op": "toggle_reaction", "channel_id": text_ch, "message_id": msg1_id, "emoji": "🔥"}),
            )
            .await?);
        assert_eq!(reacted["added"], true);
        assert_eq!(reacted["reactions"][0]["emoji"], "🔥");
        assert_eq!(reacted["reactions"][0]["count"], 1);

        // Alice (owner) can delete Bob's message
        let deleted = ok(client
            .call(
                Some(&alice_session),
                "history",
                json!({"op": "delete_message", "channel_id": text_ch, "message_id": msg1_id}),
            )
            .await?);
        assert_eq!(deleted["deleted"], true);

        // 4. Typing indicators
        ok(client
            .call(
                Some(&bob_session),
                "typing",
                json!({"op": "set", "channel_id": text_ch}),
            )
            .await?);
        let typing = ok(client
            .call(
                Some(&alice_session),
                "typing",
                json!({"op": "list", "channel_id": text_ch}),
            )
            .await?);
        assert!(typing["member_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m.as_i64() == Some(bob_id)));

        // 5. Custom per-server emojis
        let png_stub = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"\x89PNG\r\n\x1a\nstub-emoji",
        );
        let created_emoji = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "create_emoji", "name": "party_parrot", "content_type": "image/png", "data_b64": png_stub}),
            )
            .await?);
        let emoji_id = created_emoji["emoji_id"].as_i64().unwrap();
        let emoji_list = ok(client
            .call(Some(&bob_session), "account", json!({"op": "list_emojis"}))
            .await?);
        assert_eq!(emoji_list["emojis"].as_array().unwrap().len(), 1);
        let fetched_emoji = ok(client
            .call(Some(&bob_session), "account", json!({"op": "get_emoji", "emoji_id": emoji_id}))
            .await?);
        assert_eq!(fetched_emoji["data_b64"], png_stub);
        ok(client
            .call(Some(&alice_session), "account", json!({"op": "delete_emoji", "emoji_id": emoji_id}))
            .await?);

        // 6. Per-server Soundboard upload, live voice playback, and stop
        let mut opus_stream = Vec::new();
        // 250 frames (5 s) of minimal valid Opus silence TOC frames (0xF8 0xFF 0xFE).
        // Long enough that the first clip is still playing when the eighth starts,
        // however slow the machine (the concurrency-cap assertions need all 8 live).
        for _ in 0..250 {
            let pkt: [u8; 3] = [0xF8, 0xFF, 0xFE];
            opus_stream.extend_from_slice(&(pkt.len() as u16).to_le_bytes());
            opus_stream.extend_from_slice(&pkt);
        }
        let chunk_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &opus_stream);
        let began = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "begin_soundboard_upload", "name": "Airhorn", "emoji": "📯", "duration_ms": 5000, "volume": 100}),
            )
            .await?);
        let clip_id = began["clip_id"].as_i64().unwrap();
        ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "upload_soundboard_chunk", "clip_id": clip_id, "chunk_index": 0, "data_b64": chunk_b64}),
            )
            .await?);
        ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "commit_soundboard_upload", "clip_id": clip_id, "frame_count": 250, "duration_ms": 5000}),
            )
            .await?);

        let sb_list = ok(client
            .call(Some(&bob_session), "account", json!({"op": "list_soundboard"}))
            .await?);
        assert_eq!(sb_list["clips"].as_array().unwrap().len(), 1);
        assert_eq!(sb_list["clips"][0]["name"], "Airhorn");

        // Bob listens in voice channel and triggers soundboard clip twice to overlap
        let bob_watch = media(&host, &bob_session, voice_ch, json!({"kind": "watch", "tracks": []})).await?;
        let played1 = ok(client
            .call(
                Some(&bob_session),
                "soundboard",
                json!({"op": "play", "channel_id": voice_ch, "clip_id": clip_id}),
            )
            .await?);
        let sb_track1 = played1["track"].as_u64().unwrap() as u8;
        assert!((240..=254).contains(&sb_track1));

        let played2 = ok(client
            .call(
                Some(&bob_session),
                "soundboard",
                json!({"op": "play", "channel_id": voice_ch, "clip_id": clip_id}),
            )
            .await?);
        let sb_track2 = played2["track"].as_u64().unwrap() as u8;
        assert!((240..=254).contains(&sb_track2));
        assert_ne!(sb_track1, sb_track2, "pressing the same clip twice must overlap on distinct tracks");

        // Presence reports `soundboards` (every concurrent active playback) and both tracks.
        let pres = ok(client
            .call(Some(&bob_session), "presence", json!({"channel": voice_ch}))
            .await?);
        assert!(pres.get("soundboard").is_none(), "legacy soundboard presence field must not be emitted");
        let active = pres["soundboards"].as_array().expect("soundboards presence is an array");
        assert_eq!(active.len(), 2);
        assert_eq!(active[0]["clip_id"], clip_id);
        assert_eq!(active[1]["clip_id"], clip_id);
        assert!(pres["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["track"] == sb_track1 && t["audio_kind"] == "soundboard"));
        assert!(pres["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["track"] == sb_track2 && t["audio_kind"] == "soundboard"));

        // Bob subscribes to both soundboard tracks and receives real audio datagram
        control::subscribe(&bob_watch.conn, &[sb_track1, sb_track2]).await?;
        let dgram = tokio::time::timeout(Duration::from_secs(2), bob_watch.conn.read_datagram())
            .await??;
        assert!(!dgram.is_empty());

        // Fill up to the per-channel concurrency cap (8) across Alice + Bob, then confirm 9th is capped
        for i in 2..8 {
            let sess = if i % 2 == 0 { &alice_session } else { &bob_session };
            ok(client
                .call(
                    Some(sess),
                    "soundboard",
                    json!({"op": "play", "channel_id": voice_ch, "clip_id": clip_id}),
                )
                .await?);
        }
        let pres_full = ok(client
            .call(Some(&bob_session), "presence", json!({"channel": voice_ch}))
            .await?);
        assert!(pres_full.get("soundboard").is_none());
        assert_eq!(pres_full["soundboards"].as_array().unwrap().len(), 8);
        let over_cap = client
            .call(
                Some(&alice_session),
                "soundboard",
                json!({"op": "play", "channel_id": voice_ch, "clip_id": clip_id}),
            )
            .await?;
        assert_eq!(over_cap["ok"], false);
        assert_eq!(over_cap["error"], "conflict:soundboard_limit");

        // Stop-all ends every concurrent playback in the channel
        let stopped = ok(client
            .call(
                Some(&bob_session),
                "soundboard",
                json!({"op": "stop", "channel_id": voice_ch}),
            )
            .await?);
        assert_eq!(stopped["stopped"], true);
        let pres_after = ok(client
            .call(Some(&bob_session), "presence", json!({"channel": voice_ch}))
            .await?);
        assert!(pres_after.get("soundboard").is_none());
        assert_eq!(pres_after["soundboards"].as_array().unwrap().len(), 0);

        // Per-member rate limit triggers after exceeding burst in one window
        let mut rate_limited = false;
        for _ in 0..12 {
            let reply = client
                .call(
                    Some(&alice_session),
                    "soundboard",
                    json!({"op": "play", "channel_id": voice_ch, "clip_id": clip_id}),
                )
                .await?;
            if reply["ok"] == false && reply["error"] == "rate_limited" {
                assert!(reply["retry_after_ms"].as_u64().unwrap_or(0) > 0);
                rate_limited = true;
                break;
            }
            // Stop periodically so we hit the per-member rate limit rather than the 8-track cap
            let _ = client
                .call(
                    Some(&alice_session),
                    "soundboard",
                    json!({"op": "stop", "channel_id": voice_ch}),
                )
                .await?;
        }
        assert!(rate_limited, "rapid per-member soundboard presses must be rate-limited");
        let _ = client
            .call(
                Some(&alice_session),
                "soundboard",
                json!({"op": "stop", "channel_id": voice_ch}),
            )
            .await?;

        ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "delete_soundboard_clip", "clip_id": clip_id}),
            )
            .await?);

        bob_watch.close();
        client.close();
        host.stop().await
    })
    .await
}

#[path = "product/attachments_http.rs"]
mod attachments_http;
#[path = "product/background.rs"]
mod background;
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
#[path = "product/native_watch.rs"]
mod native_watch;
#[path = "product/video.rs"]
mod client_video;
#[path = "product/offline.rs"]
mod offline;
#[path = "product/resize.rs"]
mod resize;
#[path = "product/search.rs"]
mod search;
#[path = "product/soundboard.rs"]
mod soundboard;
#[path = "product/upload_access.rs"]
mod upload_access;
#[path = "product/wp6.rs"]
mod wp6;
#[path = "product/release.rs"]
mod release;
#[path = "product/permissions_b1.rs"]
mod permissions_b1;

#[cfg(feature = "opus-audio")]
#[path = "product/audio.rs"]
mod client_audio;

/// One event wakes many listeners at once; delivery reads queue on their own
/// slots, so none of them gets `server_busy` and every one sees every round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_event_wakes_many_listeners_without_server_busy() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let mut privates = Vec::new();
        for name in ["crew-a", "crew-b", "crew-c"] {
            privates.push(
                ok(owner
                    .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": name, "kind": "text", "private": true}))
                    .await?)["channel_id"]
                    .as_i64()
                    .context("channel id")?,
            );
        }
        let role = ok(owner.call(Some(&owner_session), "account", json!({"op": "create_role", "name": "crew"})).await?)["role_id"]
            .as_i64()
            .context("role id")?;
        for channel in &privates {
            ok(owner
                .call(Some(&owner_session), "account", json!({"op": "set_channel_overrides", "channel_id": channel, "target_type": "role", "target_id": role, "allow": ["view_channels"], "deny": []}))
                .await?);
        }
        const LISTENERS: usize = 18;
        const ROUNDS: usize = 3;
        let mut sessions = Vec::new();
        for n in 0..LISTENERS {
            let (session, id) = new_member(&host, &owner, &owner_session, &format!("Listener {n}")).await?;
            if n % 2 == 0 {
                ok(owner
                    .call(Some(&owner_session), "account", json!({"op": "assign_role", "role_id": role, "member_id": id}))
                    .await?);
            }
            sessions.push(session);
        }
        let start = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;
        // Listener 0 holds the role, so it can post in the private channels.
        let sender = sessions[0].clone();
        let (addr, pin) = (host.addr, host.fingerprint());
        let mut tasks = Vec::new();
        for (n, session) in sessions.into_iter().enumerate() {
            // Connect and sign in one at a time: admission is bounded until
            // a connection's first authenticated request.
            let client = Client::connect_pinned(addr, pin).await?;
            ok(client
                .call(Some(&session), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100}))
                .await?);
            tasks.push(tokio::spawn(async move {
                // Staggered, as real clients are.
                sleep(Duration::from_millis(10 * n as u64)).await;
                let (mut cursor, mut chats) = (start, 0usize);
                let end = Instant::now() + Duration::from_secs(20);
                while chats < ROUNDS && Instant::now() < end {
                    let page = ok(client
                        .call(Some(&session), "events", json!({"op": "wait", "since": cursor, "timeout_ms": 4000}))
                        .await?);
                    cursor = page["seq"].as_u64().context("seq")?;
                    chats += page["events"]
                        .as_array()
                        .context("events")?
                        .iter()
                        .filter(|e| e["kind"] == "chat" && e["channel_id"] == accounts::GENERAL_TEXT)
                        .count();
                }
                client.close();
                Ok::<_, anyhow::Error>(chats)
            }));
        }
        sleep(Duration::from_millis(600)).await;
        for round in 0..ROUNDS {
            // One burst touching every private channel and the public one.
            for (k, channel) in privates.iter().chain([&accounts::GENERAL_TEXT]).enumerate() {
                ok(owner
                    .call(
                        Some(&sender),
                        "history",
                        json!({"op": "send_message", "channel_id": channel, "client_message_id": format!("load-{round}-{k}"), "body": "ping"}),
                    )
                    .await?);
            }
            sleep(Duration::from_millis(400)).await;
        }
        for task in tasks {
            assert_eq!(task.await??, ROUNDS, "every listener saw every round");
        }
        owner.close();
        host.stop().await
    })
    .await
}

/// A connection of its own, admitted by a first quick wait, then one
/// `events.wait` from `since` running on it.
async fn parked_wait(host: &Host, session: &str, since: u64, timeout_ms: u64) -> Result<JoinHandle<Result<Value>>> {
    let client = Client::connect(host).await?;
    ok(client
        .call(Some(session), "events", json!({"op": "wait", "since": u64::MAX, "timeout_ms": 100}))
        .await?);
    let session = session.to_owned();
    Ok(tokio::spawn(async move {
        let page = ok(client
            .call(Some(&session), "events", json!({"op": "wait", "since": since, "timeout_ms": timeout_ms}))
            .await?);
        client.close();
        Ok(page)
    }))
}

fn event_kinds(page: &Value) -> Vec<String> {
    page["events"]
        .as_array()
        .map(|events| events.iter().map(|e| e["kind"].as_str().unwrap_or("?").to_owned()).collect())
        .unwrap_or_default()
}

async fn head(client: &Client, session: &str) -> Result<u64> {
    ok(client
        .call(Some(session), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100}))
        .await?)["seq"]
        .as_u64()
        .context("seq")
}

/// P5: a read marker moving is an event for its member only. Other members'
/// parked waits stay parked (no empty page, no reconnect) while the
/// reader's own second session wakes at once; the next real event wakes
/// them all with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mark_read_does_not_wake_other_waiters_with_empty_page() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "upgrade", "username": "host", "password": PASSWORD}))
            .await?);
        let second = ok(owner
            .call(None, "account", json!({"op": "sign_in", "username": "host", "password": PASSWORD}))
            .await?)["token"]
            .as_str()
            .context("token")?
            .to_owned();
        const OTHERS: usize = 20;
        let mut sessions = Vec::new();
        for n in 0..OTHERS {
            sessions.push(new_member(&host, &owner, &owner_session, &format!("Parked {n}")).await?.0);
        }
        let sent = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "p5-read", "body": "read me"}),
            )
            .await?);
        let message_seq = sent["message"]["seq"].as_i64().context("seq")?;
        let cursor = head(&owner, &owner_session).await?;

        let mut others = Vec::new();
        for session in &sessions {
            others.push(parked_wait(&host, session, cursor, 6_000).await?);
        }
        let mine = parked_wait(&host, &second, cursor, 6_000).await?;
        sleep(Duration::from_millis(300)).await;
        assert!(!mine.is_finished(), "nothing happened yet");

        let marked = Instant::now();
        ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "mark_read", "channel_id": accounts::GENERAL_TEXT, "seq": message_seq}),
            )
            .await?);
        let page = timeout(Duration::from_secs(3), mine).await.context("the reader's own session was not woken")???;
        assert!(marked.elapsed() < Duration::from_secs(3));
        assert_eq!(event_kinds(&page), vec!["read"], "{page}");
        assert!(page["seq"].as_u64().context("seq")? > cursor);

        sleep(Duration::from_millis(400)).await;
        let woken = others.iter().filter(|wait| wait.is_finished()).count();
        assert_eq!(woken, 0, "another member's read marker woke {woken} parked waits");

        let chat = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "p5-chat", "body": "everyone"}),
            )
            .await?);
        ensure!(chat["message"]["seq"].as_i64() > Some(message_seq));
        let now = head(&owner, &owner_session).await?;
        for wait in others {
            let page = timeout(Duration::from_secs(4), wait).await.context("a chat did not wake a parked wait")???;
            assert_eq!(event_kinds(&page), vec!["chat"], "only the chat, never the owner's read: {page}");
            assert_eq!(page["seq"].as_u64(), Some(now), "{page}");
        }
        owner.close();
        host.stop().await
    })
    .await
}

/// P5 cursor semantics around skipped events. A wait parked through events
/// addressed to another member delivers the next event for it alone, with
/// the same cursor a replay gives; one that runs out moves its cursor past
/// them; a reader whose cursor the ring overran is told to resync and
/// then waits normally from the resync cursor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waits_skip_other_members_events_and_deliver_after_cursor_gaps() -> Result<()> {
    bounded(async {
        const CAPACITY: usize = 8;
        let (_temp, dir, invite) = bootstrap()?;
        let hooks = product::PresenceHooks::default().with_event_capacity(CAPACITY);
        // No maintenance sweep publishes events the test does not expect.
        hooks.set_pause_maintenance(true);
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let os = random_secret();
        ok(owner.call(None, "account", join_command(&invite, &os, "Host")).await?);
        let (reader, _) = new_member(&host, &owner, &os, "Reader").await?;
        let (other, _) = new_member(&host, &owner, &os, "Other").await?;
        let other_client = Client::connect(&host).await?;
        let mut mutes = 0u64;
        // One `read` event addressed to `other` per call.
        let mut skip = async |n: usize| -> Result<()> {
            for _ in 0..n {
                mutes += 1;
                ok(other_client
                    .call(
                        Some(&other),
                        "history",
                        json!({"op": "set_notifications", "channel_id": accounts::GENERAL_TEXT, "mute": {"minutes": mutes}}),
                    )
                    .await?);
            }
            Ok(())
        };
        let mut chats = 0;
        let mut chat = async || -> Result<()> {
            chats += 1;
            ok(owner
                .call(
                    Some(&os),
                    "history",
                    json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": format!("gap-{chats}"), "body": "hi"}),
                )
                .await?);
            Ok(())
        };

        // Parked through skipped events, woken by the next one for it.
        let start = head(&owner, &os).await?;
        let parked = parked_wait(&host, &reader, start, 6_000).await?;
        sleep(Duration::from_millis(200)).await;
        skip(CAPACITY / 2).await?;
        sleep(Duration::from_millis(300)).await;
        assert!(!parked.is_finished(), "events for another member woke the wait");
        chat().await?;
        let top = head(&owner, &os).await?;
        let page = timeout(Duration::from_secs(4), parked).await???;
        assert_eq!(event_kinds(&page), vec!["chat"], "{page}");
        assert_eq!(page["seq"].as_u64(), Some(top), "{page}");
        // A replay from the same cursor gives the same page.
        let replayed = parked_wait(&host, &reader, start, 6_000).await?.await??;
        assert_eq!(event_kinds(&replayed), event_kinds(&page), "{replayed}");
        assert_eq!(replayed["seq"], page["seq"], "{replayed}");
        assert_eq!(replayed["events"][0]["change_seq"], page["events"][0]["change_seq"]);

        // A wait that runs out after skipped events moves past them.
        let start = head(&owner, &os).await?;
        let parked = parked_wait(&host, &reader, start, 800).await?;
        let began = Instant::now();
        sleep(Duration::from_millis(150)).await;
        skip(2).await?;
        let top = head(&owner, &os).await?;
        let page = timeout(Duration::from_secs(4), parked).await???;
        assert!(began.elapsed() >= Duration::from_millis(600), "returned before its timeout");
        assert_eq!(event_kinds(&page), Vec::<String>::new(), "{page}");
        assert_eq!(page["seq"].as_u64(), Some(top), "{page}");

        // A cursor the ring overran gets `resync` at the head, then waits.
        let start = head(&owner, &os).await?;
        skip(CAPACITY + 4).await?;
        let top = head(&owner, &os).await?;
        let page = parked_wait(&host, &reader, start, 6_000).await?.await??;
        assert_eq!(event_kinds(&page), vec!["resync"], "{page}");
        assert_eq!(page["seq"].as_u64(), Some(top), "{page}");
        let parked = parked_wait(&host, &reader, top, 6_000).await?;
        sleep(Duration::from_millis(200)).await;
        chat().await?;
        let page = timeout(Duration::from_secs(4), parked).await???;
        assert_eq!(event_kinds(&page), vec!["chat"], "{page}");
        assert_eq!(page["seq"].as_u64(), Some(top + 1), "{page}");

        // Parked while skipped events overrun the ring: never an empty page
        // and never a lost chat; `resync` only if the ring passed events the
        // wait had not judged yet.
        let start = head(&owner, &os).await?;
        let parked = parked_wait(&host, &reader, start, 6_000).await?;
        sleep(Duration::from_millis(200)).await;
        skip(CAPACITY + 4).await?;
        chat().await?;
        let top = head(&owner, &os).await?;
        let page = timeout(Duration::from_secs(4), parked).await???;
        match event_kinds(&page).as_slice() {
            [kind] if kind == "chat" => assert_eq!(page["seq"].as_u64(), Some(top), "{page}"),
            [kind] if kind == "resync" => {}
            _ => panic!("expected the chat or a resync: {page}"),
        }

        other_client.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// RC17 blocker regression: after a restart (before any new event is emitted),
/// `events.wait(since: 0)` still bootstraps new clients immediately with a
/// non-zero cursor, subsequent waits park instead of hot-looping, reconnecting
/// clients with a higher pre-restart cursor reset once and then park, the
/// first post-restart event wakes parked waits and replays cleanly, and
/// overrunning the ring from the idle bootstrap cursor returns `resync`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_idle_events_wait_bootstraps_fast_and_parks_without_spinning() -> Result<()> {
    bounded(async {
        const CAPACITY: usize = 4;
        let (_temp, dir, invite) = bootstrap()?;
        let os = random_secret();
        let old_cursor = {
            let hooks = product::PresenceHooks::default().with_voice_preview(false);
            hooks.set_pause_maintenance(true);
            let host = Host::start_with_hooks(&dir, None, hooks).await?;
            let owner = Client::connect(&host).await?;
            ok(owner
                .call(None, "account", join_command(&invite, &os, "Host"))
                .await?);
            for i in 0..3 {
                ok(owner
                    .call(
                        Some(&os),
                        "history",
                        json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": format!("pre-{i}"), "body": "before restart"}),
                    )
                    .await?);
            }
            let seq = head(&owner, &os).await?;
            owner.close();
            host.stop().await?;
            seq
        };

        // Restart cleanly on the same state directory: zero events emitted yet.
        let hooks = product::PresenceHooks::default()
            .with_voice_preview(false)
            .with_event_capacity(CAPACITY);
        hooks.set_pause_maintenance(true);
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;

        // 1. New client fast bootstrap (`since: 0`) returns immediately with a non-zero cursor.
        let t0 = Instant::now();
        let boot = ok(owner
            .call(
                Some(&os),
                "events",
                json!({"op": "wait", "since": 0, "timeout_ms": 5_000}),
            )
            .await?);
        assert!(
            t0.elapsed() < PROMPT,
            "first-request bootstrap must return immediately, took {:?}",
            t0.elapsed()
        );
        let seq = boot["seq"].as_u64().context("seq")?;
        assert!(seq > 0, "idle bus must hand out a non-zero cursor: {boot}");
        assert_eq!(event_kinds(&boot), Vec::<String>::new(), "{boot}");

        // 2. Follow-up wait with the returned cursor parks for its timeout (no spin loop).
        let t1 = Instant::now();
        let idle = ok(owner
            .call(
                Some(&os),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 700}),
            )
            .await?);
        assert!(
            t1.elapsed() >= Duration::from_millis(500),
            "idle wait after bootstrap must park, returned in {:?}",
            t1.elapsed()
        );
        assert_eq!(idle["seq"].as_u64(), Some(seq), "{idle}");
        assert_eq!(event_kinds(&idle), Vec::<String>::new(), "{idle}");

        // 3. Reconnecting existing client with a higher pre-restart cursor resets once, then parks.
        assert!(
            old_cursor > seq,
            "pre-restart cursor ({old_cursor}) must exceed fresh idle cursor ({seq})"
        );
        let t2 = Instant::now();
        let reset = ok(owner
            .call(
                Some(&os),
                "events",
                json!({"op": "wait", "since": old_cursor, "timeout_ms": 5_000}),
            )
            .await?);
        assert!(
            t2.elapsed() < PROMPT,
            "stale pre-restart cursor must reset promptly, took {:?}",
            t2.elapsed()
        );
        assert_eq!(reset["seq"].as_u64(), Some(seq), "{reset}");
        assert_eq!(event_kinds(&reset), Vec::<String>::new(), "{reset}");

        let t3 = Instant::now();
        let after_reset = ok(owner
            .call(
                Some(&os),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 700}),
            )
            .await?);
        assert!(
            t3.elapsed() >= Duration::from_millis(500),
            "wait after pre-restart cursor reset must park, returned in {:?}",
            t3.elapsed()
        );
        assert_eq!(after_reset["seq"].as_u64(), Some(seq), "{after_reset}");

        // 4. First event after restart wakes a parked wait and replays cleanly from `seq`.
        let parked = parked_wait(&host, &os, seq, 5_000).await?;
        sleep(Duration::from_millis(200)).await;
        assert!(!parked.is_finished(), "wait must remain parked until first event");
        ok(owner
            .call(
                Some(&os),
                "history",
                json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "post-0", "body": "first after restart"}),
            )
            .await?);
        let woken = timeout(Duration::from_secs(4), parked).await???;
        assert_eq!(event_kinds(&woken), vec!["chat"], "{woken}");
        assert_eq!(woken["seq"].as_u64(), Some(seq + 1), "{woken}");

        let replayed = ok(owner
            .call(
                Some(&os),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 100}),
            )
            .await?);
        assert_eq!(event_kinds(&replayed), vec!["chat"], "{replayed}");
        assert_eq!(replayed["seq"].as_u64(), Some(seq + 1), "{replayed}");

        // 5. Overrunning the ring past the first event yields `resync` for the idle bootstrap cursor.
        for i in 1..=(CAPACITY + 2) {
            ok(owner
                .call(
                    Some(&os),
                    "history",
                    json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": format!("post-{i}"), "body": "fill ring"}),
                )
                .await?);
        }
        let gap = ok(owner
            .call(
                Some(&os),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 100}),
            )
            .await?);
        assert_eq!(event_kinds(&gap), vec!["resync"], "{gap}");
        assert!(gap["seq"].as_u64().context("seq")? > seq + CAPACITY as u64, "{gap}");

        owner.close();
        host.stop().await
    })
    .await
}

/// P5: a wait never misses an event published while it subscribes. Each
/// round starts a wait from the head while another member's event and a
/// chat are published at once; the wait always returns the chat, promptly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_wake_is_lost_when_events_race_a_new_wait() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = owned_host(None).await?;
        let (reader, _) = new_member(&host, &owner, &os, "Reader").await?;
        let (other, _) = new_member(&host, &owner, &os, "Other").await?;
        let reader_client = Client::connect(&host).await?;
        let other_client = Client::connect(&host).await?;
        for round in 0..40u64 {
            let start = head(&owner, &os).await?;
            let wait = async {
                let began = Instant::now();
                let page = ok(reader_client
                    .call(Some(&reader), "events", json!({"op": "wait", "since": start, "timeout_ms": 5_000}))
                    .await?);
                anyhow::Ok((page, began.elapsed()))
            };
            let publish = async {
                if round % 2 == 1 {
                    tokio::task::yield_now().await;
                }
                ok(other_client
                    .call(
                        Some(&other),
                        "history",
                        json!({"op": "set_notifications", "channel_id": accounts::GENERAL_TEXT, "mute": {"minutes": round + 1}}),
                    )
                    .await?);
                ok(owner
                    .call(
                        Some(&os),
                        "history",
                        json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": format!("race-{round}"), "body": "race"}),
                    )
                    .await?);
                anyhow::Ok(())
            };
            let (waited, published) = tokio::join!(wait, publish);
            published?;
            let (page, took) = waited?;
            assert!(took < Duration::from_secs(4), "round {round}: the wait slept through the chat ({took:?})");
            let kinds = event_kinds(&page);
            // Returned before the chat landed: wait again from its cursor.
            let page = if kinds.iter().any(|k| k == "chat") {
                page
            } else {
                assert!(kinds.is_empty(), "round {round}: {page}");
                let since = page["seq"].as_u64().context("seq")?;
                ok(reader_client
                    .call(Some(&reader), "events", json!({"op": "wait", "since": since, "timeout_ms": 5_000}))
                    .await?)
            };
            assert_eq!(event_kinds(&page), vec!["chat"], "round {round}: {page}");
        }
        reader_client.close();
        other_client.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// P5: on the native endpoint a parked wait holds its own stream, not the
/// connection: a request sent after it on the same connection is answered
/// while the wait stays parked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_wait_does_not_hold_up_its_connection() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = owned_host(None).await?;
        let start = head(&owner, &os).await?;
        let conn = owner.conn.clone();
        let session = os.clone();
        let parked = tokio::spawn(async move {
            call(&conn, Some(&session), "events", json!({"op": "wait", "since": start, "timeout_ms": 5_000})).await
        });
        sleep(Duration::from_millis(200)).await;
        let asked = Instant::now();
        let me = ok(owner.call(Some(&os), "account", json!({"op": "whoami"})).await?);
        assert_eq!(me["rank"], "owner");
        assert!(asked.elapsed() < Duration::from_secs(2), "the request waited behind the parked wait");
        assert!(!parked.is_finished(), "the wait is still parked");
        ok(owner
            .call(
                Some(&os),
                "history",
                json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "beside", "body": "wake"}),
            )
            .await?);
        let page = ok(timeout(Duration::from_secs(4), parked).await???);
        assert_eq!(event_kinds(&page), vec!["chat"], "{page}");
        owner.close();
        host.stop().await
    })
    .await
}

/// Events for a private channel reach only members who can read it at
/// delivery time, in live delivery and in replay; the cursor still advances.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn channel_events_reach_only_members_with_access() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let call = |session: String, area: &'static str, body: Value| {
            let host = &host;
            async move {
                let client = Client::connect(host).await?;
                let reply = client.call(Some(&session), area, body).await;
                client.close();
                reply
            }
        };
        let secret = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": "secret", "kind": "text", "private": true}))
            .await?)["channel_id"]
            .as_i64()
            .context("channel id")?;
        let role = ok(owner.call(Some(&owner_session), "account", json!({"op": "create_role", "name": "crew"})).await?)["role_id"]
            .as_i64()
            .context("role id")?;
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "set_channel_overrides", "channel_id": secret, "target_type": "role", "target_id": role, "allow": ["view_channels"], "deny": []}))
            .await?);
        let (viewer, viewer_id) = new_member(&host, &owner, &owner_session, "Viewer").await?;
        let (outsider, _) = new_member(&host, &owner, &owner_session, "Outsider").await?;
        let (revoked, revoked_id) = new_member(&host, &owner, &owner_session, "Revoked").await?;
        for id in [viewer_id, revoked_id] {
            ok(owner
                .call(Some(&owner_session), "account", json!({"op": "assign_role", "role_id": role, "member_id": id}))
                .await?);
        }
        let start = ok(call(viewer.clone(), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100})).await?)["seq"]
            .as_u64()
            .context("seq")?;
        // Each subscriber long-polls from the same cursor for a while.
        let (addr, pin) = (host.addr, host.fingerprint());
        // Each collector warms its connection (its first request is slow)
        // and meets the test at `ready` before the window opens.
        let ready = std::sync::Arc::new(tokio::sync::Barrier::new(3 + 1));
        let collect = |session: String| {
            let (pin, ready) = (pin, ready.clone());
            tokio::spawn(async move {
                let client = Client::connect_pinned(addr, pin).await?;
                ok(client.call(Some(&session), "account", json!({"op": "whoami"})).await?);
                ready.wait().await;
                let (mut cursor, mut seen) = (start, Vec::new());
                let end = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < end {
                    let page = ok(client.call(Some(&session), "events", json!({"op": "wait", "since": cursor, "timeout_ms": 300})).await?);
                    cursor = page["seq"].as_u64().context("seq")?;
                    seen.extend(page["events"].as_array().context("events")?.iter().cloned());
                }
                client.close();
                Ok::<_, anyhow::Error>((cursor, seen))
            })
        };
        let tasks = [collect(viewer.clone()), collect(outsider.clone()), collect(revoked.clone())];
        ready.wait().await;
        sleep(Duration::from_millis(150)).await;
        // Revoked while waiting.
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "unassign_role", "role_id": role, "member_id": revoked_id}))
            .await?);
        sleep(Duration::from_millis(100)).await;
        for (channel, id) in [(secret, "p-1"), (accounts::GENERAL_TEXT, "g-1")] {
            ok(call(
                viewer.clone(),
                "history",
                json!({"op": "send_message", "channel_id": channel, "client_message_id": id, "body": "hello"}),
            )
            .await?);
        }
        ok(call(viewer.clone(), "typing", json!({"op": "set", "channel_id": secret})).await?);
        let mut results = Vec::new();
        for task in tasks {
            results.push(task.await??);
        }
        let saw = |events: &[Value], kind: &str, channel: i64| {
            events.iter().any(|e| e["kind"] == kind && e["channel_id"] == channel)
        };
        let latest = results[0].0;
        let (_, ref viewer_events) = results[0];
        assert!(saw(viewer_events, "chat", secret) && saw(viewer_events, "typing", secret));
        for (cursor, events) in &results[1..] {
            assert!(!saw(events, "chat", secret), "private chat event leaked: {events:?}");
            assert!(!saw(events, "typing", secret), "private typing event leaked");
            assert!(saw(events, "chat", accounts::GENERAL_TEXT), "public events still arrive");
            assert_eq!(*cursor, latest, "the cursor moves past filtered events");
        }
        // Replay from the old cursor filters the same way and still advances.
        for (session, sees) in [(viewer, true), (outsider, false), (revoked, false)] {
            let page = ok(call(session, "events", json!({"op": "wait", "since": start, "timeout_ms": 100})).await?);
            let events = page["events"].as_array().context("events")?;
            assert_eq!(saw(events, "chat", secret), sees);
            assert_eq!(page["seq"].as_u64(), Some(latest));
        }
        owner.close();
        host.stop().await
    })
    .await
}

/// The presence events `session` receives after `since`, by room, and the
/// cursor after them.
async fn presence_after(client: &Client, session: &str, since: u64) -> Result<(u64, Vec<i64>)> {
    let page = ok(client
        .call(Some(session), "events", json!({"op": "wait", "since": since, "timeout_ms": 300}))
        .await?);
    let rooms = page["events"]
        .as_array()
        .context("events")?
        .iter()
        .filter(|e| e["kind"] == "presence")
        .map(|e| e["channel_id"].as_i64().unwrap_or(-1))
        .collect();
    Ok((page["seq"].as_u64().context("seq")?, rooms))
}

/// Backdates every presence lease so that it lapses within a second (as a
/// client that stopped heartbeating 89 s ago): the host announces it at the
/// first expiry check after that.
fn lapse_now(host: &Host) -> Result<()> {
    let seen = accounts::presence_clock_ms() - 89_000;
    let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute(
        "UPDATE workspace_presence SET seen_at = ?1",
        [seen],
    )?;
    Ok(())
}

/// Every way a member's clients leave a voice room tells that room once,
/// after the commit: recovery and reset redemption (all sessions end), sign
/// out, removal, the operator's session revocation, and access taken (a
/// role unassigned, a grant revoked from two members at once, a role
/// deleted). Read-only commands tell nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_way_out_of_a_voice_room_tells_the_room_once() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let voice = accounts::GENERAL_VOICE;
        let pulse = |room: i64| json!({"op": "online_members", "client_id": "web", "voice_channel": room, "takeover": false});
        let member = |name: &'static str| new_member(&host, &owner, &owner_session, name);
        let roster = |room: i64| {
            let owner = &owner;
            let session = owner_session.clone();
            async move {
                let reply = ok(owner.call(Some(&session), "presence", json!({"channel": room})).await?);
                Ok::<_, anyhow::Error>(reply["voice_members"].clone())
            }
        };
        let mut at = presence_after(&owner, &owner_session, 0).await?.0;
        // In the room, then out by `leave`: exactly one event, for the room.
        macro_rules! out_by {
            ($who:expr, $id:expr, $room:expr, $observer:expr, $leave:expr) => {{
                let (observer_session, observer_client): (&str, &Client) = $observer;
                ok(owner.call(Some(&$who), "account", pulse($room)).await?);
                let (next, joined) = presence_after(observer_client, observer_session, at).await?;
                assert_eq!(joined, vec![$room], "joined");
                let _ = $leave;
                let (next, left) = presence_after(observer_client, observer_session, next).await?;
                at = next;
                assert_eq!(left, vec![$room], "{}: one event for the room", stringify!($leave));
                let _ = $id;
            }};
        }
        let observer = (owner_session.as_str(), &owner);

        // Recovery: every session ends.
        let (a, a_id) = member("Alice").await?;
        let recovery = ok(owner
            .call(Some(&a), "account", json!({"op": "upgrade", "username": "alice", "password": PASSWORD}))
            .await?)["recovery_code"]
            .as_str()
            .context("recovery code")?
            .to_owned();
        out_by!(a, a_id, voice, observer, {
            let reply = ok(owner
                .call(None, "account", json!({"op": "recover", "username": "alice", "recovery_code": recovery, "new_password": "another good password"}))
                .await?);
            assert!(reply.get("_presence_rooms").is_none(), "internal field leaked: {reply}");
        });
        // Reset redemption.
        let (b, b_id) = member("Bob").await?;
        let code = ok(product::local_admin(&host.dir, json!({"op": "issue_reset", "member_id": b_id})).await?)["reset_code"]
            .as_str()
            .context("reset code")?
            .to_owned();
        out_by!(b, b_id, voice, observer, {
            ok(owner
                .call(None, "account", json!({"op": "redeem_reset", "reset_code": code, "new_password": PASSWORD, "username": "bob"}))
                .await?)
        });
        // Signing out.
        let (c, c_id) = member("Carol").await?;
        out_by!(c, c_id, voice, observer, ok(owner.call(Some(&c), "account", json!({"op": "sign_out"})).await?));
        // Removal.
        let (d, d_id) = member("Dave").await?;
        out_by!(d, d_id, voice, observer, ok(owner.call(Some(&owner_session), "account", json!({"op": "kick_member", "member_id": d_id})).await?));
        // The operator's session revocation.
        let (e, e_id) = member("Erin").await?;
        out_by!(e, e_id, voice, observer, {
            let reply = ok(product::local_admin(&host.dir, json!({"op": "revoke_sessions", "member_id": e_id})).await?);
            assert!(reply.get("_presence_rooms").is_none(), "internal field leaked: {reply}");
        });
        assert_eq!(roster(voice).await?, json!([]));
        assert!(at > 0);

        // Access taken, in a private room an observer keeps (another role).
        let crew_room = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": "crew", "kind": "voice", "private": true}))
            .await?)["channel_id"]
            .as_i64()
            .context("channel id")?;
        let role = |name: &'static str| {
            let owner = &owner;
            let session = owner_session.clone();
            async move {
                let id = ok(owner.call(Some(&session), "account", json!({"op": "create_role", "name": name})).await?)["role_id"]
                    .as_i64()
                    .context("role id")?;
                ok(owner
                    .call(Some(&session), "account", json!({"op": "set_channel_overrides", "channel_id": crew_room, "target_type": "role", "target_id": id, "allow": ["view_channels"], "deny": []}))
                    .await?);
                Ok::<_, anyhow::Error>(id)
            }
        };
        let assign = |role_id: i64, member_id: i64| json!({"op": "assign_role", "role_id": role_id, "member_id": member_id});
        let (watch, crew, keys) = (role("watch").await?, role("crew").await?, role("keys").await?);
        let (o, o_id) = member("Olga").await?;
        ok(owner.call(Some(&owner_session), "account", assign(watch, o_id)).await?);
        let olga = Client::connect(&host).await?;
        at = presence_after(&olga, &o, 0).await?.0;
        let watcher = (o.as_str(), &olga);
        let (f, f_id) = member("Finn").await?;
        let (g, g_id) = member("Gus").await?;
        let (i, i_id) = member("Ivy").await?;
        for (id, role_id) in [(f_id, crew), (g_id, crew), (i_id, keys)] {
            ok(owner.call(Some(&owner_session), "account", assign(role_id, id)).await?);
        }
        out_by!(f, f_id, crew_room, watcher, {
            ok(owner
                .call(Some(&owner_session), "account", json!({"op": "unassign_role", "role_id": crew, "member_id": f_id}))
                .await?)
        });
        // Two members lose the room in one change: one event.
        ok(owner.call(Some(&owner_session), "account", assign(crew, f_id)).await?);
        ok(owner.call(Some(&f), "account", pulse(crew_room)).await?);
        let (next, finn_back) = presence_after(&olga, &o, at).await?;
        assert_eq!(finn_back, vec![crew_room]);
        at = next;
        out_by!(g, g_id, crew_room, watcher, {
            ok(owner
                .call(Some(&owner_session), "account", json!({"op": "set_channel_overrides", "channel_id": crew_room, "target_type": "role", "target_id": crew, "allow": [], "deny": []}))
                .await?)
        });
        out_by!(i, i_id, crew_room, watcher, {
            ok(owner.call(Some(&owner_session), "account", json!({"op": "delete_role", "role_id": keys})).await?)
        });
        let crew_roster = ok(olga.call(Some(&o), "presence", json!({"channel": crew_room})).await?);
        assert_eq!(crew_roster["voice_members"], json!([]), "{crew_roster}");

        // Read-only commands: no event, nothing internal on the reply.
        for read in [json!({"op": "list_channels"}), json!({"op": "whoami"}), json!({"op": "list_members"})] {
            let reply = ok(owner.call(Some(&o), "account", read.clone()).await?);
            assert!(reply.get("_presence_rooms").is_none(), "{read}");
        }
        let (_, quiet) = presence_after(&olga, &o, at).await?;
        assert!(quiet.is_empty(), "read-only commands: {quiet:?}");
        olga.close();
        Ok(())
    })
    .await
}

/// Voice rosters reach everyone through presence events: exactly one per
/// room whose roster changed (a join, a leave, both rooms of a move, a
/// client leaving the workspace, a lapsed lease cleared by the host's sweep),
/// and none for a heartbeat that changes nothing (nor for one of a member's
/// two clients leaving, which changes no roster, nor for the first heartbeat
/// of a member a live microphone already showed): every client refreshes on
/// a presence event and heartbeats as part of that refresh, so an event per
/// heartbeat would never stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_rosters_announce_each_change_once_and_nothing_else() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let channels = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "list_channels"}))
            .await?);
        let lounge = channels["channels"]
            .as_array()
            .context("channels")?
            .iter()
            .find(|c| c["kind"] == "voice")
            .context("a voice room")?["channel_id"]
            .as_i64()
            .context("channel id")?;
        let side = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": "side", "kind": "voice", "private": false}))
            .await?)["channel_id"]
            .as_i64()
            .context("channel id")?;
        let start = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;
        let pulse = |room: Option<i64>| json!({"op": "online_members", "client_id": "web", "voice_channel": room, "takeover": false});
        // In, twice more in place, moved, out, in again, then the page goes.
        let steps = [
            pulse(Some(lounge)),
            pulse(Some(lounge)),
            pulse(Some(lounge)),
            pulse(Some(side)),
            pulse(None),
            pulse(None),
            pulse(Some(lounge)),
            json!({"op": "leave_workspace", "client_id": "web"}),
            pulse(Some(side)),
        ];
        for step in steps {
            let reply = ok(owner.call(Some(&owner_session), "account", step).await?);
            assert!(reply.get("_presence_rooms").is_none(), "internal field leaked: {reply}");
        }
        let presence = |page: &Value| -> Result<Vec<i64>> {
            Ok(page["events"]
                .as_array()
                .context("events")?
                .iter()
                .filter(|e| e["kind"] == "presence")
                .map(|e| e["channel_id"].as_i64().unwrap_or(-1))
                .collect())
        };
        let page = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": start, "timeout_ms": 100}))
            .await?);
        let mut moved = presence(&page)?;
        // A move announces both rooms (in room order within one change).
        moved[1..3].sort_unstable();
        let mut both = [lounge, side];
        both.sort_unstable();
        assert_eq!(
            moved,
            [vec![lounge], both.to_vec(), vec![side, lounge, lounge, side]].concat(),
            "join, move, leave, join, leave_workspace, join: {page}"
        );
        // The lease lapses (the client stopped heartbeating): the host
        // tells the room at expiry, once, and the sweep then clears it.
        let cursor = page["seq"].as_u64().context("seq")?;
        lapse_now(&host)?;
        let started = Instant::now();
        let mut lapsed = Vec::new();
        let mut at = cursor;
        while lapsed.is_empty() && started.elapsed() < Duration::from_secs(15) {
            let page = ok(owner
                .call(Some(&owner_session), "events", json!({"op": "wait", "since": at, "timeout_ms": 1000}))
                .await?);
            at = page["seq"].as_u64().context("seq")?;
            lapsed.extend(presence(&page)?);
        }
        assert_eq!(lapsed, vec![side], "the lapsed lease's room, at expiry");
        let roster = ok(owner.call(Some(&owner_session), "presence", json!({"channel": side})).await?);
        assert_eq!(roster["voice_members"], json!([]), "{roster}");
        // Nothing more: the sweep clearing it changes nothing anyone sees.
        let quiet = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": at, "timeout_ms": 6000}))
            .await?);
        assert!(presence(&quiet)?.is_empty(), "{quiet}");
        // One member in a room from two legacy clients (no `takeover`): the
        // earlier one leaving changes the member's join ticket, not the
        // roster peers see, so nothing is announced; the last one leaving
        // is a departure.
        let at = quiet["seq"].as_u64().context("seq")?;
        let legacy = |client: &str| json!({"op": "online_members", "client_id": client, "voice_channel": lounge});
        for step in [legacy("old-a"), legacy("old-b"), legacy("old-b"), legacy("old-a")] {
            ok(owner.call(Some(&owner_session), "account", step).await?);
        }
        let (at, joined) = presence_after(&owner, &owner_session, at).await?;
        assert_eq!(joined, vec![lounge], "one join for two clients");
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "leave_workspace", "client_id": "old-a"}))
            .await?);
        let roster = ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(roster["voice_members"].as_array().map(Vec::len), Some(1), "{roster}");
        let (at, unchanged) = presence_after(&owner, &owner_session, at).await?;
        assert!(unchanged.is_empty(), "the roster did not change: {unchanged:?}");
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "leave_workspace", "client_id": "old-b"}))
            .await?);
        let (at, left) = presence_after(&owner, &owner_session, at).await?;
        assert_eq!(left, vec![lounge], "the last client leaving");
        // A microphone joining the empty room: its media session shows the
        // member at once (one event); the first heartbeat in the room then
        // lists them where peers already see them, and says nothing.
        let seen = || async {
            Ok::<_, anyhow::Error>(
                ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?)["voice_members"].clone(),
            )
        };
        let mic = media(
            &host,
            &owner_session,
            lounge,
            json!({"kind": "audio", "track": 1, "codec": "opus", "audio_source": {"kind": "microphone"}}),
        )
        .await?;
        let (at, joined) = presence_after(&owner, &owner_session, at).await?;
        assert_eq!(joined, vec![lounge], "the microphone joining");
        let by_mic = seen().await?;
        assert_eq!(by_mic.as_array().map(Vec::len), Some(1), "{by_mic}");
        ok(owner.call(Some(&owner_session), "account", pulse(Some(lounge))).await?);
        ok(owner.call(Some(&owner_session), "account", pulse(Some(lounge))).await?);
        let (_, after_heartbeat) = presence_after(&owner, &owner_session, at).await?;
        assert!(after_heartbeat.is_empty(), "the heartbeat changed nothing peers see: {after_heartbeat:?}");
        assert_eq!(seen().await?, by_mic);
        mic.close();
        Ok(())
    })
    .await
}

/// A lapsed lease's room is told, and the lease cleared, under sustained
/// write load too: another connection holds the write lock most of the time
/// (much longer than the sweep's own short wait, never as long as a
/// request's) while members keep sending. Expiry is announced from a read,
/// at once; the sweep is skipped until it waits as a request would.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lapsed_leases_are_cleared_under_sustained_write_load() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let lounge = accounts::GENERAL_VOICE;
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "online_members", "client_id": "web", "voice_channel": lounge, "takeover": false}))
            .await?);
        let start = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;
        let (writer_session, _) = new_member(&host, &owner, &owner_session, "Writer").await?;
        let mut clients = Vec::new();
        for _ in 0..3 {
            let client = Client::connect(&host).await?;
            // A connection whose first request fails is not admitted
            // for long: one read first (reads take no lock).
            ok(client
                .call(Some(&writer_session), "account", json!({"op": "whoami"}))
                .await?);
            clients.push(client);
        }
        let db = host.dir.join("noise.sqlite3");
        lapse_now(&host)?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // The lock held 2.5 s of every 2.8: a short wait mostly misses the
        // gap, a request's 3 s wait always finds it.
        let holder = {
            let (stop, db) = (stop.clone(), db.clone());
            std::thread::spawn(move || -> Result<()> {
                let lock = rusqlite::Connection::open(db)?;
                lock.busy_timeout(Duration::from_secs(5))?;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    lock.execute_batch("BEGIN IMMEDIATE")?;
                    std::thread::sleep(Duration::from_millis(2500));
                    lock.execute_batch("COMMIT")?;
                    std::thread::sleep(Duration::from_millis(300));
                }
                Ok(())
            })
        };
        let writers: Vec<_> = clients
            .into_iter()
            .enumerate()
            .map(|(w, client)| {
                let (stop, session) = (stop.clone(), writer_session.clone());
                async move {
                    let mut sent = 0;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let reply = client
                            .call(Some(&session), "history", json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": format!("load-{w}-{sent}"), "body": "load", "upload_ids": []}))
                            .await?;
                        if reply["ok"] == true {
                            sent += 1;
                        } else {
                            assert_eq!(reply["error"], "server_busy", "{reply}");
                        }
                    }
                    client.close();
                    Ok::<_, anyhow::Error>(sent)
                }
            })
            .map(tokio::spawn)
            .collect();
        let started = Instant::now();
        let mut at = start;
        let mut told = Vec::new();
        while told.is_empty() && started.elapsed() < Duration::from_secs(45) {
            let (next, rooms) = presence_after(&owner, &owner_session, at).await?;
            at = next;
            told.extend(rooms);
        }
        let told_after = started.elapsed();
        let reader = rusqlite::Connection::open(&db)?;
        reader.busy_timeout(Duration::from_secs(5))?;
        let stored = || -> Result<i64> {
            Ok(reader.query_row("SELECT count(*) FROM workspace_presence", [], |r| r.get(0))?)
        };
        while stored()? > 0 && started.elapsed() < Duration::from_secs(45) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let cleared = stored()? == 0;
        let cleared_after = started.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        holder.join().expect("lock holder")?;
        let mut sent = 0;
        for writer in writers {
            sent += writer.await??;
        }
        assert_eq!(told, vec![lounge], "the lapsed lease's room, under load ({told_after:?})");
        assert!(told_after < Duration::from_secs(5), "told at expiry, not after the sweep: {told_after:?}");
        assert!(cleared, "the sweep cleared the lease under load ({cleared_after:?})");
        assert!(sent > 0, "the writers got through too");
        let roster = ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(roster["voice_members"], json!([]), "{roster}");
        owner.close();
        host.stop().await?;
        Ok(())
    })
    .await
}

/// Two microphones join a voice room before either member's first
/// heartbeat, and the second member heartbeats first: peers saw the first
/// member, then the second, and still do. Neither heartbeat says anything,
/// and the presence reply keeps the order (join order follows when each
/// member joined, microphone or heartbeat, never which heartbeat came
/// first).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_microphone_joins_keep_their_order_through_heartbeats() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let lounge = accounts::GENERAL_VOICE;
        let owner_id = ok(owner.call(Some(&owner_session), "account", json!({"op": "whoami"})).await?)["member_id"]
            .as_i64()
            .context("member id")?;
        let (second_session, second_id) = new_member(&host, &owner, &owner_session, "Second").await?;
        let second = Client::connect(&host).await?;
        ok(second.call(Some(&second_session), "account", json!({"op": "whoami"})).await?);
        let start = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;
        let mic = |track: u8| json!({"kind": "audio", "track": track, "codec": "opus", "audio_source": {"kind": "microphone"}});
        let first_mic = media(&host, &owner_session, lounge, mic(1)).await?;
        let second_mic = media(&host, &second_session, lounge, mic(2)).await?;
        let seen = || async {
            Ok::<_, anyhow::Error>(
                ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?)["voice_members"].clone(),
            )
        };
        let (at, joined) = presence_after(&owner, &owner_session, start).await?;
        assert_eq!(joined, vec![lounge, lounge], "one event per microphone");
        assert_eq!(seen().await?, json!([owner_id, second_id]));
        let pulse = json!({"op": "online_members", "client_id": "web", "voice_channel": lounge, "takeover": false});
        ok(second.call(Some(&second_session), "account", pulse.clone()).await?);
        let (at, after_second) = presence_after(&owner, &owner_session, at).await?;
        assert!(after_second.is_empty(), "the second member's heartbeat changed nothing peers see: {after_second:?}");
        assert_eq!(seen().await?, json!([owner_id, second_id]), "order after the second member's heartbeat");
        ok(owner.call(Some(&owner_session), "account", pulse.clone()).await?);
        ok(second.call(Some(&second_session), "account", pulse.clone()).await?);
        let (_, after_both) = presence_after(&owner, &owner_session, at).await?;
        assert!(after_both.is_empty(), "nor did the first member's: {after_both:?}");
        assert_eq!(seen().await?, json!([owner_id, second_id]), "order after both heartbeats");
        first_mic.close();
        second_mic.close();
        second.close();
        Ok(())
    })
    .await
}

/// A lapsed lease leaves the roster at expiry even while another connection
/// holds the database's write lock (8 s, longer than any wait of the host's):
/// the presence reply stops listing the member and the room is told, both
/// before the lock is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lapsed_lease_leaves_the_roster_at_expiry_under_a_held_write_lock() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let lounge = accounts::GENERAL_VOICE;
        let (member_session, member_id) = new_member(&host, &owner, &owner_session, "Quiet").await?;
        let member = Client::connect(&host).await?;
        ok(member
            .call(Some(&member_session), "account", json!({"op": "online_members", "client_id": "web", "voice_channel": lounge, "takeover": false}))
            .await?);
        let listed = || async {
            Ok::<_, anyhow::Error>(
                ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?)["voice_members"].clone(),
            )
        };
        assert_eq!(listed().await?, json!([member_id]));
        let start = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;
        // The member's client went quiet 88 s ago: the lease lapses within
        // two seconds, while the lock below is held.
        let db = host.dir.join("noise.sqlite3");
        let lock = rusqlite::Connection::open(&db)?;
        let seen = accounts::presence_clock_ms() - 88_000;
        lock.execute("UPDATE workspace_presence SET seen_at = ?1", [seen])?;
        let expiry = Instant::now() + Duration::from_secs(2);
        let (held_tx, held) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || -> Result<()> {
            lock.execute_batch("BEGIN IMMEDIATE")?;
            held_tx.send(())?;
            std::thread::sleep(Duration::from_secs(8));
            lock.execute_batch("COMMIT")?;
            Ok(())
        });
        held.recv()?;
        let locked_at = Instant::now();
        let mut at = start;
        let mut told = None;
        let mut gone = None;
        while (told.is_none() || gone.is_none()) && locked_at.elapsed() < Duration::from_secs(7) {
            if gone.is_none() && listed().await? == json!([]) {
                gone = Some(Instant::now());
            }
            let (next, rooms) = presence_after(&owner, &owner_session, at).await?;
            at = next;
            if told.is_none() && !rooms.is_empty() {
                assert_eq!(rooms, vec![lounge]);
                told = Some(Instant::now());
            }
        }
        let still_held = locked_at.elapsed() < Duration::from_secs(8);
        holder.join().expect("lock holder")?;
        assert!(still_held, "checked while the lock was held");
        let gone = gone.context("the presence reply kept listing the lapsed member while the lock was held")?;
        let told = told.context("the room was not told while the lock was held")?;
        for (what, when) in [("unlisted", gone), ("told", told)] {
            let late = when.saturating_duration_since(expiry);
            assert!(late < Duration::from_secs(3), "{what} {late:?} after expiry");
        }
        // Nothing more once the sweep clears the row.
        let (at, more) = presence_after(&owner, &owner_session, at).await?;
        assert!(more.is_empty(), "{more:?}");
        tokio::time::sleep(Duration::from_secs(6)).await;
        let (_, after_sweep) = presence_after(&owner, &owner_session, at).await?;
        assert!(after_sweep.is_empty(), "the sweep changed nothing anyone sees: {after_sweep:?}");
        member.close();
        Ok(())
    })
    .await
}

/// Sol's repro 1 (end-to-end): a silent member's lease expires on the boundary
/// and an unrelated heartbeat arrives right after that boundary (before the
/// 1 s expiry tick), deleting the expired row. The room still gets exactly one
/// presence event and the roster empties.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_lease_cleared_by_unrelated_heartbeat_announces_room() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let lounge = accounts::GENERAL_VOICE;
        let (silent_session, silent_id) = new_member(&host, &owner, &owner_session, "Silent").await?;
        let (bystander_session, _) = new_member(&host, &owner, &owner_session, "Bystander").await?;
        let start = presence_after(&owner, &owner_session, 0).await?.0;
        ok(owner
            .call(
                Some(&silent_session),
                "account",
                json!({"op": "online_members", "client_id": "web", "voice_channel": lounge, "takeover": false}),
            )
            .await?);
        let (at, joined) = presence_after(&owner, &owner_session, start).await?;
        assert_eq!(joined, vec![lounge], "silent member joined");
        let roster = ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(roster["voice_members"], json!([silent_id]));

        // Backdate the lease so it has just expired, then immediately send an
        // unrelated heartbeat (no voice room) before the 1 s expiry tick runs.
        let expired = accounts::presence_clock_ms() - 90_000;
        rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?.execute(
            "UPDATE workspace_presence SET seen_at = ?1",
            [expired],
        )?;
        ok(owner
            .call(
                Some(&bystander_session),
                "account",
                json!({"op": "online_members", "client_id": "web", "voice_channel": null, "takeover": false}),
            )
            .await?);
        let remaining: i64 = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?
            .query_row(
                "SELECT count(*) FROM workspace_presence WHERE voice_channel = ?1",
                [lounge],
                |r| r.get(0),
            )?;
        assert_eq!(remaining, 0, "unrelated heartbeat deleted the expired row");

        // Wait up to 2.5 s so either the heartbeat's reconciliation or the 1 s
        // tick has had a chance to announce (and verify no duplicate).
        let started = Instant::now();
        let mut cursor = at;
        let mut events = Vec::new();
        while started.elapsed() < Duration::from_millis(2500) {
            let (next, rooms) = presence_after(&owner, &owner_session, cursor).await?;
            cursor = next;
            events.extend(rooms);
        }
        assert_eq!(
            events,
            vec![lounge],
            "room must be announced once even when an unrelated heartbeat deleted the expired lease"
        );
        let roster = ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(roster["voice_members"], json!([]));
        Ok(())
    })
    .await
}

/// Sol's repro 2 (end-to-end): register A's mic, register B's mic, then B's
/// room heartbeat arrives before A's ([A, B]). Dropping A's mic while both
/// leases stay active must keep [A, B], and returning A's mic must keep [A, B].
/// Only a full leave and rejoin moves A behind B.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mic_drop_and_return_keep_room_roster_order() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let lounge = accounts::GENERAL_VOICE;
        let owner_id = ok(owner.call(Some(&owner_session), "account", json!({"op": "whoami"})).await?)["member_id"]
            .as_i64()
            .context("member id")?;
        let (second_session, second_id) = new_member(&host, &owner, &owner_session, "Second").await?;
        let second = Client::connect(&host).await?;
        ok(second.call(Some(&second_session), "account", json!({"op": "whoami"})).await?);
        let mic = |track: u8| json!({"kind": "audio", "track": track, "codec": "opus", "audio_source": {"kind": "microphone"}});
        let presence = || async {
            Ok::<_, anyhow::Error>(
                ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?),
            )
        };

        let first_mic = media(&host, &owner_session, lounge, mic(1)).await?;
        let second_mic = media(&host, &second_session, lounge, mic(2)).await?;
        assert_eq!(presence().await?["voice_members"], json!([owner_id, second_id]));

        // B's heartbeat arrives before A's.
        let pulse = json!({"op": "online_members", "client_id": "web", "voice_channel": lounge, "takeover": false});
        ok(second.call(Some(&second_session), "account", pulse.clone()).await?);
        ok(owner.call(Some(&owner_session), "account", pulse.clone()).await?);
        assert_eq!(presence().await?["voice_members"], json!([owner_id, second_id]));

        // Drop A's mic while both leases stay active; wait until A's track leaves.
        first_mic.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let p = presence().await?;
            let has_owner_track = p["tracks"]
                .as_array()
                .context("tracks")?
                .iter()
                .any(|t| t["member_id"] == owner_id);
            if !has_owner_track {
                assert_eq!(
                    p["voice_members"],
                    json!([owner_id, second_id]),
                    "dropping A's mic must not reorder [A, B]"
                );
                break;
            }
            ensure!(Instant::now() < deadline, "A's mic track did not drop in time: {p}");
            sleep(Duration::from_millis(50)).await;
        }

        // Re-register A's mic: order stays [A, B].
        let first_mic_back = media(&host, &owner_session, lounge, mic(1)).await?;
        assert_eq!(
            presence().await?["voice_members"],
            json!([owner_id, second_id]),
            "returning A's mic must keep [A, B]"
        );

        // Full leave (drop A's mic and leave room), then rejoin moves A to the end.
        first_mic_back.close();
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "online_members", "client_id": "web", "voice_channel": null, "takeover": false}),
            )
            .await?);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let p = presence().await?;
            if p["voice_members"] == json!([second_id]) {
                break;
            }
            ensure!(Instant::now() < deadline, "A did not leave the roster: {p}");
            sleep(Duration::from_millis(50)).await;
        }
        ok(owner.call(Some(&owner_session), "account", pulse).await?);
        assert_eq!(
            presence().await?["voice_members"],
            json!([second_id, owner_id]),
            "full leave and rejoin moves A to the end"
        );

        second_mic.close();
        second.close();
        Ok(())
    })
    .await
}

/// Sol's round-10 repro (end-to-end): Alpha, then Bravo, join the same voice
/// room without mics. Only Alpha's lease expires, and Alpha's next heartbeat
/// arrives before the 1 s presence scan. The room must reorder to
/// [Bravo, Alpha] and emit one presence event.
///
/// The test holds the scan off from the expiry to the heartbeat instead of
/// racing a ~950 ms window against it (a loaded run lost the race and saw the
/// scan announce the expiry first); the scans after it run as they do in
/// production, and the single event is still the heartbeat's reorder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_lease_renewed_between_scans_reorders_and_announces() -> Result<()> {
    bounded(async {
        let hooks = product::PresenceHooks::default();
        let (_temp, dir, invite) = bootstrap()?;
        let host = Host::start_with_hooks(&dir, None, hooks.clone()).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Host"))
            .await?);
        let lounge = accounts::GENERAL_VOICE;
        let (alpha_session, alpha_id) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        let (bravo_session, bravo_id) = new_member(&host, &owner, &owner_session, "Bravo").await?;
        let pulse = |room: i64| json!({"op": "online_members", "client_id": "web", "voice_channel": room, "takeover": false});

        // Alpha joins, then Bravo joins, both without mics.
        ok(owner.call(Some(&alpha_session), "account", pulse(lounge)).await?);
        ok(owner.call(Some(&bravo_session), "account", pulse(lounge)).await?);
        let roster = ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(roster["voice_members"], json!([alpha_id, bravo_id]));

        // Hold the scans off. The scan loop is sequential: once one scan has
        // been skipped, none is still reading the roster.
        let skipped = hooks.skipped_all_reconciles();
        hooks.set_skip_reconcile(true);
        timeout(WAIT, async {
            while hooks.skipped_all_reconciles() == skipped {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("no 1 s scan ran")?;
        let (at, _) = presence_after(&owner, &owner_session, 0).await?;

        // Expire ONLY Alpha's lease in lounge, then send Alpha's next
        // heartbeat: it lands between two scans, however slow either is.
        let expired_alpha = accounts::presence_clock_ms() - 90_000;
        rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?.execute(
            "UPDATE workspace_presence SET seen_at = ?1
             WHERE token_hash IN (SELECT token_hash FROM sessions WHERE member_id = ?2)",
            rusqlite::params![expired_alpha, alpha_id],
        )?;
        ok(owner.call(Some(&alpha_session), "account", pulse(lounge)).await?);
        hooks.set_skip_reconcile(false);

        let roster = ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(
            roster["voice_members"],
            json!([bravo_id, alpha_id]),
            "expired-and-renewed Alpha must move behind Bravo: {roster}"
        );

        // Wait for the reorder's announcement, then past one more 1 s scan to
        // verify exactly one presence event and no duplicate on the next tick.
        let (mut at, mut events) = (at, Vec::new());
        let announced_by = Instant::now() + WAIT;
        while events.is_empty() {
            ensure!(Instant::now() < announced_by, "the reorder was never announced");
            let (next, rooms) = presence_after(&owner, &owner_session, at).await?;
            at = next;
            events.extend(rooms.into_iter().filter(|&r| r == lounge));
        }
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(1800) {
            let (next, rooms) = presence_after(&owner, &owner_session, at).await?;
            at = next;
            events.extend(rooms.into_iter().filter(|&r| r == lounge));
        }
        assert_eq!(
            events,
            vec![lounge],
            "lounge must emit exactly one presence event on the reorder"
        );
        owner.close();
        host.stop().await
    })
    .await
}

/// Sol's round-10 blocking repro (host-level, deterministic): uses an
/// injectable presence clock and a reconciliation-skip hook so no synthetic
/// rooms or sleeps are needed to widen the scan window.
///
/// 1. Mic-to-lease handoff: Alpha is ahead of Bravo with a live mic and a
///    lease. Pause reconciliation, advance the clock past Alpha's lease expiry
///    (keeping Bravo fresh), renew Alpha's lease while Alpha's mic stays
///    connected, then drop Alpha's mic before reconciliation samples the room.
///    The next presence read must still put Alpha first ([Alpha, Bravo]).
/// 2. Lease-to-mic handoff: Alpha holds a lease ahead of Bravo (no mic). Pause
///    reconciliation, connect Alpha's mic (inheriting the unexpired lease
///    ticket), then drop Alpha's lease before reconciliation samples the room.
///    The next presence read must still put Alpha first ([Alpha, Bravo]).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mic_lease_handoffs_across_scan_gap_preserve_roster_order() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    bounded(async {
        let clock = Arc::new(AtomicI64::new(accounts::presence_clock_ms()));
        let clock_read = clock.clone();
        let hooks = product::PresenceHooks::with_clock(Arc::new(move || {
            clock_read.load(Ordering::Acquire)
        }));
        let (_temp, dir, invite) = bootstrap()?;
        let host = Host::start_with_hooks(&dir, None, hooks.clone()).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        let joined = ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Host"))
            .await?);
        assert_eq!(joined["rank"], "owner");

        let lounge = accounts::GENERAL_VOICE;
        let (alpha_session, alpha_id) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        let (bravo_session, bravo_id) = new_member(&host, &owner, &owner_session, "Bravo").await?;
        let pulse = |room: Option<i64>| {
            json!({"op": "online_members", "client_id": "web", "voice_channel": room, "takeover": false})
        };
        let mic_role = |track: u8| {
            json!({"kind": "audio", "track": track, "codec": "opus", "audio_source": {"kind": "microphone"}})
        };

        // --- Part 1: mic-to-lease handoff (Sol's exact repro) ---
        let mic = media(&host, &alpha_session, lounge, mic_role(1)).await?;
        ok(owner.call(Some(&alpha_session), "account", pulse(Some(lounge))).await?);
        ok(owner.call(Some(&bravo_session), "account", pulse(Some(lounge))).await?);
        let initial = ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(initial["voice_members"], json!([alpha_id, bravo_id]));
        assert_eq!(initial["tracks"].as_array().context("tracks")?.len(), 1);

        // Pause background and post-mutation reconciliation to create a
        // deterministic scan gap across the entire handoff.
        hooks.set_skip_reconcile(true);

        // Advance past half the lease TTL and refresh Bravo so ONLY Alpha's
        // lease expires on the next step.
        clock.fetch_add(45_000, Ordering::AcqRel);
        ok(owner.call(Some(&bravo_session), "account", pulse(Some(lounge))).await?);

        // Cross Alpha's lease expiry while Alpha's mic is still live, then
        // renew Alpha's lease.
        clock.fetch_add(45_001, Ordering::AcqRel);
        let renewed = ok(owner.call(Some(&alpha_session), "account", pulse(Some(lounge))).await?);
        assert_eq!(renewed["superseded"], false);

        // Drop Alpha's mic and wait until LiveRegistration::drop has removed it
        // from `Product::live` and hit the skipped `sync_presence_room` hook,
        // proving ZERO reconciliations sampled the mic+lease overlap.
        let skipped_before = hooks.skipped_room_reconciles();
        mic.close();
        let drop_deadline = Instant::now() + Duration::from_secs(5);
        while hooks.skipped_room_reconciles() == skipped_before {
            ensure!(
                Instant::now() < drop_deadline,
                "mic drop did not reach host LiveRegistration::drop in time"
            );
            sleep(Duration::from_millis(5)).await;
        }

        // Resume reconciliation and read presence: Alpha must stay ahead of Bravo.
        hooks.set_skip_reconcile(false);
        let after_mic_to_lease =
            ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert!(
            after_mic_to_lease["tracks"].as_array().context("tracks")?.is_empty(),
            "Alpha's mic must already be gone before this sample: {after_mic_to_lease}"
        );
        assert_eq!(
            after_mic_to_lease["voice_members"],
            json!([alpha_id, bravo_id]),
            "mic-to-lease handoff across a scan gap must keep Alpha ahead of Bravo: {after_mic_to_lease}"
        );

        // --- Part 2: lease-to-mic handoff (reverse direction) ---
        hooks.set_skip_reconcile(true);
        let mic2 = media(&host, &alpha_session, lounge, mic_role(1)).await?;
        ok(owner.call(Some(&alpha_session), "account", pulse(None)).await?);
        hooks.set_skip_reconcile(false);

        let after_lease_to_mic =
            ok(owner.call(Some(&owner_session), "presence", json!({"channel": lounge})).await?);
        assert_eq!(
            after_lease_to_mic["tracks"].as_array().context("tracks")?.len(),
            1
        );
        assert_eq!(
            after_lease_to_mic["voice_members"],
            json!([alpha_id, bravo_id]),
            "lease-to-mic handoff across a scan gap must keep Alpha ahead of Bravo: {after_lease_to_mic}"
        );

        mic2.close();
        owner.close();
        host.stop().await?;
        Ok(())
    })
    .await
}

/// Blocker 1 host-level regression + reverse invariant:
/// 1. Alpha then Bravo join Lounge without mics. Alpha's lease is set to expire
///    in 650 ms while a second SQLite connection holds `BEGIN IMMEDIATE`.
///    Alpha's renewal arrives before expiry but cannot acquire SQLite's write
///    lock until 1.15 s later (after expiry). Because the host reads the clock
///    AFTER acquiring `BEGIN IMMEDIATE`, Alpha must mint a new ticket and move
///    behind Bravo ([Bravo, Alpha]).
/// 2. Reverse invariant: Bravo's lease is set to expire in 400 ms and Bravo's
///    renewal commits before expiry; subsequent 1 s reconcile ticks past the
///    old expiry must see the committed renewal and emit no expiry event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_delayed_past_expiry_rejoins_at_end_and_committed_renewal_never_expires()
-> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let (alpha, alpha_id) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        let (bravo, bravo_id) = new_member(&host, &owner, &owner_session, "Bravo").await?;
        let room = accounts::GENERAL_VOICE;
        let pulse = |ch: i64| {
            json!({"op": "online_members", "client_id": "web", "voice_channel": ch, "takeover": false})
        };

        ok(owner.call(Some(&alpha), "account", pulse(room)).await?);
        ok(owner.call(Some(&bravo), "account", pulse(room)).await?);
        assert_eq!(
            ok(owner
                .call(Some(&owner_session), "presence", json!({"channel": room}))
                .await?)["voice_members"],
            json!([alpha_id, bravo_id])
        );

        let heartbeat_client = Client::connect(&host).await?;
        let mut db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(2))?;
        let expiry = accounts::presence_clock_ms() + 650;
        db.execute(
            "UPDATE workspace_presence SET seen_at = ?1
             WHERE token_hash IN (SELECT token_hash FROM sessions WHERE member_id = ?2)",
            rusqlite::params![expiry - 90_000, alpha_id],
        )?;
        let read_row = |conn: &rusqlite::Connection, mid: i64| -> rusqlite::Result<(i64, i64)> {
            conn.query_row(
                "SELECT p.seen_at, p.voice_join_seq
                 FROM workspace_presence p JOIN sessions s USING(token_hash)
                 WHERE s.member_id = ?1",
                [mid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        };
        let old = read_row(&db, alpha_id)?;

        // Hold SQLite's write lock across Alpha's expiry while Alpha's renewal waits.
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let alpha_tok = alpha.clone();
        let pulse_task = tokio::spawn(async move {
            let reply = heartbeat_client
                .call(Some(&alpha_tok), "account", pulse(room))
                .await;
            heartbeat_client.close();
            reply
        });
        sleep(Duration::from_millis(1150)).await;
        assert!(
            !pulse_task.is_finished(),
            "renewal must still be waiting on the held SQLite writer"
        );
        assert!(
            accounts::presence_clock_ms() > expiry,
            "clock must have crossed Alpha's lease expiry"
        );
        assert_eq!(read_row(&writer, alpha_id)?, old);
        writer.rollback()?;

        ok(pulse_task.await??);
        let new = read_row(&db, alpha_id)?;
        assert!(
            new.0 > expiry && new.1 > old.1,
            "delayed renewal must stamp post-lock seen_at and a fresh ticket: {old:?} -> {new:?}"
        );
        let roster = ok(owner
            .call(Some(&owner_session), "presence", json!({"channel": room}))
            .await?)["voice_members"]
            .clone();
        assert_eq!(
            roster,
            json!([bravo_id, alpha_id]),
            "renewal whose write waited past expiry must rejoin at the end"
        );

        // Reverse invariant: Bravo renews before expiry and commits; later 1 s
        // reconcile ticks past the old expiry must not announce an expiry.
        let cursor = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;
        // The renewal must commit before the old expiry: a margin a loaded
        // run's one request cannot spend (the ticks are waited out below).
        let bravo_old_expiry = accounts::presence_clock_ms() + 4_000;
        db.execute(
            "UPDATE workspace_presence SET seen_at = ?1
             WHERE token_hash IN (SELECT token_hash FROM sessions WHERE member_id = ?2)",
            rusqlite::params![bravo_old_expiry - 90_000, bravo_id],
        )?;
        ok(owner.call(Some(&bravo), "account", pulse(room)).await?);
        let renewed_at = accounts::presence_clock_ms();
        ensure!(
            renewed_at < bravo_old_expiry,
            "Bravo's renewal took until {renewed_at}, past the old expiry {bravo_old_expiry}: the run is too loaded to test a renewal before expiry"
        );
        // Past the old expiry by more than one 1 s tick.
        sleep(Duration::from_millis((bravo_old_expiry + 1300 - renewed_at).max(0) as u64)).await;
        let (_next, rooms) = presence_after(&owner, &owner_session, cursor).await?;
        assert!(
            rooms.is_empty(),
            "reconcile tick must not announce an expiry for Bravo's committed renewal: {rooms:?}"
        );
        let after = ok(owner
            .call(Some(&owner_session), "presence", json!({"channel": room}))
            .await?)["voice_members"]
            .clone();
        assert_eq!(after, json!([bravo_id, alpha_id]));

        owner.close();
        host.stop().await?;
        Ok(())
    })
    .await
}

/// Blocker 2 host-level regression:
/// Alpha and Bravo are in Lounge, and Alpha's lease expires in 400 ms. Hold a
/// SQLite `BEGIN IMMEDIATE` writer on a second connection and send a heartbeat
/// for an unrelated voice room (Side). Because the blocked Side heartbeat does
/// not hold `presence_gate` while waiting for SQLite, Lounge's 1 s expiry tick
/// emits its presence event and Lounge's roster read answers promptly (well
/// under 300 ms) while the writer is still held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_heartbeat_does_not_stall_unrelated_room_expiry_or_roster_read() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let (alpha, alpha_id) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        let (bravo, bravo_id) = new_member(&host, &owner, &owner_session, "Bravo").await?;
        let lounge = accounts::GENERAL_VOICE;
        let side = ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "create_channel", "name": "Side", "kind": "voice", "private": false}),
            )
            .await?)["channel_id"]
            .as_i64()
            .context("side channel id")?;
        let pulse = |ch: i64| {
            json!({"op": "online_members", "client_id": "web", "voice_channel": ch, "takeover": false})
        };

        ok(owner.call(Some(&alpha), "account", pulse(lounge)).await?);
        ok(owner.call(Some(&bravo), "account", pulse(lounge)).await?);
        assert_eq!(
            ok(owner
                .call(Some(&owner_session), "presence", json!({"channel": lounge}))
                .await?)["voice_members"],
            json!([alpha_id, bravo_id])
        );

        let at = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;
        let heartbeat_client = Client::connect(&host).await?;
        let watch = Client::connect(&host).await?;

        let mut db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute(
            "UPDATE workspace_presence SET seen_at = ?1
             WHERE token_hash IN (SELECT token_hash FROM sessions WHERE member_id = ?2)",
            rusqlite::params![accounts::presence_clock_ms() - 89_600, alpha_id],
        )?;

        // Hold SQLite's write lock and send a heartbeat for Side so it blocks on SQLite.
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let owner_tok = owner_session.clone();
        let pulse_task = tokio::spawn(async move {
            let reply = heartbeat_client
                .call(Some(&owner_tok), "account", pulse(side))
                .await;
            heartbeat_client.close();
            reply
        });
        sleep(Duration::from_millis(1500)).await;
        assert!(
            !pulse_task.is_finished(),
            "Side heartbeat must still be waiting on the held SQLite writer"
        );

        // While the writer is still held, Lounge's expiry event must already
        // have been emitted and Lounge's roster read must answer well under 300 ms.
        let event_started = Instant::now();
        let reply = ok(timeout(
            Duration::from_millis(250),
            owner.call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": at, "timeout_ms": 100}),
            ),
        )
        .await
        .context("events.wait stalled while writer and Side heartbeat were held")??);
        let event_elapsed = event_started.elapsed();
        let got_expiry = reply["events"]
            .as_array()
            .context("events")?
            .iter()
            .any(|e| e["kind"] == "presence" && e["channel_id"] == lounge);
        assert!(
            got_expiry,
            "Lounge expiry event must arrive while SQLite writer and Side heartbeat are held (checked in {event_elapsed:?})"
        );

        let read_started = Instant::now();
        let roster_reply = timeout(
            Duration::from_millis(200),
            watch.call(Some(&owner_session), "presence", json!({"channel": lounge})),
        )
        .await
        .context("Lounge roster read stalled past 200 ms while writer and Side heartbeat were held")??;
        let read_elapsed = read_started.elapsed();
        let roster = ok(roster_reply);
        assert_eq!(
            roster["voice_members"],
            json!([bravo_id]),
            "Lounge roster must exclude expired Alpha while writer is held (answered in {read_elapsed:?})"
        );
        assert!(
            read_elapsed < Duration::from_millis(200),
            "Lounge roster read took {read_elapsed:?}, expected well under 300 ms"
        );

        // Release writer and confirm Side heartbeat finishes cleanly.
        writer.rollback()?;
        ok(pulse_task.await??);
        let after = ok(owner
            .call(Some(&owner_session), "presence", json!({"channel": lounge}))
            .await?);
        assert_eq!(after["voice_members"], json!([bravo_id]));

        watch.close();
        owner.close();
        host.stop().await?;
        Ok(())
    })
    .await
}

/// UX work package 4: read markers live on the host, reach only their
/// member's own sessions (with the new state attached), count unread
/// messages from others and @mentions outside code, and go with access.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_markers_sync_to_own_sessions_and_go_with_access() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let call = |session: String, area: &'static str, body: Value| {
            let host = &host;
            async move {
                let client = Client::connect(host).await?;
                let reply = client.call(Some(&session), area, body).await;
                client.close();
                reply
            }
        };
        let general = accounts::GENERAL_TEXT;
        let secret = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": "secret", "kind": "text", "private": true}))
            .await?)["channel_id"]
            .as_i64()
            .context("channel id")?;
        let role = ok(owner.call(Some(&owner_session), "account", json!({"op": "create_role", "name": "crew"})).await?)["role_id"]
            .as_i64()
            .context("role id")?;
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "set_channel_overrides", "channel_id": secret, "target_type": "role", "target_id": role, "allow": ["view_channels"], "deny": []}))
            .await?);
        let (reader, reader_id) = new_member(&host, &owner, &owner_session, "Reader").await?;
        let (other, _) = new_member(&host, &owner, &owner_session, "Other").await?;
        let (poster, poster_id) = new_member(&host, &owner, &owner_session, "Poster").await?;
        for id in [reader_id, poster_id] {
            ok(owner
                .call(Some(&owner_session), "account", json!({"op": "assign_role", "role_id": role, "member_id": id}))
                .await?);
        }
        let dm = ok(call(other.clone(), "account", json!({"op": "open_dm", "member_id": reader_id})).await?)["channel_id"]
            .as_i64()
            .context("dm id")?;
        let send = |session: &String, channel: i64, id: &str, body: &str| {
            call(
                session.clone(),
                "history",
                json!({"op": "send_message", "channel_id": channel, "client_message_id": id, "body": body}),
            )
        };
        ok(send(&owner_session, general, "g-1", "hello @Reader").await?);
        ok(send(&owner_session, general, "g-2", "not this: `@Reader`").await?);
        let g3_seq = ok(send(&reader, general, "g-3", "my own @Reader message").await?)["message"]["seq"]
            .as_i64()
            .context("g3 seq")?;
        ok(send(&poster, secret, "s-1", "secret @reader").await?);
        ok(send(&other, dm, "d-1", "psst").await?);

        let state_of = |list: &Value, channel: i64| {
            list["read_state"]
                .as_array()
                .and_then(|states| states.iter().find(|s| s["channel_id"] == channel).cloned())
        };
        let list = ok(call(reader.clone(), "account", json!({"op": "list_channels"})).await?);
        let g = state_of(&list, general).context("general state")?;
        assert_eq!((g["unread"].as_i64(), g["mentions"].as_i64()), (Some(2), Some(1)), "{g}");
        assert_eq!(g["latest_seq"], g3_seq);
        let s = state_of(&list, secret).context("secret state")?;
        assert_eq!((s["unread"].as_i64(), s["mentions"].as_i64()), (Some(1), Some(1)));
        let d = state_of(&list, dm).context("dm state")?;
        assert_eq!(d["unread"], 1);
        let others = ok(call(other.clone(), "account", json!({"op": "list_channels"})).await?);
        assert!(state_of(&others, secret).is_none(), "no state for a channel without access");
        assert_eq!(state_of(&others, general).context("general")?["mentions"], 0);
        let owners = ok(owner.call(Some(&owner_session), "account", json!({"op": "list_channels"})).await?);
        assert!(state_of(&owners, dm).is_none(), "no state for another pair's DM");
        denied(
            &call(other.clone(), "history", json!({"op": "mark_read", "channel_id": secret, "seq": 1})).await?,
            "forbidden",
        );
        let asked = ok(call(other.clone(), "history", json!({"op": "read_state", "channel_ids": [secret, general]})).await?);
        assert_eq!(asked["read"].as_array().map(Vec::len), Some(1), "unreadable channels are left out");

        // Two sessions listening: the reader's and another member's.
        let start = ok(call(reader.clone(), "events", json!({"op": "wait", "since": 0, "timeout_ms": 100})).await?)["seq"]
            .as_u64()
            .context("seq")?;
        let (addr, pin) = (host.addr, host.fingerprint());
        // Each collector warms its connection (its first request is slow)
        // and meets the test at `ready` before the window opens.
        let ready = std::sync::Arc::new(tokio::sync::Barrier::new(2 + 1));
        // WP14 item 32: each collector stops once the last message's chat
        // event (g-4, sent after every marker change) reaches it, not after
        // a fixed window; the bus is in commit order, so every earlier event
        // is in hand by then. The bound only stops a broken run.
        let last = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(i64::MAX));
        let collect = |session: String| {
            let (pin, ready, last) = (pin, ready.clone(), last.clone());
            tokio::spawn(async move {
                let client = Client::connect_pinned(addr, pin).await?;
                ok(client.call(Some(&session), "account", json!({"op": "whoami"})).await?);
                ready.wait().await;
                let (mut cursor, mut seen) = (start, Vec::<Value>::new());
                let end = Instant::now() + Duration::from_secs(60);
                let arrived = |seen: &[Value]| {
                    let last = last.load(std::sync::atomic::Ordering::SeqCst);
                    seen.iter().any(|e| {
                        e["kind"] == "chat"
                            && e["channel_id"] == general
                            && e["read"]["latest_seq"].as_i64().is_some_and(|seq| seq >= last)
                    })
                };
                while !arrived(&seen) && Instant::now() < end {
                    let page = ok(client.call(Some(&session), "events", json!({"op": "wait", "since": cursor, "timeout_ms": 300})).await?);
                    cursor = page["seq"].as_u64().context("seq")?;
                    seen.extend(page["events"].as_array().context("events")?.iter().cloned());
                }
                client.close();
                Ok::<_, anyhow::Error>(seen)
            })
        };
        let tasks = [collect(reader.clone()), collect(other.clone())];
        ready.wait().await;
        sleep(Duration::from_millis(150)).await;
        let marked = ok(call(reader.clone(), "history", json!({"op": "mark_read", "channel_id": general, "seq": 99})).await?);
        assert_eq!(marked["moved"], true);
        assert_eq!(marked["read"]["last_read_seq"], g3_seq, "clamped to the newest message");
        assert_eq!((marked["read"]["unread"].as_i64(), marked["read"]["mentions"].as_i64()), (Some(0), Some(0)));
        let again = ok(call(reader.clone(), "history", json!({"op": "mark_read", "channel_id": general, "seq": 1})).await?);
        assert_eq!((again["moved"].as_bool(), again["read"]["last_read_seq"].as_i64()), (Some(false), Some(g3_seq)), "never moves back");
        let set = ok(call(reader.clone(), "history", json!({"op": "set_notifications", "channel_id": secret, "level": "mentions", "mute": {"minutes": 60}})).await?);
        assert_eq!((set["read"]["level"].as_str(), set["read"]["muted"].as_bool()), (Some("mentions"), Some(true)));
        let left = set["read"]["mute_left_ms"].as_i64().context("mute left")?;
        assert!((3_500_000..=3_600_000).contains(&left), "{left}");
        let g4_seq = ok(send(&owner_session, general, "g-4", "more").await?)["message"]["seq"]
            .as_i64()
            .context("g4 seq")?;
        last.store(g4_seq, std::sync::atomic::Ordering::SeqCst);
        let mut seen = Vec::new();
        for task in tasks {
            seen.push(task.await??);
        }
        let reads = |events: &[Value], channel: i64| {
            events
                .iter()
                .filter(|e| e["kind"] == "read" && e["channel_id"] == channel)
                .cloned()
                .collect::<Vec<_>>()
        };
        let mine = reads(&seen[0], general);
        assert_eq!(mine.len(), 1, "one read event for the one move: {:?}", seen[0]);
        // The state rides an event as of its delivery, not of its commit: a
        // page that reaches a loaded collector after g-4 was sent shows that
        // message as unread. Either way the move is in the state, and the
        // unread count is the messages from others past it.
        let moved = &mine[0]["read"];
        assert_eq!(moved["last_read_seq"], g3_seq, "{moved}");
        let behind = if moved["latest_seq"].as_i64() == Some(g3_seq) { 0 } else { 1 };
        assert_eq!(moved["unread"], behind, "{moved}");
        assert_eq!(mine[0]["member_id"], reader_id);
        assert_eq!(reads(&seen[0], secret)[0]["read"]["level"], "mentions");
        let chat = seen[0]
            .iter()
            .rev()
            .find(|e| e["kind"] == "chat" && e["channel_id"] == general)
            .context("chat event")?;
        assert_eq!((chat["read"]["unread"].as_i64(), chat["read"]["latest_seq"].as_i64()), (Some(1), Some(g4_seq)));
        assert!(seen[1].iter().all(|e| e["kind"] != "read"), "another member's markers leaked: {:?}", seen[1]);
        let theirs = seen[1]
            .iter()
            .rev()
            .find(|e| e["kind"] == "chat" && e["channel_id"] == general)
            .context("their chat event")?;
        assert_eq!(theirs["read"]["unread"], 4, "each subscriber gets their own state");

        // Losing the grant drops the marker and the setting: given back, the
        // channel starts again from the baseline.
        let db_path = host.dir.join("noise.sqlite3");
        let rows = |member: i64| -> Result<(i64, i64)> {
            let db = rusqlite::Connection::open(&db_path)?;
            Ok(db.query_row(
                "SELECT (SELECT COUNT(*) FROM history_read_state WHERE member_id = ?1),
                        (SELECT COUNT(*) FROM history_mentions WHERE member_id = ?1)",
                [member],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        };
        let held = ok(call(reader.clone(), "history", json!({"op": "mark_read", "channel_id": secret, "seq": 1})).await?);
        let held = held["read"]["version"].as_i64().context("version")?;
        assert_eq!(rows(reader_id)?, (2, 2));
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "unassign_role", "role_id": role, "member_id": reader_id}))
            .await?);
        assert_eq!(rows(reader_id)?, (1, 1), "the secret marker and mention went");
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "assign_role", "role_id": role, "member_id": reader_id}))
            .await?);
        let back = ok(call(reader.clone(), "history", json!({"op": "read_state", "channel_ids": [secret]})).await?);
        assert_eq!((back["read"][0]["last_read_seq"].as_i64(), back["read"][0]["level"].is_null()), (Some(0), true));
        assert!(
            back["read"][0]["version"].as_i64() > Some(held),
            "a reset state is never older than the dropped one: {back}"
        );
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "kick_member", "member_id": reader_id}))
            .await?);
        assert_eq!(rows(reader_id)?, (0, 0), "removal drops every marker and mention");
        owner.close();
        host.stop().await
    })
    .await
}

/// Round-13 Blocker 1 host-level regression (Sol's exact 4-writer repro):
/// Hold `BEGIN IMMEDIATE` on a second SQLite connection while three
/// `online_members` writes and one `leave_workspace` wait on separate clients.
/// Because WAL-read-only paths use a separate read pool and writers serialize
/// through a single writer slot, Lounge's expiry event, roster read, and
/// microphone admission all succeed while all four writers remain blocked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_waiting_presence_writes_do_not_starve_unrelated_roster_or_mic() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let (a, aid) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        let (b, bid) = new_member(&host, &owner, &owner_session, "Bravo").await?;
        let (c, _) = new_member(&host, &owner, &owner_session, "Charlie").await?;
        let lounge = accounts::GENERAL_VOICE;
        let side = ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "create_channel", "name": "Side", "kind": "voice", "private": false}),
            )
            .await?)["channel_id"]
            .as_i64()
            .context("side channel id")?;
        let pulse = |room: i64| {
            json!({"op": "online_members", "client_id": "web", "voice_channel": room, "takeover": false})
        };
        ok(owner.call(Some(&a), "account", pulse(lounge)).await?);
        ok(owner.call(Some(&b), "account", pulse(lounge)).await?);
        let at = ok(owner
            .call(Some(&owner_session), "events", json!({"op": "wait", "since": 0}))
            .await?)["seq"]
            .as_u64()
            .context("seq")?;

        let mut clients = Vec::new();
        for _ in 0..4 {
            clients.push(Client::connect(&host).await?);
        }
        let watch = Client::connect(&host).await?;
        let mut db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
        db.execute(
            "UPDATE workspace_presence SET seen_at = ?1
             WHERE token_hash IN (SELECT token_hash FROM sessions WHERE member_id = ?2)",
            rusqlite::params![accounts::presence_clock_ms() - 89_600, aid],
        )?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let requests: Vec<_> = clients
            .into_iter()
            .zip([a, owner_session.clone(), c, owner_session.clone()])
            .enumerate()
            .map(|(i, (client, token))| {
                tokio::spawn(async move {
                    let cmd = if i == 3 {
                        json!({"op": "leave_workspace", "client_id": "web"})
                    } else {
                        json!({"op": "online_members", "client_id": "side", "voice_channel": side, "takeover": false})
                    };
                    let reply = client.call(Some(&token), "account", cmd).await;
                    client.close();
                    reply
                })
            })
            .collect();

        sleep(Duration::from_millis(1400)).await;
        assert!(
            requests.iter().all(|t| !t.is_finished()),
            "all four writers must still be waiting on the held SQLite writer"
        );
        let push = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": at, "timeout_ms": 100}),
            )
            .await?);
        assert!(
            push["events"]
                .as_array()
                .context("events")?
                .iter()
                .any(|e| e["kind"] == "presence" && e["channel_id"] == lounge),
            "Lounge expiry event must arrive while four writers wait: {push}"
        );
        let roster = timeout(
            Duration::from_millis(300),
            watch.call(Some(&owner_session), "presence", json!({"channel": lounge})),
        )
        .await
        .context("unrelated roster read timed out")??;
        let (mic, admission) = timeout(
            Duration::from_millis(300),
            join_media(
                &host,
                Some(&b),
                lounge,
                json!({"kind": "audio", "track": 7, "codec": "opus", "audio_source": {"kind": "microphone"}}),
            ),
        )
        .await
        .context("unrelated mic admission timed out")??;
        assert!(
            requests.iter().all(|t| !t.is_finished()),
            "writers must still be blocked while reads succeeded"
        );

        writer.rollback()?;
        for request in requests {
            ok(request.await??);
        }
        let after = ok(watch
            .call(Some(&owner_session), "presence", json!({"channel": lounge}))
            .await?);
        assert_eq!(after["voice_members"], json!([bid]));

        mic.close();
        watch.close();
        owner.close();
        host.stop().await?;
        assert_eq!(
            roster["ok"], true,
            "unrelated roster read rejected while four writers waited: {roster}"
        );
        assert_eq!(roster["result"]["voice_members"], json!([bid]));
        assert_eq!(
            admission["ok"], true,
            "unrelated mic admission rejected while four writers waited: {admission}"
        );
        Ok(())
    })
    .await
}

/// Round-13/14 Blocker 1 stress & back-pressure test:
/// Run N = 68 concurrent writers (exceeding both `READ_DB_SLOTS = 4` and
/// `WRITE_QUEUE_SLOTS = 64`) while an external connection holds
/// `BEGIN IMMEDIATE`. Overflow writers immediately receive `server_busy`,
/// queued writers wait cleanly on the single writer slot, and concurrent WAL
/// reads (`presence`, `whoami`, `list_channels`, `history.sync`) plus mic
/// admission all succeed promptly while the lock is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_waiting_writers_never_starve_reads_and_preserve_backpressure() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let (member_session, member_id) = new_member(&host, &owner, &owner_session, "Member").await?;
        let lounge = accounts::GENERAL_VOICE;
        let general = accounts::GENERAL_TEXT;
        let pulse = |room: i64| {
            json!({"op": "online_members", "client_id": "web", "voice_channel": room, "takeover": false})
        };
        ok(owner.call(Some(&member_session), "account", pulse(lounge)).await?);

        // Pre-admit 68 independent clients so none contend on the 16 pending
        // handshake slots when all 68 submit writes simultaneously.
        let mut writer_clients = Vec::with_capacity(68);
        for _ in 0..68 {
            let client = Client::connect(&host).await?;
            ok(client
                .call(Some(&owner_session), "account", json!({"op": "whoami"}))
                .await?);
            writer_clients.push(client);
        }
        let reader = Client::connect(&host).await?;
        ok(reader
            .call(Some(&owner_session), "account", json!({"op": "whoami"}))
            .await?);
        // The queued writers' wait is bounded by DB_BUSY_WAIT (3 s) from the
        // moment they queue, so the window below spends it on requests only:
        // the microphone's connection is made before it opens.
        let mic_client = Client::connect(&host).await?;

        let mut db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let handles: Vec<_> = writer_clients
            .into_iter()
            .enumerate()
            .map(|(i, client)| {
                let token = owner_session.clone();
                tokio::spawn(async move {
                    let reply = client
                        .call(
                            Some(&token),
                            "history",
                            json!({
                                "op": "send_message",
                                "channel_id": general,
                                "client_message_id": format!("burst-{i}"),
                                "body": format!("burst message {i}"),
                                "upload_ids": []
                            }),
                        )
                        .await;
                    client.close();
                    reply
                })
            })
            .collect();

        // The queue is full once the 4 overflow writers have been answered
        // (they are the last arrivals and are refused at once); the other 64
        // hold the queue's slots until the held writer ends.
        let mut waiting = handles;
        let mut overflow = Vec::new();
        let queued_by = Instant::now() + WAIT;
        while overflow.len() < 4 {
            ensure!(Instant::now() < queued_by, "the 68 writers never filled the queue: {} refused", overflow.len());
            let mut i = 0;
            while i < waiting.len() {
                if waiting[i].is_finished() {
                    overflow.push(waiting.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            sleep(Duration::from_millis(5)).await;
        }
        // Nothing else may answer while the writer is held.
        sleep(Duration::from_millis(100)).await;
        let mut immediate_busy = 0usize;
        for handle in overflow {
            denied(&handle.await??, "server_busy");
            immediate_busy += 1;
        }
        immediate_busy += waiting.iter().filter(|h| h.is_finished()).count();
        assert_eq!(
            immediate_busy, 4,
            "expected 4 overflow writers to hit server_busy back-pressure (got {immediate_busy})"
        );
        assert_eq!(
            waiting.len(),
            64,
            "expected 64 writers queued on the single writer slot"
        );

        // While all 64 writers remain blocked on BEGIN IMMEDIATE, every WAL
        // read path and mic admission must succeed promptly.
        let roster = timeout(
            PROMPT,
            reader.call(Some(&owner_session), "presence", json!({"channel": lounge})),
        )
        .await
        .context("presence read stalled")??;
        assert_eq!(ok(roster)["voice_members"], json!([member_id]));

        let whoami = timeout(
            PROMPT,
            reader.call(Some(&owner_session), "account", json!({"op": "whoami"})),
        )
        .await
        .context("whoami read stalled")??;
        assert_eq!(ok(whoami)["rank"], "owner");

        let channels = timeout(
            PROMPT,
            reader.call(Some(&owner_session), "account", json!({"op": "list_channels"})),
        )
        .await
        .context("list_channels read stalled")??;
        assert!(ok(channels)["channels"].as_array().is_some());

        let synced = timeout(
            PROMPT,
            reader.call(
                Some(&owner_session),
                "history",
                json!({"op": "sync", "channel_id": general}),
            ),
        )
        .await
        .context("history.sync read stalled")??;
        assert_eq!(synced["ok"], true, "history.sync failed: {synced}");

        let admission = timeout(
            PROMPT,
            mic_client.call(
                Some(&member_session),
                "media",
                media_command(
                    lounge,
                    json!({"kind": "audio", "track": 3, "codec": "opus", "audio_source": {"kind": "microphone"}}),
                ),
            ),
        )
        .await
        .context("mic admission stalled")??;
        assert_eq!(admission["ok"], true, "mic admission failed: {admission}");
        assert!(
            waiting.iter().all(|h| !h.is_finished()),
            "queued writers must still be blocked while reads succeeded"
        );

        writer.rollback()?;
        for handle in waiting {
            ok(handle.await??);
        }

        mic_client.close();
        reader.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// Round-13 Blocker 2 host-level regression (Sol's sign-out repro + mic join):
/// Hold `BEGIN IMMEDIATE` on a second SQLite connection and send `sign_out`
/// for a member outside Lounge. Because `Product::change` commits SQLite
/// before taking `changes` and `Request::Presence` does not take `changes`,
/// Lounge's roster read and an unrelated mic join both succeed within 300 ms
/// while `sign_out` waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_signout_does_not_delay_unrelated_roster_or_mic_admission() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let (a, _) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        let (b, bid) = new_member(&host, &owner, &owner_session, "Bravo").await?;
        let lounge = accounts::GENERAL_VOICE;
        ok(owner
            .call(
                Some(&b),
                "account",
                json!({"op": "online_members", "client_id": "web", "voice_channel": lounge, "takeover": false}),
            )
            .await?);
        let signout_client = Client::connect(&host).await?;
        let watch = Client::connect(&host).await?;

        let mut db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let a_token = a.clone();
        let signout = tokio::spawn(async move {
            let reply = signout_client
                .call(Some(&a_token), "account", json!({"op": "sign_out"}))
                .await;
            signout_client.close();
            reply
        });
        sleep(Duration::from_millis(150)).await;
        assert!(!signout.is_finished(), "sign_out must be waiting on BEGIN IMMEDIATE");

        let roster = timeout(
            Duration::from_millis(300),
            watch.call(Some(&owner_session), "presence", json!({"channel": lounge})),
        )
        .await
        .context("unrelated roster blocked behind sign_out's changes lock")??;
        assert_eq!(ok(roster)["voice_members"], json!([bid]));

        let (mic, admission) = timeout(
            Duration::from_millis(300),
            join_media(
                &host,
                Some(&b),
                lounge,
                json!({"kind": "audio", "track": 5, "codec": "opus", "audio_source": {"kind": "microphone"}}),
            ),
        )
        .await
        .context("unrelated mic admission blocked behind sign_out's changes lock")??;
        assert_eq!(admission["ok"], true, "mic admission failed: {admission}");
        assert!(!signout.is_finished());

        writer.rollback()?;
        ok(signout.await??);
        denied(
            &owner
                .call(Some(&a), "account", json!({"op": "whoami"}))
                .await?,
            "unauthenticated",
        );

        mic.close();
        watch.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// Round-13 Blocker 3 host-level regression:
/// 1. An admitted `send_message` waiting on a held writer completes and returns
///    its acknowledgment to the sender when the writer releases within the 2 s
///    shutdown grace period.
/// 2. New requests arriving on an existing connection after authenticated stop
///    immediately receive `server_stopping` without mutating state.
/// 3. An admitted `send_message` still blocked past the 2 s grace period is
///    cancelled atomically (leaving zero message, receipt, or mention rows
///    even when the held writer rolls back afterwards), so a retry with the
///    same `client_message_id` after restart commits cleanly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn graceful_shutdown_drains_admitted_requests_rejects_new_and_cancels_past_grace() -> Result<()> {
    bounded(async {
        // --- Part 1: admitted send completes within grace + new request gets server_stopping ---
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let dir = host.dir.clone();
        let sender = Client::connect(&host).await?;
        let late = Client::connect(&host).await?;
        ok(sender.call(Some(&owner_session), "account", json!({"op": "whoami"})).await?);
        ok(late.call(Some(&owner_session), "account", json!({"op": "whoami"})).await?);

        let mut db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let token = owner_session.clone();
        let mut send = tokio::spawn(async move {
            let reply = sender
                .call(
                    Some(&token),
                    "history",
                    json!({
                        "op": "send_message",
                        "channel_id": accounts::GENERAL_TEXT,
                        "client_message_id": "shutdown-within-grace",
                        "body": "within grace message",
                        "upload_ids": []
                    }),
                )
                .await;
            sender.close();
            reply
        });
        sleep(Duration::from_millis(150)).await;
        assert!(!send.is_finished(), "send must be waiting on BEGIN IMMEDIATE");

        let stopped = product::local_admin(&dir, json!({"op": "stop"})).await?;
        assert_eq!(ok(stopped)["state"], "stopping");

        // New requests on an existing connection after stop must get server_stopping.
        let late_read = late
            .call(Some(&owner_session), "account", json!({"op": "whoami"}))
            .await?;
        denied(&late_read, "server_stopping");
        let late_write = late
            .call(
                Some(&owner_session),
                "history",
                json!({
                    "op": "send_message",
                    "channel_id": accounts::GENERAL_TEXT,
                    "client_message_id": "after-stop-rejected",
                    "body": "must not commit",
                    "upload_ids": []
                }),
            )
            .await?;
        denied(&late_write, "server_stopping");

        // Admitted send must NOT be disconnected while still inside grace.
        let early = timeout(Duration::from_millis(300), &mut send).await;
        assert!(
            early.is_err(),
            "admitted send must not disconnect during the shutdown grace period: {early:?}"
        );

        // Release writer within grace: sender must receive its ok acknowledgment.
        writer.rollback()?;
        let ack = ok(send.await??);
        assert_eq!(ack["message"]["body"], "within grace message");
        timeout(Duration::from_secs(3), host.task)
            .await
            .context("host did not exit after draining")???;
        assert!(!product::host_running(&dir)?);
        let committed: i64 = db.query_row(
            "SELECT count(*) FROM history_messages WHERE client_message_id = 'shutdown-within-grace'",
            [],
            |r| r.get(0),
        )?;
        let rejected: i64 = db.query_row(
            "SELECT count(*) FROM history_messages WHERE client_message_id = 'after-stop-rejected'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(committed, 1);
        assert_eq!(rejected, 0);
        late.close();
        owner.close();

        // --- Part 2: admitted send still running past grace is cancelled with no partial state ---
        let host = Host::start(&dir, None).await?;
        let owner = Client::connect(&host).await?;
        let (alpha_session, _) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        owner.close();
        let sender = Client::connect(&host).await?;
        ok(sender.call(Some(&alpha_session), "account", json!({"op": "whoami"})).await?);

        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let token = alpha_session.clone();
        let send = tokio::spawn(async move {
            let reply = sender
                .call(
                    Some(&token),
                    "history",
                    json!({
                        "op": "send_message",
                        "channel_id": accounts::GENERAL_TEXT,
                        "client_message_id": "shutdown-past-grace",
                        "body": "@Host past grace message",
                        "upload_ids": []
                    }),
                )
                .await;
            sender.close();
            reply
        });
        sleep(Duration::from_millis(150)).await;
        assert!(!send.is_finished());

        let stop_at = Instant::now();
        let stopped = product::local_admin(&dir, json!({"op": "stop"})).await?;
        assert_eq!(ok(stopped)["state"], "stopping");

        // Wait for the grace period to expire and close the connection.
        let send_outcome = timeout(Duration::from_secs(4), send)
            .await
            .context("past-grace send did not terminate")??;
        let disconnect_elapsed = stop_at.elapsed();
        assert!(
            disconnect_elapsed >= Duration::from_millis(1800),
            "connection closed before grace period elapsed ({disconnect_elapsed:?})"
        );
        assert!(
            send_outcome.is_err()
                || send_outcome
                    .as_ref()
                    .is_ok_and(|v| v["ok"] == false),
            "past-grace send must not report success: {send_outcome:?}"
        );

        // Release the external writer AFTER grace expired (and before the 3 s
        // SQLite busy timeout would have fired on its own): the cancelled
        // write must NOT commit and must leave zero partial rows.
        writer.rollback()?;
        timeout(Duration::from_secs(4), host.task)
            .await
            .context("host did not exit after cancelling past-grace write")???;
        assert!(!product::host_running(&dir)?);

        let (msgs, receipts, mentions): (i64, i64, i64) = db.query_row(
            "SELECT
                (SELECT count(*) FROM history_messages WHERE client_message_id = 'shutdown-past-grace'),
                (SELECT count(*) FROM history_receipts WHERE client_message_id = 'shutdown-past-grace'),
                (SELECT count(*) FROM history_mentions)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(
            (msgs, receipts, mentions),
            (0, 0, 0),
            "cancelled past-grace write must leave zero partial state"
        );

        // Restart host and verify safe client retry with the same client_message_id.
        let host = Host::start(&dir, None).await?;
        let retry = Client::connect(&host).await?;
        let retried = ok(retry
            .call(
                Some(&alpha_session),
                "history",
                json!({
                    "op": "send_message",
                    "channel_id": accounts::GENERAL_TEXT,
                    "client_message_id": "shutdown-past-grace",
                    "body": "@Host past grace message",
                    "upload_ids": []
                }),
            )
            .await?);
        assert_eq!(retried["deduplicated"], false);
        assert_eq!(retried["message"]["body"], "@Host past grace message");
        let (msgs, receipts, mentions): (i64, i64, i64) = db.query_row(
            "SELECT
                (SELECT count(*) FROM history_messages WHERE client_message_id = 'shutdown-past-grace'),
                (SELECT count(*) FROM history_receipts WHERE client_message_id = 'shutdown-past-grace'),
                (SELECT count(*) FROM history_mentions)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!((msgs, receipts, mentions), (1, 1, 1));
        retry.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_join_posts_one_join_row_skips_on_retry_or_full_store_and_keeps_unread_zero() -> Result<()> {
    bounded(async {
        let (_temp, dir, owner_invite) = bootstrap()?;
        let host = Host::start(&dir, None).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        let owner_joined = ok(owner
            .call(None, "account", join_command(&owner_invite, &owner_session, "Jamie"))
            .await?);
        let owner_id = owner_joined["member_id"].as_i64().context("owner id")?;

        // Bootstrap join posted one join row with invited_by: null.
        let sync_general = || async {
            let page = ok(owner
                .call(
                    Some(&owner_session),
                    "history",
                    json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT}),
                )
                .await?);
            Ok::<_, anyhow::Error>(
                page["messages"]
                    .as_array()
                    .context("messages")?
                    .iter()
                    .filter(|m| m["kind"] == "join")
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        };
        let rows = sync_general().await?;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["author_id"], owner_id);
        assert_eq!(rows[0]["body"], "joined");
        assert_eq!(rows[0]["event"], json!({"invited_by": null}));

        // Start event cursor before guest joins.
        let cursor = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": 0, "timeout_ms": 100}),
            )
            .await?)["seq"]
            .as_u64()
            .context("cursor")?;

        // First guest join posts one join row with invited_by == owner_id and emits a chat event.
        let inv = create_invite(&owner, &owner_session, Some(5)).await?;
        let guest = Client::connect(&host).await?;
        let guest_secret = random_secret();
        let guest_joined = ok(guest
            .call(None, "account", join_command(&inv, &guest_secret, "Mara"))
            .await?);
        let guest_id = guest_joined["member_id"].as_i64().context("guest id")?;
        assert_eq!(guest_joined["retried"], false);

        let ev = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": cursor, "timeout_ms": 500}),
            )
            .await?);
        let ev_cursor = ev["seq"].as_u64().context("ev cursor")?;
        let ev_list = ev["events"].as_array().context("events")?;
        let chat_ev = ev_list
            .iter()
            .find(|e| e["kind"] == "chat" && e["channel_id"] == accounts::GENERAL_TEXT)
            .context("first join must emit chat event for #general")?;
        assert_eq!(chat_ev["read"]["unread"], 0, "join row must not raise unread: {chat_ev}");
        assert_eq!(chat_ev["read"]["mentions"], 0, "join row must not raise mentions: {chat_ev}");
        assert_eq!(chat_ev["read"]["last_other_seq"], 0, "join row must not bump last_other_seq: {chat_ev}");

        // Retried join (same join_secret) posts NO second row and emits NO chat event.
        let retried = ok(guest
            .call(None, "account", join_command(&inv, &guest_secret, "Mara"))
            .await?);
        assert_eq!(retried["retried"], true);
        let retry_ev = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": ev_cursor, "timeout_ms": 150}),
            )
            .await?);
        assert!(
            retry_ev["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["kind"] != "chat"),
            "retried join must emit no chat event: {retry_ev}"
        );

        let rows = sync_general().await?;
        assert_eq!(rows.len(), 2, "exactly one row per first join: {rows:?}");
        assert_eq!(rows[1]["author_id"], guest_id);
        assert_eq!(rows[1]["body"], "joined");
        assert_eq!(rows[1]["event"], json!({"invited_by": owner_id}));

        // Editing a join row is refused even by its author.
        let join_msg_id = rows[1]["message_id"].as_i64().context("msg id")?;
        denied(
            &guest
                .call(
                    Some(&guest_secret),
                    "history",
                    json!({"op": "edit_message", "channel_id": accounts::GENERAL_TEXT, "message_id": join_msg_id, "body": "changed"}),
                )
                .await?,
            "forbidden",
        );

        // Owner's read_state still shows 0 unread and 0 mentions.
        let rs = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "read_state", "channel_ids": [accounts::GENERAL_TEXT]}),
            )
            .await?);
        assert_eq!(rs["read"][0]["unread"], 0);
        assert_eq!(rs["read"][0]["mentions"], 0);
        assert_eq!(rs["read"][0]["last_other_seq"], 0);

        // When the storage budget is full, a new member's join still succeeds
        // and the join row is skipped.
        let policy = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "get_policy", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        let used = policy["policy"]["used_bytes"].as_u64().context("used_bytes")?;
        product::local_admin(&dir, json!({"op": "set_storage", "max_total_bytes": used})).await?;
        let full_guest = ok(guest
            .call(None, "account", join_command(&inv, &random_secret(), "Jules"))
            .await?);
        assert_eq!(full_guest["retried"], false);
        assert_eq!(full_guest["display_name"], "Jules");
        let rows_after_full = sync_general().await?;
        assert_eq!(rows_after_full.len(), 2, "full store skips join row but keeps the join");

        guest.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// Round-14 Blocker 1a host regression:
/// Pause an `OnlineMembers` heartbeat between SQLite statements (inside its
/// `BEGIN IMMEDIATE` transaction, via the post-lock clock hook) when an
/// authenticated stop arrives. Once the client receives close code 5, releasing
/// the pause must NOT allow the heartbeat to commit afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_cancels_writer_paused_between_statements() -> Result<()> {
    bounded(async {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let (_temp, dir, invite) = bootstrap()?;
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let hooks = product::PresenceHooks::with_clock(Arc::new({
            let armed = armed.clone();
            let entered = entered.clone();
            let release = release.clone();
            move || {
                if armed.swap(false, Ordering::SeqCst) {
                    entered.store(true, Ordering::SeqCst);
                    let start = std::time::Instant::now();
                    while !release.load(Ordering::SeqCst)
                        && start.elapsed() < Duration::from_secs(5)
                    {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                1_000_000
            }
        }));
        hooks.set_skip_reconcile(true);
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &session, "Host"))
            .await?);
        sleep(Duration::from_millis(100)).await;

        armed.store(true, Ordering::SeqCst);
        let send = tokio::spawn(async move {
            let reply = owner
                .call(
                    Some(&session),
                    "account",
                    json!({"op": "online_members", "client_id": "web", "voice_channel": accounts::GENERAL_VOICE, "takeover": false}),
                )
                .await;
            owner.close();
            reply
        });
        timeout(Duration::from_secs(2), async {
            while !entered.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .context("heartbeat did not enter its post-BEGIN clock hook")?;

        assert_eq!(
            ok(product::local_admin(&dir, json!({"op": "stop"})).await?)["state"],
            "stopping"
        );
        let reply = timeout(Duration::from_secs(3), send)
            .await
            .context("client did not receive close code 5 before resuming")??;
        ensure!(
            reply.is_err(),
            "expected connection closed (code 5) before resuming heartbeat, got {reply:?}"
        );

        release.store(true, Ordering::SeqCst);
        timeout(Duration::from_secs(4), host.task)
            .await
            .context("host did not finish shutdown")???;
        assert!(
            !product::host_running(&dir)?,
            "host.lock must be released before serve returns"
        );
        let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        let rows: i64 = db.query_row("SELECT count(*) FROM workspace_presence", [], |r| r.get(0))?;
        assert_eq!(
            rows, 0,
            "cancelled heartbeat must never commit after close code 5 was sent"
        );
        Ok(())
    })
    .await
}

/// Round-14 Blocker 1b host regression:
/// Prove BOTH directions of Commit-vs-Close mutual exclusion using hooks right
/// before COMMIT and right after COMMIT:
/// 1. Phase 3 wins: a `send_message` paused inside `sqlite3_commit_hook` right
///    before COMMIT sees close code 5, and on resume rolls back atomically
///    with zero message or receipt rows persisted.
/// 2. Commit wins: a `send_message` that already passed `sqlite3_commit_hook`
///    before Phase 3 cancelled, paused right after COMMIT before writing its
///    reply, still delivers its `ok` reply to the client BEFORE close code 5.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_before_commit_hook_enforces_commit_vs_close_exclusivity() -> Result<()> {
    bounded(async {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        // --- Direction 1: paused right before COMMIT when Phase 3 cancels ---
        {
            let (_temp, dir, invite) = bootstrap()?;
            let armed = Arc::new(AtomicBool::new(false));
            let entered = Arc::new(AtomicBool::new(false));
            let release = Arc::new(AtomicBool::new(false));
            let hooks = product::PresenceHooks::default().with_before_commit(Arc::new({
                let armed = armed.clone();
                let entered = entered.clone();
                let release = release.clone();
                move || {
                    if armed.swap(false, Ordering::SeqCst) {
                        entered.store(true, Ordering::SeqCst);
                        let start = std::time::Instant::now();
                        while !release.load(Ordering::SeqCst)
                            && start.elapsed() < Duration::from_secs(30)
                        {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
            }));
            let host = Host::start_with_hooks(&dir, None, hooks).await?;
            let owner = Client::connect(&host).await?;
            let session = random_secret();
            ok(owner
                .call(None, "account", join_command(&invite, &session, "Host"))
                .await?);

            armed.store(true, Ordering::SeqCst);
            let send = tokio::spawn(async move {
                let reply = owner
                    .call(
                        Some(&session),
                        "history",
                        json!({
                            "op": "send_message",
                            "channel_id": accounts::GENERAL_TEXT,
                            "client_message_id": "before-commit-cancel",
                            "body": "must roll back on phase 3",
                            "upload_ids": []
                        }),
                    )
                    .await;
                owner.close();
                reply
            });
            timeout(WAIT, async {
                while !entered.load(Ordering::SeqCst) {
                    sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .context("send_message did not reach before_commit hook")?;

            assert_eq!(
                ok(product::local_admin(&dir, json!({"op": "stop"})).await?)["state"],
                "stopping"
            );
            let reply = timeout(WAIT, send)
                .await
                .context("client did not receive close code 5 before resuming")??;
            ensure!(reply.is_err(), "expected close code 5, got {reply:?}");

            release.store(true, Ordering::SeqCst);
            timeout(WAIT, host.task)
                .await
                .context("host did not finish shutdown")???;
            assert!(!product::host_running(&dir)?);
            let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            let (msgs, receipts): (i64, i64) = db.query_row(
                "SELECT
                    (SELECT count(*) FROM history_messages WHERE client_message_id = 'before-commit-cancel'),
                    (SELECT count(*) FROM history_receipts WHERE client_message_id = 'before-commit-cancel')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(
                (msgs, receipts),
                (0, 0),
                "write paused right before COMMIT must roll back once Phase 3 closes connections"
            );
        }

        // --- Direction 2: committed BEFORE Phase 3 cancels -> reply delivered before close ---
        {
            let (_temp, dir, invite) = bootstrap()?;
            let armed = Arc::new(AtomicBool::new(false));
            let entered = Arc::new(AtomicBool::new(false));
            let release = Arc::new(AtomicBool::new(false));
            let hooks = product::PresenceHooks::default().with_after_commit(Arc::new({
                let armed = armed.clone();
                let entered = entered.clone();
                let release = release.clone();
                move || {
                    if armed.swap(false, Ordering::SeqCst) {
                        entered.store(true, Ordering::SeqCst);
                        let start = std::time::Instant::now();
                        while !release.load(Ordering::SeqCst)
                            && start.elapsed() < Duration::from_secs(30)
                        {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
            }));
            let host = Host::start_with_hooks(&dir, None, hooks).await?;
            let owner = Client::connect(&host).await?;
            let session = random_secret();
            ok(owner
                .call(None, "account", join_command(&invite, &session, "Host"))
                .await?);

            armed.store(true, Ordering::SeqCst);
            let send = tokio::spawn(async move {
                let reply = owner
                    .call(
                        Some(&session),
                        "history",
                        json!({
                            "op": "send_message",
                            "channel_id": accounts::GENERAL_TEXT,
                            "client_message_id": "committed-must-deliver",
                            "body": "already committed before phase 3",
                            "upload_ids": []
                        }),
                    )
                    .await;
                let close = timeout(WAIT, owner.conn.closed()).await;
                owner.close();
                (reply, close)
            });
            timeout(WAIT, async {
                while !entered.load(Ordering::SeqCst) {
                    sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .context("send_message did not reach after_commit hook")?;

            let stop_started = Instant::now();
            assert_eq!(
                ok(product::local_admin(&dir, json!({"op": "stop"})).await?)["state"],
                "stopping"
            );
            // Hold past the 2 s SHUTDOWN_GRACE so Phase 3a flips `cancelled = true`
            // and enters `wait_flushed()`, then release within SHUTDOWN_REPLY_FLUSH (500 ms).
            // The grace runs from when the host wakes for the stop, not from
            // when this test hears the reply: 2250 ms puts the release in the
            // middle of that window, 250 ms from either edge, so a loaded
            // host or test that wakes late still lands inside it.
            sleep(Duration::from_millis(2250)).await;
            release.store(true, Ordering::SeqCst);

            let (reply, close) = timeout(WAIT, send)
                .await
                .context("committed send did not complete")??;
            let ack = ok(reply.context("committed write must deliver reply before close code 5")?);
            assert_eq!(ack["message"]["body"], "already committed before phase 3");
            assert!(
                matches!(
                    close,
                    Ok(ConnectionError::ApplicationClosed(ref e)) if e.error_code == 5u8.into()
                ),
                "expected close code 5 after committed reply flushed (elapsed {:?}): {close:?}",
                stop_started.elapsed()
            );
            timeout(WAIT, host.task)
                .await
                .context("host did not exit")???;
            assert!(!product::host_running(&dir)?);
            let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            let msgs: i64 = db.query_row(
                "SELECT count(*) FROM history_messages WHERE client_message_id = 'committed-must-deliver'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(msgs, 1);
        }
        Ok(())
    })
    .await
}

/// Round-14 Blocker 2a host regression:
/// When `presence_sweep` is running in patient mode on `writer_slot` while an
/// external writer holds SQLite's write lock and shutdown arrives, `serve` must
/// cancel and drain the sweep BEFORE returning and releasing `host.lock`, so
/// rolling back the external writer afterwards observes zero late commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_drains_patient_sweep_and_never_commits_after_serve_returns() -> Result<()> {
    bounded(async {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let (_temp, dir, invite) = bootstrap()?;
        let calls = Arc::new(AtomicUsize::new(0));
        let hooks = product::PresenceHooks::with_clock(Arc::new({
            let calls = calls.clone();
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
                1_000_000
            }
        }));
        hooks.set_skip_reconcile(true);
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &session, "Host"))
            .await?);
        ok(owner
            .call(
                Some(&session),
                "account",
                json!({"op": "online_members", "client_id": "web", "voice_channel": accounts::GENERAL_VOICE, "takeover": false}),
            )
            .await?);
        sleep(Duration::from_millis(100)).await;

        let mut db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute("UPDATE workspace_presence SET seen_at = 0", [])?;
        db.execute("UPDATE active_member_clients SET updated_at = 0", [])?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let initial_calls = calls.load(Ordering::SeqCst);
        // 3 impatient skips (0, 5 s, 10 s) + 4th tick enters patient mode (~15 s).
        timeout(Duration::from_secs(22), async {
            while calls.load(Ordering::SeqCst) < initial_calls + 4 {
                sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .context("patient sweep did not start")?;

        assert_eq!(
            ok(product::local_admin(&dir, json!({"op": "stop"})).await?)["state"],
            "stopping"
        );
        timeout(Duration::from_secs(3), host.task)
            .await
            .context("host did not finish shutdown with patient sweep active")???;
        let locked_at_return = product::host_running(&dir)?;
        let count = |db: &rusqlite::Connection| -> rusqlite::Result<i64> {
            db.query_row("SELECT count(*) FROM workspace_presence", [], |r| r.get(0))
        };
        let rows_at_return = count(&writer)?;
        writer.rollback()?;
        let committed_late = timeout(Duration::from_millis(500), async {
            while count(&db).unwrap() == rows_at_return {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        owner.close();
        assert!(
            !locked_at_return,
            "host.lock must be released before serve returns"
        );
        assert!(
            !committed_late,
            "patient sweep must never commit after serve returns"
        );
        Ok(())
    })
    .await
}

/// Round-14 Blocker 2b host regression:
/// A recently published video track spawns `announce_live` (which waits 1.5 s
/// for `LIVE_SETTLE`). When shutdown arrives before `LIVE_SETTLE` elapses,
/// `announce_live` must be cancelled and joined inside `serve`, releasing
/// `host.lock` immediately when `serve` returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_releases_host_lock_with_recent_video_announce_pending() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, token) = owned_host(None).await?;
        let dir = host.dir.clone();
        let video = media(
            &host,
            &token,
            accounts::GENERAL_VOICE,
            json!({"kind": "video", "track": 8}),
        )
        .await?;
        assert_eq!(
            ok(product::local_admin(&dir, json!({"op": "stop"})).await?)["state"],
            "stopping"
        );
        timeout(Duration::from_secs(3), host.task)
            .await
            .context("host did not exit")???;
        let locked = product::host_running(&dir)?;
        video.close();
        owner.close();
        assert!(
            !locked,
            "stopped host must release host.lock before serve returns (announce_live leaked lock)"
        );
        Ok(())
    })
    .await
}

/// Round-14 Audit item 2 host regression:
/// With `Product::changes` acquired after SQLite commit, verify that
/// revocation (`sign_out` and `kick_member`) is strictly linearizable
/// against concurrent microphone admission:
/// 1. A mic admitted while revocation waits on a held SQLite writer is closed
///    with close code 4 BEFORE the revocation reply is acknowledged.
/// 2. A mic racing in the window between SQLite commit and acquiring `changes`
///    (pinned via `with_before_changes_lock`) is denied on its WAL read.
/// 3. After revocation is acknowledged, the revoked member holds no media,
///    cannot gain any new media, and is absent from `presence`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revocation_is_linearizable_against_mic_admission_with_held_writer_and_post_commit_hook() -> Result<()> {
    bounded(async {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let (_temp, dir, invite) = bootstrap()?;
        let armed = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let hooks = product::PresenceHooks::default().with_before_changes_lock(Arc::new({
            let armed = armed.clone();
            let paused = paused.clone();
            let release = release.clone();
            move || {
                if armed.swap(false, Ordering::SeqCst) {
                    paused.store(true, Ordering::SeqCst);
                    let start = std::time::Instant::now();
                    // Only keeps a broken run from hanging; a loaded run
                    // reaches `release` long before.
                    while !release.load(Ordering::SeqCst)
                        && start.elapsed() < Duration::from_secs(30)
                    {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }));
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Host"))
            .await?);
        let (a_session, _) = new_member(&host, &owner, &owner_session, "Alpha").await?;
        let (b_session, b_id) = new_member(&host, &owner, &owner_session, "Bravo").await?;
        let lounge = accounts::GENERAL_VOICE;
        // The held writer spends the revoking request's DB_BUSY_WAIT (3 s):
        // every connection the window needs is made before it opens, so a
        // loaded run spends the window on requests, not on handshakes.
        let mic_role = |track: u32| {
            media_command(
                lounge,
                json!({"kind": "audio", "track": track, "codec": "opus", "audio_source": {"kind": "microphone"}}),
            )
        };
        let (mic_before, mic_during) = (Client::connect(&host).await?, Client::connect(&host).await?);

        // --- Case 1: sign_out raced against mic admission (held writer + post-commit hook) ---
        let signout_client = Client::connect(&host).await?;
        ok(signout_client
            .call(Some(&a_session), "account", json!({"op": "whoami"}))
            .await?);
        let mut db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        armed.store(true, Ordering::SeqCst);
        let a_tok = a_session.clone();
        let mut signout = tokio::spawn(async move {
            let r = signout_client
                .call(Some(&a_tok), "account", json!({"op": "sign_out"}))
                .await;
            signout_client.close();
            r
        });
        sleep(Duration::from_millis(120)).await;
        assert!(!signout.is_finished());

        // Mic admitted while sign_out waits on BEGIN IMMEDIATE succeeds pre-commit.
        assert_eq!(
            ok(mic_before.call(Some(&a_session), "media", mic_role(1)).await?)["channel"],
            lounge
        );

        // Release SQLite writer -> sign_out commits and pauses in `before_changes_lock`!
        writer.rollback()?;
        timeout(WAIT, async {
            while !paused.load(Ordering::SeqCst) && !signout.is_finished() {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .context("sign_out did not reach before_changes_lock hook")?;
        ensure!(
            paused.load(Ordering::SeqCst),
            "sign_out ended before the before_changes_lock hook: {:?}",
            (&mut signout).await
        );
        assert!(!signout.is_finished());

        // Race a second mic admission right between SQLite commit and `changes`:
        // WAL read MUST observe the committed sign_out and deny admission.
        let reply_during = mic_during.call(Some(&a_session), "media", mic_role(2)).await?;
        denied(&reply_during, "unauthenticated");
        mic_during.close();

        // Let sign_out acquire `changes`, close pre-commit media, and acknowledge.
        release.store(true, Ordering::SeqCst);
        ok(timeout(WAIT, signout).await???);

        // Pre-commit mic MUST already be closed with ACCESS_ENDED (code 4).
        let close = timeout(WAIT, mic_before.conn.closed())
            .await
            .context("pre-commit mic stayed open after sign_out ack")?;
        assert!(
            matches!(close, ConnectionError::ApplicationClosed(ref e) if e.error_code == VarInt::from_u32(ACCESS_ENDED)),
            "expected close code {ACCESS_ENDED}, got {close:?}"
        );
        mic_before.close();

        // Post-ack mic admission MUST fail, and presence MUST be empty.
        let (mic_after, reply_after) = join_media(
            &host,
            Some(&a_session),
            lounge,
            json!({"kind": "audio", "track": 3, "codec": "opus", "audio_source": {"kind": "microphone"}}),
        )
        .await?;
        denied(&reply_after, "unauthenticated");
        mic_after.close();
        let pres = ok(owner
            .call(Some(&owner_session), "presence", json!({"channel": lounge}))
            .await?);
        assert_eq!(pres["voice_members"], json!([]));
        assert_eq!(pres["tracks"], json!([]));

        // --- Case 2: kick_member raced against mic admission (held writer + post-commit hook) ---
        paused.store(false, Ordering::SeqCst);
        release.store(false, Ordering::SeqCst);
        let (mic_b_before, mic_b_during) = (Client::connect(&host).await?, Client::connect(&host).await?);
        let remover = Client::connect(&host).await?;
        ok(remover
            .call(Some(&owner_session), "account", json!({"op": "whoami"}))
            .await?);
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        armed.store(true, Ordering::SeqCst);
        let o_tok = owner_session.clone();
        let mut remove = tokio::spawn(async move {
            let r = remover
                .call(
                    Some(&o_tok),
                    "account",
                    json!({"op": "kick_member", "member_id": b_id}),
                )
                .await;
            remover.close();
            r
        });
        sleep(Duration::from_millis(120)).await;
        assert!(!remove.is_finished());

        assert_eq!(
            ok(mic_b_before.call(Some(&b_session), "media", mic_role(4)).await?)["channel"],
            lounge
        );

        writer.rollback()?;
        timeout(WAIT, async {
            while !paused.load(Ordering::SeqCst) && !remove.is_finished() {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .context("kick_member did not reach before_changes_lock hook")?;
        ensure!(
            paused.load(Ordering::SeqCst),
            "kick_member ended before the before_changes_lock hook: {:?}",
            (&mut remove).await
        );

        let reply_b_during = mic_b_during.call(Some(&b_session), "media", mic_role(5)).await?;
        denied(&reply_b_during, "member_removed");
        mic_b_during.close();

        release.store(true, Ordering::SeqCst);
        ok(timeout(WAIT, remove).await???);

        let close_b = timeout(WAIT, mic_b_before.conn.closed())
            .await
            .context("pre-commit mic stayed open after kick_member ack")?;
        assert!(
            matches!(close_b, ConnectionError::ApplicationClosed(ref e) if e.error_code == VarInt::from_u32(ACCESS_ENDED)),
            "expected close code {ACCESS_ENDED}, got {close_b:?}"
        );
        mic_b_before.close();

        let pres = ok(owner
            .call(Some(&owner_session), "presence", json!({"channel": lounge}))
            .await?);
        assert_eq!(pres["voice_members"], json!([]));
        assert_eq!(pres["tracks"], json!([]));

        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_invite_counts_live_presence_and_public_original_video_streams() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    bounded(async {
        let (_temp, dir, owner_invite) = bootstrap()?;
        let clock = Arc::new(AtomicI64::new(accounts::presence_clock_ms()));
        let hooks = {
            let clock = clock.clone();
            product::PresenceHooks::with_clock(Arc::new(move || clock.load(Ordering::Acquire)))
        };
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        let owner_id = ok(owner
            .call(None, "account", join_command(&owner_invite, &owner_session, "Jamie"))
            .await?)["member_id"]
            .as_i64()
            .context("owner id")?;
        let inv = create_invite(&owner, &owner_session, Some(5)).await?;
        let (guest_session, _) = new_member(&host, &owner, &owner_session, "Mara").await?;

        // Create a private voice room and grant owner access to it.
        let private_room = ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "create_channel", "name": "backstage", "kind": "voice", "private": true}),
            )
            .await?)["channel_id"]
            .as_i64()
            .context("private room")?;
        let role_id = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_role", "name": "crew"}))
            .await?)["role_id"]
            .as_i64()
            .context("role id")?;
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "set_channel_overrides", "channel_id": private_room, "target_type": "role", "target_id": role_id, "allow": ["view_channels"], "deny": []}),
            )
            .await?);
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "assign_role", "role_id": role_id, "member_id": owner_id}),
            )
            .await?);

        let preview = || async {
            let probe = Client::connect(&host).await?;
            let out = ok(probe
                .call(None, "account", json!({"op": "preview_invite", "invite": inv}))
                .await?);
            probe.close();
            Ok::<_, anyhow::Error>(out)
        };

        // Initially: 0 online, 2 members, 0 live_streams.
        let p0 = preview().await?;
        assert_eq!(p0["counts"], json!({"online": 0, "members": 2, "live_streams": 0}));

        // Presence lease: two clients of owner count once; guest makes 2.
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "online_members", "client_id": "owner-a", "voice_channel": null}),
            )
            .await?);
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "online_members", "client_id": "owner-b", "voice_channel": accounts::GENERAL_VOICE}),
            )
            .await?);
        assert_eq!(preview().await?["counts"]["online"], 1);
        ok(owner
            .call(
                Some(&guest_session),
                "account",
                json!({"op": "online_members", "client_id": "mara-a", "voice_channel": null}),
            )
            .await?);
        assert_eq!(preview().await?["counts"]["online"], 2);

        // Advance presence clock past 90 s TTL: leases expire, online drops to 0.
        clock.fetch_add(95_000, Ordering::AcqRel);
        assert_eq!(preview().await?["counts"]["online"], 0);

        // Live streams:
        // 1. Audio publication in public voice room does NOT count.
        let mic = media(
            &host,
            &owner_session,
            accounts::GENERAL_VOICE,
            json!({"kind": "audio", "track": 1, "codec": "opus", "audio_source": {"kind": "microphone"}}),
        )
        .await?;
        assert_eq!(preview().await?["counts"]["live_streams"], 0);

        // 2. Original video publication in public voice room counts (1).
        let format = json!({"width": 640, "height": 360, "fps": 30, "color": "sdr"});
        let (pub_video, pub_reply) = join_media(
            &host,
            Some(&owner_session),
            accounts::GENERAL_VOICE,
            json!({"kind": "video", "track": 21, "codec": "av1", "format": format}),
        )
        .await?;
        let orig_gen = ok(pub_reply)["format_generation"]
            .as_u64()
            .context("format_generation")?;
        assert_eq!(preview().await?["counts"]["live_streams"], 1);

        // 3. A host rendition of that video (worker on the local admin socket) is EXCLUDED.
        let admin_port: u16 = std::fs::read_to_string(dir.join("admin.port"))?.trim().parse()?;
        let admin_addr: SocketAddr = format!("127.0.0.1:{admin_port}").parse()?;
        let worker_client = Client::connect_pinned(admin_addr, host.fingerprint()).await?;
        let worker_reply = worker_client
            .call(
                Some(&owner_session),
                "media",
                json!({
                    "channel": accounts::GENERAL_VOICE,
                    "role": {
                        "kind": "video",
                        "track": 22,
                        "codec": "av1",
                        "format": {"width": 320, "height": 180, "fps": 15, "color": "sdr"}
                    },
                    "worker": {
                        "operator": operator_key(&dir),
                        "source": 21,
                        "generation": orig_gen,
                        "input_size": [640, 360]
                    }
                }),
            )
            .await?;
        assert_eq!(ok(worker_reply)["channel"], accounts::GENERAL_VOICE);
        assert_eq!(
            preview().await?["counts"]["live_streams"],
            1,
            "rendition tracks must be excluded from live_streams"
        );

        // 4. An original video publication in a private voice room is EXCLUDED.
        // Use a separate publisher. The owner is already sharing in public
        // and a single account cannot broadcast across rooms.
        let (private_session, private_id) = new_member(&host, &owner, &owner_session, "Ari").await?;
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "assign_role", "role_id": role_id, "member_id": private_id}),
            )
            .await?);
        let priv_video = media(
            &host,
            &private_session,
            private_room,
            json!({"kind": "video", "track": 25, "codec": "av1", "format": format}),
        )
        .await?;
        assert_eq!(
            preview().await?["counts"]["live_streams"],
            1,
            "private voice room streams must be excluded from live_streams"
        );

        // 5. A second original video in the public voice room brings the count to 2.
        let pub_video2 = media(
            &host,
            &guest_session,
            accounts::GENERAL_VOICE,
            json!({"kind": "video", "track": 23, "codec": "av1", "format": format}),
        )
        .await?;
        assert_eq!(preview().await?["counts"]["live_streams"], 2);

        // Closing the public streams brings live_streams back to 0 (even while
        // the private stream is still up). Wait for the room's presence to drop
        // the video tracks before taking the final preview so the test stays
        // within the preview burst budget.
        pub_video2.close();
        worker_client.close();
        pub_video.close();
        let deadline = Instant::now() + WAIT;
        loop {
            let pres = ok(owner
                .call(
                    Some(&owner_session),
                    "presence",
                    json!({"channel": accounts::GENERAL_VOICE}),
                )
                .await?);
            let has_video = pres["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["kind"] == "video");
            if !has_video {
                break;
            }
            ensure!(Instant::now() < deadline, "video tracks did not close");
            sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(preview().await?["counts"]["live_streams"], 0);

        priv_video.close();
        mic.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// Round-14 Audit item 3 host regression:
/// Verify that even with an aggressive sweep cadence (`sweep_interval = 15 ms`),
/// the patient sweep bypassing `write_queue` cannot starve interactive writers
/// indefinitely and obeys its `SWEEP_SKIPS` (= 3) cooldown bound (at most 1
/// patient attempt per 4 sweep ticks) while still clearing lapsed leases.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn patient_sweep_bounded_and_cannot_starve_interactive_writers() -> Result<()> {
    bounded(async {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let (_temp, dir, invite) = bootstrap()?;
        let hooks = product::PresenceHooks::default().with_sweep_interval(Duration::from_millis(15));
        let host = Host::start_with_hooks(&dir, None, hooks.clone()).await?;
        let owner = Client::connect(&host).await?;
        let session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &session, "Host"))
            .await?);
        ok(owner
            .call(
                Some(&session),
                "account",
                json!({"op": "online_members", "client_id": "web", "voice_channel": accounts::GENERAL_VOICE, "takeover": false}),
            )
            .await?);

        // Make the lease expired so every sweep actually attempts BEGIN IMMEDIATE.
        let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute("UPDATE workspace_presence SET seen_at = 0", [])?;

        let stop = Arc::new(AtomicBool::new(false));
        let mut writers = Vec::new();
        for w in 0..4 {
            let client = Client::connect(&host).await?;
            ok(client
                .call(Some(&session), "account", json!({"op": "whoami"}))
                .await?);
            let token = session.clone();
            let stop = stop.clone();
            writers.push(tokio::spawn(async move {
                let mut sent = 0usize;
                let mut busy = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let reply = client
                        .call(
                            Some(&token),
                            "history",
                            json!({
                                "op": "send_message",
                                "channel_id": accounts::GENERAL_TEXT,
                                "client_message_id": format!("sweep-bound-{w}-{sent}"),
                                "body": "interactive writer under rapid sweep",
                                "upload_ids": []
                            }),
                        )
                        .await?;
                    if reply["ok"] == true {
                        sent += 1;
                    } else if reply["error"] == "server_busy" {
                        busy += 1;
                    } else {
                        anyhow::bail!("unexpected interactive write failure: {reply}");
                    }
                }
                client.close();
                Ok::<_, anyhow::Error>((sent, busy))
            }));
        }

        // Run under sustained interactive write traffic for 800 ms.
        sleep(Duration::from_millis(800)).await;
        stop.store(true, Ordering::Relaxed);
        let mut total_sent = 0usize;
        let mut total_busy = 0usize;
        for w in writers {
            let (sent, busy) = w.await??;
            assert!(sent > 0, "interactive writer starved under rapid sweep");
            total_sent += sent;
            total_busy += busy;
        }

        let patient = hooks.patient_sweep_attempts();
        let impatient = hooks.impatient_sweep_attempts();
        // Patient mode requires SWEEP_SKIPS (= 3) consecutive busy skips and
        // resets after every patient attempt, so patient <= impatient / 3 + 1.
        assert!(
            patient <= impatient / 3 + 1,
            "patient sweep exceeded SWEEP_SKIPS cooldown bound: patient={patient}, impatient={impatient}"
        );
        assert!(
            total_sent >= 40 && total_busy == 0,
            "interactive writers degraded under rapid sweep: sent={total_sent}, busy={total_busy}"
        );
        let remaining: i64 =
            db.query_row("SELECT count(*) FROM workspace_presence", [], |r| r.get(0))?;
        assert_eq!(remaining, 0, "lapsed lease should be cleared cleanly");

        owner.close();
        host.stop().await
    })
    .await
}

/// Round-14 Audit item 4 throughput & concurrency regression:
/// 50 concurrent clients each send 20 messages (= 1,000 messages total) at
/// normal load. All 1,000 must succeed with zero `server_busy` within a tight
/// wall-clock bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_fifty_clients_twenty_messages_each_without_server_busy() -> Result<()> {
    bounded(async {
        const CLIENTS: usize = 50;
        const MESSAGES_PER_CLIENT: usize = 20;
        let (_temp, host, owner, token) = owned_host(None).await?;

        // Admit all 50 clients in small handshake waves (pending handshake cap
        // is 16; admitted persistent connection cap is 128).
        let mut clients = Vec::with_capacity(CLIENTS);
        for _ in 0..CLIENTS {
            let c = Client::connect(&host).await?;
            ok(c.call(Some(&token), "account", json!({"op": "whoami"})).await?);
            clients.push(c);
        }

        // The bound below is the machine's own pace: 20 sends of one client
        // alone, now, price the same write under the load this run is in.
        let alone = Instant::now();
        for j in 0..20 {
            let reply = clients[0]
                .call(
                    Some(&token),
                    "history",
                    json!({
                        "op": "send_message",
                        "channel_id": accounts::GENERAL_TEXT,
                        "client_message_id": format!("alone-{j}"),
                        "body": format!("alone {j}"),
                        "upload_ids": []
                    }),
                )
                .await?;
            ensure!(reply["ok"] == true, "send {j} failed alone: {reply}");
        }
        let one_send = alone.elapsed() / 20;

        let wall = Instant::now();
        let mut tasks = tokio::task::JoinSet::new();
        for (i, c) in clients.into_iter().enumerate() {
            let token = token.clone();
            tasks.spawn(async move {
                let mut latencies = Vec::with_capacity(MESSAGES_PER_CLIENT);
                for j in 0..MESSAGES_PER_CLIENT {
                    let t = Instant::now();
                    let reply = c
                        .call(
                            Some(&token),
                            "history",
                            json!({
                                "op": "send_message",
                                "channel_id": accounts::GENERAL_TEXT,
                                "client_message_id": format!("c50-{i}-{j}"),
                                "body": format!("client {i} msg {j}"),
                                "upload_ids": []
                            }),
                        )
                        .await?;
                    ensure!(
                        reply["ok"] == true,
                        "client {i} msg {j} failed under normal load: {reply}"
                    );
                    latencies.push(t.elapsed());
                }
                c.close();
                Ok::<_, anyhow::Error>(latencies)
            });
        }

        let mut samples = Vec::with_capacity(CLIENTS * MESSAGES_PER_CLIENT);
        while let Some(done) = tasks.join_next().await {
            samples.extend(done??);
        }
        let elapsed = wall.elapsed();
        samples.sort();
        let total = samples.len();
        assert_eq!(total, CLIENTS * MESSAGES_PER_CLIENT);
        let p50 = samples[total / 2];
        let p95 = samples[(total * 95) / 100];
        let max = samples[total - 1];
        let rate = total as f64 / elapsed.as_secs_f64();
        println!(
            "throughput_50x20: {total} messages in {elapsed:?} ({rate:.1} msg/s); p50={p50:?} p95={p95:?} max={max:?}"
        );
        // 30 s on an idle machine; under load, twice what the same writes
        // take one after the other at today's pace (the host serializes
        // them, so concurrency must not cost more than that).
        let bound = Duration::from_secs(30).max(one_send * total as u32 * 2);
        println!("throughput_50x20: one send alone {one_send:?}, bound {bound:?}");
        assert!(
            elapsed < bound,
            "50x20 concurrent sends exceeded bound {bound:?} (one send alone {one_send:?}): {elapsed:?}"
        );

        let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
        let persisted: i64 =
            // Join rows (WP11) and the timing sends are not the clients' sends.
            db.query_row("SELECT count(*) FROM history_messages WHERE client_message_id LIKE 'c50-%'", [], |r| r.get(0))?;
        assert_eq!(persisted, (CLIENTS * MESSAGES_PER_CLIENT) as i64);

        owner.close();
        host.stop().await
    })
    .await
}

/// Sol's WP11 round-1 blocker 4 repro: a failed `kind = 'join'` history insert
/// must not commit the membership while silently dropping the join row.
/// With membership and join row written in one `BEGIN IMMEDIATE` transaction,
/// the failed attempt rolls back completely (returning an error, leaving the
/// single-use invite unconsumed), and removing the trigger lets the retry with
/// the same `join_secret` commit the membership and exactly one join row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_join_history_insert_rolls_back_and_retry_writes_exactly_one_join_row() -> Result<()> {
    bounded(async {
        let (_temp, dir, owner_invite) = bootstrap()?;
        let host = Host::start(&dir, None).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        let owner_joined = ok(owner
            .call(None, "account", join_command(&owner_invite, &owner_session, "Jamie"))
            .await?);
        let owner_id = owner_joined["member_id"].as_i64().context("owner id")?;

        let join_rows_for = |author_id: i64| {
            let owner = &owner;
            let owner_session = &owner_session;
            async move {
                let page = ok(owner
                    .call(
                        Some(owner_session),
                        "history",
                        json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT}),
                    )
                    .await?);
                Ok::<_, anyhow::Error>(
                    page["messages"]
                        .as_array()
                        .context("messages")?
                        .iter()
                        .filter(|m| m["kind"] == "join" && m["author_id"] == author_id)
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            }
        };

        // Create a single-use invite so rollback of invite consumption is tested too.
        let one_use_inv = create_invite(&owner, &owner_session, Some(1)).await?;
        let cursor = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": 0, "timeout_ms": 100}),
            )
            .await?)["seq"]
            .as_u64()
            .context("cursor")?;

        // Inject a SQLite trigger that rejects `kind = 'join'` history inserts.
        {
            let conn = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            conn.busy_timeout(Duration::from_secs(5))?;
            conn.execute_batch(
                "CREATE TRIGGER reject_join_history
                 BEFORE INSERT ON history_messages
                 WHEN NEW.kind = 'join'
                 BEGIN
                     SELECT RAISE(ABORT, 'injected join history failure');
                 END;",
            )?;
        }

        let guest = Client::connect(&host).await?;
        let guest_secret = random_secret();
        let failed = guest
            .call(None, "account", join_command(&one_use_inv, &guest_secret, "Mara"))
            .await?;
        denied(&failed, "request_failed");

        // Preview stays read-only and still shows the single-use invite as valid (1 use left).
        let preview_after_fail = ok(guest
            .call(None, "account", json!({"op": "preview_invite", "invite": one_use_inv}))
            .await?);
        assert_eq!(preview_after_fail["status"], "valid", "{preview_after_fail}");
        assert_eq!(preview_after_fail["remaining_uses"], 1, "{preview_after_fail}");

        // No member row, no join row, and no chat/members events were emitted.
        let members = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "list_members"}))
            .await?)["members"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            members.iter().all(|m| m["display_name"] != "Mara"),
            "failed join must roll back membership: {members:?}"
        );
        let ev_after_fail = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": cursor, "timeout_ms": 150}),
            )
            .await?);
        assert!(
            ev_after_fail["events"].as_array().unwrap().is_empty(),
            "failed join must emit no events: {ev_after_fail}"
        );

        // Remove the rejecting trigger and retry with the same join_secret.
        {
            let conn = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            conn.busy_timeout(Duration::from_secs(5))?;
            conn.execute_batch("DROP TRIGGER reject_join_history;")?;
        }

        let recovered = ok(guest
            .call(None, "account", join_command(&one_use_inv, &guest_secret, "Mara"))
            .await?);
        let mara_id = recovered["member_id"].as_i64().context("mara id")?;
        assert_eq!(recovered["retried"], false, "{recovered}");
        assert_eq!(recovered["display_name"], "Mara");

        // Exactly one join row exists for Mara, with original inviter meta and zero unread impact.
        let mara_rows = join_rows_for(mara_id).await?;
        assert_eq!(mara_rows.len(), 1, "retry after trigger removal must write 1 join row: {mara_rows:?}");
        assert_eq!(mara_rows[0]["body"], "joined");
        assert_eq!(mara_rows[0]["event"], json!({"invited_by": owner_id}));

        let ev_after_retry = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": cursor, "timeout_ms": 500}),
            )
            .await?);
        let ev_cursor = ev_after_retry["seq"].as_u64().context("ev cursor")?;
        let chat_ev = ev_after_retry["events"]
            .as_array()
            .context("events")?
            .iter()
            .find(|e| e["kind"] == "chat" && e["channel_id"] == accounts::GENERAL_TEXT)
            .context("recovered first join must emit chat event for #general")?;
        assert_eq!(chat_ev["read"]["unread"], 0, "{chat_ev}");
        assert_eq!(chat_ev["read"]["mentions"], 0, "{chat_ev}");
        assert_eq!(chat_ev["read"]["last_other_seq"], 0, "{chat_ev}");

        // Preview now shows the single-use invite exhausted (read-only).
        let preview_exhausted = ok(guest
            .call(None, "account", json!({"op": "preview_invite", "invite": one_use_inv}))
            .await?);
        assert_eq!(preview_exhausted["status"], "exhausted", "{preview_exhausted}");
        assert_eq!(preview_exhausted["remaining_uses"], 0, "{preview_exhausted}");

        // A further retry with the same secret returns retried=true and posts no second row.
        let second_retry = ok(guest
            .call(None, "account", join_command(&one_use_inv, &guest_secret, "Mara"))
            .await?);
        assert_eq!(second_retry["retried"], true, "{second_retry}");
        assert_eq!(second_retry["member_id"], mara_id);
        assert_eq!(join_rows_for(mara_id).await?.len(), 1);
        let quiet_ev = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": ev_cursor, "timeout_ms": 150}),
            )
            .await?);
        assert!(
            quiet_ev["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["kind"] != "chat"),
            "idempotent retry must emit no chat event: {quiet_ev}"
        );

        guest.close();
        owner.close();
        host.stop().await
    })
    .await
}

async fn http_post_request(
    addr: SocketAddr,
    session: &str,
    area: &str,
    command: Value,
) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = serde_json::to_string(&json!({
        "session": session,
        "request": { "area": area, "command": command }
    }))?;
    let request = format!(
        "POST /api/v1/request HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut conn = tokio::net::TcpStream::connect(addr).await?;
    conn.write_all(request.as_bytes()).await?;
    let mut reply = Vec::new();
    conn.read_to_end(&mut reply).await?;
    Ok(String::from_utf8_lossy(&reply).into_owned())
}

/// Round-15 Blocker 1a regression: a slow HTTP request (Klipy mock answering
/// after 6 s) must be tracked and cancelled during Phase 3b so `serve` returns
/// promptly with `host.lock` free and an immediate restart on the same state
/// directory succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_cancels_slow_http_request_and_releases_host_lock() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    bounded(async {
        let mock = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let provider_addr = mock.local_addr()?;
        let (got_tx, got_rx) = tokio::sync::oneshot::channel::<()>();
        let provider = tokio::spawn(async move {
            let Ok((mut s, _)) = mock.accept().await else {
                return;
            };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await;
            let _ = got_tx.send(());
            sleep(Duration::from_secs(6)).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await;
        });

        let (_temp, dir, invite) = bootstrap()?;
        let hooks = product::PresenceHooks::default()
            .with_web(noise_relay::web::WebConfig::new(
                Some("127.0.0.1:0".parse()?),
                None,
            ))
            .with_klipy("local-test-key".into(), format!("http://{provider_addr}"));
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &session, "Host"))
            .await?);
        owner.close();

        let status = ok(product::local_admin(&dir, json!({"op": "status"})).await?);
        let http_addr: SocketAddr = status["listeners"]["http"]
            .as_str()
            .context("http listener")?
            .parse()?;

        let req = tokio::spawn(async move {
            http_post_request(http_addr, &session, "gifs", json!({"op": "trending"})).await
        });
        timeout(Duration::from_secs(5), got_rx)
            .await
            .context("mock klipy provider never received request")??;

        let t0 = Instant::now();
        ok(product::local_admin(&dir, json!({"op": "stop"})).await?);
        let Host { task, .. } = host;
        timeout(Duration::from_secs(8), task)
            .await
            .context("host did not stop")???;
        let stopped_in = t0.elapsed();
        assert!(
            stopped_in < Duration::from_secs(5),
            "serve waited on slow HTTP handler instead of cancelling it: {stopped_in:?}"
        );
        assert!(
            !product::host_running(&dir)?,
            "host.lock remained held after serve returned"
        );

        // An immediate restart on the same state directory must succeed.
        let restarted = Host::start(&dir, None).await?;
        restarted.stop().await?;

        let _ = timeout(Duration::from_secs(2), req).await;
        provider.abort();
        let _ = provider.await;
        Ok(())
    })
    .await
}

/// Round-15 Blocker 1b / Lead-1 regression: even when a write closure blocks
/// inside `before_commit` until released (past Phase 3c's drain deadline), `serve`
/// explicitly releases `host.lock` after `commit_gate.cancel()`, an immediate
/// restart on the same state directory succeeds, and the straggling write
/// never commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_releases_host_lock_past_drain_deadline_and_rejects_straggling_commit() -> Result<()>
{
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let hooks = product::PresenceHooks::default().with_before_commit(Arc::new({
            let armed = armed.clone();
            let entered = entered.clone();
            let finished = finished.clone();
            let release = release.clone();
            move || {
                if armed.swap(false, Ordering::SeqCst) {
                    entered.store(true, Ordering::SeqCst);
                    // Held until the test lets it go (past the drain
                    // deadline by construction, not by a fixed sleep).
                    let cap = std::time::Instant::now() + Duration::from_secs(90);
                    while !release.load(Ordering::SeqCst) && std::time::Instant::now() < cap {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    finished.store(true, Ordering::SeqCst);
                }
            }
        }));
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &session, "Host"))
            .await?);

        armed.store(true, Ordering::SeqCst);
        let send = tokio::spawn(async move {
            let res = owner
                .call(
                    Some(&session),
                    "history",
                    json!({
                        "op": "send_message",
                        "channel_id": accounts::GENERAL_TEXT,
                        "client_message_id": "lead1-straggler",
                        "body": "must never commit",
                        "upload_ids": []
                    }),
                )
                .await;
            owner.close();
            res
        });

        let wait_entered = Instant::now() + Duration::from_secs(30);
        while !entered.load(Ordering::SeqCst) {
            ensure!(Instant::now() < wait_entered, "before_commit never entered");
            sleep(Duration::from_millis(5)).await;
        }

        ok(product::local_admin(&dir, json!({"op": "stop"})).await?);
        let Host { task, .. } = host;
        timeout(Duration::from_secs(60), task)
            .await
            .context("host did not stop")???;
        // WP14 item 31: the condition, not a wall-clock budget. Serve
        // returned while the straggler is still held in before_commit.
        assert!(
            !finished.load(Ordering::SeqCst),
            "serve waited for the straggling write instead of its drain deadline"
        );
        assert!(
            !product::host_running(&dir)?,
            "host.lock remained held after serve returned past drain deadline"
        );

        assert!(!finished.load(Ordering::SeqCst), "the lock went while the straggler is held");

        // Immediate restart on the same state directory succeeds while the
        // straggling closure, let go now, finishes its guaranteed rollback
        // (it holds the SQLite writer until then).
        release.store(true, Ordering::SeqCst);
        let restarted = Host::start(&dir, None).await?;
        restarted.stop().await?;

        let _ = timeout(Duration::from_secs(5), send).await;
        let wait_finished = Instant::now() + Duration::from_secs(30);
        while !finished.load(Ordering::SeqCst) {
            ensure!(
                Instant::now() < wait_finished,
                "before_commit never finished"
            );
            sleep(Duration::from_millis(20)).await;
        }
        // Allow SQLite's commit-hook rollback to complete after the hook returns.
        sleep(Duration::from_millis(100)).await;

        let db = rusqlite::Connection::open_with_flags(
            dir.join("noise.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.busy_timeout(Duration::from_secs(2))?;
        let count: i64 = db.query_row(
            "SELECT count(*) FROM history_receipts WHERE client_message_id = 'lead1-straggler'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 0, "straggling write committed after commit_gate cancel");
        Ok(())
    })
    .await
}

/// Round-15 Minor 2 regression: an HTTP commit released inside Phase 3a's
/// 500 ms `SHUTDOWN_REPLY_FLUSH` window keeps its `InFlightGuard` until Hyper
/// flushes the reply bytes and always receives its `200 OK` reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_commit_released_in_flush_window_receives_reply() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    bounded(async {
        for hold_ms in [2050u64, 2150, 2250] {
            let (_temp, dir, invite) = bootstrap()?;
            let armed = Arc::new(AtomicBool::new(false));
            let entered = Arc::new(AtomicBool::new(false));
            let hooks = product::PresenceHooks::default()
                .with_web(noise_relay::web::WebConfig::new(
                    Some("127.0.0.1:0".parse()?),
                    None,
                ))
                .with_after_commit(Arc::new({
                    let armed = armed.clone();
                    let entered = entered.clone();
                    move || {
                        if armed.swap(false, Ordering::SeqCst) {
                            entered.store(true, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(hold_ms));
                        }
                    }
                }));
            let host = Host::start_with_hooks(&dir, None, hooks).await?;
            let owner = Client::connect(&host).await?;
            let session = random_secret();
            ok(owner
                .call(None, "account", join_command(&invite, &session, "Host"))
                .await?);
            owner.close();

            let status = ok(product::local_admin(&dir, json!({"op": "status"})).await?);
            let http_addr: SocketAddr = status["listeners"]["http"]
                .as_str()
                .context("http listener")?
                .parse()?;

            let msg_id = format!("http-flush-{hold_ms}");
            let msg_id_c = msg_id.clone();
            armed.store(true, Ordering::SeqCst);
            let send = tokio::spawn(async move {
                http_post_request(
                    http_addr,
                    &session,
                    "history",
                    json!({
                        "op": "send_message",
                        "channel_id": accounts::GENERAL_TEXT,
                        "client_message_id": msg_id_c,
                        "body": "http flush window",
                        "upload_ids": []
                    }),
                )
                .await
            });

            let wait_entered = Instant::now() + Duration::from_secs(5);
            while !entered.load(Ordering::SeqCst) {
                ensure!(Instant::now() < wait_entered, "after_commit never entered");
                sleep(Duration::from_millis(2)).await;
            }
            ok(product::local_admin(&dir, json!({"op": "stop"})).await?);
            let reply = timeout(Duration::from_secs(6), send)
                .await
                .context("HTTP send timed out")???;
            let Host { task, .. } = host;
            timeout(Duration::from_secs(8), task)
                .await
                .context("host did not stop")???;
            assert!(
                reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.contains("\"ok\":true"),
                "HTTP commit released at {hold_ms} ms did not get its 200 ok reply: {reply:?}"
            );
            assert!(!product::host_running(&dir)?, "host.lock held after stop");

            let db = rusqlite::Connection::open_with_flags(
                dir.join("noise.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let count: i64 = db.query_row(
                "SELECT count(*) FROM history_receipts WHERE client_message_id = ?1",
                [&msg_id],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1, "committed HTTP message missing receipt");
        }
        Ok(())
    })
    .await
}

/// Concurrent retries with the same `join_secret` serialize through SQLite's
/// `BEGIN IMMEDIATE` transaction and produce exactly one membership, one invite
/// use, and one join row. A storage-full skip commits the membership with zero
/// join rows and leaves no owed state across storage expansion, host restart,
/// or subsequent retries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_join_retries_and_storage_full_preserve_exact_join_row_guarantees() -> Result<()> {
    bounded(async {
        let (_temp, dir, owner_invite) = bootstrap()?;
        let host = Host::start(&dir, None).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        let owner_joined = ok(owner
            .call(None, "account", join_command(&owner_invite, &owner_session, "Jamie"))
            .await?);
        let owner_id = owner_joined["member_id"].as_i64().context("owner id")?;

        // 1. Concurrent retries with the same secret on a multi-use invite:
        //    all callers fire together behind a barrier (saturating the 4 interactive
        //    DB slots; any `server_busy` slot rejection retries cleanly). Every caller
        //    succeeds with the same member_id, invite uses drops by 1, and #general
        //    gets exactly 1 join row.
        let inv = create_invite(&owner, &owner_session, Some(5)).await?;
        let race_secret = random_secret();
        let concurrency = 6usize;
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(concurrency));
        let mut clients = Vec::new();
        for _ in 0..concurrency {
            clients.push(Client::connect(&host).await?);
        }
        let mut handles = Vec::new();
        for client in clients {
            let inv = inv.clone();
            let secret = race_secret.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let mut reply = Value::Null;
                for _ in 0..8 {
                    reply = client
                        .call(None, "account", join_command(&inv, &secret, "Theo"))
                        .await?;
                    if reply["ok"] == true || reply["error"] != "server_busy" {
                        break;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
                client.close();
                Ok::<_, anyhow::Error>(reply)
            }));
        }
        let mut member_ids = std::collections::BTreeSet::new();
        let mut first_count = 0usize;
        let mut retry_count = 0usize;
        for h in handles {
            let reply = ok(h.await??);
            member_ids.insert(reply["member_id"].as_i64().context("member id")?);
            if reply["retried"] == true {
                retry_count += 1;
            } else {
                first_count += 1;
            }
        }
        assert_eq!(member_ids.len(), 1, "all concurrent retries must share one member_id: {member_ids:?}");
        assert_eq!(first_count, 1, "exactly one concurrent join should be first");
        assert_eq!(retry_count, concurrency - 1, "remaining concurrent joins should be retried");
        let theo_id = *member_ids.iter().next().unwrap();

        let preview = ok(owner
            .call(None, "account", json!({"op": "preview_invite", "invite": inv}))
            .await?);
        assert_eq!(preview["remaining_uses"], 4, "concurrent retries must consume only 1 use: {preview}");

        let page = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        let theo_rows: Vec<&Value> = page["messages"]
            .as_array()
            .context("messages")?
            .iter()
            .filter(|m| m["kind"] == "join" && m["author_id"] == theo_id)
            .collect();
        assert_eq!(theo_rows.len(), 1, "concurrent retries must write exactly 1 join row: {theo_rows:?}");
        assert_eq!(theo_rows[0]["event"], json!({"invited_by": owner_id}));

        // 2. Storage full: join succeeds with 0 rows and leaves NO permanent owed state
        //    even after raising the budget, restarting the host, and retrying the same secret.
        let policy = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "get_policy", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        let used = policy["policy"]["used_bytes"].as_u64().context("used_bytes")?;
        product::local_admin(&dir, json!({"op": "set_storage", "max_total_bytes": used})).await?;

        let guest = Client::connect(&host).await?;
        let full_secret = random_secret();
        let full_joined = ok(guest
            .call(None, "account", join_command(&inv, &full_secret, "Jules"))
            .await?);
        let jules_id = full_joined["member_id"].as_i64().context("jules id")?;
        assert_eq!(full_joined["retried"], false);

        // Raise storage budget back up so space is plentiful again.
        product::local_admin(
            &dir,
            json!({"op": "set_storage", "max_total_bytes": used + 65_536}),
        )
        .await?;

        // Restart the host cleanly to verify no owed row is emitted on restart or retry.
        guest.close();
        owner.close();
        host.stop().await?;

        let host = Host::start(&dir, None).await?;
        let owner = Client::connect(&host).await?;
        let guest = Client::connect(&host).await?;

        // Retrying Jules's join secret after restart + free space still emits 0 rows for Jules.
        let full_retry = ok(guest
            .call(None, "account", join_command(&inv, &full_secret, "Jules"))
            .await?);
        assert_eq!(full_retry["retried"], true);
        assert_eq!(full_retry["member_id"], jules_id);

        // A new member joining now that storage is available DOES get 1 join row.
        let rik_joined = ok(guest
            .call(None, "account", join_command(&inv, &random_secret(), "Rik"))
            .await?);
        let rik_id = rik_joined["member_id"].as_i64().context("rik id")?;

        let page_after = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        let msgs = page_after["messages"].as_array().context("messages")?;
        let jules_rows: Vec<&Value> = msgs
            .iter()
            .filter(|m| m["kind"] == "join" && m["author_id"] == jules_id)
            .collect();
        let rik_rows: Vec<&Value> = msgs
            .iter()
            .filter(|m| m["kind"] == "join" && m["author_id"] == rik_id)
            .collect();
        assert_eq!(jules_rows.len(), 0, "storage-full join must leave no owed row: {jules_rows:?}");
        assert_eq!(rik_rows.len(), 1, "join after storage freed must post 1 row: {rik_rows:?}");
        assert_eq!(rik_rows[0]["event"], json!({"invited_by": owner_id}));

        guest.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// Regression for rc.3 review item 1: `account.set_server_profile` (with an icon)
/// `account.set_server_profile` (with an icon) go through `require_owner` and
/// `execute_set_server_*_prepared` on the HTTP/product dispatch path, which
/// must check `members.rank = 'owner' AND removed_at IS NULL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_icon_and_server_profile_succeed_through_http_dispatch() -> Result<()> {
    use base64::engine::general_purpose::STANDARD as BASE64;
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let hooks = product::PresenceHooks::default().with_web(noise_relay::web::WebConfig::new(
            Some("127.0.0.1:0".parse()?),
            None,
        ));
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Jamie"))
            .await?);
        let (member_session, _) = new_member(&host, &owner, &owner_session, "Mara").await?;

        let status = ok(product::local_admin(&dir, json!({"op": "status"})).await?);
        let http_addr: SocketAddr = status["listeners"]["http"]
            .as_str()
            .context("http listener")?
            .parse()?;

        let make_png = |rgba: [u8; 4]| -> Result<String> {
            let mut out = std::io::Cursor::new(Vec::new());
            let img = image::ImageBuffer::from_pixel(16, 16, image::Rgba(rgba));
            img.write_to(&mut out, image::ImageFormat::Png)?;
            Ok(BASE64.encode(out.into_inner()))
        };
        let png1 = make_png([10, 120, 220, 255])?;
        let png2 = make_png([220, 80, 40, 255])?;

        let parse_http_json = |raw: &str| -> Result<Value> {
            let (head, body) = raw.split_once("\r\n\r\n").context("http separator")?;
            ensure!(head.starts_with("HTTP/1.1 200"), "unexpected status: {head}");
            Ok(serde_json::from_str(body)?)
        };

        // Owner updates server icon via HTTP dispatch (`set_server_profile`).
        let raw = http_post_request(
            http_addr,
            &owner_session,
            "account",
            json!({"op": "set_server_profile", "icon": {"content_type": "image/png", "data_b64": png1}}),
        )
        .await?;
        let set_icon = ok(parse_http_json(&raw)?);
        let hash1 = set_icon["icon_hash"]
            .as_str()
            .context("icon_hash after set_server_profile icon")?
            .to_owned();
        ensure!(!hash1.is_empty());

        // Fetch back via HTTP dispatch (`get_server_icon`).
        let raw_get = http_post_request(
            http_addr,
            &member_session,
            "account",
            json!({"op": "get_server_icon"}),
        )
        .await?;
        let fetched = ok(parse_http_json(&raw_get)?);
        assert_eq!(fetched["hash"], hash1);

        // Owner updates server profile (name + new icon) via HTTP dispatch.
        let raw_prof = http_post_request(
            http_addr,
            &owner_session,
            "account",
            json!({
                "op": "set_server_profile",
                "name": "After Hours",
                "icon": {"content_type": "image/png", "data_b64": png2}
            }),
        )
        .await?;
        let prof = ok(parse_http_json(&raw_prof)?);
        assert_eq!(prof["name"], "After Hours");
        let hash2 = prof["icon_hash"]
            .as_str()
            .context("icon_hash after set_server_profile")?;
        assert_ne!(hash2, hash1);

        // Non-owner is denied with `forbidden` (never `request_failed`).
        let raw_forb2 = http_post_request(
            http_addr,
            &member_session,
            "account",
            json!({
                "op": "set_server_profile",
                "icon": {"content_type": "image/png", "data_b64": png1}
            }),
        )
        .await?;
        let forb2 = parse_http_json(&raw_forb2)?;
        assert_eq!(forb2["ok"], false);
        assert_eq!(forb2["error"], "forbidden");

        owner.close();
        host.stop().await
    })
    .await
}

/// Regression for rc.3 review item 2: a connection's per-IP pre-auth slot is
/// released ONLY when `accounts::authenticate` actually succeeds, never by an
/// unauthenticated op like `preview_invite` that merely carries a junk
/// `session` field.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_auth_slot_released_only_after_real_authenticate() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let mut web_cfg = noise_relay::web::WebConfig::new(Some("127.0.0.1:0".parse()?), None);
        web_cfg.max_pre_auth_per_ip = 1;
        // Explicit trusted_proxies without loopback so 127.0.0.1 is capped at 1.
        web_cfg.trusted_proxies = vec![noise_relay::web::IpNet::parse("198.51.100.1/32")?];
        let hooks = product::PresenceHooks::default().with_web(web_cfg);
        let host = Host::start_with_hooks(&dir, None, hooks).await?;

        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Jamie"))
            .await?);
        let guest_invite = create_invite(&owner, &owner_session, Some(5)).await?;

        let status = ok(product::local_admin(&dir, json!({"op": "status"})).await?);
        let http_addr: SocketAddr = status["listeners"]["http"]
            .as_str()
            .context("http listener")?
            .parse()?;

        async fn read_one_http_response(stream: &mut tokio::net::TcpStream) -> Result<String> {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = timeout(Duration::from_secs(3), stream.read(&mut chunk))
                    .await
                    .context("reading http response")??;
                ensure!(n > 0, "unexpected EOF before complete HTTP response");
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if body.len() >= content_len {
                        return Ok(text.into_owned());
                    }
                }
            }
        }

        // Open keep-alive socket #1 and send `preview_invite` with a junk session.
        let mut s1 = tokio::net::TcpStream::connect(http_addr).await?;
        let junk_body = serde_json::to_string(&json!({
            "session": "junk-session-never-checked-by-preview-invite",
            "request": {
                "area": "account",
                "command": {"op": "preview_invite", "invite": guest_invite}
            }
        }))?;
        let req1 = format!(
            "POST /api/v1/request HTTP/1.1\r\nHost: {http_addr}\r\nConnection: keep-alive\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{junk_body}",
            junk_body.len()
        );
        s1.write_all(req1.as_bytes()).await?;
        let resp1 = read_one_http_response(&mut s1).await?;
        assert!(resp1.starts_with("HTTP/1.1 200"), "preview_invite should succeed: {resp1}");
        let body1 = resp1.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(serde_json::from_str::<Value>(body1)?["ok"], true);

        // Socket #1 is STILL unauthenticated, so socket #2 must hit the 1-per-IP cap
        // and get HTTP 503 + Retry-After.
        let mut s2 = tokio::net::TcpStream::connect(http_addr).await?;
        s2.write_all(
            format!("GET /health HTTP/1.1\r\nHost: {http_addr}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        let mut resp2_bytes = Vec::new();
        timeout(Duration::from_secs(3), s2.read_to_end(&mut resp2_bytes)).await??;
        let resp2 = String::from_utf8_lossy(&resp2_bytes);
        assert!(
            resp2.starts_with("HTTP/1.1 503"),
            "preview_invite with junk session must NOT release pre-auth slot; got: {resp2}"
        );
        assert!(
            resp2.to_ascii_lowercase().contains("retry-after: 1"),
            "over-cap 503 must include Retry-After: {resp2}"
        );

        // Now send a genuinely authenticated request on socket #1 (`account.list_channels`).
        let auth_body = serde_json::to_string(&json!({
            "session": owner_session,
            "request": {
                "area": "account",
                "command": {"op": "list_channels"}
            }
        }))?;
        let req_auth = format!(
            "POST /api/v1/request HTTP/1.1\r\nHost: {http_addr}\r\nConnection: keep-alive\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{auth_body}",
            auth_body.len()
        );
        s1.write_all(req_auth.as_bytes()).await?;
        let resp_auth = read_one_http_response(&mut s1).await?;
        assert!(resp_auth.starts_with("HTTP/1.1 200"), "list_channels should succeed: {resp_auth}");
        let body_auth = resp_auth.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(serde_json::from_str::<Value>(body_auth)?["ok"], true);

        // Socket #1 has now promoted out of the pre-auth pool while staying open,
        // so socket #3 is admitted and receives 200 OK.
        let mut s3 = tokio::net::TcpStream::connect(http_addr).await?;
        s3.write_all(
            format!("GET /health HTTP/1.1\r\nHost: {http_addr}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        let mut resp3_bytes = Vec::new();
        timeout(Duration::from_secs(3), s3.read_to_end(&mut resp3_bytes)).await??;
        let resp3 = String::from_utf8_lossy(&resp3_bytes);
        assert!(
            resp3.starts_with("HTTP/1.1 200"),
            "after real authenticate, pre-auth slot must be free; got: {resp3}"
        );

        drop(s1);
        owner.close();
        host.stop().await
    })
    .await
}

/// Regression for rc.3 review item 3: junk sessions hitting `history.upload_chunk`
/// during a live call must be rejected by authentication BEFORE reserving in
/// `UploadPacer`, so a real uploader keeps full speed and never sees `server_busy`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_upload_pacer_ignores_unauthenticated_junk_sessions() -> Result<()> {
    use base64::engine::general_purpose::STANDARD as BASE64;
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let host = Host::start(&dir, None).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Jamie"))
            .await?);

        // Start a live audio publication so the live-call upload pacer is active.
        let mic = media(
            &host,
            &owner_session,
            accounts::GENERAL_VOICE,
            json!({"kind": "audio", "track": 1, "codec": "opus", "audio_source": {"kind": "microphone"}}),
        )
        .await?;

        // Flood with 200 distinct junk sessions trying `history.upload_chunk`.
        let chunk_b64 = BASE64.encode(vec![0xABu8; noise_relay::history::MAX_CHUNK_BYTES]);
        for i in 0..200 {
            let reply = owner
                .call(
                    Some(&format!("junk-upload-session-{i}")),
                    "history",
                    json!({
                        "op": "upload_chunk",
                        "channel_id": accounts::GENERAL_TEXT,
                        "upload_id": "nonexistent",
                        "offset": 0,
                        "data_b64": chunk_b64,
                    }),
                )
                .await?;
            assert_eq!(reply["ok"], false);
            assert_eq!(reply["error"], "unauthenticated");
        }

        // Now a real authenticated uploader sends 4×64 KiB chunks back-to-back.
        // Without the fix, the 200 junk sessions would drop the real uploader
        // to the floor share and trip `server_busy` on chunk 2.
        let total_size = noise_relay::history::MAX_CHUNK_BYTES * 4;
        let started = ok(owner
            .call(
                Some(&owner_session),
                "history",
                json!({
                    "op": "start_upload",
                    "channel_id": accounts::GENERAL_TEXT,
                    "filename": "clip.bin",
                    "content_type": "application/octet-stream",
                    "size_bytes": total_size,
                }),
            )
            .await?);
        let upload_id = started["upload_id"]
            .as_str()
            .context("upload_id")?
            .to_owned();
        let t0 = Instant::now();
        for idx in 0..4 {
            let res = ok(owner
                .call(
                    Some(&owner_session),
                    "history",
                    json!({
                        "op": "upload_chunk",
                        "channel_id": accounts::GENERAL_TEXT,
                        "upload_id": upload_id,
                        "offset": idx * noise_relay::history::MAX_CHUNK_BYTES,
                        "data_b64": chunk_b64,
                    }),
                )
                .await?);
            assert_eq!(
                res["received_bytes"],
                (idx + 1) * noise_relay::history::MAX_CHUNK_BYTES
            );
        }
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "real uploader should not be throttled by junk sessions, took {:?}",
            t0.elapsed()
        );

        mic.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// Regression for rc.3 review item 8 (W12 host contract): typing events include
/// `ttl_ms` (5000) and `at_ms` (host time); when another device supersedes a
/// session, the member's typing entry is dropped immediately and subsequent
/// Opening another device preserves typing and both devices can emit events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_events_include_ttl_and_work_across_sessions() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let clock = Arc::new(AtomicI64::new(1_760_000_000_000));
        let hooks = {
            let clock = clock.clone();
            product::PresenceHooks::with_clock(Arc::new(move || clock.load(Ordering::Acquire)))
        };
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Jamie"))
            .await?);
        let (mara_s1, mara_id) = new_member(&host, &owner, &owner_session, "Mara").await?;
        // Upgrade Mara to an account so she can sign in on a second device.
        ok(owner
            .call(
                Some(&mara_s1),
                "account",
                json!({"op": "upgrade", "username": "mara", "password": PASSWORD}),
            )
            .await?);
        let mara_s2 = ok(owner
            .call(
                None,
                "account",
                json!({"op": "sign_in", "username": "mara", "password": PASSWORD}),
            )
            .await?)["token"]
            .as_str()
            .context("mara session 2")?
            .to_owned();

        // Device 1 establishes active presence.
        ok(owner
            .call(
                Some(&mara_s1),
                "account",
                json!({"op": "online_members", "client_id": "dev-1", "takeover": true}),
            )
            .await?);

        // Snapshot event seq before typing.
        let initial = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": 0, "timeout_ms": 100}),
            )
            .await?);
        let mut seq = initial["seq"].as_u64().context("initial seq")?;

        // Device 1 sets typing: typing.list has Mara and event has ttl_ms=5000, at_ms=clock.
        let set1 = ok(owner
            .call(
                Some(&mara_s1),
                "typing",
                json!({"op": "set", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        assert_eq!(set1["member_ids"], json!([mara_id]));

        let ev1 = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 500}),
            )
            .await?);
        seq = ev1["seq"].as_u64().context("seq after typing 1")?;
        let typing_ev = ev1["events"]
            .as_array()
            .context("events array")?
            .iter()
            .find(|e| e["kind"] == "typing")
            .context("expected typing event from active device 1")?;
        assert_eq!(typing_ev["channel_id"], accounts::GENERAL_TEXT);
        assert_eq!(typing_ev["member_id"], mara_id);
        assert_eq!(typing_ev["ttl_ms"], 5_000);
        assert_eq!(typing_ev["at_ms"], 1_760_000_000_000i64);

        // Device 2 opens the workspace.
        clock.store(1_760_000_001_000, Ordering::Release);
        let hb2 = ok(owner
            .call(
                Some(&mara_s2),
                "account",
                json!({"op": "online_members", "client_id": "dev-2", "takeover": true}),
            )
            .await?);
        assert_eq!(hb2["evicted_other"], false);

        // Opening a second device leaves the first typing entry intact.
        let list_after_login = ok(owner
            .call(
                Some(&owner_session),
                "typing",
                json!({"op": "list", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        assert_eq!(list_after_login["member_ids"], json!([mara_id]));

        // Advance seq past login events.
        let drain = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 150}),
            )
            .await?);
        seq = drain["seq"].as_u64().context("seq after login")?;

        // Device 1 still sends typing events after the cooldown.
        clock.store(1_760_000_002_000, Ordering::Release);
        let first_set = ok(owner
            .call(
                Some(&mara_s1),
                "typing",
                json!({"op": "set", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        assert_eq!(first_set["member_ids"], json!([mara_id]));

        let ev_first = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 150}),
            )
            .await?);
        assert!(
            ev_first["events"]
                .as_array()
                .context("events")?
                .iter()
                .any(|e| e["kind"] == "typing"),
            "first device should still emit typing events: {ev_first}"
        );

        seq = ev_first["seq"].as_u64().unwrap();
        // Device 2 sets typing: succeeds and emits typing event with updated at_ms.
        clock.store(1_760_000_004_000, Ordering::Release);
        let set2 = ok(owner
            .call(
                Some(&mara_s2),
                "typing",
                json!({"op": "set", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        assert_eq!(set2["member_ids"], json!([mara_id]));

        let ev2 = ok(owner
            .call(
                Some(&owner_session),
                "events",
                json!({"op": "wait", "since": seq, "timeout_ms": 500}),
            )
            .await?);
        let typing_ev2 = ev2["events"]
            .as_array()
            .context("events array 2")?
            .iter()
            .find(|e| e["kind"] == "typing")
            .context("expected typing event from active device 2")?;
        assert_eq!(typing_ev2["ttl_ms"], 5_000);
        assert_eq!(typing_ev2["at_ms"], 1_760_000_004_000i64);

        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remembered_device_sign_in_expires_on_host_dispatch_and_read_pool() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "upgrade", "username": "host", "password": PASSWORD}),
            )
            .await?);

        let plain = ok(owner
            .call(
                None,
                "account",
                json!({"op": "sign_in", "username": "host", "password": PASSWORD}),
            )
            .await?);
        assert!(plain.get("expires_at").is_none());
        let plain_token = plain["token"].as_str().context("plain token")?.to_owned();

        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64;
        let remembered = ok(owner
            .call(
                None,
                "account",
                json!({
                    "op": "sign_in",
                    "username": "host",
                    "password": PASSWORD,
                    "remember_device": true,
                }),
            )
            .await?);
        let after = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64;
        let rem_token = remembered["token"]
            .as_str()
            .context("remembered token")?
            .to_owned();
        let expires_at = remembered["expires_at"].as_i64().context("expires_at")?;
        ensure!(
            (before + accounts::REMEMBERED_SESSION_TTL..=after + accounts::REMEMBERED_SESSION_TTL)
                .contains(&expires_at),
            "expires_at {expires_at} outside expected 7-day window"
        );

        // Before expiry, remembered token works across read-only pool and event pool.
        assert_eq!(
            ok(owner.call(Some(&rem_token), "account", json!({"op": "whoami"})).await?)["username"],
            "host"
        );
        ok(owner
            .call(
                Some(&rem_token),
                "history",
                json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT}),
            )
            .await?);
        ok(owner
            .call(
                Some(&rem_token),
                "events",
                json!({"op": "wait", "since": 0, "timeout_ms": 50}),
            )
            .await?);

        // Advance the remembered token past its cutoff directly in SQLite (simulating
        // an offline browser never reopening before 7 days elapse).
        let mut input = Vec::with_capacity(b"noise/session".len() + 1 + rem_token.len());
        input.extend_from_slice(b"noise/session");
        input.push(0);
        input.extend_from_slice(rem_token.as_bytes());
        let rem_hash = ring::digest::digest(&ring::digest::SHA256, &input)
            .as_ref()
            .to_vec();
        {
            let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
            db.busy_timeout(Duration::from_secs(5))?;
            let updated = db.execute(
                "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
                rusqlite::params![before - 1, &rem_hash],
            )?;
            assert_eq!(updated, 1);
        }

        // Expired token is refused immediately on read-only, history, and event paths,
        // while non-remembered sign-in and original session remain valid.
        denied(
            &owner.call(Some(&rem_token), "account", json!({"op": "whoami"})).await?,
            "unauthenticated",
        );
        denied(
            &owner
                .call(
                    Some(&rem_token),
                    "history",
                    json!({"op": "sync", "channel_id": accounts::GENERAL_TEXT}),
                )
                .await?,
            "unauthenticated",
        );
        denied(
            &owner
                .call(
                    Some(&rem_token),
                    "events",
                    json!({"op": "wait", "since": 0, "timeout_ms": 50}),
                )
                .await?,
            "unauthenticated",
        );
        assert_eq!(
            ok(owner.call(Some(&plain_token), "account", json!({"op": "whoami"})).await?)["username"],
            "host"
        );
        assert_eq!(
            ok(owner
                .call(Some(&owner_session), "account", json!({"op": "whoami"}))
                .await?)["username"],
            "host"
        );

        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn periodic_maintenance_prunes_expired_remembered_sessions_and_presence() -> Result<()> {
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let hooks = product::PresenceHooks::default();
        hooks.set_pause_maintenance(true);
        let host = Host::start_with_hooks(&dir, None, hooks.clone()).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Host"))
            .await?);
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "upgrade", "username": "host", "password": PASSWORD}),
            )
            .await?);

        let plain_token = ok(owner
            .call(
                None,
                "account",
                json!({"op": "sign_in", "username": "host", "password": PASSWORD}),
            )
            .await?)["token"]
            .as_str()
            .context("plain token")?
            .to_owned();
        let rem_expired = ok(owner
            .call(
                None,
                "account",
                json!({
                    "op": "sign_in",
                    "username": "host",
                    "password": PASSWORD,
                    "remember_device": true,
                }),
            )
            .await?)["token"]
            .as_str()
            .context("expired remembered token")?
            .to_owned();
        let rem_active = ok(owner
            .call(
                None,
                "account",
                json!({
                    "op": "sign_in",
                    "username": "host",
                    "password": PASSWORD,
                    "remember_device": true,
                }),
            )
            .await?)["token"]
            .as_str()
            .context("active remembered token")?
            .to_owned();

        // Populate a live workspace_presence row for the soon-to-expire remembered session.
        ok(owner
            .call(
                Some(&rem_expired),
                "account",
                json!({
                    "op": "online_members",
                    "client_id": "rem-expired-client",
                    "voice_channel": null,
                }),
            )
            .await?);

        let mut input = Vec::with_capacity(b"noise/session".len() + 1 + rem_expired.len());
        input.extend_from_slice(b"noise/session");
        input.push(0);
        input.extend_from_slice(rem_expired.as_bytes());
        let rem_expired_hash = ring::digest::digest(&ring::digest::SHA256, &input)
            .as_ref()
            .to_vec();
        let past = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64
            - 5;
        {
            let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
            db.busy_timeout(Duration::from_secs(5))?;
            let updated = db.execute(
                "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
                rusqlite::params![past, &rem_expired_hash],
            )?;
            assert_eq!(updated, 1);
        }

        // Expired token is refused on read-only whoami and sign_out without writing on the hot path.
        denied(
            &owner
                .call(Some(&rem_expired), "account", json!({"op": "whoami"}))
                .await?,
            "unauthenticated",
        );
        denied(
            &owner
                .call(Some(&rem_expired), "account", json!({"op": "sign_out"}))
                .await?,
            "unauthenticated",
        );
        {
            let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
            db.busy_timeout(Duration::from_secs(5))?;
            let still_in_sessions: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE token_hash = ?1)",
                [&rem_expired_hash],
                |r| r.get(0),
            )?;
            let still_in_presence: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspace_presence WHERE token_hash = ?1)",
                [&rem_expired_hash],
                |r| r.get(0),
            )?;
            assert!(still_in_sessions);
            assert!(still_in_presence);
        }

        // Trigger one periodic maintenance pass and verify bounded cleanup removes
        // the expired session and cascades session_expiries + workspace_presence.
        let runs = hooks.maintenance_runs();
        hooks.tick_maintenance();
        let deadline = Instant::now() + WAIT;
        while hooks.maintenance_runs() == runs {
            ensure!(Instant::now() < deadline, "maintenance pass did not run");
            sleep(Duration::from_millis(5)).await;
        }
        {
            let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
            db.busy_timeout(Duration::from_secs(5))?;
            for table in ["sessions", "session_expiries", "workspace_presence"] {
                let present: bool = db.query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE token_hash = ?1)"),
                    [&rem_expired_hash],
                    |r| r.get(0),
                )?;
                assert!(!present, "maintenance must clear expired row from {table}");
            }
        }

        // Unexpired remembered session, plain sign-in, and initial session stay valid.
        for live in [&rem_active, &plain_token, &owner_session] {
            assert_eq!(
                ok(owner.call(Some(live), "account", json!({"op": "whoami"})).await?)["username"],
                "host"
            );
        }

        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_cuts_live_voice_and_video_when_remembered_session_expires() -> Result<()> {
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let hooks = product::PresenceHooks::default();
        hooks.set_pause_maintenance(true);
        let host = Host::start_with_hooks(&dir, None, hooks.clone()).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Host"))
            .await?);
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "upgrade", "username": "host", "password": PASSWORD}),
            )
            .await?);

        let plain_token = ok(owner
            .call(
                None,
                "account",
                json!({"op": "sign_in", "username": "host", "password": PASSWORD}),
            )
            .await?)["token"]
            .as_str()
            .context("plain token")?
            .to_owned();
        let rem_expiring = ok(owner
            .call(
                None,
                "account",
                json!({
                    "op": "sign_in",
                    "username": "host",
                    "password": PASSWORD,
                    "remember_device": true,
                }),
            )
            .await?)["token"]
            .as_str()
            .context("expiring remembered token")?
            .to_owned();
        let rem_active = ok(owner
            .call(
                None,
                "account",
                json!({
                    "op": "sign_in",
                    "username": "host",
                    "password": PASSWORD,
                    "remember_device": true,
                }),
            )
            .await?)["token"]
            .as_str()
            .context("active remembered token")?
            .to_owned();

        // Open live voice publish, video publish, and watch media on the expiring remembered
        // session, plus live watch connections on a plain session and an unexpired remembered one.
        let voice_ch = accounts::GENERAL_VOICE;
        let exp_voice = media(&host, &rem_expiring, voice_ch, json!({"kind": "audio", "track": 1})).await?;
        let exp_video = media(&host, &rem_expiring, voice_ch, json!({"kind": "video", "track": 2})).await?;
        let exp_watch = media(&host, &rem_expiring, voice_ch, json!({"kind": "watch", "tracks": [1, 2]})).await?;
        let plain_watch = media(&host, &plain_token, voice_ch, json!({"kind": "watch", "tracks": []})).await?;
        let active_watch = media(&host, &rem_active, voice_ch, json!({"kind": "watch", "tracks": []})).await?;

        let hash_token = |tok: &str| {
            let mut input = Vec::with_capacity(b"noise/session".len() + 1 + tok.len());
            input.extend_from_slice(b"noise/session");
            input.push(0);
            input.extend_from_slice(tok.as_bytes());
            ring::digest::digest(&ring::digest::SHA256, &input)
                .as_ref()
                .to_vec()
        };
        let past = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64
            - 5;
        {
            let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
            db.busy_timeout(Duration::from_secs(5))?;
            assert_eq!(
                db.execute(
                    "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
                    rusqlite::params![past, hash_token(&rem_expiring)],
                )?,
                1
            );
        }

        // No client timers, no sign_out, no unrelated Product::change — one periodic
        // maintenance pass cuts all expired voice/video/watch connections with ACCESS_ENDED.
        let run_maint = || async {
            let runs = hooks.maintenance_runs();
            hooks.tick_maintenance();
            let deadline = Instant::now() + WAIT;
            while hooks.maintenance_runs() == runs {
                ensure!(Instant::now() < deadline, "maintenance pass did not run");
                sleep(Duration::from_millis(5)).await;
            }
            Ok::<(), anyhow::Error>(())
        };
        run_maint().await?;

        expect_closed(&exp_voice, ACCESS_ENDED).await;
        expect_closed(&exp_video, ACCESS_ENDED).await;
        expect_closed(&exp_watch, ACCESS_ENDED).await;
        let (_, rejoin) = join_media(
            &host,
            Some(&rem_expiring),
            voice_ch,
            json!({"kind": "watch", "tracks": []}),
        )
        .await?;
        denied(&rejoin, "unauthenticated");

        // Unrelated live media on plain and unexpired remembered sessions stays open.
        assert_live_viewer(&plain_watch, &[]).await;
        assert_live_viewer(&active_watch, &[]).await;

        // Even when a subsequent sign_in already pruned the expired DB row (so maintenance
        // itself prunes 0 rows), maintenance still closes the stale live media connection.
        let rem_prepruned = ok(owner
            .call(
                None,
                "account",
                json!({
                    "op": "sign_in",
                    "username": "host",
                    "password": PASSWORD,
                    "remember_device": true,
                }),
            )
            .await?)["token"]
            .as_str()
            .context("prepruned remembered token")?
            .to_owned();
        let prepruned_voice =
            media(&host, &rem_prepruned, voice_ch, json!({"kind": "audio", "track": 3})).await?;
        {
            let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
            db.busy_timeout(Duration::from_secs(5))?;
            assert_eq!(
                db.execute(
                    "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
                    rusqlite::params![past, hash_token(&rem_prepruned)],
                )?,
                1
            );
        }
        // Another sign_in prunes the expired DB row without going through Product::change.
        ok(owner
            .call(
                None,
                "account",
                json!({"op": "sign_in", "username": "host", "password": PASSWORD}),
            )
            .await?);
        run_maint().await?;
        expect_closed(&prepruned_voice, ACCESS_ENDED).await;
        assert_live_viewer(&plain_watch, &[]).await;
        assert_live_viewer(&active_watch, &[]).await;

        plain_watch.close();
        active_watch.close();
        owner.close();
        host.stop().await
    })
    .await
}
