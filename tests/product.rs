//! End-to-end tests of the native product host: a real pinned QUIC endpoint
//! served by `product::serve`, driven by independent client endpoints.
//!
//! No external network: every endpoint binds 127.0.0.1. Every wait is bounded.
use std::{
    future::Future,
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
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(120);
const PASSWORD: &str = "correct horse battery";
/// Close code the host uses when a live media session loses channel access.
const ACCESS_ENDED: u32 = 4;

async fn bounded<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(TEST_LIMIT, work)
        .await
        .context("test exceeded its time limit")?
}

fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).unwrap();
    URL_SAFE_NO_PAD.encode(bytes)
}

fn hour_from_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3600
}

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
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(dir)?)?;
        let addr = endpoint.local_addr()?;
        let owned = dir.to_path_buf();
        let serving = endpoint.clone();
        let task = tokio::spawn(async move { product::serve(serving, &owned, budget).await });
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
        timeout(WAIT, self.endpoint.wait_idle())
            .await
            .context("endpoint not idle")?;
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
        let bodies: Vec<_> = synced["messages"].as_array().unwrap().iter().map(|m| m["body"].clone()).collect();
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
        let bodies: Vec<_> = history["messages"].as_array().unwrap().iter().map(|m| m["body"].clone()).collect();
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
        let too_many: Vec<u8> = (0..=16).collect();
        denied(&probe.call(Some(&guest_session), "media", media_command(voice, watch(&too_many))).await?, "invalid_input:tracks");
        let private = ok(owner
            .call(Some(&owner_session), "account", json!({"op": "create_channel", "name": "backstage", "kind": "voice", "private": true}))
            .await?)["channel_id"]
            .as_i64()
            .context("channel id")?;
        // Private channels require a grant for everyone, the owner included.
        denied(&probe.call(Some(&owner_session), "media", media_command(private, watch(&[1]))).await?, "forbidden");
        denied(&probe.call(Some(&guest_session), "media", media_command(private, watch(&[1]))).await?, "forbidden");
        denied(&probe.call(Some(&guest_session), "rendition", json!({"channel":private,"source":1,"height":180,"fps":15,"kbps":600})).await?, "forbidden");
        denied(&probe.call(Some(&guest_session), "media", json!({"channel":voice,"role":watch(&[1]),"worker":{"operator":"guest","source":1}})).await?, "forbidden");
        assert_eq!(product::request(&probe.conn, b"PING").await?, b"PONG");
        probe.close();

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
        let who = ok(owner.call(Some(&owner_token), "account", json!({"op":"whoami"})).await?);
        assert_eq!(who["media_audio_sources"], true);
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
                    .call(Some(&owner_session), "account", json!({"op": "grant_channel", "role_id": role_id, "channel_id": channel}))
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
            .call(Some(&owner_session), "account", json!({"op": "revoke_channel", "role_id": stage, "channel_id": channel}))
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
        ok(owner.call(Some(&owner_session), "account", json!({"op": "remove_member", "member_id": e_id})).await?);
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
                control::next_keyframe_target(&publisher.conn, 50_000)
            )
            .await??,
            37_500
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

        // 1. Single-active-client takeover + media eviction
        let p1 = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "online_members", "client_id": "alice-desktop", "takeover": true}),
            )
            .await?);
        assert_eq!(p1["superseded"], false);
        assert_eq!(p1["evicted_other"], false);

        // Alice publishes a voice track on device 1
        let alice_media = media(
            &host,
            &alice_session,
            voice_ch,
            json!({"kind": "audio", "track": 1, "codec": "opus", "audio_source": {"kind": "microphone"}}),
        )
        .await?;

        // Alice opens device 2 (web) with takeover: true -> evicts device 1
        let p2 = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "online_members", "client_id": "alice-web", "takeover": true}),
            )
            .await?);
        assert_eq!(p2["superseded"], false);
        assert_eq!(p2["evicted_other"], true);

        // Device 1's background heartbeat (takeover: false) now sees superseded: true
        let p1_after = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "online_members", "client_id": "alice-desktop", "takeover": false}),
            )
            .await?);
        assert_eq!(p1_after["superseded"], true);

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
        // 30 frames (600ms) of minimal valid Opus silence TOC frames (0xF8 0xFF 0xFE)
        for _ in 0..30 {
            let pkt: [u8; 3] = [0xF8, 0xFF, 0xFE];
            opus_stream.extend_from_slice(&(pkt.len() as u16).to_le_bytes());
            opus_stream.extend_from_slice(&pkt);
        }
        let chunk_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &opus_stream);
        let began = ok(client
            .call(
                Some(&alice_session),
                "account",
                json!({"op": "begin_soundboard_upload", "name": "Airhorn", "emoji": "📯", "duration_ms": 600, "volume": 100}),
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
                json!({"op": "commit_soundboard_upload", "clip_id": clip_id, "frame_count": 30, "duration_ms": 600}),
            )
            .await?);

        let sb_list = ok(client
            .call(Some(&bob_session), "account", json!({"op": "list_soundboard"}))
            .await?);
        assert_eq!(sb_list["clips"].as_array().unwrap().len(), 1);
        assert_eq!(sb_list["clips"][0]["name"], "Airhorn");

        // Bob listens in voice channel and triggers soundboard clip
        let bob_watch = media(&host, &bob_session, voice_ch, json!({"kind": "watch", "tracks": []})).await?;
        let played = ok(client
            .call(
                Some(&bob_session),
                "soundboard",
                json!({"op": "play", "channel_id": voice_ch, "clip_id": clip_id}),
            )
            .await?);
        let sb_track = played["track"].as_u64().unwrap() as u8;
        assert!(sb_track >= 250);

        // Presence reports soundboard track + active soundboard metadata
        let pres = ok(client
            .call(Some(&bob_session), "presence", json!({"channel": voice_ch}))
            .await?);
        assert_eq!(pres["soundboard"]["clip_id"], clip_id);
        assert!(pres["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["track"] == sb_track && t["audio_kind"] == "soundboard"));

        // Bob subscribes to soundboard track and receives real audio datagram
        control::subscribe(&bob_watch.conn, &[sb_track]).await?;
        let dgram = tokio::time::timeout(Duration::from_secs(2), bob_watch.conn.read_datagram())
            .await??;
        assert!(!dgram.is_empty());

        let stopped = ok(client
            .call(
                Some(&bob_session),
                "soundboard",
                json!({"op": "stop", "channel_id": voice_ch}),
            )
            .await?);
        assert_eq!(stopped["stopped"], true);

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

#[path = "product/background.rs"]
mod background;
#[path = "product/video.rs"]
mod client_video;
#[path = "product/offline.rs"]
mod offline;
#[path = "product/resize.rs"]
mod resize;
#[path = "product/upload_access.rs"]
mod upload_access;

#[cfg(feature = "opus-audio")]
#[path = "product/audio.rs"]
mod client_audio;
