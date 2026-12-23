//! Streaming v1 host transport (UX work package 8, "Host transport" in
//! `docs/ux-hillclimb/IMPLEMENTATION.md`) end to end: a real pinned QUIC
//! host with `NOISE_VOICE_PREVIEW` and `NOISE_STREAMING_V1` on through the
//! test hooks and a decimal video payload budget, driven by independent
//! publishers, watchers and occupants. Covers every `streaming` op, field
//! bound and refusal in the contract, the publisher-only allocation, the
//! revision and invalidation of grant changes, and the allocation examples
//! (decimal payload rates, each subscriber counted, viewers versus copies,
//! the consequence for another publisher).
//!
//! No external network: every endpoint binds 127.0.0.1. Every wait is bounded.
use std::{
    future::Future,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use noise_relay::{
    accounts, control,
    identity, product, transport,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::{Instant, sleep, timeout};

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(180);
const VOICE: i64 = accounts::GENERAL_VOICE;
/// The contract's example budget (decimal payload kbps).
const BUDGET: u32 = 81_000;

#[path = "support/host_basics.rs"]
mod host_basics;
use host_basics::{bounded, hour_from_now, random_secret};
#[path = "support/http_json.rs"]
mod http_json;
use http_json::http;

// ---------- Host and clients ----------

#[path = "support/pinned_host.rs"]
mod pinned_host;
use pinned_host::{Client, Host};

impl Drop for Client {
    fn drop(&mut self) {
        self.conn.close(0u8.into(), b"client dropped");
    }
}

fn ok(response: Value) -> Value {
    assert_eq!(response["ok"], true, "expected success, got {response}");
    response["result"].clone()
}

fn denied(response: &Value, code: &str) {
    assert_eq!(response["ok"], false, "expected `{code}`, got {response}");
    assert_eq!(response["error"], code, "expected `{code}`, got {response}");
}

/// A host with previews and streaming v1 on, and its owner.
struct Rig {
    _temp: TempDir,
    dir: PathBuf,
    host: Option<Host>,
    owner: Client,
    owner_session: String,
    hooks: product::PresenceHooks,
}

impl Rig {
    async fn new() -> Result<Self> {
        Self::with(Some(BUDGET), |hooks| hooks).await
    }

    async fn with(
        budget: Option<u32>,
        configure: impl Fn(product::PresenceHooks) -> product::PresenceHooks,
    ) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let mut db = product::open_store(&dir, true)?;
        let invite = accounts::bootstrap(&mut db)?["invite"]
            .as_str()
            .context("owner invite")?
            .to_owned();
        drop(db);
        let hooks = configure(
            product::PresenceHooks::default()
                .with_voice_preview(true)
                .with_streaming(true),
        );
        let host = Host::start(&dir, budget, hooks.clone()).await?;
        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(
                None,
                "account",
                json!({"op":"join","invite":invite,"join_secret":owner_session,"display_name":"Host"}),
            )
            .await?);
        Ok(Self {
            _temp: temp,
            dir,
            host: Some(host),
            owner,
            owner_session,
            hooks,
        })
    }

    fn host(&self) -> &Host {
        self.host.as_ref().expect("host running")
    }

    async fn stop(mut self) -> Result<()> {
        self.owner.close();
        self.host.take().context("host running")?.stop().await
    }

    async fn call(&self, session: &str, area: &str, command: Value) -> Result<Value> {
        self.owner.call(Some(session), area, command).await
    }

    async fn owner(&self, area: &str, command: Value) -> Result<Value> {
        Ok(ok(self.call(&self.owner_session, area, command).await?))
    }

    async fn owner_id(&self) -> Result<i64> {
        self.owner("account", json!({"op":"whoami"})).await?["member_id"]
            .as_i64()
            .context("owner id")
    }

    /// A new member; returns (session, member id).
    async fn member(&self, name: &str) -> Result<(String, i64)> {
        let invite = self
            .owner(
                "account",
                json!({"op":"create_invite","expires_at":hour_from_now(),"max_uses":1}),
            )
            .await?["invite"]
            .as_str()
            .context("invite")?
            .to_owned();
        let session = random_secret();
        let joined = ok(self
            .owner
            .call(
                None,
                "account",
                json!({"op":"join","invite":invite,"join_secret":session,"display_name":name}),
            )
            .await?);
        Ok((session, joined["member_id"].as_i64().context("member id")?))
    }

    /// A second session of the member behind `session` (a sign-in).
    async fn second_session(&self, session: &str, username: &str) -> Result<String> {
        ok(self
            .call(
                session,
                "account",
                json!({"op":"upgrade","username":username,"password":"correct horse battery"}),
            )
            .await?);
        let signed = ok(self
            .owner
            .call(
                None,
                "account",
                json!({"op":"sign_in","username":username,"password":"correct horse battery"}),
            )
            .await?);
        Ok(signed["token"].as_str().context("token")?.to_owned())
    }

    /// A private voice room only the owner may join.
    async fn private_room(&self, name: &str) -> Result<i64> {
        let room = self
            .owner(
                "account",
                json!({"op":"create_channel","name":name,"kind":"voice","private":true}),
            )
            .await?["channel_id"]
            .as_i64()
            .context("channel id")?;
        let role = self
            .owner("account", json!({"op":"create_role","name":format!("{name}-crew")}))
            .await?["role_id"]
            .as_i64()
            .context("role id")?;
        self.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
        )
        .await?;
        let owner = self.owner_id().await?;
        self.owner(
            "account",
            json!({"op":"assign_role","role_id":role,"member_id":owner}),
        )
        .await?;
        Ok(room)
    }

    async fn voice_room(&self, name: &str) -> Result<i64> {
        self.owner(
            "account",
            json!({"op":"create_channel","name":name,"kind":"voice","private":false}),
        )
        .await?["channel_id"]
            .as_i64()
            .context("channel id")
    }

    async fn presence(&self, session: &str, room: i64) -> Result<Value> {
        Ok(ok(self
            .call(session, "presence", json!({"channel": room}))
            .await?))
    }

    async fn streaming(&self, session: &str, command: Value) -> Result<Value> {
        self.call(session, "streaming", command).await
    }

    /// The owner's projection for `requested` kbps in `room`.
    async fn project(&self, room: i64, requested: u32) -> Result<Value> {
        Ok(ok(self
            .streaming(&self.owner_session, preview(room, requested))
            .await?))
    }

    /// Join `room` (or leave voice with `None`) from `client`.
    async fn heartbeat(&self, session: &str, client: &str, room: Option<i64>) -> Result<()> {
        ok(self
            .call(
                session,
                "account",
                json!({"op":"online_members","client_id":client,"voice_channel":room,"takeover":true}),
            )
            .await?);
        Ok(())
    }

    /// A legacy heartbeat (no single-client takeover): the member may hold
    /// leases from several clients at once.
    async fn heartbeat_legacy(&self, session: &str, client: &str, room: Option<i64>) -> Result<()> {
        ok(self
            .call(
                session,
                "account",
                json!({"op":"online_members","client_id":client,"voice_channel":room}),
            )
            .await?);
        Ok(())
    }

    /// A private voice room whose own role `member` (and the owner) holds;
    /// returns (room, role).
    async fn crew_room(&self, name: &str, member: i64) -> Result<(i64, i64)> {
        let room = self
            .owner(
                "account",
                json!({"op":"create_channel","name":name,"kind":"voice","private":true}),
            )
            .await?["channel_id"]
            .as_i64()
            .context("channel id")?;
        let role = self
            .owner("account", json!({"op":"create_role","name":format!("{name}-crew")}))
            .await?["role_id"]
            .as_i64()
            .context("role id")?;
        self.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
        )
        .await?;
        for who in [self.owner_id().await?, member] {
            self.owner(
                "account",
                json!({"op":"assign_role","role_id":role,"member_id":who}),
            )
            .await?;
        }
        Ok((room, role))
    }

    /// `member`'s av1 decoder state in the owner's projection of `room`.
    async fn decoder(&self, room: i64, member: i64) -> Result<Value> {
        Ok(self.project(room, 15_000).await?["decoders"]
            .as_array()
            .and_then(|d| d.iter().find(|d| d["member_id"] == member).cloned())
            .map_or(Value::Null, |d| d["state"].clone()))
    }

    /// A media session (publish or watch) on its own connection.
    async fn media(&self, session: &str, room: i64, role: Value) -> Result<Client> {
        let client = Client::connect(self.host()).await?;
        let reply = client
            .call(Some(session), "media", json!({"channel": room, "role": role}))
            .await?;
        assert_eq!(ok(reply)["channel"], room);
        Ok(client)
    }

    /// A root video publication on `track` whose publisher asks for `kbps`.
    async fn publish(&self, session: &str, room: i64, track: u8, kbps: u32) -> Result<Client> {
        let client = self.media(session, room, video(track)).await?;
        control::video_target(&client.conn, kbps).await?;
        Ok(client)
    }

    /// A media join's raw reply, for refusals.
    async fn join(&self, session: &str, room: i64, role: Value) -> Result<Value> {
        let client = Client::connect(self.host()).await?;
        client
            .call(Some(session), "media", json!({"channel": room, "role": role}))
            .await
    }

    async fn watch(&self, session: &str, room: i64, tracks: &[u8]) -> Result<Client> {
        self.media(session, room, json!({"kind":"watch","tracks":tracks}))
            .await
    }

    /// The caller's occupancy id in `room`.
    async fn occupancy(&self, session: &str, room: i64, member: i64) -> Result<u64> {
        let presence = self.presence(session, room).await?;
        presence["voice_preview"]["members"]
            .as_array()
            .and_then(|m| m.iter().find(|m| m["member_id"] == member))
            .and_then(|m| m["occupancy"].as_u64())
            .with_context(|| format!("no occupancy for {member}: {presence}"))
    }

    async fn report(
        &self,
        session: &str,
        room: i64,
        occupancy: Value,
        client: &str,
        reports: Value,
    ) -> Result<Value> {
        self.streaming(
            session,
            json!({"op":"report_decoders","channel":room,"occupancy":occupancy,
                "client_id":client,"reports":reports}),
        )
        .await
    }

    /// The preview cursor now.
    async fn preview_cursor(&self, session: &str) -> Result<(u64, u64)> {
        let page = ok(self
            .call(session, "events", json!({"op":"wait","since":0,"timeout_ms":0}))
            .await?);
        Ok((
            page["seq"].as_u64().context("seq")?,
            page["preview_seq"].as_u64().context("preview_seq")?,
        ))
    }

    /// Follow `session`'s event cursors until a preview invalidation of
    /// `room` arrives (bounded).
    async fn told(&self, session: &str, (mut seq, mut cursor): (u64, u64), room: i64) -> Result<bool> {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            let page = ok(self
                .call(
                    session,
                    "events",
                    json!({"op":"wait","since":seq,"preview_since":cursor,"timeout_ms":1000}),
                )
                .await?);
            if page["events"]
                .as_array()
                .is_some_and(|e| e.iter().any(|e| e["preview"] == true && e["channel_id"] == room))
            {
                return Ok(true);
            }
            seq = page["seq"].as_u64().context("seq")?;
            cursor = page["preview_seq"].as_u64().context("preview_seq")?;
        }
        Ok(false)
    }

    /// Whether a preview invalidation of `room` reaches `session` within
    /// `within` (one bounded wait).
    async fn told_within(&self, session: &str, (seq, cursor): (u64, u64), room: i64, within: Duration) -> Result<bool> {
        let page = ok(self
            .call(
                session,
                "events",
                json!({"op":"wait","since":seq,"preview_since":cursor,"timeout_ms":within.as_millis() as u64}),
            )
            .await?);
        Ok(page["events"]
            .as_array()
            .is_some_and(|e| e.iter().any(|e| e["preview"] == true && e["channel_id"] == room)))
    }

    /// `member`'s occupancy in `room` as the owner's presence lists it, if
    /// they are listed.
    async fn listed_occupancy(&self, room: i64, member: i64) -> Result<Option<u64>> {
        let presence = self.presence(&self.owner_session, room).await?;
        Ok(presence["voice_preview"]["members"]
            .as_array()
            .and_then(|m| m.iter().find(|m| m["member_id"] == member))
            .and_then(|m| m["occupancy"].as_u64()))
    }

    async fn http_addr(&self) -> Result<SocketAddr> {
        let status = ok(product::local_admin(&self.dir, json!({"op":"status"})).await?);
        Ok(status["listeners"]["http"]
            .as_str()
            .context("http listener")?
            .parse()?)
    }
}

fn video(track: u8) -> Value {
    json!({"kind":"video","track":track,"codec":"av1",
        "format":{"width":1280,"height":720,"fps":30,"color":"sdr"}})
}

fn preview(room: i64, requested: u32) -> Value {
    json!({"op":"preview","channel":room,"requested_kbps":requested,"codec":"av1",
        "width":2560,"height":1440,"fps":60})
}

fn root(presence: &Value, track: u8) -> Value {
    presence["tracks"]
        .as_array()
        .and_then(|t| {
            t.iter()
                .find(|t| t["track"] == track && t["kind"] == "video" && t["rendition_of"].is_null())
                .cloned()
        })
        .unwrap_or(Value::Null)
}

fn rev(presence: &Value) -> u64 {
    presence["voice_preview"]["preview_rev"]
        .as_u64()
        .expect("preview_rev")
}

/// Poll `read` until `done` holds (bounded).
async fn until<F, Fut>(what: &str, read: F, done: impl Fn(&Value) -> bool) -> Result<Value>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let deadline = Instant::now() + WAIT;
    loop {
        let value = read().await?;
        if done(&value) {
            return Ok(value);
        }
        ensure!(Instant::now() < deadline, "{what} never held: {value}");
        sleep(Duration::from_millis(25)).await;
    }
}

/// A hold point a host thread blocks at (test hooks run on blocking
/// threads): `arm(n)` holds the next `n` arrivals until `release`.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    cv: Condvar,
}

#[derive(Default)]
struct GateState {
    armed: usize,
    reached: usize,
    released: bool,
}

impl Gate {
    fn arm(&self, n: usize) {
        *self.state.lock().unwrap() = GateState {
            armed: n,
            reached: 0,
            released: false,
        };
    }

    fn hit(&self) {
        let mut state = self.state.lock().unwrap();
        if state.armed == 0 {
            return;
        }
        state.armed -= 1;
        state.reached += 1;
        self.cv.notify_all();
        while !state.released {
            state = self.cv.wait(state).unwrap();
        }
    }

    fn release(&self) {
        self.state.lock().unwrap().released = true;
        self.cv.notify_all();
    }

    /// Release every hold for good (a failing test must not leave a host
    /// thread blocked).
    fn open(&self) {
        let mut state = self.state.lock().unwrap();
        state.armed = 0;
        state.released = true;
        self.cv.notify_all();
    }

    fn count(&self) -> usize {
        self.state.lock().unwrap().reached
    }

    async fn reached(&self, n: usize) -> Result<()> {
        let deadline = Instant::now() + WAIT;
        while self.state.lock().unwrap().reached < n {
            ensure!(Instant::now() < deadline, "the hold point was never reached");
            sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }
}

/// Opens its gates when dropped.
struct Opens(Vec<Arc<Gate>>);

impl Drop for Opens {
    fn drop(&mut self) {
        for gate in &self.0 {
            gate.open();
        }
    }
}

/// The hold points of a gated host.
struct Gates {
    /// A streaming write after its checks, before its write boundary.
    write: Arc<Gate>,
    /// A streaming write on the writer, after its access recheck, before
    /// the change.
    checked: Arc<Gate>,
    /// A presence read after its roster read and live capture.
    presence: Arc<Gate>,
    /// An access change after its commit, before its media cleanup
    /// (`before_changes_lock`).
    changes: Arc<Gate>,
}

impl Gates {
    fn opens(&self) -> Opens {
        Opens(vec![self.write.clone(), self.checked.clone(), self.presence.clone(), self.changes.clone()])
    }
}

/// A host with the [`Gates`] hold points.
async fn gated_rig() -> Result<(Rig, Gates)> {
    let gates = Gates {
        write: Arc::default(),
        checked: Arc::default(),
        presence: Arc::default(),
        changes: Arc::default(),
    };
    let (w, k, p, c) = (gates.write.clone(), gates.checked.clone(), gates.presence.clone(), gates.changes.clone());
    let rig = Rig::with(Some(BUDGET), move |hooks| {
        let (w, k, p, c) = (w.clone(), k.clone(), p.clone(), c.clone());
        hooks
            .with_preview_pause(Arc::new(move |point| {
                match point {
                    "streaming_write" => w.hit(),
                    "streaming_checked" => k.hit(),
                    "presence_live_captured" => p.hit(),
                    _ => {}
                }
                true
            }))
            .with_before_changes_lock(Arc::new(move || c.hit()))
    })
    .await?;
    Ok((rig, gates))
}

fn free_udp_port() -> Result<SocketAddr> {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0")?;
    Ok(socket.local_addr()?)
}

/// A browser offer for AV1 `track` in VOICE (published with `publish`,
/// watched otherwise) from a peer that never takes part in ICE: the
/// gateway answers and joins upstream, nothing more.
fn silent_offer(track: u8, publish: bool) -> Result<Value> {
    use str0m::{
        Candidate,
        media::{Direction as Flow, MediaKind},
    };
    let mut peer = str0m::RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .enable_av1(true)
        .build(std::time::Instant::now());
    peer.add_local_candidate(Candidate::host("127.0.0.1:9".parse()?, "udp")?);
    let mut api = peer.sdp_api();
    let flow = if publish { Flow::SendOnly } else { Flow::RecvOnly };
    let mid = api.add_media(MediaKind::Video, flow, None, None, None);
    let (offer, _pending) = api.apply().context("offer")?;
    let map = noise_relay::rtc::TrackMap {
        mid: mid.to_string(),
        track,
        generation: None,
        direction: if publish {
            noise_relay::rtc::Direction::Publish
        } else {
            noise_relay::rtc::Direction::Watch
        },
        kind: noise_relay::rtc::Kind::Video,
        codec: Some(noise_relay::rtc::Codec::Av1),
        audio_source: None,
    };
    Ok(json!({"channel": VOICE, "sdp": offer.to_sdp_string(), "tracks": [map]}))
}

/// A separate browser Opus offer for game audio linked to `video_track` in
/// `channel` (matching the browser source-change path that negotiates audio
/// on its own peer without `video_generation`).
fn silent_game_audio_offer(channel: i64, track: u8, video_track: u8) -> Result<Value> {
    use str0m::{
        Candidate,
        media::{Direction as Flow, MediaKind},
    };
    let mut peer = str0m::RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .build(std::time::Instant::now());
    peer.add_local_candidate(Candidate::host("127.0.0.1:9".parse()?, "udp")?);
    let mut api = peer.sdp_api();
    let mid = api.add_media(MediaKind::Audio, Flow::SendOnly, None, None, None);
    let (offer, _pending) = api.apply().context("offer")?;
    let map = noise_relay::rtc::TrackMap {
        mid: mid.to_string(),
        track,
        generation: None,
        direction: noise_relay::rtc::Direction::Publish,
        kind: noise_relay::rtc::Kind::Audio,
        codec: Some(noise_relay::rtc::Codec::Opus),
        audio_source: Some(noise_relay::rtc::AudioSource::Game { video_track }),
    };
    Ok(json!({"channel": channel, "sdp": offer.to_sdp_string(), "tracks": [map]}))
}

/// Open the private, pinned local worker endpoint as the rendition service
/// does and publish rendition track 238 of the 1280x720 `source`.
async fn rendition_worker(rig: &Rig, source: u8, generation: &Value) -> Result<Client> {
    rendition_worker_as(rig, &rig.owner_session, source, generation).await
}

/// [`rendition_worker`] for a root `session` published (a worker leg
/// carries its source's session).
async fn rendition_worker_as(rig: &Rig, session: &str, source: u8, generation: &Value) -> Result<Client> {
    let port: u16 = std::fs::read_to_string(rig.dir.join("admin.port"))?
        .trim()
        .parse()?;
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mode = transport::NativeTransport::Udp;
    let endpoint = mode.client(addr, identity::pinned_client_config_for(rig.host().fingerprint(), mode)?)?;
    let conn = timeout(WAIT, endpoint.connect(addr, identity::SERVER_NAME)?).await??;
    let local = Client { endpoint, conn };
    let key = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA256,
        &std::fs::read(rig.dir.join("private.der"))?,
    );
    let operator = URL_SAFE_NO_PAD.encode(ring::hmac::sign(&key, b"Noise local operator v1").as_ref());
    let reply = local
        .call(
            Some(session),
            "media",
            json!({"channel":VOICE,
                "role":{"kind":"video","codec":"av1","track":238,"format":{"width":640,"height":360,"fps":15,"color":"sdr"}},
                "worker":{"operator":operator,"source":source,"generation":generation,"input_size":[1280,720]}}),
        )
        .await?;
    ok(reply);
    Ok(local)
}

fn web_hooks(hooks: product::PresenceHooks) -> product::PresenceHooks {
    hooks.with_web(noise_relay::web::WebConfig::new(
        Some("127.0.0.1:0".parse().unwrap()),
        None,
    ))
}

/// The contract's room: Mara publishes 25000 kbps on track 21, Theo and
/// Jules (each their own session) watch it, all three hold voice leases.
struct Room {
    mara: (String, i64),
    theo: (String, i64),
    jules: (String, i64),
    _media: Vec<Client>,
}

async fn contract_room(rig: &Rig) -> Result<Room> {
    let mara = rig.member("Mara").await?;
    let jules = rig.member("Jules").await?;
    let theo = rig.member("Theo").await?;
    for (who, client) in [(&mara, "mara-tab"), (&theo, "theo-tab"), (&jules, "jules-tab")] {
        rig.heartbeat(&who.0, client, Some(VOICE)).await?;
    }
    let publisher = rig.publish(&mara.0, VOICE, 21, 25_000).await?;
    let a = rig.watch(&theo.0, VOICE, &[21]).await?;
    let b = rig.watch(&jules.0, VOICE, &[21]).await?;
    Ok(Room {
        mara,
        theo,
        jules,
        _media: vec![publisher, a, b],
    })
}

// ---------- Flag ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streaming_flag_off_is_stock() -> Result<()> {
    bounded(async {
        // Off, and on without room previews (which it needs): both stock.
        for (previews, streaming) in [(true, false), (false, true)] {
            let rig = Rig::with(Some(BUDGET), move |hooks| {
                hooks.with_voice_preview(previews).with_streaming(streaming)
            })
            .await?;
            let owner = rig.owner_session.clone();
            let _live = rig.publish(&owner, VOICE, 21, 25_000).await?;
            let presence = rig.presence(&owner, VOICE).await?;
            assert!(presence.get("streaming_version").is_none(), "{presence}");
            // The stock allocation: the publishing member.
            assert_eq!(root(&presence, 21)["allocation"]["requested_kbps"], 25_000);
            let generation = root(&presence, 21)["generation"].clone();
            for command in [
                preview(VOICE, 15_000),
                json!({"op":"report_decoders","channel":VOICE,"occupancy":1,"client_id":"x","reports":[]}),
                json!({"op":"set_publication","channel":VOICE,"track":21,"generation":1,"title":"x","requested_kbps":1}),
                json!({"op":"set_paused","channel":VOICE,"track":21,"generation":generation,"paused":true}),
                json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation}),
            ] {
                denied(&rig.streaming(&owner, command).await?, "invalid_request");
            }
            assert!(_live.conn.close_reason().is_none(), "end_publication ended nothing");
            // The audio-lane reservation is a streaming v1 field.
            let mut reserving = video(22);
            reserving["audio_track"] = json!(23);
            denied(&rig.join(&owner, VOICE, reserving).await?, "invalid_request");
            rig.stop().await?;
        }
        Ok(())
    })
    .await
}

// ---------- Presence ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_and_share_use_one_room_while_watching_is_independent() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let other = rig.voice_room("Studio").await?;
        let (sender, member) = rig.member("Sender").await?;
        let (friend, _) = rig.member("Friend").await?;
        let _source = rig.publish(&friend, other, 11, 12_000).await?;
        let _watch = rig.watch(&sender, other, &[11]).await?;
        let broadcast = rig.publish(&sender, VOICE, 21, 12_000).await?;
        let conflict = "conflict:voice_share_channel";
        denied(&rig.join(&sender, other, video(31)).await?, conflict);
        let join = json!({"op":"online_members","client_id":"web","voice_channel":other,"takeover":true});
        denied(&rig.call(&sender, "account", join).await?, conflict);
        rig.heartbeat(&sender, "web", Some(VOICE)).await?;
        let moved = rig.owner("account", json!({
            "op":"move_voice_member", "member_id":member, "channel_id":other
        })).await?;
        assert_eq!(moved["moved"], true);
        timeout(WAIT, broadcast.conn.closed()).await?;
        // A listener has no live microphone but still has a voice lease.
        denied(&rig.join(&sender, VOICE, video(31)).await?, conflict);
        let _same = rig.publish(&sender, other, 31, 12_000).await?;
        rig.owner("account", json!({"op":"disconnect_voice", "member_id":member})).await?;
        timeout(WAIT, _same.conn.closed()).await?;
        assert_eq!(root(&rig.presence(&friend, other).await?, 11)["viewers"], 1);
        Ok(())
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_quality_reports_are_bound_to_live_media_and_visible_only_in_owner_health() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (sender, _) = rig.member("Sender").await?;
        let (viewer, _) = rig.member("Viewer").await?;
        let _source = rig.publish(&sender, VOICE, 21, 18_000).await?;
        let own = rig.presence(&sender, VOICE).await?;
        assert_eq!(own["stream_quality_version"], 1);
        assert_eq!(own["stream_quality_playback"], true);
        assert_eq!(own["stream_quality_pressure"], true);
        assert_eq!(own["stream_quality_gaps"], true);
        assert_eq!(own["stream_quality_loss_peak"], true);
        assert_eq!(own["stream_quality_pipeline"], true);
        assert_eq!(own["stream_quality_game"], true);
        let generation = root(&own, 21)["generation"].as_u64().unwrap();
        let report = |path, id| json!({"op":"report_quality","channel":VOICE,"track":21,"generation":id,
            "sample":{"path":path,"metrics":{"fps":24,"kbps":3700,"width":960,"height":540}}});
        denied(&rig.streaming(&viewer, report("viewer", generation)).await?, "forbidden");
        let watch = rig.watch(&viewer, VOICE, &[21]).await?;
        denied(&rig.streaming(&viewer, report("browser", generation)).await?, "forbidden");
        denied(&rig.streaming(&sender, report("nvenc", generation + 1)).await?, "forbidden");
        let pipeline = json!({"span_ms":5012,"fresh":90,"repeats":11,"capture_age_ms":150,"minimized":false,
            "skipped":42,"expired":2,"short":1,"failed":0,
            "late":1,"delivered":98,"max_queue_us":5300,"max_ack_us":22000,"rtt_ms":12,
            "sent_packets":901,"lost_packets":2,
            "queue_cuts":0,"miss_cuts":1,"rollbacks":0,"drains":2,
            "peak":{"total_us":211000,"rate_us":100,"input_us":200000,"submit_us":800,"output_us":10000}});
        let mut native = report("nvenc", generation);
        native["sample"]["pipeline"] = pipeline.clone();
        let mut wrong = report("viewer", generation);
        wrong["sample"]["pipeline"] = pipeline.clone();
        denied(&rig.streaming(&viewer, wrong).await?, "invalid_request");
        let mut impossible = native.clone();
        impossible["sample"]["pipeline"]["peak"]["total_us"] = json!(1000);
        denied(&rig.streaming(&sender, impossible).await?, "invalid_request");
        for _ in 0..2 {
            ok(rig.streaming(&sender, native.clone()).await?);
            ok(rig.streaming(&viewer, report("viewer", generation)).await?);
        }
        let mut bad = report("viewer", generation);
        bad["sample"]["metrics"]["fps"] = json!(99999);
        denied(&rig.streaming(&viewer, bad).await?, "invalid_request");
        for metrics in [json!({"fps":24,"min_fps":25}), json!({"frame_age_ms":30,"max_frame_age_ms":29})] {
            let mut inconsistent = report("viewer", generation);
            inconsistent["sample"]["metrics"] = metrics;
            denied(&rig.streaming(&viewer, inconsistent).await?, "invalid_request");
        }
        let mut wrong_codec = report("browser", generation);
        for (role, current, peak) in [("browser", 20, 19), ("browser", 0, 10001), ("nvenc", 0, 5)] {
            let mut bad_peak = report(role, generation);
            bad_peak["sample"]["metrics"] = json!({"loss_bp":current,"max_loss_bp":peak});
            denied(&rig.streaming(&sender, bad_peak).await?, "invalid_request");
        }
        let mut wrong_role = report("browser", generation);
        for key in ["game_jitter_ms", "game_buffer_ms", "game_concealed_ms", "game_lost"] {
            let mut wrong = report("browser", generation);
            wrong["sample"]["metrics"][key] = json!(1);
            denied(&rig.streaming(&sender, wrong).await?, "invalid_request");
            let mut bad = report("viewer", generation);
            bad["sample"]["metrics"][key] = json!(10001);
            denied(&rig.streaming(&viewer, bad).await?, "invalid_request");
        }
        wrong_role["sample"]["metrics"]["max_callback_gap_ms"] = json!(420);
        denied(&rig.streaming(&sender, wrong_role).await?, "invalid_request");
        wrong_codec["sample"]["metrics"]["h264_qp"] = json!(38);
        denied(&rig.streaming(&sender, wrong_codec).await?, "invalid_request");
        let overview = json!({"op":"overview"});
        denied(&rig.call(&viewer, "health", overview.clone()).await?, "forbidden");
        let health = rig.owner("health", overview).await?;
        let samples = health["video"]["client_samples"].as_array().context("missing client samples")?;
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0]["path"], "nvenc");
        assert_eq!(samples[0]["pipeline"], pipeline);
        assert_eq!(samples[1]["path"], "viewer");
        assert_eq!(samples[1]["metrics"]["fps"], 24);
        assert_ne!(samples[0]["leg"], samples[1]["leg"]);
        for sample in samples {
            assert_eq!(sample["generation"], generation);
            let age = health["now_ms"].as_i64().unwrap() - sample["at_ms"].as_i64().unwrap();
            assert!((0..30_000).contains(&age), "unexpected report age {age}");
            for key in ["session", "member_id", "title", "peer", "channel"] {
                assert!(sample.get(key).is_none());
            }
        }
        assert!(rig.presence(&viewer, VOICE).await?.get("client_samples").is_none());
        // Reconnecting to the same track must not merge two legs or rate
        // limit the first observation from the replacement connection.
        drop(watch);
        until(
            "old watch gone",
            || rig.presence(&sender, VOICE),
            |p| root(p, 21)["viewers"] == 0,
        )
        .await?;
        denied(&rig.streaming(&viewer, report("viewer", generation)).await?, "forbidden");
        let _new_watch = rig.watch(&viewer, VOICE, &[21]).await?;
        let mut first = report("viewer", generation);
        first["sample"]["metrics"]["compositor_fps"] = json!(22);
        first["sample"]["metrics"]["playback_total"] = json!(960);
        denied(&rig.streaming(&viewer, first.clone()).await?, "invalid_request");
        first["sample"]["metrics"]["playback_dropped"] = json!(961);
        denied(&rig.streaming(&viewer, first.clone()).await?, "invalid_request");
        first["sample"]["metrics"]["playback_dropped"] = json!(38);
        first["sample"]["metrics"]["game_jitter_ms"] = json!(2);
        first["sample"]["metrics"]["game_buffer_ms"] = json!(20);
        first["sample"]["metrics"]["game_concealed_ms"] = json!(10);
        first["sample"]["metrics"]["game_lost"] = json!(0);
        ok(rig.streaming(&viewer, first).await?);
        let overview = rig.owner("health", json!({"op":"overview"})).await?;
        let later = overview["video"]["client_samples"].as_array().unwrap();
        assert_eq!(later.len(), 3);
        assert_ne!(later[1]["leg"], later[2]["leg"]);
        assert_eq!(later[2]["metrics"]["compositor_fps"], 22);
        assert_eq!(later[2]["metrics"]["playback_dropped"], 38);
        assert_eq!(later[2]["metrics"]["playback_total"], 960);
        assert_eq!(later[2]["metrics"]["game_jitter_ms"], 2);
        assert_eq!(later[2]["metrics"]["game_buffer_ms"], 20);
        assert_eq!(later[2]["metrics"]["game_concealed_ms"], 10);
        assert_eq!(later[2]["metrics"]["game_lost"], 0);
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_pressure_reports_bind_to_codec_path_and_interval() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (sender, _) = rig.member("Sender").await?;
        let mut role = video(21);
        role["codec"] = json!("h264");
        let _source = rig.media(&sender, VOICE, role).await?;
        let own = rig.presence(&sender, VOICE).await?;
        let generation = root(&own, 21)["generation"].as_u64().unwrap();
        let report = |path, qp, peak| json!({"op":"report_quality","channel":VOICE,"track":21,"generation":generation,
            "sample":{"path":path,"metrics":{"h264_qp":qp,"max_packet_delay_ms":peak,"packet_delay_ms":3}}});
        for invalid in [report("browser", 52, 4), report("browser", 51, 2),
            report("nvenc", 44, 3), report("viewer", 41, 12)] {
            denied(&rig.streaming(&sender, invalid).await?, "invalid_request");
        }
        ok(rig.streaming(&sender, report("browser", 51, 250)).await?);
        let health = rig.owner("health", json!({"op":"overview"})).await?;
        let metrics = &health["video"]["client_samples"][0]["metrics"];
        assert_eq!(metrics["max_packet_delay_ms"], 250);
        assert_eq!(metrics["h264_qp"], 51);
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_watches_on_one_session_report_separately() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (sender, _) = rig.member("Sender").await?;
        let (viewer, _) = rig.member("Viewer").await?;
        let _source = rig.publish(&sender, VOICE, 21, 18_000).await?;
        let own = rig.presence(&sender, VOICE).await?;
        let generation = root(&own, 21)["generation"].as_u64().unwrap();
        let mut watches = Vec::new();
        for _ in 0..2 {
            let client = Client::connect(rig.host()).await?;
            let reply = client.call(Some(&viewer), "media", json!({
                "channel":VOICE,"role":{"kind":"watch","tracks":[21]}
            })).await?;
            watches.push((client, ok(reply)));
        }
        let report = |key: Value, fps| json!({"op":"report_quality","channel":VOICE,
            "track":21,"generation":generation,
            "sample":{"path":"viewer","watch_id":key,"metrics":{"fps":fps}}});
        // A report without a handle cannot identify which leg it describes.
        let mut ambiguous = report(Value::Null, 30);
        ambiguous["sample"].as_object_mut().unwrap().remove("watch_id");
        denied(&rig.streaming(&viewer, ambiguous).await?, "forbidden");
        let a = watches[0].1["watch_id"].clone();
        let b = watches[1].1["watch_id"].clone();
        assert!(a.is_u64() && b.is_u64() && a != b);
        denied(&rig.streaming(&viewer, report(json!(u64::MAX), 20)).await?, "forbidden");
        ok(rig.streaming(&viewer, report(a.clone(), 60)).await?);
        ok(rig.streaming(&viewer, report(b, 25)).await?);
        let overview = rig.owner("health", json!({"op":"overview"})).await?;
        let samples = overview["video"]["client_samples"].as_array().unwrap();
        assert_eq!(samples.len(), 2);
        assert_ne!(samples[0]["leg"], samples[1]["leg"]);
        assert_eq!(samples[0]["metrics"]["fps"], 60);
        assert_eq!(samples[1]["metrics"]["fps"], 25);
        assert!(samples.iter().all(|s| s.get("watch_id").is_none()));
        assert!(samples.iter().all(|s| s["viewer_transport"] == "native"));
        let mut spoof = report(a, 30);
        spoof["sample"]["viewer_transport"] = json!("webrtc");
        denied(&rig.streaming(&viewer, spoof).await?, "invalid_request");
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn presence_advertises_version_and_private_allocation() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let mara_laptop = rig.second_session(&mara, "mara").await?;
        let _live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let own = rig.presence(&mara, VOICE).await?;
        assert_eq!(own["streaming_version"], 1);
        assert_eq!(
            root(&own, 21)["allocation"],
            json!({"requested_kbps":25000,"effective_kbps":0,"limiting_reason":"no_viewers"})
        );
        // Only the publishing session: not the member's other session, not
        // another member.
        for session in [&mara_laptop, &theo, &rig.owner_session] {
            let presence = rig.presence(session, VOICE).await?;
            assert_eq!(presence["streaming_version"], 1);
            assert!(root(&presence, 21).get("allocation").is_none(), "{presence}");
            assert_eq!(root(&presence, 21)["viewers"], 0);
        }
        let _watch = rig.watch(&theo, VOICE, &[21]).await?;
        let own = rig.presence(&mara, VOICE).await?;
        assert_eq!(
            root(&own, 21)["allocation"],
            json!({"requested_kbps":25000,"effective_kbps":25000})
        );
        assert_eq!(root(&own, 21)["viewers"], 1);
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewers_count_distinct_remote_sessions() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let theo_laptop = rig.second_session(&theo, "theo").await?;
        let _live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let viewers = || async {
            Ok::<_, anyhow::Error>(root(&rig.presence(&mara, VOICE).await?, 21)["viewers"].clone())
        };
        // Two receive peers of one session count once.
        let _a = rig.watch(&theo, VOICE, &[21]).await?;
        let _b = rig.watch(&theo, VOICE, &[21]).await?;
        assert_eq!(viewers().await?, 1);
        // Another session of the same member is another viewer (sessions,
        // not members).
        let c = rig.watch(&theo_laptop, VOICE, &[21]).await?;
        assert_eq!(viewers().await?, 2);
        // The publishing session's own receiver (a local preview) never counts.
        let _own = rig.watch(&mara, VOICE, &[21]).await?;
        assert_eq!(viewers().await?, 2);
        // A viewer's last receive peer closing drops it.
        c.close();
        until("the laptop's viewer gone", || async { viewers().await }, |v| *v == 1).await?;
        // The projection agrees: three copies, one remote session.
        let projected = rig.project(VOICE, 1_000).await?;
        let stream = &projected["current_streams"][0];
        assert_eq!((stream["copies"].clone(), stream["viewers"].clone()), (json!(3), json!(1)));
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grant_change_in_another_room_moves_revision() -> Result<()> {
    bounded(async {
        let rig = Rig::with(Some(30_000), |hooks| hooks).await?;
        let other = rig.voice_room("Stage").await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let (jules, _) = rig.member("Jules").await?;
        let _a = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let _w = rig.watch(&theo, VOICE, &[21]).await?;
        let first = until(
            "Mara's full grant",
            || rig.presence(&mara, VOICE),
            |p| root(p, 21)["allocation"]["effective_kbps"] == 25_000,
        )
        .await?;
        // Let the grants watcher settle on the Lounge first.
        sleep(Duration::from_millis(500)).await;
        let cursors = rig.preview_cursor(&mara).await?;
        // A stream in another room takes half the shared budget: nothing in
        // the Lounge changed but Mara's grant.
        let _b = rig.publish(&theo, other, 31, 25_000).await?;
        let _x = rig.watch(&jules, other, &[31]).await?;
        assert!(rig.told(&mara, cursors, VOICE).await?, "the Lounge was told");
        let after = until(
            "Mara's reduced grant",
            || rig.presence(&mara, VOICE),
            |p| root(p, 21)["allocation"]["effective_kbps"] == 15_000,
        )
        .await?;
        assert_eq!(
            root(&after, 21)["allocation"],
            json!({"requested_kbps":25000,"effective_kbps":15000,"limiting_reason":"server_upload"})
        );
        assert!(rev(&after) > rev(&first), "the revision moved with the grant");
        // An unchanged room reports the same revision twice.
        assert_eq!(rev(&rig.presence(&mara, VOICE).await?), rev(&after));
        rig.stop().await
    })
    .await
}

// ---------- Projection ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allocation_examples_decimal_payload_rates_and_consequence() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let room = contract_room(&rig).await?;
        let (mara, theo, jules) = (room.mara.1, room.theo.1, room.jules.1);
        // Two 25000 copies cost 50000. Two more at 15000 bring it to 80000
        // of 81000. Adding Mara reduces her grant to 18000 while the
        // proposal holds at 15000.
        let p = rig.project(VOICE, 15_000).await?;
        assert_eq!(p["codec"], "av1");
        assert_eq!(
            [&p["budget_kbps"], &p["current_kbps"], &p["projected_kbps"]],
            [&json!(81_000), &json!(50_000), &json!(80_000)]
        );
        let mut assumed = vec![theo, jules];
        assumed.sort_unstable();
        assert_eq!(p["assumed_viewers"], json!(assumed));
        assert_eq!([&p["grant_kbps"], &p["forwarded_kbps"]], [&json!(15_000), &json!(30_000)]);
        assert_eq!(
            p["current_streams"],
            json!([{"publisher":mara,"track":21,"grant_kbps":25000,"viewers":2,"copies":2}])
        );
        assert_eq!(
            p["consequence"],
            json!({"viewer":mara,"publisher":mara,"before_kbps":25000,"after_kbps":18000,"own_kbps":15000})
        );
        // A 30000 proposal can itself fall from 20250 to 16200.
        let sharp = rig.project(VOICE, 30_000).await?;
        assert_eq!(
            [&sharp["grant_kbps"], &sharp["forwarded_kbps"], &sharp["projected_kbps"]],
            [&json!(20_250), &json!(40_500), &json!(81_000)]
        );
        assert_eq!(
            sharp["consequence"],
            json!({"viewer":mara,"publisher":mara,"before_kbps":20250,"after_kbps":16200,"own_kbps":16200})
        );
        // The projection changes nothing: Mara's grant is still her target.
        let own = rig.presence(&room.mara.0, VOICE).await?;
        assert_eq!(root(&own, 21)["allocation"]["effective_kbps"], 25_000);
        // Without a cap the budget is null and every grant is its target.
        rig.stop().await?;
        let uncapped = Rig::with(None, |hooks| hooks).await?;
        let room = contract_room(&uncapped).await?;
        let p = uncapped.project(VOICE, 15_000).await?;
        assert_eq!(p["budget_kbps"], Value::Null);
        assert_eq!([&p["current_kbps"], &p["projected_kbps"]], [&json!(50_000), &json!(80_000)]);
        assert_eq!(p["consequence"], Value::Null, "nothing decreases");
        drop(room);
        uncapped.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn consequence_for_another_publisher_and_publishers_are_not_assumed() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let room = contract_room(&rig).await?;
        let (mara, theo, jules) = (room.mara.1, room.theo.1, room.jules.1);
        // Theo publishes too, unwatched: he is no assumed viewer, and the
        // lowest-id publisher with a voice lease takes the extra copy.
        let _second = rig.publish(&room.theo.0, VOICE, 22, 15_000).await?;
        let p = rig.project(VOICE, 50_000).await?;
        assert_eq!(p["assumed_viewers"], json!([jules]));
        assert_eq!(p["consequence"]["viewer"], mara.min(theo));
        let mut streams = vec![
            json!({"publisher":mara,"track":21,"grant_kbps":25000,"viewers":2,"copies":2}),
            json!({"publisher":theo,"track":22,"grant_kbps":0,"viewers":0,"copies":0}),
        ];
        streams.sort_by_key(|s| s["publisher"].as_i64());
        assert_eq!(p["current_streams"], json!(streams));
        assert_eq!(p["current_kbps"], 50_000, "an unwatched stream costs nothing");
        // A publisher without a voice lease is never the extra viewer: with
        // Mara's lease gone (she leaves voice, her stream stays), it is Theo.
        rig.heartbeat(&room.mara.0, "mara-tab", None).await?;
        let p = until(
            "Mara out of the room",
            || rig.project(VOICE, 50_000),
            |p| p["decoders"].as_array().is_some_and(|d| d.iter().all(|d| d["member_id"] != mara)),
        )
        .await?;
        assert_eq!(p["consequence"]["viewer"], theo);
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copies_versus_viewers_and_an_idle_publisher() -> Result<()> {
    bounded(async {
        let rig = Rig::with(Some(60_000), |hooks| hooks).await?;
        let (mara, mara_id) = rig.member("Mara").await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let (one, _) = rig.member("One").await?;
        let (two, _) = rig.member("Two").await?;
        let (obi, _) = rig.member("Obi").await?;
        let _a = rig.publish(&mara, VOICE, 21, 50_000).await?;
        let _b = rig.publish(&theo, VOICE, 22, 50_000).await?;
        // One session watches 21 through two receive peers: two copies that
        // share the session's budget, one viewer.
        let _w1 = rig.watch(&one, VOICE, &[21]).await?;
        let _w2 = rig.watch(&one, VOICE, &[21]).await?;
        let _w3 = rig.watch(&two, VOICE, &[22]).await?;
        // An idle publisher (nobody watches) costs nothing.
        let _idle = rig.publish(&obi, VOICE, 23, 40_000).await?;
        let p = rig.project(VOICE, 1_000).await?;
        let streams = p["current_streams"].as_array().context("streams")?;
        let of = |track: u8| streams.iter().find(|s| s["track"] == track).cloned().unwrap();
        assert_eq!(
            of(21),
            json!({"publisher":mara_id,"track":21,"grant_kbps":15000,"viewers":1,"copies":2})
        );
        assert_eq!(
            of(22),
            json!({"publisher":theo_id,"track":22,"grant_kbps":30000,"viewers":1,"copies":1})
        );
        assert_eq!(of(23)["copies"], 0);
        assert_eq!(of(23)["grant_kbps"], 0);
        // Each copy is counted: 2 × 15000 + 30000.
        assert_eq!(p["current_kbps"], 60_000);
        assert_eq!(
            root(&rig.presence(&mara, VOICE).await?, 21)["allocation"],
            json!({"requested_kbps":50000,"effective_kbps":15000,"limiting_reason":"server_upload"})
        );
        assert_eq!(
            root(&rig.presence(&obi, VOICE).await?, 23)["allocation"],
            json!({"requested_kbps":40000,"effective_kbps":0,"limiting_reason":"no_viewers"})
        );
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_lists_at_most_four_roots() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let mut live = Vec::new();
        for track in [25u8, 21, 24, 22, 23] {
            live.push(rig.publish(&mara, VOICE, track, 1_000).await?);
        }
        let p = rig.project(VOICE, 1_000).await?;
        let tracks: Vec<u64> = p["current_streams"]
            .as_array()
            .context("streams")?
            .iter()
            .map(|s| s["track"].as_u64().unwrap())
            .collect();
        assert_eq!(tracks, [21, 22, 23, 24], "four roots, by publisher then track");
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_bounds() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let base = preview(VOICE, 15_000);
        let with = |field: &str, value: Value| {
            let mut c = base.clone();
            c[field] = value;
            c
        };
        for (field, value) in [
            ("requested_kbps", json!(0)),
            ("requested_kbps", json!(1_000_001)),
            ("requested_kbps", json!(1.5)),
            ("requested_kbps", json!("15000")),
            ("requested_kbps", Value::Null),
            ("codec", json!("other")),
            ("codec", json!("AV1")),
            ("width", json!(0)),
            ("width", json!(7_681)),
            ("height", json!(4_321)),
            ("height", json!(-1)),
            ("fps", json!(0)),
            ("fps", json!(121)),
        ] {
            denied(&rig.streaming(&owner, with(field, value.clone())).await?, "invalid_request");
        }
        let mut missing = base.clone();
        missing.as_object_mut().unwrap().remove("fps");
        denied(&rig.streaming(&owner, missing).await?, "invalid_request");
        let mut unknown = base.clone();
        unknown["extra"] = json!(1);
        denied(&rig.streaming(&owner, unknown).await?, "invalid_request");
        // The bounds themselves, and every codec.
        for codec in ["av1", "h264", "vp9", "vp8", "h265"] {
            let edge = json!({"op":"preview","channel":VOICE,"requested_kbps":1_000_000,
                "codec":codec,"width":7680,"height":4320,"fps":120});
            assert_eq!(ok(rig.streaming(&owner, edge).await?)["codec"], codec);
        }
        ok(rig
            .streaming(
                &owner,
                json!({"op":"preview","channel":VOICE,"requested_kbps":1,"codec":"vp8","width":1,"height":1,"fps":1}),
            )
            .await?);
        rig.stop().await
    })
    .await
}

// ---------- Committed title and rate ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_publication_owner_generation_and_bounds() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let laptop = rig.second_session(&mara, "mara").await?;
        let _live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        let write = json!({"op":"set_publication","channel":VOICE,"track":21,
            "generation":generation,"title":"Selected picture","requested_kbps":5000});
        let with = |field: &str, value: Value| {
            let mut c = write.clone();
            c[field] = value;
            c
        };
        // Only the exact publishing session owns the root and generation.
        for session in [&theo, &laptop, &rig.owner_session] {
            denied(&rig.streaming(session, write.clone()).await?, "forbidden");
        }
        for (field, value) in [
            ("generation", json!(generation.as_u64().unwrap() + 1)),
            ("generation", json!(-1)),
            ("track", json!(22)),
            ("track", json!(300)),
            ("track", json!(-21)),
        ] {
            denied(&rig.streaming(&mara, with(field, value)).await?, "forbidden");
        }
        for (field, value) in [
            ("track", json!("21")),
            ("track", Value::Null),
            ("generation", json!(1.5)),
            ("title", json!("")),
            ("title", json!("x".repeat(129))),
            ("title", json!("line\nbreak")),
            ("title", json!(7)),
            ("title", Value::Null),
            ("requested_kbps", json!(0)),
            ("requested_kbps", json!(1_000_001)),
            ("requested_kbps", json!(2.5)),
            ("requested_kbps", Value::Null),
        ] {
            denied(&rig.streaming(&mara, with(field, value.clone())).await?, "invalid_request");
        }
        // Nothing changed.
        let unchanged = root(&rig.presence(&mara, VOICE).await?, 21);
        assert!(unchanged.get("title").is_none(), "{unchanged}");
        assert_eq!(unchanged["allocation"]["requested_kbps"], 25_000);
        // The bounds: 128 Unicode characters, 1 and 1000000 kbps.
        let long: String = "é".repeat(128);
        ok(rig.streaming(&mara, with("title", json!(long))).await?);
        assert_eq!(root(&rig.presence(&mara, VOICE).await?, 21)["title"], long);
        ok(rig.streaming(&mara, with("requested_kbps", json!(1))).await?);
        ok(rig.streaming(&mara, with("requested_kbps", json!(1_000_000))).await?);
        ok(rig.streaming(&mara, write.clone()).await?);
        let read = root(&rig.presence(&theo, VOICE).await?, 21);
        assert_eq!((read["title"].clone(), read["generation"].clone()), (json!("Selected picture"), generation));
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uncapped_live_quality_switch_wakes_the_waiting_encoder() -> Result<()> {
    bounded(async {
        let rig = Rig::with(None, |hooks| hooks).await?;
        let (sender, _) = rig.member("Sender").await?;
        let live = rig.publish(&sender, VOICE, 21, 15_000).await?;
        let generation = root(&rig.presence(&sender, VOICE).await?, 21)["generation"].clone();
        let commit = |kbps: u32| {
            rig.streaming(
                &sender,
                json!({"op":"set_publication","channel":VOICE,"track":21,"generation":generation,
                    "title":"Test capture","requested_kbps":kbps}),
            )
        };
        ok(commit(15_000).await?);
        for (old, new) in [(15_000, 30_000), (30_000, 15_000)] {
            // The helper changes its target before the desktop commits the
            // new publication. No viewer churn or keyframe should be needed.
            assert_eq!(control::video_target(&live.conn, new).await?, old);
            let pending = control::next_video_update(&live.conn, new, old);
            tokio::pin!(pending);
            assert!(timeout(Duration::from_millis(100), &mut pending).await.is_err());
            ok(commit(new).await?);
            assert_eq!(
                timeout(Duration::from_secs(2), pending).await.context("encoder still waiting after commit")??,
                (false, new)
            );
        }
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_publication_commits_the_allocator_target() -> Result<()> {
    bounded(async {
        let rig = Rig::with(Some(30_000), |hooks| hooks).await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let _watch = rig.watch(&theo, VOICE, &[21]).await?;
        let before = rig.presence(&mara, VOICE).await?;
        let generation = root(&before, 21)["generation"].clone();
        let cursors = rig.preview_cursor(&theo).await?;
        // Above the budget: the grant is recomputed at once.
        ok(rig
            .streaming(
                &mara,
                json!({"op":"set_publication","channel":VOICE,"track":21,"generation":generation,
                    "title":"Code editor","requested_kbps":40000}),
            )
            .await?);
        assert!(rig.told(&theo, cursors, VOICE).await?, "readers are told");
        let after = rig.presence(&mara, VOICE).await?;
        assert!(rev(&after) > rev(&before), "the revision moved");
        assert_eq!(root(&after, 21)["generation"], generation, "same generation");
        assert_eq!(
            root(&after, 21)["allocation"],
            json!({"requested_kbps":40000,"effective_kbps":30000,"limiting_reason":"server_upload"})
        );
        // The publisher's own control requests keep asking 25000; the
        // committed target wins in the relay's own offer.
        assert_eq!(control::video_target(&live.conn, 25_000).await?, 30_000);
        assert_eq!(
            root(&rig.presence(&mara, VOICE).await?, 21)["allocation"]["requested_kbps"],
            40_000
        );
        // A new publication on the same track starts from its own request.
        drop(live);
        until("the publication ended", || rig.presence(&mara, VOICE), |p| root(p, 21).is_null()).await?;
        let _again = rig.publish(&mara, VOICE, 21, 10_000).await?;
        let fresh = root(&rig.presence(&mara, VOICE).await?, 21);
        assert_ne!(fresh["generation"], generation);
        assert_eq!(fresh["allocation"]["requested_kbps"], 10_000);
        assert!(fresh.get("title").is_none(), "{fresh}");
        // The old generation is refused.
        denied(
            &rig.streaming(
                &mara,
                json!({"op":"set_publication","channel":VOICE,"track":21,"generation":generation,
                    "title":"Late","requested_kbps":5000}),
            )
            .await?,
            "forbidden",
        );
        rig.stop().await
    })
    .await
}

/// Native request (b): a root reserves its audio lane at start, even with
/// its audio Off, so a collision on either lane is refused at start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_root_reserves_its_audio_lane() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let root_with = |track: u8, lane: Value| {
            let mut role = video(track);
            role["audio_track"] = lane;
            role
        };
        let mic = |track: u8| json!({"kind":"audio","track":track,"codec":"opus","audio_source":{"kind":"microphone"}});
        let game = |track: u8, root: u8, generation: &Value| json!({"kind":"audio","track":track,"codec":"opus",
            "audio_source":{"kind":"game","video_track":root},"video_generation":generation});
        // Bounds: the lane is a u8 other than the video track; null is no lane.
        denied(&rig.join(&mara, VOICE, root_with(21, json!(21))).await?, "invalid_input:audio_track");
        denied(&rig.join(&mara, VOICE, root_with(21, json!(256))).await?, "invalid_request");
        denied(&rig.join(&mara, VOICE, root_with(21, json!("22"))).await?, "invalid_request");
        let plain = rig.media(&mara, VOICE, root_with(24, Value::Null)).await?;
        drop(plain);
        until("the plain root ended", || rig.presence(&mara, VOICE), |p| root(p, 24).is_null()).await?;

        let live = rig.media(&mara, VOICE, root_with(21, json!(22))).await?;
        control::video_target(&live.conn, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        // Either lane is taken: a video, a microphone, or another root's lane.
        for (who, role) in [
            (&theo, video(22)),
            (&theo, mic(22)),
            (&theo, video(21)),
            (&theo, root_with(23, json!(22))),
            (&theo, root_with(23, json!(21))),
            (&theo, root_with(22, json!(23))),
            (&theo, game(22, 21, &generation)),
            (&mara, mic(22)),
            (&mara, game(22, 23, &generation)),
        ] {
            denied(&rig.join(who, VOICE, role).await?, "track_busy");
        }
        // The owner's game audio bound to this root may use the lane.
        let audio = rig.media(&mara, VOICE, game(22, 21, &generation)).await?;
        drop(audio);
        // The reservation ends with the root.
        drop(live);
        until("the root ended", || rig.presence(&mara, VOICE), |p| root(p, 21).is_null()).await?;
        let mut taken = None;
        for _ in 0..50 {
            let reply = rig.join(&theo, VOICE, root_with(23, json!(22))).await?;
            if reply["ok"] == true {
                taken = Some(reply);
                break;
            }
            denied(&reply, "track_busy");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(taken.is_some(), "the lane was released");
        rig.stop().await
    })
    .await
}

// ---------- Decoder reports ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_decoders_bound_to_the_exact_lease() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let (mara, _) = rig.member("Mara").await?;
        let laptop = rig.second_session(&theo, "theo").await?;
        // Not in the room: no lease.
        denied(&rig.report(&theo, VOICE, json!(1), "theo-tab", json!([])).await?, "forbidden");
        rig.heartbeat(&theo, "theo-tab", Some(VOICE)).await?;
        let occupancy = rig.occupancy(&theo, VOICE, theo_id).await?;
        let av1 = json!([{"codec":"av1","state":"software"}]);
        // Missing proofs, a wrong id, a wrong client, another session of the
        // same member, another member: each forbidden.
        denied(
            &rig.streaming(&theo, json!({"op":"report_decoders","channel":VOICE,"reports":[]})).await?,
            "forbidden",
        );
        for (session, id, client) in [
            (&theo, json!(occupancy + 1), "theo-tab"),
            (&theo, json!(-1), "theo-tab"),
            (&theo, json!("x"), "theo-tab"),
            (&theo, json!(occupancy), "old-tab"),
            (&laptop, json!(occupancy), "theo-tab"),
            (&mara, json!(occupancy), "theo-tab"),
        ] {
            denied(&rig.report(session, VOICE, id, client, av1.clone()).await?, "forbidden");
        }
        // A refused report is not stored.
        let p = rig.project(VOICE, 15_000).await?;
        assert_eq!(p["decoders"], json!([{"member_id":theo_id,"state":"unknown"}]));
        ok(rig.report(&theo, VOICE, json!(occupancy), "theo-tab", av1).await?);
        let p = rig.project(VOICE, 15_000).await?;
        assert_eq!(p["decoders"], json!([{"member_id":theo_id,"state":"software"}]));
        assert_eq!(p["decoder_states"]["av1"], json!(["software"]));
        assert_eq!(p["decoder_states"]["h265"], json!(["unknown"]));
        assert_eq!(p["decoder_truncated"], false);
        // Another codec's estimate has no report for it.
        let mut h264 = preview(VOICE, 15_000);
        h264["codec"] = json!("h264");
        let p = ok(rig.streaming(&rig.owner_session, h264).await?);
        assert_eq!(p["decoders"], json!([{"member_id":theo_id,"state":"unknown"}]));
        // The caller's own report is not listed: decoders are other occupants'.
        let p = ok(rig.streaming(&theo, preview(VOICE, 15_000)).await?);
        assert_eq!(p["decoders"], json!([]));
        assert_eq!(p["decoder_states"]["av1"], json!([]));
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_decoders_bounds() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        rig.heartbeat(&theo, "tab", Some(VOICE)).await?;
        let id = json!(rig.occupancy(&theo, VOICE, theo_id).await?);
        let entry = |codec: &str, state: &str| json!({"codec":codec,"state":state});
        for reports in [
            json!([entry("av1", "hardware"), entry("av1", "software")]),
            json!([entry("av1", "yes")]),
            json!([entry("av2", "hardware")]),
            json!([{"codec":"av1","state":"hardware","extra":1}]),
            json!([{"codec":"av1"}]),
            json!(["av1"]),
            json!({"codec":"av1","state":"hardware"}),
            Value::Null,
            json!(vec![entry("av1", "hardware"); 6]),
            json!([entry("av1", "hardware"), entry("h264", "hardware"), entry("vp9", "hardware"),
                entry("vp8", "hardware"), entry("h265", "hardware"), entry("av1", "unknown")]),
        ] {
            denied(&rig.report(&theo, VOICE, id.clone(), "tab", reports.clone()).await?, "invalid_request");
        }
        // Five unique entries, every state, and an empty list.
        ok(rig
            .report(
                &theo,
                VOICE,
                id.clone(),
                "tab",
                json!([entry("av1", "hardware"), entry("h264", "software"), entry("vp9", "unsupported"),
                    entry("vp8", "unknown"), entry("h265", "hardware")]),
            )
            .await?);
        for (codec, state) in [("av1", "hardware"), ("h264", "software"), ("vp9", "unsupported"), ("vp8", "unknown"), ("h265", "hardware")] {
            let mut command = preview(VOICE, 15_000);
            command["codec"] = json!(codec);
            let p = ok(rig.streaming(&rig.owner_session, command).await?);
            assert_eq!(p["decoders"], json!([{"member_id":theo_id,"state":state}]), "{codec}");
            assert_eq!(p["decoder_states"][codec], json!([state]));
            assert_eq!(p["decoder_states"]["h265"], json!(["hardware"]));
        }
        // The exact lease's report is replaced, not merged.
        ok(rig.report(&theo, VOICE, id, "tab", json!([])).await?);
        let p = rig.project(VOICE, 15_000).await?;
        assert_eq!(p["decoders"], json!([{"member_id":theo_id,"state":"unknown"}]));
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decoder_report_expires_on_leave_rejoin_and_rebind() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let software = json!([{"codec":"av1","state":"software"}]);
        let state = || async {
            Ok::<_, anyhow::Error>(rig.project(VOICE, 15_000).await?["decoders"]
                .as_array()
                .and_then(|d| d.iter().find(|d| d["member_id"] == theo_id).cloned())
                .map_or(Value::Null, |d| d["state"].clone()))
        };
        rig.heartbeat(&theo, "tab-a", Some(VOICE)).await?;
        let first = rig.occupancy(&theo, VOICE, theo_id).await?;
        ok(rig.report(&theo, VOICE, json!(first), "tab-a", software.clone()).await?);
        assert_eq!(state().await?, "software");
        // Leave and rejoin from the same client: a new lease, unknown until
        // it reports, and the old proof refused.
        rig.heartbeat(&theo, "tab-a", None).await?;
        rig.heartbeat(&theo, "tab-a", Some(VOICE)).await?;
        let second = rig.occupancy(&theo, VOICE, theo_id).await?;
        assert!(second > first);
        assert_eq!(state().await?, "unknown");
        denied(&rig.report(&theo, VOICE, json!(first), "tab-a", software.clone()).await?, "forbidden");
        ok(rig.report(&theo, VOICE, json!(second), "tab-a", software.clone()).await?);
        assert_eq!(state().await?, "software");
        // A later client of the member supersedes the lease.
        rig.heartbeat(&theo, "tab-b", Some(VOICE)).await?;
        let third = rig.occupancy(&theo, VOICE, theo_id).await?;
        assert!(third > second);
        assert_eq!(state().await?, "unknown");
        denied(&rig.report(&theo, VOICE, json!(second), "tab-a", software.clone()).await?, "forbidden");
        denied(&rig.report(&theo, VOICE, json!(third), "tab-a", software.clone()).await?, "forbidden");
        ok(rig.report(&theo, VOICE, json!(third), "tab-b", software).await?);
        assert_eq!(state().await?, "software");
        // Restart: reports live in memory only.
        rig.stop().await
    })
    .await
}

// ---------- Refusals and replies ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusals_match_presence_and_replies_are_no_store() -> Result<()> {
    bounded(async {
        let rig = Rig::with(Some(BUDGET), web_hooks).await?;
        let owner = rig.owner_session.clone();
        let private = rig.private_room("Mods").await?;
        let (theo, _) = rig.member("Theo").await?;
        let _live = rig.publish(&owner, private, 21, 25_000).await?;
        let generation = root(&rig.presence(&owner, private).await?, 21)["generation"].clone();
        let ops = |room: i64| {
            [
                preview(room, 15_000),
                json!({"op":"report_decoders","channel":room,"occupancy":1,"client_id":"tab","reports":[]}),
                json!({"op":"set_publication","channel":room,"track":21,"generation":generation,
                    "title":"x","requested_kbps":1000}),
                // Malformed identity and fields: the room's refusal first.
                json!({"op":"set_publication","channel":room,"track":"x","generation":{},
                    "title":5,"requested_kbps":"no"}),
                json!({"op":"set_publication","channel":room,"track":-1,"generation":1.5}),
                json!({"op":"report_decoders","channel":room,"occupancy":"x","client_id":7,"reports":"no"}),
                json!({"op":"preview","channel":room,"requested_kbps":0,"codec":"mjpeg"}),
            ]
        };
        // Natively: a member without the room's join permission, no session
        // and an unknown session each get exactly presence's refusal, with
        // no state change.
        for session in [Some(theo.as_str()), None, Some("not-a-session")] {
            let expected = rig
                .owner
                .call(session, "presence", json!({"channel":private}))
                .await?;
            assert_eq!(expected["ok"], false);
            for command in ops(private) {
                let actual = rig.owner.call(session, "streaming", command.clone()).await?;
                assert_eq!(actual, expected, "{command}");
            }
        }
        assert!(root(&rig.presence(&owner, private).await?, 21).get("title").is_none());
        // Over HTTP: private, no-store replies; the stock pin refusal.
        let addr = rig.http_addr().await?;
        let pin = ok(rig.call(&owner, "account", json!({"op":"whoami"})).await?)["server_pin"]
            .as_str()
            .context("server pin")?
            .to_owned();
        for command in ops(private) {
            let (status, head, _) = http(addr, &owner, "streaming", command.clone(), Some(&pin)).await?;
            assert_eq!(status, 200, "{command}");
            assert!(head.contains("cache-control: no-store"), "{head}");
            let (status, head, body) =
                http(addr, &owner, "streaming", command.clone(), Some("not-this-host")).await?;
            assert_eq!(status, 409);
            assert_eq!(body["error"], "server_identity_changed");
            assert!(head.contains("cache-control: no-store"));
            let (status, _, body) = http(addr, &theo, "streaming", command.clone(), Some(&pin)).await?;
            let (p_status, _, p_body) =
                http(addr, &theo, "presence", json!({"channel":private}), Some(&pin)).await?;
            assert_eq!((status, body), (p_status, p_body), "{command}");
        }
        let (_, head, body) = http(addr, &owner, "presence", json!({"channel":private}), Some(&pin)).await?;
        assert_eq!(body["result"]["streaming_version"], 1);
        assert!(head.contains("cache-control: no-store"));
        rig.stop().await
    })
    .await
}

// ---------- Review round 2 ----------

/// A watcher that changes its subscriptions in place moves the viewer
/// counts in presence and the projection, without reconnecting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_subscription_changes_move_viewer_counts() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let _a = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let _b = rig.publish(&mara, VOICE, 22, 25_000).await?;
        let viewing = rig.watch(&theo, VOICE, &[21]).await?;
        let counts = |p: &Value| (root(p, 21)["viewers"].clone(), root(p, 22)["viewers"].clone());
        until("A watched", || rig.presence(&mara, VOICE), |p| counts(p) == (json!(1), json!(0))).await?;
        control::subscribe(&viewing.conn, &[22]).await?;
        until("B watched", || rig.presence(&mara, VOICE), |p| counts(p) == (json!(0), json!(1))).await?;
        let p = rig.project(VOICE, 15_000).await?;
        let streams = p["current_streams"].as_array().context("streams")?;
        let of = |t: u8| streams.iter().find(|s| s["track"] == t).cloned().unwrap_or(Value::Null);
        assert_eq!((of(21)["viewers"].clone(), of(22)["viewers"].clone()), (json!(0), json!(1)), "{p}");
        assert_eq!((of(21)["copies"].clone(), of(22)["copies"].clone()), (json!(0), json!(1)), "{p}");
        rig.stop().await
    })
    .await
}

/// A decoder report lives with its lease: moving rooms, leaving and losing
/// access each release it, so nothing accumulates across rooms.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decoder_reports_end_with_their_lease_across_rooms() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let av1 = json!([{"codec":"av1","state":"hardware"}]);
        let held = || rig.hooks.streaming_decoder_reports();
        let mut last = None;
        for name in ["one", "two", "three", "four"] {
            let room = rig.voice_room(name).await?;
            // Joining here ends the lease (and report) in the last room.
            rig.heartbeat(&theo, "tab", Some(room)).await?;
            let id = rig.occupancy(&theo, room, theo_id).await?;
            ok(rig.report(&theo, room, json!(id), "tab", av1.clone()).await?);
            assert_eq!(held(), 1, "one report per current lease ({name})");
            last = Some(room);
        }
        rig.heartbeat(&theo, "tab", None).await?;
        assert_eq!(held(), 0, "a leave ends it");
        rig.heartbeat(&theo, "tab", last).await?;
        assert_eq!(held(), 0, "a rejoin starts without one");
        // Access loss.
        let (crew, role) = rig.crew_room("crew", theo_id).await?;
        rig.heartbeat(&theo, "tab", Some(crew)).await?;
        let id = rig.occupancy(&theo, crew, theo_id).await?;
        ok(rig.report(&theo, crew, json!(id), "tab", av1).await?);
        assert_eq!(held(), 1);
        rig.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":crew,"target_type":"role","target_id":role,"allow":[],"deny":[]}),
        )
        .await?;
        let deadline = Instant::now() + WAIT;
        while held() != 0 {
            ensure!(Instant::now() < deadline, "the report outlived the room's access");
            sleep(Duration::from_millis(25)).await;
        }
        rig.stop().await
    })
    .await
}

/// The same client id under another session of the member is a new join:
/// a new occupancy, unknown until it reports, and the first session's
/// report never comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_handoff_starts_a_new_occupancy() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let laptop = rig.second_session(&theo, "theo").await?;
        let software = json!([{"codec":"av1","state":"software"}]);
        rig.heartbeat(&theo, "tab", Some(VOICE)).await?;
        let first = rig.occupancy(&theo, VOICE, theo_id).await?;
        ok(rig.report(&theo, VOICE, json!(first), "tab", software.clone()).await?);
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "software");
        rig.heartbeat(&laptop, "tab", Some(VOICE)).await?;
        let second = rig.occupancy(&laptop, VOICE, theo_id).await?;
        assert_ne!(second, first, "a handoff is a new occupancy");
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "unknown");
        rig.heartbeat(&theo, "tab", Some(VOICE)).await?;
        let third = rig.occupancy(&theo, VOICE, theo_id).await?;
        assert!(third != second && third != first, "and back again");
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "unknown");
        denied(&rig.report(&theo, VOICE, json!(first), "tab", software).await?, "forbidden");
        rig.stop().await
    })
    .await
}

/// A report held after its checks while the member rejoins from a new
/// client, which reports, is refused and leaves the new report in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_report_cannot_erase_the_replacement() -> Result<()> {
    bounded(async {
        let (rig, gates) = gated_rig().await?;
        let _opens = gates.opens();
        let pause = gates.write.clone();
        let (theo, theo_id) = rig.member("Theo").await?;
        rig.heartbeat(&theo, "tab-a", Some(VOICE)).await?;
        let old = rig.occupancy(&theo, VOICE, theo_id).await?;
        pause.arm(1);
        let late = {
            let client = Client::connect(rig.host()).await?;
            let (theo, command) = (
                theo.clone(),
                json!({"op":"report_decoders","channel":VOICE,"occupancy":old,"client_id":"tab-a",
                    "reports":[{"codec":"av1","state":"software"}]}),
            );
            tokio::spawn(async move { client.call(Some(&theo), "streaming", command).await })
        };
        pause.reached(1).await?;
        rig.heartbeat(&theo, "tab-b", Some(VOICE)).await?;
        let new = rig.occupancy(&theo, VOICE, theo_id).await?;
        assert_ne!(new, old);
        ok(rig
            .report(&theo, VOICE, json!(new), "tab-b", json!([{"codec":"av1","state":"hardware"}]))
            .await?);
        pause.release();
        denied(&late.await??, "forbidden");
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "hardware");
        assert_eq!(rig.hooks.streaming_decoder_reports(), 1);
        rig.stop().await
    })
    .await
}

/// The browser offer's own `video_target_kbps` reaches the allocator, not
/// the copy capped to the budget: requested 40000, effective 30000.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtc_publication_request_reaches_the_allocator_uncapped() -> Result<()> {
    bounded(async {
        let rtc = free_udp_port()?;
        let rig = Rig::with(Some(30_000), move |hooks| web_hooks(hooks).with_rtc_addr(rtc)).await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let addr = rig.http_addr().await?;
        let mut offer = silent_offer(21, true)?;
        offer["video_target_kbps"] = json!(40_000);
        let (status, _, answer) = http(addr, &mara, "rtc", offer, None).await?;
        assert_eq!((status, answer["ok"].clone()), (200, json!(true)), "{answer}");
        let _watch = rig.watch(&theo, VOICE, &[21]).await?;
        until(
            "the offer's own request is allocated",
            || rig.presence(&mara, VOICE),
            |p| {
                root(p, 21)["allocation"]
                    == json!({"requested_kbps":40000,"effective_kbps":30000,"limiting_reason":"server_upload"})
            },
        )
        .await?;
        rig.stop().await
    })
    .await
}

/// Resizing a source in place (same generation) changes what presence
/// shows: readers are told and the revision moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_source_resize_invalidates_presence() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let _live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        // Let the start's own invalidations (its grant settles) pass.
        sleep(Duration::from_millis(500)).await;
        let before = rig.presence(&theo, VOICE).await?;
        let generation = root(&before, 21)["generation"].clone();
        let cursors = rig.preview_cursor(&theo).await?;
        ok(rig
            .call(
                &mara,
                "video_format",
                json!({"channel":VOICE,"source":{"track":21,"generation":generation},
                    "format":{"width":1024,"height":576,"fps":30,"color":"sdr"}}),
            )
            .await?);
        assert!(rig.told(&theo, cursors, VOICE).await?, "readers are told");
        let after = rig.presence(&theo, VOICE).await?;
        assert!(rev(&after) > rev(&before), "the revision moved");
        assert_eq!(root(&after, 21)["generation"], generation);
        assert_eq!(root(&after, 21)["format"]["width"], 1024, "{after}");
        rig.stop().await
    })
    .await
}

/// WP14 round 2 (blocker 9). The wire shape the host notes describe: the
/// root's generation goes on the audio role beside `audio_source`; inside
/// `audio_source` (beside `video_track`) the host refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn game_audio_takes_the_generation_beside_its_source() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let live = rig.media(&mara, VOICE, video(21)).await?;
        control::video_target(&live.conn, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        let nested = json!({"kind":"audio","track":23,"codec":"opus",
            "audio_source":{"kind":"game","video_track":21,"video_generation":generation}});
        denied(&rig.join(&mara, VOICE, nested).await?, "invalid_request");
        let audio = Client::connect(rig.host()).await?;
        let bound = ok(audio
            .call(Some(&mara), "media", json!({"channel":VOICE,"role":{"kind":"audio","track":23,"codec":"opus",
                "audio_source":{"kind":"game","video_track":21},"video_generation":generation}}))
            .await?);
        assert_eq!(bound["bound_game_video"], json!({"track":21,"generation":generation}), "{bound}");
        audio.close();
        live.close();
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP14 item 21. The native game audio path: a game audio join that names
/// its root's generation (`video_generation`, the optional binding the
/// native publisher sends) is bound to that very root and says so, a stale
/// generation is refused, and a join without one still binds by session.
/// The metadata is reciprocal: the root and its rendition name the game
/// audio track, the audio says it is game audio, and both go when it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_game_audio_binds_its_generation_and_both_sides_say_so() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (mara, _) = rig.member("Mara").await?;
        let mut role = video(21);
        role["audio_track"] = json!(22);
        let live = rig.media(&mara, VOICE, role).await?;
        control::video_target(&live.conn, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        let game = |generation: Option<&Value>| {
            let mut role = json!({"kind":"audio","track":22,"codec":"opus",
                "audio_source":{"kind":"game","video_track":21}});
            if let Some(generation) = generation {
                role["video_generation"] = generation.clone();
            }
            role
        };
        let stale = json!(generation.as_u64().context("generation")? + 1);
        // The reserved lane is only for the audio bound to this generation.
        denied(&rig.join(&mara, VOICE, game(Some(&stale))).await?, "track_busy");
        // Off the lane, a stale generation has no root to bind.
        let mut elsewhere = game(Some(&stale));
        elsewhere["track"] = json!(23);
        denied(&rig.join(&mara, VOICE, elsewhere).await?, "invalid_input:source_unavailable");
        denied(&rig.join(&owner, VOICE, game(Some(&generation))).await?, "track_busy");
        let audio = Client::connect(rig.host()).await?;
        let bound = ok(audio
            .call(Some(&mara), "media", json!({"channel":VOICE,"role":game(Some(&generation))}))
            .await?);
        assert_eq!(bound["bound_game_video"], json!({"track":21,"generation":generation}), "{bound}");
        // A fast rebind can arrive before the previous audio connection has
        // closed. Exercise the same wire translation used by the game sender.
        let next = Client::connect(rig.host()).await?;
        let busy = noise_relay::client::publish::member_request(
            &next.conn, &mara, "media", json!({"channel":VOICE,"role":game(Some(&generation))}),
        ).await.unwrap_err();
        assert!(busy.is::<noise_relay::client::publish::TrackBusy>(), "{busy:#}");
        let _rendition = rendition_worker_as(&rig, &mara, 21, &generation).await?;
        let tracks = |p: &Value| p["tracks"].as_array().cloned().unwrap_or_default();
        let presence = until(
            "the game audio and the rendition listed",
            || rig.presence(&owner, VOICE),
            |p| tracks(p).iter().any(|t| t["track"] == 22) && tracks(p).iter().any(|t| t["track"] == 238),
        )
        .await?;
        let by = |track: u8| tracks(&presence).into_iter().find(|t| t["track"] == track).unwrap_or_default();
        assert_eq!(by(21)["game_audio_track"], 22, "the root names its audio: {presence}");
        assert_eq!(by(238)["game_audio_track"], 22, "its rendition too: {presence}");
        assert_eq!(by(22)["audio_kind"], "game", "{presence}");
        audio.close();
        // The audio ends: neither side names it any more.
        until(
            "the game audio gone",
            || rig.presence(&owner, VOICE),
            |p| !tracks(p).iter().any(|t| t["track"] == 22),
        )
        .await?;
        // Without a generation, the join binds by its session.
        let unbound = rig.media(&mara, VOICE, game(None)).await?;
        let presence = until(
            "the unbound game audio listed",
            || rig.presence(&owner, VOICE),
            |p| root(p, 21)["game_audio_track"] == 22,
        )
        .await?;
        assert!(presence.to_string().contains("\"audio_kind\":\"game\""), "{presence}");
        drop(unbound);
        drop(live);
        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soundboard_publications_and_lanes_are_host_only() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (member, _) = rig.member("Mara").await?;
        for role in [
            json!({"kind":"audio","track":21,"codec":"opus","audio_source":{"kind":"soundboard"}}),
            json!({"kind":"audio","track":240,"codec":"opus","audio_source":{"kind":"soundboard"}}),
            json!({"kind":"audio","track":254,"codec":"opus"}),
            video(241),
            json!({"kind":"video","track":21,"audio_track":253}),
        ] {
            denied(&rig.join(&member, VOICE, role).await?, "forbidden");
        }
        let _watch = rig.watch(&member, VOICE, &[240, 254]).await?;
        rig.stop().await
    }).await
}

/// A rendition request picks a free track, never a root's reserved audio
/// lane, and the lane stays reserved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renditions_skip_reserved_audio_lanes() -> Result<()> {
    bounded(async {
        // A rendition service whose encoder never starts (a data file, not
        // a program): its track choice and worker admission still run.
        let tools = tempfile::tempdir()?;
        let ffmpeg = tools.path().join("not-ffmpeg.bin");
        std::fs::write(&ffmpeg, b"not a program")?;
        let rig = Rig::with(Some(BUDGET), move |hooks| hooks.with_rendition_ffmpeg(ffmpeg.clone())).await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let mut role = video(21);
        role["audio_track"] = json!(255);
        let _live = rig.media(&mara, VOICE, role).await?;
        let reply = ok(rig
            .call(&theo, "rendition", json!({"channel":VOICE,"source":21,"height":360,"fps":15,"kbps":1000}))
            .await?);
        assert_eq!(reply["track"], 239, "also skips the reserved clip range: {reply}");
        denied(
            &rig.join(&theo, VOICE, json!({"kind":"audio","track":255,"codec":"opus","audio_source":{"kind":"microphone"}}))
                .await?,
            "track_busy",
        );
        rig.stop().await
    })
    .await
}

/// A write is authorised where it is made. A revocation that committed
/// while a write was held after its first checks (its media cleanup still
/// pending, the writer still its own) refuses the write, which waits for
/// the writer and then changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_are_authorised_where_they_are_made() -> Result<()> {
    bounded(async {
        let (rig, gates) = gated_rig().await?;
        let _opens = gates.opens();
        let owner = rig.owner_session.clone();
        let (theo, theo_id) = rig.member("Theo").await?;
        // Hold `command` after its checks, commit the room's revocation
        // with its cleanup held, then let the write go on to the writer.
        let race = |room: i64, role: i64, command: Value| {
            let (write_gate, changes, theo, owner) =
                (gates.write.clone(), gates.changes.clone(), theo.clone(), owner.clone());
            let host = rig.host();
            async move {
                let writer = Client::connect(host).await?;
                let revoker = Client::connect(host).await?;
                write_gate.arm(1);
                let write =
                    tokio::spawn(async move { writer.call(Some(&theo), "streaming", command).await });
                write_gate.reached(1).await?;
                changes.arm(1);
                let revoke = tokio::spawn(async move {
                    revoker
                        .call(
                            Some(&owner),
                            "account",
                            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":role,"allow":[],"deny":[]}),
                        )
                        .await
                });
                changes.reached(1).await?;
                write_gate.release();
                sleep(Duration::from_millis(300)).await;
                Ok::<_, anyhow::Error>((write, revoke))
            }
        };
        // The publication update.
        let (room, role) = rig.crew_room("crew", theo_id).await?;
        let live = rig.publish(&theo, room, 21, 25_000).await?;
        let _watch = rig.watch(&owner, room, &[21]).await?;
        let generation = root(&rig.presence(&theo, room).await?, 21)["generation"].clone();
        until("granted", || rig.presence(&theo, room), |p| root(p, 21)["allocation"]["effective_kbps"] == 25_000)
            .await?;
        let (write, revoke) = race(
            room,
            role,
            json!({"op":"set_publication","channel":room,"track":21,"generation":generation,
                "title":"After revocation","requested_kbps":1000}),
        )
        .await?;
        // Committed revocation, cleanup held: the publication is still open
        // and no target was committed (presence would wait for the writer).
        assert!(live.conn.close_reason().is_none(), "the publication is still open");
        assert_eq!(control::video_target(&live.conn, 25_000).await?, 25_000, "no committed target");
        gates.changes.release();
        denied(&write.await??, "forbidden");
        ok(revoke.await??);
        // The decoder report.
        let (room, role) = rig.crew_room("crew-two", theo_id).await?;
        rig.heartbeat(&theo, "tab", Some(room)).await?;
        let id = rig.occupancy(&theo, room, theo_id).await?;
        let (write, revoke) = race(
            room,
            role,
            json!({"op":"report_decoders","channel":room,"occupancy":id,"client_id":"tab",
                "reports":[{"codec":"av1","state":"hardware"}]}),
        )
        .await?;
        assert_eq!(rig.hooks.streaming_decoder_reports(), 0, "nothing stored");
        gates.changes.release();
        denied(&write.await??, "forbidden");
        ok(revoke.await??);
        assert_eq!(rig.hooks.streaming_decoder_reports(), 0, "nothing stored");
        rig.stop().await
    })
    .await
}

/// The projection counts a root's audience as presence does: an answered
/// browser watch that never connected is no viewer or copy, a viewer of
/// only its rendition is a viewer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn projection_audience_matches_presence() -> Result<()> {
    bounded(async {
        let rtc = free_udp_port()?;
        let rig = Rig::with(Some(BUDGET), move |hooks| web_hooks(hooks).with_rtc_addr(rtc)).await?;
        let owner = rig.owner_session.clone();
        let (theo, _) = rig.member("Theo").await?;
        let (jules, _) = rig.member("Jules").await?;
        let _source = rig.publish(&owner, VOICE, 21, 25_000).await?;
        let generation = root(&rig.presence(&owner, VOICE).await?, 21)["generation"].clone();
        let _rendition = rendition_worker(&rig, 21, &generation).await?;
        let audience = || async {
            let presence = rig.presence(&owner, VOICE).await?;
            let projection = rig.project(VOICE, 15_000).await?;
            let stream = projection["current_streams"]
                .as_array()
                .and_then(|s| s.iter().find(|s| s["track"] == 21).cloned())
                .context("root stream")?;
            Ok::<_, anyhow::Error>((root(&presence, 21)["viewers"].clone(), stream["viewers"].clone(), stream["copies"].clone()))
        };
        let addr = rig.http_addr().await?;
        let (status, _, answer) = http(addr, &theo, "rtc", silent_offer(21, false)?, None).await?;
        assert_eq!((status, answer["ok"].clone()), (200, json!(true)), "{answer}");
        sleep(Duration::from_millis(500)).await;
        assert_eq!(audience().await?, (json!(0), json!(0), json!(0)), "an unconnected offer");
        let _lighter = rig.watch(&jules, VOICE, &[238]).await?;
        let deadline = Instant::now() + WAIT;
        loop {
            let now = audience().await?;
            if now.0 == 1 {
                assert_eq!(now, (json!(1), json!(1), json!(0)), "a rendition-only viewer");
                break;
            }
            ensure!(Instant::now() < deadline, "presence never counted the rendition viewer: {now:?}");
            sleep(Duration::from_millis(25)).await;
        }
        rig.stop().await
    })
    .await
}

/// A signed-out session's occupancy (and report) ends even though its
/// member stays in the room through another session's lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_out_sessions_report_is_not_shown() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let laptop = rig.second_session(&theo, "theo").await?;
        rig.heartbeat_legacy(&theo, "tab-a", Some(VOICE)).await?;
        rig.heartbeat_legacy(&laptop, "tab-b", Some(VOICE)).await?;
        let occupancy = rig.occupancy(&laptop, VOICE, theo_id).await?;
        ok(rig
            .report(&laptop, VOICE, json!(occupancy), "tab-b", json!([{"codec":"av1","state":"software"}]))
            .await?);
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "software");
        ok(rig.call(&laptop, "account", json!({"op":"sign_out"})).await?);
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "unknown", "the signed-out lease's report");
        let presence = rig.presence(&rig.owner_session, VOICE).await?;
        assert!(
            presence["voice_members"].as_array().is_some_and(|m| m.iter().any(|m| m == theo_id)),
            "still in the room through the first lease: {presence}"
        );
        assert_ne!(rig.occupancy(&rig.owner_session, VOICE, theo_id).await?, occupancy);
        rig.stop().await
    })
    .await
}

// ---------- Round 3 ----------

/// A leave (or a heartbeat into another room) from a member's old session
/// with the same client id leaves the session that took over alone: its
/// occupancy and its report stay, and it can still replace the report.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leave_from_the_old_session_keeps_the_handoff() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let laptop = rig.second_session(&theo, "theo").await?;
        let elsewhere = rig.voice_room("elsewhere").await?;
        // Legacy heartbeats: both sessions' rows stay; the laptop took over.
        rig.heartbeat_legacy(&theo, "tab", Some(VOICE)).await?;
        rig.heartbeat_legacy(&laptop, "tab", Some(VOICE)).await?;
        let current = rig.occupancy(&laptop, VOICE, theo_id).await?;
        ok(rig
            .report(&laptop, VOICE, json!(current), "tab", json!([{"codec":"av1","state":"hardware"}]))
            .await?);
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "hardware");
        // The old session moves to another room.
        rig.heartbeat_legacy(&theo, "tab", Some(elsewhere)).await?;
        assert_eq!(rig.occupancy(&rig.owner_session, VOICE, theo_id).await?, current, "after the move");
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "hardware", "after the move");
        // The old session leaves.
        ok(rig
            .call(&theo, "account", json!({"op":"leave_workspace","client_id":"tab"}))
            .await?);
        assert_eq!(rig.occupancy(&rig.owner_session, VOICE, theo_id).await?, current, "after the leave");
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "hardware", "after the leave");
        ok(rig
            .report(&laptop, VOICE, json!(current), "tab", json!([{"codec":"av1","state":"software"}]))
            .await?);
        assert_eq!(rig.decoder(VOICE, theo_id).await?, "software");
        rig.stop().await
    })
    .await
}

/// With streaming off (previews on), an in-place subscription change is
/// stock: WP7 presence keeps the join-time viewer counts and no preview
/// invalidation goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subscription_changes_are_stock_without_streaming() -> Result<()> {
    bounded(async {
        let rig = Rig::with(Some(BUDGET), |hooks| hooks.with_streaming(false)).await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let _a = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let _b = rig.publish(&mara, VOICE, 22, 25_000).await?;
        let viewing = rig.watch(&theo, VOICE, &[21]).await?;
        let counts = |p: &Value| (root(p, 21)["viewers"].clone(), root(p, 22)["viewers"].clone());
        until("A watched", || rig.presence(&mara, VOICE), |p| counts(p) == (json!(1), json!(0))).await?;
        sleep(Duration::from_millis(300)).await;
        let cursors = rig.preview_cursor(&mara).await?;
        control::subscribe(&viewing.conn, &[22]).await?;
        assert!(
            !rig.told_within(&mara, cursors, VOICE, Duration::from_millis(700)).await?,
            "no preview invalidation"
        );
        let presence = rig.presence(&mara, VOICE).await?;
        assert_eq!(counts(&presence), (json!(1), json!(0)), "the join-time counts: {presence}");
        rig.stop().await
    })
    .await
}

/// A subscription change that only changes a root's copy count (viewers and
/// grant unchanged) still moves the revision and tells waiting readers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_change_moves_the_revision() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let _live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let _first = rig.watch(&theo, VOICE, &[21]).await?;
        let second = rig.watch(&theo, VOICE, &[21]).await?;
        let stream = || async {
            let p = rig.project(VOICE, 15_000).await?;
            Ok::<_, anyhow::Error>(
                p["current_streams"]
                    .as_array()
                    .and_then(|s| s.iter().find(|s| s["track"] == 21).cloned())
                    .unwrap_or(Value::Null),
            )
        };
        until("two copies", stream, |s| s["viewers"] == 1 && s["copies"] == 2).await?;
        until("granted", || rig.presence(&mara, VOICE), |p| root(p, 21)["allocation"]["effective_kbps"] == 25_000)
            .await?;
        sleep(Duration::from_millis(300)).await;
        let before = rig.presence(&mara, VOICE).await?;
        let cursors = rig.preview_cursor(&mara).await?;
        control::subscribe(&second.conn, &[]).await?;
        assert!(rig.told(&mara, cursors, VOICE).await?, "readers are told");
        let after = rig.presence(&mara, VOICE).await?;
        assert!(rev(&after) > rev(&before), "the revision moved");
        assert_eq!(root(&after, 21)["viewers"], 1);
        assert_eq!(root(&after, 21)["allocation"]["effective_kbps"], 25_000, "the same grant");
        assert_eq!(stream().await?["copies"], 1);
        rig.stop().await
    })
    .await
}

/// No revocation commits inside a streaming write's boundary: held after
/// its access recheck (on the writer), the write keeps the revocation from
/// committing; the write lands, then the revocation commits and its cleanup
/// ends what the write touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_revocation_commits_inside_the_write_boundary() -> Result<()> {
    bounded(async {
        let (rig, gates) = gated_rig().await?;
        let _opens = gates.opens();
        let owner = rig.owner_session.clone();
        let (theo, theo_id) = rig.member("Theo").await?;
        // Hold `command` at `streaming_checked`, start the revocation, and
        // check it has not committed (held at most 500 ms: the revocation
        // waits up to 3 s for the writer).
        let race = |room: i64, role: i64, command: Value| {
            let (checked, changes, theo, owner) =
                (gates.checked.clone(), gates.changes.clone(), theo.clone(), owner.clone());
            let host = rig.host();
            async move {
                let writer = Client::connect(host).await?;
                let revoker = Client::connect(host).await?;
                checked.arm(1);
                let write =
                    tokio::spawn(async move { writer.call(Some(&theo), "streaming", command).await });
                checked.reached(1).await?;
                changes.arm(1);
                let revoke = tokio::spawn(async move {
                    revoker
                        .call(
                            Some(&owner),
                            "account",
                            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":role,"allow":[],"deny":[]}),
                        )
                        .await
                });
                sleep(Duration::from_millis(500)).await;
                assert_eq!(changes.count(), 0, "the revocation committed inside the write boundary");
                checked.release();
                ok(write.await??);
                changes.reached(1).await?;
                changes.release();
                ok(revoke.await??);
                Ok::<_, anyhow::Error>(())
            }
        };
        // The publication update lands, then the revocation ends it.
        let (room, role) = rig.crew_room("crew", theo_id).await?;
        let live = rig.publish(&theo, room, 21, 25_000).await?;
        let generation = root(&rig.presence(&theo, room).await?, 21)["generation"].clone();
        race(
            room,
            role,
            json!({"op":"set_publication","channel":room,"track":21,"generation":generation,
                "title":"Before revocation","requested_kbps":1000}),
        )
        .await?;
        timeout(WAIT, live.conn.closed()).await.context("the revocation ended the publication")?;
        // The decoder report lands, then the revocation ends its lease.
        let (room, role) = rig.crew_room("crew-two", theo_id).await?;
        rig.heartbeat(&theo, "tab", Some(room)).await?;
        let id = rig.occupancy(&theo, room, theo_id).await?;
        race(
            room,
            role,
            json!({"op":"report_decoders","channel":room,"occupancy":id,"client_id":"tab",
                "reports":[{"codec":"av1","state":"hardware"}]}),
        )
        .await?;
        let deadline = Instant::now() + WAIT;
        while rig.hooks.streaming_decoder_reports() != 0 {
            ensure!(Instant::now() < deadline, "the report outlived the room's access");
            sleep(Duration::from_millis(25)).await;
        }
        rig.stop().await
    })
    .await
}

/// Exercise the product's actual gateway (not a separately bound gateway).
/// A live browser estimate is advisory and excludes unmeasured native legs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_feedback_tracks_connected_browser_and_direct_subscriptions() -> Result<()> {
    use std::time::Instant as Clock;
    use str0m::{Candidate, Input, Output, change::SdpAnswer, media::{Direction as Flow, MediaKind}, net::{Protocol, Receive}};
    bounded(async {
        let rtc = free_udp_port()?;
        let rig = Rig::with(Some(60_000), move |h| web_hooks(h).with_rtc_addr(rtc)).await?;
        let (browser, _) = rig.member("Browser").await?;
        let (native, _) = rig.member("Direct").await?;
        let source = Client::connect(rig.host()).await?;
        let joined = ok(source.call(Some(&rig.owner_session), "media", json!({
            "channel": VOICE, "role": video(21)
        })).await?);
        assert_eq!(joined["viewer_feedback"], true);
        assert_eq!(joined["adaptive_viewer_feedback"], true);
        // A budgeted host reserves no bandwidth before the first viewer.
        assert_eq!(control::video_target(&source.conn, 25_000).await?, 0);
        assert_eq!(control::viewer_hint(&source.conn).await?, None);
        assert_eq!(control::adaptive_viewer_hint(&source.conn).await?, None);
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
        let local = socket.local_addr()?;
        let mut peer = str0m::RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .enable_av1(true).build(Clock::now());
        peer.add_local_candidate(Candidate::host(local, "udp")?);
        let mut api = peer.sdp_api();
        let mid = api.add_media(MediaKind::Video, Flow::RecvOnly, None, None, None);
        let (offer, pending) = api.apply().context("watch offer")?;
        let command = json!({"channel":VOICE,"sdp":offer.to_sdp_string(),
            "tracks":[{"mid":mid.to_string(),"direction":"watch","kind":"video","codec":"av1","track":21}]});
        let (_, _, answer) = http(rig.http_addr().await?, &browser, "rtc", command, None).await?;
        assert_eq!(answer["ok"], true, "{answer}");
        let sdp = answer["result"]["sdp"].as_str().context("answer SDP")?;
        peer.sdp_api().accept_answer(pending, SdpAnswer::from_sdp_string(sdp)?)?;
        let mut packet = [0; 2048];
        let mut check = tokio::time::interval(Duration::from_millis(50));
        timeout(WAIT, async {
            loop {
                let wake = loop {
                    match peer.poll_output()? {
                        Output::Timeout(at) => break at,
                        Output::Transmit(t) => { socket.send_to(&t.contents, t.destination).await?; }
                        Output::Event(_) => {}
                    }
                };
                tokio::select! {
                    p = socket.recv_from(&mut packet) => {
                        let (n, from) = p?;
                        let contents = packet[..n].try_into().ok().context("RTC packet")?;
                        peer.handle_input(Input::Receive(Clock::now(), Receive {
                            proto: Protocol::Udp, source: from, destination: local, contents
                        }))?;
                    }
                    _ = tokio::time::sleep_until(wake.into()) => peer.handle_input(Input::Timeout(Clock::now()))?,
                    _ = check.tick() => {
                        if control::viewer_hint(&source.conn).await?.is_some() { break; }
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        }).await.context("browser never supplied a viewer estimate")??;
        assert!(control::adaptive_viewer_hint(&source.conn).await?.is_some());
        let direct = rig.watch(&native, VOICE, &[21]).await?;
        assert_eq!(control::viewer_hint(&source.conn).await?, None);
        assert_eq!(control::adaptive_viewer_hint(&source.conn).await?, None);
        assert_eq!(control::video_target(&source.conn, 25_000).await?, 25_000);
        control::subscribe(&direct.conn, &[]).await?;
        assert!(control::viewer_hint(&source.conn).await?.is_some());
        rig.stop().await
    }).await
}

/// An answered browser watch that never connected costs nothing in the
/// projection: no current forwarding cost and nothing taken from the
/// proposal's grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unconnected_receiver_costs_nothing_in_the_projection() -> Result<()> {
    bounded(async {
        let rtc = free_udp_port()?;
        let rig = Rig::with(Some(25_000), move |hooks| web_hooks(hooks).with_rtc_addr(rtc)).await?;
        let owner = rig.owner_session.clone();
        let (theo, _) = rig.member("Theo").await?;
        let (jules, _) = rig.member("Jules").await?;
        let _source = rig.publish(&owner, VOICE, 21, 25_000).await?;
        rig.heartbeat(&jules, "tab", Some(VOICE)).await?;
        let addr = rig.http_addr().await?;
        let (status, _, answer) = http(addr, &theo, "rtc", silent_offer(21, false)?, None).await?;
        assert_eq!((status, answer["ok"].clone()), (200, json!(true)), "{answer}");
        sleep(Duration::from_millis(500)).await;
        let p = rig.project(VOICE, 25_000).await?;
        let stream = p["current_streams"]
            .as_array()
            .and_then(|s| s.iter().find(|s| s["track"] == 21).cloned())
            .context("root stream")?;
        assert_eq!((stream["viewers"].clone(), stream["copies"].clone()), (json!(0), json!(0)), "{p}");
        assert_eq!(p["current_kbps"], 0, "no current cost: {p}");
        assert_eq!(p["grant_kbps"], 25_000, "the whole budget for the proposal: {p}");
        assert_eq!(p["projected_kbps"], 25_000, "{p}");
        rig.stop().await
    })
    .await
}

/// A sign-out that commits while a presence read sits between its roster
/// and its lease reads ends the session's occupancy once and opens none in
/// its place: neither the held read nor any read after it lists the member
/// under a new occupancy. (Until rc.8 this was read from the room's join and
/// leave rows, which the host no longer writes.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_racing_presence_opens_no_second_occupancy() -> Result<()> {
    bounded(async {
        let (rig, gates) = gated_rig().await?;
        let _opens = gates.opens();
        let owner = rig.owner_session.clone();
        let (theo, theo_id) = rig.member("Theo").await?;
        let laptop = rig.second_session(&theo, "theo").await?;
        rig.heartbeat(&laptop, "tab", Some(VOICE)).await?;
        let first = rig.occupancy(&owner, VOICE, theo_id).await?;
        // An observer's presence read holds after its roster read.
        gates.presence.arm(1);
        let observer = Client::connect(rig.host()).await?;
        let read = {
            let owner = owner.clone();
            tokio::spawn(async move { observer.call(Some(&owner), "presence", json!({"channel": VOICE})).await })
        };
        gates.presence.reached(1).await?;
        // The sign-out commits meanwhile.
        let signer = Client::connect(rig.host()).await?;
        let sign_out = {
            let laptop = laptop.clone();
            tokio::spawn(async move { signer.call(Some(&laptop), "account", json!({"op":"sign_out"})).await })
        };
        let deadline = Instant::now() + WAIT;
        while rig.call(&laptop, "account", json!({"op":"whoami"})).await?["ok"] == true {
            ensure!(Instant::now() < deadline, "the sign-out never committed");
            sleep(Duration::from_millis(25)).await;
        }
        gates.presence.release();
        let held = ok(read.await??);
        ok(sign_out.await??);
        let held_id = held["voice_preview"]["members"]
            .as_array()
            .and_then(|m| m.iter().find(|m| m["member_id"] == theo_id))
            .and_then(|m| m["occupancy"].as_u64());
        assert!(held_id.is_none_or(|id| id == first), "the held read reopened: {held}");
        until(
            "the occupancy ended",
            || async { Ok(json!(rig.listed_occupancy(VOICE, theo_id).await?)) },
            Value::is_null,
        )
        .await?;
        // Reads after it (each reconciles) never list Theo again.
        let quiet = Instant::now() + Duration::from_millis(800);
        while Instant::now() < quiet {
            assert_eq!(rig.listed_occupancy(VOICE, theo_id).await?, None, "an occupancy reopened");
            sleep(Duration::from_millis(25)).await;
        }
        rig.heartbeat(&theo, "web", Some(VOICE)).await?;
        assert!(rig.occupancy(&owner, VOICE, theo_id).await? > first, "a rejoin is a new occupancy");
        rig.stop().await
    })
    .await
}

/// `end_publication` wins over a `set_publication` held after its checks:
/// the root, its game audio and its reserved lane are free when it answers,
/// and the held write is refused without leaving its title or rate behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_publication_wins_over_a_held_set_publication() -> Result<()> {
    bounded(async {
        let (rig, gates) = gated_rig().await?;
        let _opens = gates.opens();
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let mut role = video(21);
        role["audio_track"] = json!(22);
        let live = rig.media(&mara, VOICE, role).await?;
        control::video_target(&live.conn, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        let game = rig
            .media(
                &mara,
                VOICE,
                json!({"kind":"audio","track":22,"codec":"opus",
                    "audio_source":{"kind":"game","video_track":21},"video_generation":generation}),
            )
            .await?;
        let _watch = rig.watch(&theo, VOICE, &[21]).await?;
        // A set_publication held after its checks.
        gates.write.arm(1);
        let late = {
            let client = Client::connect(rig.host()).await?;
            let command = json!({"op":"set_publication","channel":VOICE,"track":21,"generation":generation,
                "title":"Late","requested_kbps":1000});
            let mara = mara.clone();
            tokio::spawn(async move { client.call(Some(&mara), "streaming", command).await })
        };
        gates.write.reached(1).await?;
        let (again, mic) = (Client::connect(rig.host()).await?, Client::connect(rig.host()).await?);
        assert_eq!(
            ok(rig
                .streaming(&mara, json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation}))
                .await?),
            json!({})
        );
        // Free at the answer: the video track and the reserved lane.
        let (video_join, lane_join) = tokio::join!(
            again.call(Some(&mara), "media", json!({"channel":VOICE,"role":video(21)})),
            mic.call(
                Some(&theo),
                "media",
                json!({"channel":VOICE,"role":{"kind":"audio","track":22,"codec":"opus","audio_source":{"kind":"microphone"}}})
            ),
        );
        ok(video_join?);
        ok(lane_join?);
        control::video_target(&again.conn, 25_000).await?;
        timeout(WAIT, live.conn.closed()).await.context("the root is closed")?;
        timeout(WAIT, game.conn.closed()).await.context("its game audio is closed")?;
        gates.write.release();
        denied(&late.await??, "forbidden");
        let presence = until(
            "the new root granted",
            || rig.presence(&mara, VOICE),
            |p| root(p, 21)["allocation"]["effective_kbps"] == 25_000,
        )
        .await?;
        let fresh = root(&presence, 21);
        assert_ne!(fresh["generation"], generation);
        assert_eq!(fresh["allocation"]["requested_kbps"], 25_000, "no late rate: {fresh}");
        assert!(fresh["title"].is_null() || fresh["title"] != "Late", "no late title: {fresh}");
        assert_eq!(control::video_target(&again.conn, 25_000).await?, 25_000, "no late committed target");
        // Idempotent: the same root again is `{}`.
        assert_eq!(
            ok(rig
                .streaming(&mara, json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation}))
                .await?),
            json!({})
        );
        assert!(again.conn.close_reason().is_none(), "an old generation ends nothing");
        rig.stop().await
    })
    .await
}

/// WP14 item 22. `end_publication` answers only once the root it closed
/// has left the live peers (its 2 s release wait): while the closed root is
/// held before it leaves, the answer waits; released, it answers and the
/// track is free at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_publication_answers_once_its_root_is_released() -> Result<()> {
    bounded(async {
        let release = Arc::new(Gate::default());
        let _opens = Opens(vec![release.clone()]);
        let gate = release.clone();
        let rig = Rig::with(Some(BUDGET), move |hooks| {
            let gate = gate.clone();
            hooks.with_preview_pause(Arc::new(move |point| {
                if point == "live_release" {
                    gate.hit();
                }
                true
            }))
        })
        .await?;
        let (mara, _) = rig.member("Mara").await?;
        let live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        release.arm(1);
        let ending = {
            let client = Client::connect(rig.host()).await?;
            let command = json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation});
            let mara = mara.clone();
            tokio::spawn(async move {
                let reply = client.call(Some(&mara), "streaming", command).await;
                client.close();
                reply
            })
        };
        release.reached(1).await?;
        sleep(Duration::from_millis(400)).await;
        assert!(!ending.is_finished(), "end_publication answered while its root was still live");
        release.release();
        assert_eq!(ok(timeout(WAIT, ending).await???), json!({}));
        // Free at the answer: the same track publishes again.
        let again = rig.publish(&mara, VOICE, 21, 25_000).await?;
        timeout(WAIT, live.conn.closed()).await.context("the root is closed")?;
        drop(again);
        rig.stop().await
    })
    .await
}

/// Only the owning session ends a root: another member's (or a wrong
/// track's) `end_publication` answers `{}` and ends nothing; the room's
/// access comes before the fields.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_publication_needs_the_owner() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, theo_id) = rig.member("Theo").await?;
        let (jules, _) = rig.member("Jules").await?;
        let (room, _) = rig.crew_room("crew", theo_id).await?;
        let live = rig.publish(&theo, room, 21, 25_000).await?;
        let generation = root(&rig.presence(&theo, room).await?, 21)["generation"].clone();
        let end = |track: Value, generation: Value| json!({"op":"end_publication","channel":room,"track":track,"generation":generation});
        // The owner (a room member, not the publisher) cannot end it.
        assert_eq!(ok(rig.streaming(&rig.owner_session, end(json!(21), generation.clone())).await?), json!({}));
        // Nor a wrong track or generation, or an id that names nothing.
        for (track, g) in [(json!(22), generation.clone()), (json!(21), json!(0)), (json!(-1), generation.clone()), (json!(300), generation.clone())] {
            assert_eq!(ok(rig.streaming(&theo, end(track, g)).await?), json!({}));
        }
        // Access comes first: no room access is `forbidden`, even with bad fields.
        denied(&rig.streaming(&mara, end(json!("x"), json!(null))).await?, "forbidden");
        denied(&rig.streaming(&jules, end(json!(21), generation.clone())).await?, "forbidden");
        denied(&rig.streaming(&theo, end(json!("x"), generation.clone())).await?, "invalid_request");
        sleep(Duration::from_millis(200)).await;
        assert!(live.conn.close_reason().is_none(), "still open");
        assert_eq!(root(&rig.presence(&theo, room).await?, 21)["generation"], generation);
        // The owner of the root ends it.
        assert_eq!(ok(rig.streaming(&theo, end(json!(21), generation.clone())).await?), json!({}));
        timeout(WAIT, live.conn.closed()).await.context("the owner ended it")?;
        rig.stop().await
    })
    .await
}

/// Legacy audio (`audio_source` omitted) and game audio obey the same-channel
/// and single-call ownership rules consistently while preserving supported
/// standalone legacy audio when no modern call owns the slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_channel_rule_and_voice_ownership_apply_to_legacy_and_game_audio() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let other = rig.voice_room("Studio").await?;
        let (sender, _) = rig.member("Sender").await?;
        let second = rig.second_session(&sender, "sender").await?;
        let conflict = "conflict:voice_share_channel";
        let legacy = |track: u8| json!({"kind":"audio","track":track,"codec":"opus"});
        let game = |track: u8, video_track: u8| {
            json!({"kind":"audio","track":track,"codec":"opus",
                "audio_source":{"kind":"game","video_track":video_track}})
        };

        // Standalone legacy audio (no modern call) stays supported, and blocks
        // sharing (video or game audio) in a different channel.
        let live_legacy = rig.media(&sender, VOICE, legacy(11)).await?;
        denied(&rig.join(&sender, other, video(21)).await?, conflict);
        denied(&rig.join(&sender, other, game(22, 21)).await?, conflict);
        // Same-channel video and game audio are allowed alongside it.
        let same_video = rig.publish(&sender, VOICE, 21, 12_000).await?;
        let same_game = rig.media(&sender, VOICE, game(22, 21)).await?;
        drop((same_game, same_video, live_legacy));
        until(
            "VOICE tracks cleared",
            || rig.presence(&sender, VOICE),
            |p| p["tracks"].as_array().is_some_and(Vec::is_empty),
        )
        .await?;

        // An open share in VOICE blocks legacy audio and game audio in `other`.
        let broadcast = rig.publish(&sender, VOICE, 21, 12_000).await?;
        denied(&rig.join(&sender, other, legacy(11)).await?, conflict);
        denied(&rig.join(&sender, other, game(22, 21)).await?, conflict);
        drop(broadcast);
        until(
            "broadcast cleared",
            || rig.presence(&sender, VOICE),
            |p| p["tracks"].as_array().is_some_and(Vec::is_empty),
        )
        .await?;

        // With an active modern call (`voice: { mode }`), legacy audio cannot
        // bypass single-call ownership or open in another channel; game audio
        // in another channel hits the same-channel rule.
        let call = ok(rig
            .call(
                &sender,
                "account",
                json!({"op":"online_members","client_id":"desk","voice_channel":VOICE,
                    "takeover":true,"voice":{"mode":"mic"}}),
            )
            .await?);
        let voice_id = call["voice_id"].as_str().context("voice_id")?.to_owned();
        denied(&rig.join(&sender, other, legacy(11)).await?, "forbidden");
        denied(&rig.join(&sender, VOICE, legacy(11)).await?, "forbidden");
        let mut with_id = legacy(11);
        with_id["voice_id"] = json!(voice_id);
        denied(&rig.join(&sender, other, with_id.clone()).await?, "forbidden");
        denied(&rig.join(&second, VOICE, with_id.clone()).await?, "forbidden");
        denied(&rig.join(&sender, other, game(22, 21)).await?, conflict);
        let owned = rig.media(&sender, VOICE, with_id).await?;
        drop(owned);
        rig.stop().await
    })
    .await
}

/// Game audio linked by session without `video_generation` (the browser
/// source-change path and legacy/simultaneous publishers) closes with its root
/// video on `end_publication`, video disconnect, moderator move and voice
/// disconnect, while audio-only game audio without a matching root stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_linked_game_audio_ends_with_video_on_stop_disconnect_and_move() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let other = rig.voice_room("Studio").await?;
        let (mara, mara_id) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let game = |track: u8, video_track: u8| {
            json!({"kind":"audio","track":track,"codec":"opus",
                "audio_source":{"kind":"game","video_track":video_track}})
        };
        let mic = |track: u8| {
            json!({"kind":"audio","track":track,"codec":"opus",
                "audio_source":{"kind":"microphone"}})
        };
        let has_track = |p: &Value, track: u8| {
            p["tracks"]
                .as_array()
                .is_some_and(|t| t.iter().any(|t| t["track"] == track))
        };

        // 1. Video starts first, separate game audio joins without generation
        //    (browser source change), then host-initiated `end_publication`.
        let live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        let audio = rig.media(&mara, VOICE, game(22, 21)).await?;
        until(
            "session-linked game audio listed",
            || rig.presence(&theo, VOICE),
            |p| root(p, 21)["game_audio_track"] == 22,
        )
        .await?;
        assert_eq!(
            ok(rig
                .streaming(
                    &mara,
                    json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation}),
                )
                .await?),
            json!({})
        );
        timeout(WAIT, live.conn.closed()).await.context("video closed on end_publication")?;
        timeout(WAIT, audio.conn.closed()).await.context("linked game audio closed on end_publication")?;
        // Track 22 is free as soon as `end_publication` answers.
        let claimed = rig.media(&theo, VOICE, mic(22)).await?;
        drop(claimed);
        until("track 22 freed", || rig.presence(&theo, VOICE), |p| !has_track(p, 22)).await?;

        // 2. Video starts first, separate game audio joins without generation,
        //    then the video leg closes directly.
        let live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let audio = rig.media(&mara, VOICE, game(22, 21)).await?;
        live.close();
        timeout(WAIT, audio.conn.closed()).await.context("linked game audio closed on video disconnect")?;
        until("tracks cleared after video disconnect", || rig.presence(&theo, VOICE), |p| {
            !has_track(p, 21) && !has_track(p, 22)
        })
        .await?;

        // 3. Simultaneous / reverse track order: game audio arrives before
        //    video, then video joins and `end_publication` closes both.
        let audio = rig.media(&mara, VOICE, game(22, 21)).await?;
        let live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        assert_eq!(
            ok(rig
                .streaming(
                    &mara,
                    json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation}),
                )
                .await?),
            json!({})
        );
        timeout(WAIT, live.conn.closed()).await.context("video closed (reverse order)")?;
        timeout(WAIT, audio.conn.closed()).await.context("pre-joined game audio closed")?;
        let claimed = rig.media(&theo, VOICE, mic(22)).await?;
        drop(claimed);
        until("track 22 freed after reverse order", || rig.presence(&theo, VOICE), |p| !has_track(p, 22))
            .await?;

        // 4. Separate game audio linked to video closes on moderator move and
        //    on moderator voice disconnect.
        rig.heartbeat(&mara, "web", Some(VOICE)).await?;
        let live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let audio = rig.media(&mara, VOICE, game(22, 21)).await?;
        let moved = rig
            .owner(
                "account",
                json!({"op":"move_voice_member","member_id":mara_id,"channel_id":other}),
            )
            .await?;
        assert_eq!(moved["moved"], true);
        timeout(WAIT, live.conn.closed()).await.context("video closed on move")?;
        timeout(WAIT, audio.conn.closed()).await.context("linked game audio closed on move")?;
        until("VOICE tracks cleared after move", || rig.presence(&theo, VOICE), |p| {
            !has_track(p, 21) && !has_track(p, 22)
        })
        .await?;

        let live = rig.publish(&mara, other, 21, 25_000).await?;
        let audio = rig.media(&mara, other, game(22, 21)).await?;
        rig.owner("account", json!({"op":"disconnect_voice","member_id":mara_id}))
            .await?;
        timeout(WAIT, live.conn.closed()).await.context("video closed on disconnect")?;
        timeout(WAIT, audio.conn.closed()).await.context("linked game audio closed on disconnect")?;

        // 5. Audio-only game audio without a matching root in the same session
        //    is preserved when another session's video or another track ends.
        let standalone = rig.media(&mara, VOICE, game(22, 21)).await?;
        let other_session_video = rig.publish(&theo, VOICE, 21, 25_000).await?;
        let other_track_video = rig.publish(&mara, VOICE, 23, 25_000).await?;
        other_session_video.close();
        other_track_video.close();
        until("unrelated videos gone", || rig.presence(&theo, VOICE), |p| {
            !has_track(p, 21) && !has_track(p, 23)
        })
        .await?;
        assert!(standalone.conn.close_reason().is_none(), "audio-only game audio stayed open");
        drop(standalone);
        rig.stop().await
    })
    .await
}

/// A browser share that adds a separate game-audio WebRTC peer on source
/// change cleans up both peers on host-initiated `end_publication` and on
/// moderator `move_voice_member`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_source_change_game_audio_cleans_up_on_host_stop_and_move() -> Result<()> {
    bounded(async {
        let rtc = free_udp_port()?;
        let rig = Rig::with(Some(BUDGET), move |hooks| web_hooks(hooks).with_rtc_addr(rtc)).await?;
        let other = rig.voice_room("Studio").await?;
        let (mara, mara_id) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let addr = rig.http_addr().await?;
        let has_track = |p: &Value, track: u8| {
            p["tracks"]
                .as_array()
                .is_some_and(|t| t.iter().any(|t| t["track"] == track))
        };

        // Video-only browser peer, then a separate game-audio browser peer
        // (same /rtc signaling shape as `screen-share.mjs` source change).
        let (status, _, answer) = http(addr, &mara, "rtc", silent_offer(21, true)?, None).await?;
        assert_eq!((status, answer["ok"].clone()), (200, json!(true)), "{answer}");
        let (status, _, answer) =
            http(addr, &mara, "rtc", silent_game_audio_offer(VOICE, 22, 21)?, None).await?;
        assert_eq!((status, answer["ok"].clone()), (200, json!(true)), "{answer}");
        let presence = until(
            "browser video and separate game audio listed",
            || rig.presence(&theo, VOICE),
            |p| root(p, 21)["game_audio_track"] == 22,
        )
        .await?;
        let generation = root(&presence, 21)["generation"].clone();

        // Host-initiated stop closes both upstream legs and frees track 22 immediately.
        assert_eq!(
            ok(rig
                .streaming(
                    &mara,
                    json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation}),
                )
                .await?),
            json!({})
        );
        let after = rig.presence(&theo, VOICE).await?;
        assert!(!has_track(&after, 21) && !has_track(&after, 22), "{after}");
        let claimed = rig
            .media(
                &theo,
                VOICE,
                json!({"kind":"audio","track":22,"codec":"opus","audio_source":{"kind":"microphone"}}),
            )
            .await?;
        drop(claimed);
        until("track 22 freed", || rig.presence(&theo, VOICE), |p| !has_track(p, 22)).await?;

        // Moderator move also tears down both separate browser peers in VOICE.
        rig.heartbeat(&mara, "web", Some(VOICE)).await?;
        let (status, _, answer) = http(addr, &mara, "rtc", silent_offer(21, true)?, None).await?;
        assert_eq!((status, answer["ok"].clone()), (200, json!(true)), "{answer}");
        let (status, _, answer) =
            http(addr, &mara, "rtc", silent_game_audio_offer(VOICE, 22, 21)?, None).await?;
        assert_eq!((status, answer["ok"].clone()), (200, json!(true)), "{answer}");
        until(
            "browser video and game audio live before move",
            || rig.presence(&theo, VOICE),
            |p| root(p, 21)["game_audio_track"] == 22,
        )
        .await?;
        let moved = rig
            .owner(
                "account",
                json!({"op":"move_voice_member","member_id":mara_id,"channel_id":other}),
            )
            .await?;
        assert_eq!(moved["moved"], true);
        // Must clear promptly on move (well before the 4 s initial STUN timeout).
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let p = rig.presence(&theo, VOICE).await?;
            if !has_track(&p, 21) && !has_track(&p, 22) {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "browser share or separate game audio lingered after move: {p}"
            );
            sleep(Duration::from_millis(25)).await;
        }
        rig.stop().await
    })
    .await
}

const STILL_BASELINE: &[u8] = include_bytes!("fixtures/stills/baseline.jpg");

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_paused_owner_generation_bounds_and_presence() -> Result<()> {
    bounded(async {
        let rig = Rig::with(Some(BUDGET), web_hooks).await?;
        let other = rig.voice_room("Studio").await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let laptop = rig.second_session(&mara, "mara").await?;
        let mut role = video(21);
        role["audio_track"] = json!(22);
        let _live = rig.media(&mara, VOICE, role).await?;
        control::video_target(&_live.conn, 25_000).await?;
        let presence = rig.presence(&mara, VOICE).await?;
        let initial_track = root(&presence, 21);
        assert!(initial_track.get("paused").is_none(), "paused defaults absent: {initial_track}");
        let generation = initial_track["generation"].clone();
        let _game = rig
            .media(
                &mara,
                VOICE,
                json!({"kind":"audio","track":22,"codec":"opus",
                    "audio_source":{"kind":"game","video_track":21},"video_generation":generation}),
            )
            .await?;

        let write = json!({"op":"set_paused","channel":VOICE,"track":21,"generation":generation,"paused":true});
        let with = |field: &str, value: Value| {
            let mut c = write.clone();
            c[field] = value;
            c
        };
        // Only the exact publishing session owns the root video on that channel.
        for session in [&theo, &laptop, &rig.owner_session] {
            denied(&rig.streaming(session, write.clone()).await?, "forbidden");
            denied(
                &rig.streaming(session, json!({"op":"set_paused","channel":VOICE,"track":21,"paused":true})).await?,
                "forbidden",
            );
        }
        for (field, value) in [
            ("channel", json!(other)),
            ("generation", json!(generation.as_u64().unwrap() + 1)),
            ("generation", json!(-1)),
            ("track", json!(22)), // game audio track, not root video
            ("track", json!(23)),
            ("track", json!(300)),
            ("track", json!(-21)),
        ] {
            denied(&rig.streaming(&mara, with(field, value)).await?, "forbidden");
        }
        for (field, value) in [
            ("track", json!("21")),
            ("track", Value::Null),
            ("generation", json!("1")),
            ("generation", json!(1.5)),
            ("paused", json!("true")),
            ("paused", json!(1)),
            ("paused", Value::Null),
        ] {
            denied(&rig.streaming(&mara, with(field, value)).await?, "invalid_request");
        }
        // Missing `paused` is invalid_request for the owner.
        denied(
            &rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21})).await?,
            "invalid_request",
        );
        // Unchanged after all refusals.
        assert!(root(&rig.presence(&theo, VOICE).await?, 21).get("paused").is_none());

        // Swift SharePublication sends generic titles only. Check both the initial
        // announcement and a later quality change over the native HTTP path.
        let addr = rig.http_addr().await?;
        for (title, rate) in [("Window", 8000), ("Screen", 15000)] {
            let request = json!({"op":"set_publication","channel":VOICE,"track":21,
                "generation":generation,"title":title,"requested_kbps":rate});
            let (status, _, body) = http(addr, &mara, "streaming", request, None).await?;
            assert_eq!(status, 200);
            assert_eq!(body["ok"], true, "{body}");
            assert_eq!(root(&rig.presence(&theo, VOICE).await?, 21)["title"], title);
        }

        // Pause with explicit generation via HTTP /api/v1/request (native URLSession path).
        let before = rig.presence(&theo, VOICE).await?;
        let cursor = rig.preview_cursor(&theo).await?;
        let (status, _, body) = http(addr, &mara, "streaming", write.clone(), None).await?;
        assert_eq!((status, body["ok"].clone(), body["result"].clone()), (200, json!(true), json!({})), "{body}");
        assert!(rig.told(&theo, cursor, VOICE).await?, "viewer notified on pause");
        let paused_presence = rig.presence(&theo, VOICE).await?;
        assert!(rev(&paused_presence) > rev(&before), "preview_rev advances on pause");
        assert_eq!(root(&paused_presence, 21)["paused"], true);
        assert_eq!(root(&rig.presence(&mara, VOICE).await?, 21)["paused"], true);

        // Idempotent pause emits no spurious preview invalidation.
        let cursor = rig.preview_cursor(&theo).await?;
        assert_eq!(ok(rig.streaming(&mara, write.clone()).await?), json!({}));
        assert!(
            !rig.told_within(&theo, cursor, VOICE, Duration::from_millis(120)).await?,
            "idempotent pause should not emit a spurious invalidation"
        );

        // Resume with omitted (optional) generation clears `paused` back to absent.
        let cursor = rig.preview_cursor(&theo).await?;
        assert_eq!(
            ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"paused":false})).await?),
            json!({})
        );
        assert!(rig.told(&theo, cursor, VOICE).await?, "viewer notified on resume");
        let resumed_presence = rig.presence(&theo, VOICE).await?;
        assert!(rev(&resumed_presence) > rev(&paused_presence), "preview_rev advances on resume");
        assert!(root(&resumed_presence, 21).get("paused").is_none(), "{resumed_presence}");

        // Pause with omitted generation and null generation, then resume with explicit generation.
        assert_eq!(
            ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"paused":true})).await?),
            json!({})
        );
        assert_eq!(root(&rig.presence(&theo, VOICE).await?, 21)["paused"], true);
        assert_eq!(
            ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"generation":Value::Null,"paused":false})).await?),
            json!({})
        );
        assert!(root(&rig.presence(&theo, VOICE).await?, 21).get("paused").is_none());

        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_paused_scoped_to_publication_lifetime_and_blocks_stale_writes() -> Result<()> {
    bounded(async {
        let (rig, gates) = gated_rig().await?;
        let _opens = gates.opens();
        let (mara, mara_id) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();

        // 1. A `set_paused` WITHOUT generation held after its read check must
        //    not mutate a replacement publication that started on the same track.
        gates.write.arm(1);
        let stale_without_gen = {
            let client = Client::connect(rig.host()).await?;
            let command = json!({"op":"set_paused","channel":VOICE,"track":21,"paused":true});
            let mara = mara.clone();
            tokio::spawn(async move { client.call(Some(&mara), "streaming", command).await })
        };
        gates.write.reached(1).await?;

        assert_eq!(
            ok(rig.streaming(&mara, json!({"op":"end_publication","channel":VOICE,"track":21,"generation":generation})).await?),
            json!({})
        );
        timeout(WAIT, live.conn.closed()).await.context("old root closed")?;
        let second = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let second_gen = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();
        assert_ne!(second_gen, generation);

        gates.write.release();
        denied(&stale_without_gen.await??, "forbidden");
        assert!(
            root(&rig.presence(&theo, VOICE).await?, 21).get("paused").is_none(),
            "stale write without generation must not pause replacement root"
        );

        // 2. Ending a paused publication leaves the next publication unpaused.
        assert_eq!(
            ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"generation":second_gen,"paused":true})).await?),
            json!({})
        );
        assert_eq!(root(&rig.presence(&theo, VOICE).await?, 21)["paused"], true);
        assert_eq!(
            ok(rig.streaming(&mara, json!({"op":"end_publication","channel":VOICE,"track":21,"generation":second_gen})).await?),
            json!({})
        );
        timeout(WAIT, second.conn.closed()).await.context("second root closed")?;
        let third = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let third_track = root(&rig.presence(&theo, VOICE).await?, 21);
        assert!(third_track.get("paused").is_none(), "fresh publication must start unpaused: {third_track}");
        drop(third);

        // 3. A `set_paused` held across channel access revocation is refused.
        let (room, role) = rig.crew_room("PrivateStage", mara_id).await?;
        let _private_live = rig.publish(&mara, room, 21, 25_000).await?;
        gates.write.arm(1);
        let revoked_write = {
            let client = Client::connect(rig.host()).await?;
            let command = json!({"op":"set_paused","channel":room,"track":21,"paused":true});
            let mara = mara.clone();
            tokio::spawn(async move { client.call(Some(&mara), "streaming", command).await })
        };
        gates.write.reached(1).await?;
        rig.owner("account", json!({"op":"unassign_role","role_id":role,"member_id":mara_id})).await?;
        gates.write.release();
        denied(&revoked_write.await??, "forbidden");

        rig.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_paused_suppresses_stored_previews_and_blocks_still_uploads() -> Result<()> {
    bounded(async {
        let elapsed = Arc::new(std::sync::atomic::AtomicI64::new(100_000));
        let put_checked_gate = Arc::new(Gate::default());
        let still_validated_gate = Arc::new(Gate::default());
        let _open = Opens(vec![put_checked_gate.clone(), still_validated_gate.clone()]);
        let rig = Rig::with(Some(BUDGET), {
            let elapsed = elapsed.clone();
            let put_checked_gate = put_checked_gate.clone();
            let still_validated_gate = still_validated_gate.clone();
            move |hooks| {
                let elapsed = elapsed.clone();
                let put_checked_gate = put_checked_gate.clone();
                let still_validated_gate = still_validated_gate.clone();
                hooks
                    .with_preview_elapsed(Arc::new(move || {
                        elapsed.load(std::sync::atomic::Ordering::Relaxed)
                    }))
                    .with_preview_pause(Arc::new(move |point| {
                        match point {
                            "put_checked" => put_checked_gate.hit(),
                            "still_validated" => still_validated_gate.hit(),
                            _ => {}
                        }
                        true
                    }))
            }
        })
        .await?;
        let (mara, _) = rig.member("Mara").await?;
        let (theo, _) = rig.member("Theo").await?;
        let _live = rig.publish(&mara, VOICE, 21, 25_000).await?;
        let generation = root(&rig.presence(&mara, VOICE).await?, 21)["generation"].clone();

        // Consented publisher uploads a still; viewer sees it in presence & stills.
        ok(rig.call(&mara, "voice_preview", json!({"op":"set_previews","channel":VOICE,"enabled":true})).await?);
        let jpeg = STANDARD.encode(STILL_BASELINE);
        let put = json!({"op":"put_still","channel":VOICE,"track":21,"generation":generation,"jpeg":jpeg});
        ok(rig.call(&mara, "voice_preview", put.clone()).await?);
        assert!(rig.hooks.preview_still_bytes() > 0);
        let before = rig.presence(&theo, VOICE).await?;
        assert_eq!(before["voice_preview"]["stills"].as_array().map(Vec::len), Some(1), "{before}");
        let stills_before = ok(rig.call(&theo, "voice_preview", json!({"op":"stills","channel":VOICE})).await?);
        assert_eq!(stills_before["stills"].as_array().map(Vec::len), Some(1), "{stills_before}");

        // Pause immediately evicts the stored still and suppresses it from presence & stills.
        ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"generation":generation,"paused":true})).await?);
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        let paused = rig.presence(&theo, VOICE).await?;
        assert_eq!(root(&paused, 21)["paused"], true);
        assert_eq!(paused["voice_preview"]["stills"], json!([]), "stored still must be suppressed on pause: {paused}");
        let stills_paused = ok(rig.call(&theo, "voice_preview", json!({"op":"stills","channel":VOICE})).await?);
        assert_eq!(stills_paused["stills"], json!([]), "{stills_paused}");

        // Uploading a new still while paused is refused.
        elapsed.fetch_add(15_000, std::sync::atomic::Ordering::Relaxed);
        denied(&rig.call(&mara, "voice_preview", put.clone()).await?, "forbidden");
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        assert_eq!(rig.presence(&theo, VOICE).await?["voice_preview"]["stills"], json!([]));

        // Resume allows still uploads again.
        ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"generation":generation,"paused":false})).await?);
        ok(rig.call(&mara, "voice_preview", put.clone()).await?);
        assert!(rig.hooks.preview_still_bytes() > 0);
        assert_eq!(rig.presence(&theo, VOICE).await?["voice_preview"]["stills"].as_array().map(Vec::len), Some(1));

        // Race 1: an in-flight put_still paused before the writer (`put_checked`)
        // is refused once `set_paused(true)` commits ahead of it.
        elapsed.fetch_add(15_000, std::sync::atomic::Ordering::Relaxed);
        put_checked_gate.arm(1);
        let put_before_pause = {
            let client = Client::connect(rig.host()).await?;
            let mara = mara.clone();
            let put = put.clone();
            tokio::spawn(async move { client.call(Some(&mara), "voice_preview", put).await })
        };
        put_checked_gate.reached(1).await?;
        ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"generation":generation,"paused":true})).await?);
        put_checked_gate.release();
        denied(&put_before_pause.await??, "forbidden");
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        assert_eq!(rig.presence(&theo, VOICE).await?["voice_preview"]["stills"], json!([]));

        // Race 2: an in-flight put_still already on the writer (`still_validated`)
        // finishes, then `set_paused(true)` serializes behind it on the writer and
        // immediately evicts the stored still.
        ok(rig.streaming(&mara, json!({"op":"set_paused","channel":VOICE,"track":21,"generation":generation,"paused":false})).await?);
        elapsed.fetch_add(15_000, std::sync::atomic::Ordering::Relaxed);
        still_validated_gate.arm(1);
        let put_on_writer = {
            let client = Client::connect(rig.host()).await?;
            let mara = mara.clone();
            let put = put.clone();
            tokio::spawn(async move { client.call(Some(&mara), "voice_preview", put).await })
        };
        still_validated_gate.reached(1).await?;
        let pause_task = {
            let client = Client::connect(rig.host()).await?;
            let mara = mara.clone();
            let generation = generation.clone();
            tokio::spawn(async move {
                client
                    .call(
                        Some(&mara),
                        "streaming",
                        json!({"op":"set_paused","channel":VOICE,"track":21,"generation":generation,"paused":true}),
                    )
                    .await
            })
        };
        still_validated_gate.release();
        ok(put_on_writer.await??);
        ok(pause_task.await??);
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        let after_race = rig.presence(&theo, VOICE).await?;
        assert_eq!(root(&after_race, 21)["paused"], true);
        assert_eq!(after_race["voice_preview"]["stills"], json!([]), "{after_race}");

        rig.stop().await
    })
    .await
}
