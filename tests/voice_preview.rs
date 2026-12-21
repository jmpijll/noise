//! Room previews (UX work package 7, Host contract v3) end to end: a real
//! pinned QUIC host (and its HTTP API where the contract names HTTP) with
//! `NOISE_VOICE_PREVIEW` on through the test hooks, driven by independent
//! clients. Every test named in `docs/ux-hillclimb/IMPLEMENTATION.md`
//! ("Required Rust host tests (WP7 backend)") is here under its own name.
//!
//! No external network: every endpoint binds 127.0.0.1. Every wait is bounded.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use noise_relay::{
    accounts,
    identity, product, transport,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(180);
const VOICE: i64 = accounts::GENERAL_VOICE;
/// The preview clock's start (UTC ms); tests move it by hand.
const T0: i64 = 1_800_000_000_000;
const BASELINE: &[u8] = include_bytes!("fixtures/stills/baseline.jpg");
const PROGRESSIVE: &[u8] = include_bytes!("fixtures/stills/progressive.jpg");
// `voice_join` / `voice_leave` too: the host no longer writes them (rc.8),
// and a test that finds one fails.
const ROW_KINDS: [&str; 4] = ["voice_join", "voice_leave", "live", "stream_end"];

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

fn ok(response: Value) -> Value {
    assert_eq!(response["ok"], true, "expected success, got {response}");
    response["result"].clone()
}

fn denied(response: &Value, code: &str) {
    assert_eq!(response["ok"], false, "expected `{code}`, got {response}");
    assert_eq!(response["error"], code, "expected `{code}`, got {response}");
}

type PauseChannel = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

/// One-shot holds at the host's named room preview points
/// (`PresenceHooks::with_preview_pause`), and points made to fail.
#[derive(Clone, Default)]
struct Holds {
    armed: Arc<Mutex<HashMap<&'static str, PauseChannel>>>,
    failing: Arc<Mutex<HashSet<&'static str>>>,
    triggers: Arc<Mutex<HashMap<&'static str, CommitBarrier>>>,
}

impl Holds {
    fn hook(&self) -> Arc<dyn Fn(&'static str) -> bool + Send + Sync> {
        let holds = self.clone();
        Arc::new(move |point| {
            if let Some(barrier) = holds.triggers.lock().unwrap().remove(point) {
                barrier.armed.store(true, Ordering::SeqCst);
            }
            let armed = holds.armed.lock().unwrap().remove(point);
            if let Some((reached, release)) = armed {
                let _ = reached.send(());
                let _ = release.recv_timeout(Duration::from_secs(30));
            }
            !holds.failing.lock().unwrap().contains(point)
        })
    }

    /// Hold the next operation that passes `point` until released.
    fn arm(&self, point: &'static str) -> Held {
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        self.armed
            .lock()
            .unwrap()
            .insert(point, (reached_tx, release_rx));
        Held {
            reached: Arc::new(Mutex::new(reached_rx)),
            release: release_tx,
        }
    }

    /// Arm `barrier` once the next operation passes `point`: the next
    /// commit on the host's writer (that operation's own, since it holds
    /// the writer) is held in the commit hook.
    fn trigger(&self, point: &'static str, barrier: &CommitBarrier) {
        self.triggers.lock().unwrap().insert(point, barrier.clone());
    }

    /// Make `point` fail (where the host lets it).
    fn fail(&self, point: &'static str, failing: bool) {
        let mut set = self.failing.lock().unwrap();
        if failing {
            set.insert(point);
        } else {
            set.remove(point);
        }
    }
}

/// An armed hold; released when dropped.
struct Held {
    reached: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    release: std::sync::mpsc::Sender<()>,
}

impl Held {
    /// Whether an operation reached the point within `within`.
    async fn reached(&self, within: Duration) -> bool {
        let reached = self.reached.clone();
        tokio::task::spawn_blocking(move || reached.lock().unwrap().recv_timeout(within).is_ok())
            .await
            .unwrap_or(false)
    }

    fn release(&self) {
        let _ = self.release.send(());
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.release.send(());
    }
}

/// A one-shot hold inside the host's commit hook
/// (`PresenceHooks::with_before_commit`), before the commit gate decides.
#[derive(Clone, Default)]
struct CommitBarrier {
    armed: Arc<AtomicBool>,
    reached: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
}

impl CommitBarrier {
    fn hook(&self) -> Arc<dyn Fn() + Send + Sync> {
        let barrier = self.clone();
        Arc::new(move || {
            if barrier.armed.swap(false, Ordering::SeqCst) {
                barrier.reached.store(true, Ordering::SeqCst);
                let start = std::time::Instant::now();
                while !barrier.released.load(Ordering::SeqCst)
                    && start.elapsed() < Duration::from_secs(30)
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        })
    }

    /// Whether a commit reached the barrier within `within`.
    async fn reached(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while !self.reached.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            sleep(Duration::from_millis(5)).await;
        }
        true
    }

    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

/// The host's clocks, moved by hand: the preview UTC clock, the previews'
/// monotonic clock and an offset on the presence (lease) clock.
#[derive(Clone)]
struct Clocks {
    utc: Arc<AtomicI64>,
    mono: Arc<AtomicI64>,
    lease: Arc<AtomicI64>,
}

/// A host with previews on and hand-moved clocks, and its owner.
struct Rig {
    _temp: TempDir,
    dir: PathBuf,
    host: Option<Host>,
    owner: Client,
    owner_session: String,
    clock: Arc<AtomicI64>,
    clocks: Clocks,
    holds: Holds,
    hooks: product::PresenceHooks,
    configure: Arc<dyn Fn(product::PresenceHooks) -> product::PresenceHooks + Send + Sync>,
}

impl Rig {
    async fn new() -> Result<Self> {
        Self::with(|hooks| hooks).await
    }

    async fn with(
        configure: impl Fn(product::PresenceHooks) -> product::PresenceHooks + Send + Sync + 'static,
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
        let clock = Arc::new(AtomicI64::new(T0));
        let clocks = Clocks {
            utc: clock.clone(),
            mono: Arc::new(AtomicI64::new(0)),
            lease: Arc::new(AtomicI64::new(0)),
        };
        let holds = Holds::default();
        let configure: Arc<dyn Fn(product::PresenceHooks) -> product::PresenceHooks + Send + Sync> =
            Arc::new(configure);
        let hooks = Self::hooks(&clocks, &holds, &configure);
        let host = Host::start(&dir, None, hooks.clone()).await?;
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
            clock,
            clocks,
            holds,
            hooks,
            configure,
        })
    }

    fn hooks(
        clocks: &Clocks,
        holds: &Holds,
        configure: &Arc<dyn Fn(product::PresenceHooks) -> product::PresenceHooks + Send + Sync>,
    ) -> product::PresenceHooks {
        let (utc, mono, lease) = (clocks.utc.clone(), clocks.mono.clone(), clocks.lease.clone());
        configure(
            product::PresenceHooks::with_clock(Arc::new(move || {
                accounts::presence_clock_ms() + lease.load(Ordering::SeqCst)
            }))
            .with_voice_preview(true)
            .with_preview_clock(Arc::new(move || utc.load(Ordering::SeqCst)))
            .with_preview_elapsed(Arc::new(move || mono.load(Ordering::SeqCst)))
            .with_preview_pause(holds.hook()),
        )
    }

    fn host(&self) -> &Host {
        self.host.as_ref().expect("host running")
    }

    /// Time passes: the UTC and the monotonic clock move together.
    fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
        self.clocks.mono.fetch_add(ms, Ordering::SeqCst);
    }

    /// The wall clock is adjusted: only UTC moves.
    fn jump_utc(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    /// The presence (lease) clock moves ahead of real time.
    fn lease_advance(&self, ms: i64) {
        self.clocks.lease.fetch_add(ms, Ordering::SeqCst);
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    /// Stop the host and serve the same state directory again (fresh hooks,
    /// same configuration and clock). Returns a new owner client.
    async fn restart(&mut self) -> Result<()> {
        self.stop_host().await?;
        self.start_host(|hooks| hooks).await
    }

    /// Stop the host (a clean stop).
    async fn stop_host(&mut self) -> Result<()> {
        self.owner.close();
        self.host.take().context("host running")?.stop().await
    }

    /// Serve the state directory again with the rig's hooks, then `extra`.
    async fn start_host(
        &mut self,
        extra: impl Fn(product::PresenceHooks) -> product::PresenceHooks,
    ) -> Result<()> {
        self.hooks = extra(Self::hooks(&self.clocks, &self.holds, &self.configure));
        let host = Host::start(&self.dir, None, self.hooks.clone()).await?;
        self.owner = Client::connect(&host).await?;
        self.host = Some(host);
        Ok(())
    }

    /// The host's database, opened beside it.
    fn db(&self) -> Result<rusqlite::Connection> {
        let db = rusqlite::Connection::open(self.dir.join("noise.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(db)
    }

    async fn member_id(&self, session: &str) -> Result<i64> {
        ok(self.call(session, "account", json!({"op":"whoami"})).await?)["member_id"]
            .as_i64()
            .context("member id")
    }

    async fn call(&self, session: &str, area: &str, command: Value) -> Result<Value> {
        self.owner.call(Some(session), area, command).await
    }

    async fn owner(&self, area: &str, command: Value) -> Result<Value> {
        Ok(ok(self.call(&self.owner_session, area, command).await?))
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

    /// A private voice room and a role granted it, which the owner holds;
    /// returns (room, role).
    async fn private_room(&self, name: &str) -> Result<(i64, i64)> {
        let room = self
            .owner(
                "account",
                json!({"op":"create_channel","name":name,"kind":"voice","private":true}),
            )
            .await?["channel_id"]
            .as_i64()
            .context("channel id")?;
        let role = self.role(&format!("{name}-crew")).await?;
        self.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
        )
        .await?;
        let owner_id = self.owner("account", json!({"op":"whoami"})).await?["member_id"]
            .as_i64()
            .context("owner id")?;
        self.assign(role, owner_id).await?;
        Ok((room, role))
    }

    async fn role(&self, name: &str) -> Result<i64> {
        self.owner("account", json!({"op":"create_role","name":name}))
            .await?["role_id"]
            .as_i64()
            .context("role id")
    }

    async fn assign(&self, role: i64, member: i64) -> Result<()> {
        self.owner(
            "account",
            json!({"op":"assign_role","role_id":role,"member_id":member}),
        )
        .await?;
        Ok(())
    }

    async fn presence(&self, session: &str, room: i64) -> Result<Value> {
        Ok(ok(self
            .call(session, "presence", json!({"channel": room}))
            .await?))
    }

    async fn preview(&self, session: &str, command: Value) -> Result<Value> {
        self.call(session, "voice_preview", command).await
    }

    async fn stills(&self, session: &str, room: i64) -> Result<Value> {
        Ok(ok(self
            .preview(session, json!({"op":"stills","channel":room}))
            .await?))
    }

    async fn consent(&self, session: &str, room: i64, enabled: bool) -> Result<()> {
        ok(self
            .preview(
                session,
                json!({"op":"set_previews","channel":room,"enabled":enabled}),
            )
            .await?);
        Ok(())
    }

    async fn put_still(
        &self,
        session: &str,
        room: i64,
        track: u8,
        generation: u64,
        jpeg: &[u8],
    ) -> Result<Value> {
        self.preview(
            session,
            json!({"op":"put_still","channel":room,"track":track,"generation":generation,
                "jpeg":STANDARD.encode(jpeg)}),
        )
        .await
    }

    async fn heartbeat(&self, session: &str, client: &str, room: Option<i64>) -> Result<Value> {
        Ok(ok(self.try_heartbeat(session, client, room).await?))
    }

    /// A heartbeat whose reply may be a refusal.
    async fn try_heartbeat(&self, session: &str, client: &str, room: Option<i64>) -> Result<Value> {
        self.call(
            session,
            "account",
            json!({"op":"online_members","client_id":client,"voice_channel":room,"takeover":true}),
        )
        .await
    }

    async fn leave(&self, session: &str, client: &str) -> Result<()> {
        ok(self
            .call(
                session,
                "account",
                json!({"op":"leave_workspace","client_id":client}),
            )
            .await?);
        Ok(())
    }

    async fn set_muted(
        &self,
        session: &str,
        room: i64,
        muted: bool,
        occupancy: u64,
        client: &str,
    ) -> Result<Value> {
        self.preview(
            session,
            json!({"op":"set_muted","channel":room,"muted":muted,"occupancy":occupancy,"client_id":client}),
        )
        .await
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

    async fn wait(
        &self,
        session: &str,
        since: u64,
        preview_since: Option<u64>,
        timeout_ms: u64,
    ) -> Result<Value> {
        let mut command = json!({"op":"wait","since":since,"timeout_ms":timeout_ms});
        if let Some(cursor) = preview_since {
            command["preview_since"] = cursor.into();
        }
        self.call(session, "events", command).await
    }

    /// The host's cursors now: (seq, preview_seq).
    async fn cursors(&self, session: &str) -> Result<(u64, u64)> {
        let page = ok(self.wait(session, 0, None, 100).await?);
        Ok((
            page["seq"].as_u64().context("seq")?,
            page["preview_seq"].as_u64().context("preview_seq")?,
        ))
    }

    /// The activity rows in `room`'s chat as `session` reads them.
    async fn rows(&self, session: &str, room: i64) -> Result<Vec<Value>> {
        let page = ok(self
            .call(
                session,
                "history",
                json!({"op":"sync","channel_id":room}),
            )
            .await?);
        Ok(page["messages"]
            .as_array()
            .context("messages")?
            .iter()
            .filter(|m| m["kind"].as_str().is_some_and(|k| ROW_KINDS.contains(&k)))
            .cloned()
            .collect())
    }

    /// Poll `rows` until `done` holds (bounded).
    async fn rows_until(
        &self,
        room: i64,
        done: impl Fn(&[Value]) -> bool,
    ) -> Result<Vec<Value>> {
        let deadline = Instant::now() + WAIT;
        loop {
            let rows = self.rows(&self.owner_session, room).await?;
            if done(&rows) {
                return Ok(rows);
            }
            ensure!(Instant::now() < deadline, "rows never settled: {rows:#?}");
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn http_addr(&self) -> Result<SocketAddr> {
        let status = ok(product::local_admin(&self.dir, json!({"op":"status"})).await?);
        Ok(status["listeners"]["http"]
            .as_str()
            .context("http listener")?
            .parse()?)
    }
}

/// The preview part of a presence reply.
fn part(presence: &Value) -> &Value {
    &presence["voice_preview"]
}

fn rev(value: &Value) -> u64 {
    value["preview_rev"]
        .as_u64()
        .or_else(|| value["voice_preview"]["preview_rev"].as_u64())
        .expect("preview_rev")
}

fn occupancy_of(presence: &Value, member: i64) -> Option<u64> {
    part(presence)["members"]
        .as_array()?
        .iter()
        .find(|m| m["member_id"] == member)?["occupancy"]
        .as_u64()
}

fn entry_of(presence: &Value, member: i64) -> Value {
    part(presence)["members"]
        .as_array()
        .and_then(|m| m.iter().find(|m| m["member_id"] == member).cloned())
        .unwrap_or(Value::Null)
}

fn generation_of(presence: &Value, track: u8) -> u64 {
    presence["tracks"]
        .as_array()
        .and_then(|t| {
            t.iter()
                .find(|t| t["track"] == track && t["kind"] == "video" && t["rendition_of"].is_null())
        })
        .and_then(|t| t["generation"].as_u64())
        .unwrap_or_else(|| panic!("track {track} not live: {presence}"))
}

fn track_of(presence: &Value, track: u8) -> Value {
    presence["tracks"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["track"] == track && t["kind"] == "video").cloned())
        .unwrap_or(Value::Null)
}

fn still_refs(presence: &Value) -> Vec<(u64, u64)> {
    part(presence)["stills"]
        .as_array()
        .map(|s| {
            s.iter()
                .map(|s| (s["track"].as_u64().unwrap(), s["generation"].as_u64().unwrap()))
                .collect()
        })
        .unwrap_or_default()
}

/// The rooms of the preview invalidations in a wait answer, in order.
fn preview_rooms(page: &Value) -> Vec<i64> {
    page["events"]
        .as_array()
        .map(|e| {
            e.iter()
                .filter(|e| e["preview"] == true)
                .map(|e| e["channel_id"].as_i64().unwrap())
                .collect()
        })
        .unwrap_or_default()
}

fn has_channels(page: &Value) -> bool {
    page["events"]
        .as_array()
        .is_some_and(|e| e.iter().any(|e| e["kind"] == "channels"))
}

fn video(track: u8) -> Value {
    json!({"kind":"video","track":track,"codec":"av1",
        "format":{"width":640,"height":360,"fps":30,"color":"sdr"}})
}

fn mic(track: u8) -> Value {
    json!({"kind":"audio","track":track,"codec":"opus","audio_source":{"kind":"microphone"}})
}

fn watch(tracks: &[u8]) -> Value {
    json!({"kind":"watch","tracks":tracks})
}

/// Poll presence until `done` holds (bounded).
async fn presence_until(
    rig: &Rig,
    session: &str,
    room: i64,
    done: impl Fn(&Value) -> bool,
) -> Result<Value> {
    let deadline = Instant::now() + WAIT;
    loop {
        let presence = rig.presence(session, room).await?;
        if done(&presence) {
            return Ok(presence);
        }
        ensure!(Instant::now() < deadline, "presence never settled: {presence:#}");
        sleep(Duration::from_millis(25)).await;
    }
}

/// Poll until `set_muted` with occupancy `id` is refused (the id retired).
async fn retired(rig: &Rig, session: &str, id: u64, client: &str) -> Result<()> {
    let deadline = Instant::now() + WAIT;
    loop {
        let reply = rig.set_muted(session, VOICE, true, id, client).await?;
        if reply["error"] == "forbidden" {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "occupancy {id} never retired: {reply}");
        sleep(Duration::from_millis(25)).await;
    }
}

/// A JPEG built marker by marker (the contract's structural cases).
fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0xff, marker];
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn sof(marker: u8, w: u16, h: u16) -> Vec<u8> {
    let mut body = vec![8];
    body.extend_from_slice(&h.to_be_bytes());
    body.extend_from_slice(&w.to_be_bytes());
    body.extend_from_slice(&[1, 1, 0x11, 0]);
    segment(marker, &body)
}

fn jpeg(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

// ---------- C1: access and ordering ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_ops_require_join_permission() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (room, crew) = rig.private_room("crew-voice").await?;
        let (insider, insider_id) = rig.member("Insider").await?;
        rig.assign(crew, insider_id).await?;
        // The current grants cannot make a member who reads the room's chat
        // but may not join it (orchestrator clarification C1): the cases are
        // a member whose role has no grant to the room, and a member with no
        // role at all (a non-member of the private room).
        let (other_role, other_id) = rig.member("OtherRole").await?;
        let elsewhere = rig.role("elsewhere").await?;
        rig.assign(elsewhere, other_id).await?;
        let (outsider, _) = rig.member("Outsider").await?;
        rig.heartbeat(&insider, "insider-web", Some(room)).await?;
        let _live = rig.media(&insider, room, video(21)).await?;
        rig.consent(&insider, room, true).await?;
        let seen = rig.presence(&insider, room).await?;
        let generation = generation_of(&seen, 21);
        let occupancy = occupancy_of(&seen, insider_id).context("insider occupancy")?;
        let before = rig.presence(&insider, room).await?;
        let (seq, cursor) = rig.cursors(&insider).await?;
        for stranger in [&other_role, &outsider] {
            let expected = rig.call(stranger, "presence", json!({"channel": room})).await?;
            assert_eq!(expected["ok"], false, "{expected}");
            for command in [
                json!({"op":"stills","channel":room}),
                json!({"op":"put_still","channel":room,"track":21,"generation":generation,
                    "jpeg":STANDARD.encode(BASELINE)}),
                json!({"op":"set_previews","channel":room,"enabled":true}),
                json!({"op":"set_muted","channel":room,"muted":true,"occupancy":occupancy,
                    "client_id":"insider-web"}),
            ] {
                let reply = rig.preview(stranger, command.clone()).await?;
                assert_eq!(reply, expected, "{command} answered unlike presence");
            }
        }
        // No state change and no event.
        let after = rig.presence(&insider, room).await?;
        assert_eq!(rev(&after), rev(&before));
        assert_eq!(part(&after), part(&before));
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        let page = ok(rig.wait(&insider, seq, Some(cursor), 300).await?);
        assert!(preview_rooms(&page).is_empty(), "{page}");
        assert_eq!(page["preview_seq"], cursor);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_revoked_reader_gets_nothing() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (room, crew) = rig.private_room("crew-voice").await?;
        let (publisher, publisher_id) = rig.member("Publisher").await?;
        rig.assign(crew, publisher_id).await?;
        let readers = rig.role("readers").await?;
        rig.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":readers,"allow":["view_channels"],"deny":[]}),
        )
        .await?;
        let (reader, reader_id) = rig.member("Reader").await?;
        rig.assign(readers, reader_id).await?;
        let _live = rig.media(&publisher, room, video(21)).await?;
        rig.consent(&publisher, room, true).await?;
        let generation = generation_of(&rig.presence(&publisher, room).await?, 21);
        ok(rig.put_still(&publisher, room, 21, generation, BASELINE).await?);
        assert_eq!(rig.stills(&reader, room).await?["stills"].as_array().unwrap().len(), 1);
        let (seq, cursor) = rig.cursors(&reader).await?;
        // Revoke the reader's access (the role loses its grant).
        rig.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":readers,"allow":[],"deny":[]}),
        )
        .await?;
        denied(&rig.call(&reader, "presence", json!({"channel":room})).await?, "forbidden");
        denied(
            &rig.preview(&reader, json!({"op":"stills","channel":room})).await?,
            "forbidden",
        );
        let page = ok(rig.wait(&reader, seq, Some(cursor), 300).await?);
        assert!(has_channels(&page), "{page}");
        assert!(preview_rooms(&page).is_empty(), "{page}");
        // Nothing room-scoped follows, while the room keeps changing.
        let (seq, cursor) = (
            page["seq"].as_u64().unwrap(),
            page["preview_seq"].as_u64().unwrap(),
        );
        rig.consent(&publisher, room, false).await?;
        rig.consent(&publisher, room, true).await?;
        let page = ok(rig.wait(&reader, seq, Some(cursor), 300).await?);
        assert!(preview_rooms(&page).is_empty(), "{page}");
        assert!(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["channel_id"] != room),
            "{page}"
        );
        assert!(page["preview_seq"].as_u64().unwrap() > cursor, "the cursor still moves");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_rev_is_monotonic_per_room() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (member, member_id) = rig.member("Member").await?;
        rig.heartbeat(&member, "member-web", Some(VOICE)).await?;
        let mut publication = Some(rig.media(&owner, VOICE, video(21)).await?);
        let mut last = 0u64;
        // Each step changes one thing; presence and stills then both report a
        // strictly higher rev, and an unchanged room the same rev twice.
        let mut check = async |what: &str| -> Result<()> {
            let first = rig.presence(&owner, VOICE).await?;
            let again = rig.presence(&owner, VOICE).await?;
            let stills = rig.stills(&owner, VOICE).await?;
            assert!(rev(&first) > last, "{what}: {} after {last}", rev(&first));
            assert_eq!(rev(&again), rev(&first), "{what}: unchanged room moved");
            assert_eq!(rev(&stills), rev(&first), "{what}: stills rev");
            last = rev(&first);
            Ok(())
        };
        check("start").await?;
        rig.consent(&owner, VOICE, true).await?;
        check("consent").await?;
        let occupancy = occupancy_of(&rig.presence(&member, VOICE).await?, member_id)
            .context("occupancy")?;
        ok(rig.set_muted(&member, VOICE, true, occupancy, "member-web").await?);
        check("mute").await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        check("still").await?;
        publication.take().unwrap().close();
        publication = Some(rig.media(&owner, VOICE, video(21)).await?);
        presence_until(&rig, &owner, VOICE, |p| {
            track_of(p, 21)["generation"].as_u64().is_some_and(|g| g != generation)
        })
        .await?;
        check("generation").await?;
        let (other, _) = rig.member("Other").await?;
        rig.heartbeat(&other, "other-web", Some(VOICE)).await?;
        check("occupancy").await?;
        // Access to a room (a role change): a private room whose only grant
        // is one role, which the member gains. The room's presence and
        // stills report a strictly higher rev, read by the owner and by the
        // member who just got in; a room nobody touches reads the same rev
        // twice.
        let (private, crew) = rig.private_room("crew-voice").await?;
        let first = rig.presence(&owner, private).await?;
        assert_eq!(rev(&rig.presence(&owner, private).await?), rev(&first), "unchanged");
        denied(&rig.call(&member, "presence", json!({"channel": private})).await?, "forbidden");
        rig.assign(crew, member_id).await?;
        let after = rig.presence(&owner, private).await?;
        assert!(rev(&after) > rev(&first), "access: {} after {}", rev(&after), rev(&first));
        assert_eq!(rev(&rig.stills(&owner, private).await?), rev(&after), "access: stills rev");
        assert_eq!(rev(&rig.presence(&member, private).await?), rev(&after), "the new reader");
        let control = rig.presence(&owner, VOICE).await?;
        assert_eq!(rev(&rig.presence(&owner, VOICE).await?), rev(&control), "control room");
        drop(publication);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_rev_survives_restart() -> Result<()> {
    bounded(async {
        let mut rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        rig.consent(&owner, VOICE, true).await?;
        let (_, cursor) = rig.cursors(&owner).await?;
        let before = rev(&rig.presence(&owner, VOICE).await?).max(cursor);
        rig.restart().await?;
        rig.consent(&owner, VOICE, false).await?;
        let after = rev(&rig.presence(&owner, VOICE).await?);
        assert!(after > before, "{after} after {before}");
        assert!(rev(&rig.stills(&owner, VOICE).await?) > before);
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_rev_matches_its_snapshot() -> Result<()> {
    bounded(async {
        // The hook holds one armed presence reply after its snapshot.
        let armed = Arc::new(AtomicBool::new(false));
        let gate: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>> = Arc::new(Mutex::new(None));
        let (reached_tx, reached_rx) = std::sync::mpsc::channel::<()>();
        let reached_tx = Arc::new(Mutex::new(reached_tx));
        let rig = {
            let (armed, gate, reached_tx) = (armed.clone(), gate.clone(), reached_tx.clone());
            Rig::with(move |hooks| {
                let (armed, gate, reached_tx) = (armed.clone(), gate.clone(), reached_tx.clone());
                hooks.with_after_presence_snapshot(Arc::new(move || {
                    if armed.swap(false, Ordering::SeqCst) {
                        let _ = reached_tx.lock().unwrap().send(());
                        if let Some(release) = gate.lock().unwrap().take() {
                            let _ = release.recv_timeout(Duration::from_secs(20));
                        }
                    }
                }))
            })
            .await?
        };
        let (member, member_id) = rig.member("Member").await?;
        rig.heartbeat(&member, "member-web", Some(VOICE)).await?;
        let occupancy = occupancy_of(&rig.presence(&member, VOICE).await?, member_id)
            .context("occupancy")?;
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        *gate.lock().unwrap() = Some(release_rx);
        armed.store(true, Ordering::SeqCst);
        let held = {
            let client = Client::connect(rig.host()).await?;
            let session = member.clone();
            tokio::spawn(async move {
                let reply = client
                    .call(Some(&session), "presence", json!({"channel": VOICE}))
                    .await;
                client.close();
                reply
            })
        };
        tokio::task::spawn_blocking(move || reached_rx.recv_timeout(Duration::from_secs(10)))
            .await??;
        // The snapshot is taken; commit a mute change, then release it.
        ok(rig.set_muted(&member, VOICE, true, occupancy, "member-web").await?);
        let after = rig.presence(&member, VOICE).await?;
        release_tx.send(())?;
        let held = ok(held.await??);
        assert!(rev(&held) < rev(&after), "{} vs {}", rev(&held), rev(&after));
        assert_eq!(entry_of(&held, member_id).get("muted"), None, "held: own snapshot");
        assert_eq!(entry_of(&after, member_id)["muted"], true);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn consent_change_purges_stills_at_new_rev() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        let stored = rig.presence(&owner, VOICE).await?;
        assert_eq!(still_refs(&stored), [(21, generation)]);
        assert_eq!(rig.hooks.preview_still_bytes(), BASELINE.len());
        rig.consent(&owner, VOICE, false).await?;
        let purged = rig.presence(&owner, VOICE).await?;
        assert!(rev(&purged) > rev(&stored));
        assert!(still_refs(&purged).is_empty());
        assert_eq!(part(&purged)["allow_stills"], false);
        assert_eq!(rig.stills(&owner, VOICE).await?["stills"], json!([]));
        assert_eq!(rig.hooks.preview_still_bytes(), 0, "the bytes are gone");
        rig.consent(&owner, VOICE, true).await?;
        assert_eq!(rig.stills(&owner, VOICE).await?["stills"], json!([]), "not restored");
        assert!(still_refs(&rig.presence(&owner, VOICE).await?).is_empty());
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

// ---------- C2: occupancy ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn occupancy_allocated_on_join() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (member, member_id) = rig.member("Member").await?;
        assert_eq!(occupancy_of(&rig.presence(&member, VOICE).await?, member_id), None);
        rig.heartbeat(&member, "member-web", Some(VOICE)).await?;
        let joined = rig.presence(&member, VOICE).await?;
        let id = occupancy_of(&joined, member_id).context("a new occupancy")?;
        assert!(id < (1u64 << 53), "a JavaScript safe integer");
        rig.heartbeat(&member, "member-web", Some(VOICE)).await?;
        rig.heartbeat(&member, "member-web", Some(VOICE)).await?;
        assert_eq!(occupancy_of(&rig.presence(&member, VOICE).await?, member_id), Some(id));
        // A join by media alone (a microphone, no lease) is a join too.
        let (listener, listener_id) = rig.member("Listener").await?;
        let _listen = rig.media(&listener, VOICE, mic(11)).await?;
        let listed = presence_until(&rig, &listener, VOICE, |p| occupancy_of(p, listener_id).is_some()).await?;
        assert!(occupancy_of(&listed, listener_id).unwrap() > id);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn occupancy_ends_on_leave_disconnect_and_expiry() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (member, member_id) = rig.member("Member").await?;
        let listed = |p: &Value| {
            p["voice_members"]
                .as_array()
                .is_some_and(|m| m.iter().any(|m| m == member_id))
        };
        let mut last = 0u64;
        // 1. An explicit leave.
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let id = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).context("join")?;
        assert!(id > last);
        last = id;
        rig.leave(&member, "web").await?;
        let gone = rig.presence(&member, VOICE).await?;
        assert!(!listed(&gone));
        assert_eq!(occupancy_of(&gone, member_id), None);
        // 2. A media-session disconnect (a microphone-only member).
        let mic_session = rig.media(&member, VOICE, mic(11)).await?;
        let present = presence_until(&rig, &member, VOICE, |p| occupancy_of(p, member_id).is_some()).await?;
        let id = occupancy_of(&present, member_id).unwrap();
        assert!(id > last, "a rejoin gets a higher id");
        last = id;
        mic_session.close();
        let gone = presence_until(&rig, &member, VOICE, |p| !listed(p)).await?;
        assert_eq!(occupancy_of(&gone, member_id), None);
        // 3. Lease expiry: the client stops heartbeating.
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let id = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).context("rejoin")?;
        assert!(id > last);
        last = id;
        {
            let seen = accounts::presence_clock_ms() - 89_000;
            let db = rusqlite::Connection::open(rig.dir.join("noise.sqlite3"))?;
            db.busy_timeout(Duration::from_secs(5))?;
            db.execute("UPDATE workspace_presence SET seen_at = ?1", [seen])?;
        }
        let gone = presence_until(&rig, &member, VOICE, |p| !listed(p)).await?;
        assert_eq!(occupancy_of(&gone, member_id), None);
        // Retired: a write with the old id is refused, and a rejoin is new.
        denied(&rig.set_muted(&member, VOICE, true, id, "web").await?, "forbidden");
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let again = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).context("rejoin")?;
        assert!(again > last);
        last = again;
        // 4. A media-session disconnect while a valid lease keeps the member
        // listed: the occupancy the microphone carried is retired anyway.
        let microphone = rig.media(&member, VOICE, mic(11)).await?;
        ok(rig.set_muted(&member, VOICE, true, again, "web").await?);
        microphone.close();
        retired(&rig, &member, again, "web").await?;
        let present = rig.presence(&member, VOICE).await?;
        assert!(listed(&present), "the lease keeps the member in the room");
        let id = occupancy_of(&present, member_id).context("a new occupancy")?;
        assert!(id > last, "{id} after {last}");
        last = id;
        // 5. A lease that lapsed between two observations and was renewed
        // before any expiry tick or presence read saw the lapse: a new id.
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        rig.hooks.set_skip_reconcile(true);
        rig.lease_advance(90_001);
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        rig.hooks.set_skip_reconcile(false);
        let renewed = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).context("renewed")?;
        assert!(renewed > last, "{renewed} after {last}");
        denied(&rig.set_muted(&member, VOICE, true, last, "web").await?, "forbidden");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn occupancy_owned_by_joining_client() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (member, member_id) = rig.member("Member").await?;
        let (other, other_id) = rig.member("Other").await?;
        rig.heartbeat(&member, "client-a", Some(VOICE)).await?;
        rig.heartbeat(&other, "other-web", Some(VOICE)).await?;
        let id = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).context("A's id")?;
        denied(&rig.set_muted(&member, VOICE, true, id, "client-b").await?, "forbidden");
        denied(&rig.set_muted(&other, VOICE, true, id, "client-a").await?, "forbidden");
        denied(&rig.set_muted(&other, VOICE, true, id, "other-web").await?, "forbidden");
        let unchanged = rig.presence(&member, VOICE).await?;
        assert_eq!(entry_of(&unchanged, member_id).get("muted"), None);
        assert_eq!(entry_of(&unchanged, other_id).get("muted"), None);
        ok(rig.set_muted(&member, VOICE, true, id, "client-a").await?);
        // Identical writes are idempotent: no new revision.
        let muted = rig.presence(&member, VOICE).await?;
        ok(rig.set_muted(&member, VOICE, true, id, "client-a").await?);
        assert_eq!(rev(&rig.presence(&member, VOICE).await?), rev(&muted));
        assert_eq!(entry_of(&muted, member_id)["muted"], true);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rebind_is_a_new_join() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (member, member_id) = rig.member("Member").await?;
        rig.heartbeat(&member, "client-a", Some(VOICE)).await?;
        let a = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).context("A")?;
        ok(rig.set_muted(&member, VOICE, true, a, "client-a").await?);
        // Client B of the same member joins (takes over) the same room.
        rig.heartbeat(&member, "client-b", Some(VOICE)).await?;
        let rebound = rig.presence(&member, VOICE).await?;
        let b = occupancy_of(&rebound, member_id).context("B")?;
        assert!(b > a, "a new id");
        assert_eq!(entry_of(&rebound, member_id).get("muted"), None, "no state carries over");
        denied(&rig.set_muted(&member, VOICE, false, a, "client-a").await?, "forbidden");
        denied(&rig.set_muted(&member, VOICE, false, b, "client-a").await?, "forbidden");
        ok(rig.set_muted(&member, VOICE, false, b, "client-b").await?);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn occupancy_ids_unique_across_restart() -> Result<()> {
    bounded(async {
        let mut rig = Rig::new().await?;
        let (member, member_id) = rig.member("Member").await?;
        let mut seen = BTreeSet::new();
        for client in ["a", "b", "c"] {
            rig.heartbeat(&member, client, Some(VOICE)).await?;
            seen.insert(occupancy_of(&rig.presence(&member, VOICE).await?, member_id).unwrap());
        }
        let highest = *seen.last().unwrap();
        rig.restart().await?;
        for client in ["a", "b", "c"] {
            rig.heartbeat(&member, client, Some(VOICE)).await?;
            let id = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).unwrap();
            assert!(id > highest, "{id} after a restart, {highest} before");
            assert!(seen.insert(id), "id {id} repeated");
        }
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

// ---------- C3: the preview cursor ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_cursor_separate_from_host_seq() -> Result<()> {
    bounded(async {
        // The same script on a stock host and a preview host: the same seq.
        let stock = Rig::with(|hooks| hooks.with_voice_preview(false)).await?;
        let rig = Rig::new().await?;
        let mut seqs = Vec::new();
        for host in [&stock, &rig] {
            let first = ok(host.wait(&host.owner_session, 0, None, 100).await?);
            host.owner(
                "history",
                json!({"op":"send_message","channel_id":accounts::GENERAL_TEXT,"client_message_id":"m-1","body":"hi"}),
            )
            .await?;
            let s0 = first["seq"].as_u64().unwrap();
            let next = ok(host.wait(&host.owner_session, s0, None, 1000).await?);
            let kinds: Vec<Value> = next["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["kind"].clone())
                .collect();
            seqs.push((s0, next["seq"].as_u64().unwrap(), kinds));
            assert_eq!(first.get("preview_seq").is_some(), std::ptr::eq(host, &rig));
            assert_eq!(next.get("preview_seq").is_some(), std::ptr::eq(host, &rig));
        }
        assert_eq!(seqs[0], seqs[1], "flag on and off: the same host events and seq");
        // Preview events move only the preview cursor.
        let owner = rig.owner_session.clone();
        let (seq, cursor) = rig.cursors(&owner).await?;
        rig.consent(&owner, VOICE, true).await?;
        let page = ok(rig.wait(&owner, seq, Some(cursor), 1000).await?);
        assert_eq!(page["seq"], seq);
        assert_eq!(preview_rooms(&page), [VOICE]);
        let moved = page["preview_seq"].as_u64().unwrap();
        assert!(moved > cursor);
        rig.owner(
            "history",
            json!({"op":"send_message","channel_id":accounts::GENERAL_TEXT,"client_message_id":"m-2","body":"again"}),
        )
        .await?;
        let page = ok(rig.wait(&owner, seq, Some(moved), 1000).await?);
        assert!(page["seq"].as_u64().unwrap() > seq, "seq follows host events");
        assert_eq!(page["preview_seq"], moved);
        assert!(preview_rooms(&page).is_empty());
        stock.owner.close();
        stock.host.unwrap().stop().await?;
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_cursor_replays_ordered_prefix() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (private, _) = rig.private_room("crew-voice").await?;
        let lounge = rig
            .owner(
                "account",
                json!({"op":"create_channel","name":"lounge","kind":"voice","private":false}),
            )
            .await?["channel_id"]
            .as_i64()
            .unwrap();
        let (other, _) = rig.member("Other").await?;
        let (seq, cursor) = rig.cursors(&owner).await?;
        let (other_seq, other_cursor) = rig.cursors(&other).await?;
        assert_eq!(other_cursor, cursor);
        rig.consent(&owner, VOICE, true).await?;
        rig.consent(&owner, private, true).await?;
        let first = ok(rig.wait(&owner, seq, Some(cursor), 1000).await?);
        assert_eq!(preview_rooms(&first), [VOICE, private]);
        rig.consent(&owner, lounge, true).await?;
        rig.consent(&owner, VOICE, false).await?;
        let second = ok(rig.wait(&owner, seq, Some(cursor), 1000).await?);
        assert_eq!(preview_rooms(&second), [VOICE, private, lounge], "ordered prefix");
        // Another session at the same cursor: the same prefix, filtered.
        let filtered = ok(rig.wait(&other, other_seq, Some(other_cursor), 1000).await?);
        assert_eq!(preview_rooms(&filtered), [VOICE, lounge]);
        // Mixed: a preview-only answer, then a chat event, then a replay of
        // the same cursor pair: host events first, the preview subsequence
        // a prefix of (here equal to) the earlier one.
        let (seq_now, _) = rig.cursors(&owner).await?;
        let preview_only = ok(rig.wait(&owner, seq_now, Some(cursor), 1000).await?);
        assert_eq!(preview_rooms(&preview_only), [VOICE, private, lounge]);
        assert!(preview_only["events"].as_array().unwrap().iter().all(|e| e["preview"] == true));
        rig.owner(
            "history",
            json!({"op":"send_message","channel_id":accounts::GENERAL_TEXT,"client_message_id":"m-1","body":"hi"}),
        )
        .await?;
        let mixed = ok(rig.wait(&owner, seq_now, Some(cursor), 1000).await?);
        let events = mixed["events"].as_array().unwrap();
        let first_preview = events.iter().position(|e| e["preview"] == true).unwrap();
        assert!(first_preview > 0, "a host event first: {mixed}");
        assert!(events[..first_preview].iter().any(|e| e["kind"] == "chat"));
        assert!(events[first_preview..].iter().all(|e| e["preview"] == true), "host first");
        assert!(preview_rooms(&mixed).starts_with(&preview_rooms(&preview_only)));
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_wake_awaits_host_status() -> Result<()> {
    bounded(async {
        let rig = Rig::with(web_hooks).await?;
        let addr = rig.http_addr().await?;
        let (member, member_id) = rig.member("Member").await?;
        let (seq, cursor) = rig.cursors(&member).await?;
        let started = Instant::now();
        let over_http = {
            let session = member.clone();
            tokio::spawn(async move {
                http(
                    addr,
                    &session,
                    "events",
                    json!({"op":"wait","since":seq,"timeout_ms":12_000,"preview_since":cursor}),
                    None,
                )
                .await
            })
        };
        let poll = {
            let client = Client::connect(rig.host()).await?;
            let session = member.clone();
            tokio::spawn(async move {
                let reply = client
                    .call(
                        Some(&session),
                        "events",
                        json!({"op":"wait","since":seq,"timeout_ms":12_000,"preview_since":cursor}),
                    )
                    .await;
                client.close();
                reply
            })
        };
        sleep(Duration::from_millis(300)).await;
        // Revoke the waiting session; nothing the session can see changes.
        ok(product::local_admin(&rig.dir, json!({"op":"revoke_sessions","member_id":member_id})).await?);
        sleep(Duration::from_millis(300)).await;
        assert!(!poll.is_finished(), "the revocation alone woke the wait");
        // A preview change wakes it: the answer is the host's own.
        rig.consent(&rig.owner_session, VOICE, true).await?;
        let reply = timeout(WAIT, poll).await???;
        assert!(started.elapsed() < Duration::from_secs(8), "woken, not timed out");
        denied(&reply, "unauthenticated");
        let stock = rig.call(&member, "events", json!({"op":"wait","since":seq,"timeout_ms":100})).await?;
        assert_eq!(reply, stock, "the same reply as the host's own wait");
        // Over HTTP too: the same status and body as the host's own wait.
        let (status, _, body) = timeout(WAIT, over_http).await???;
        let (stock_status, _, stock_body) = http(
            addr,
            &member,
            "events",
            json!({"op":"wait","since":seq,"timeout_ms":100}),
            None,
        )
        .await?;
        assert_eq!(body["error"], "unauthenticated", "{body}");
        assert_eq!((status, body), (stock_status, stock_body), "HTTP: the host's own refusal");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trimmed_preview_cursor_gets_channels() -> Result<()> {
    bounded(async {
        let mut rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (seq, cursor) = rig.cursors(&owner).await?;
        // More invalidations than the retained log (1,024).
        for i in 0..1_100 {
            rig.consent(&owner, VOICE, i % 2 == 0).await?;
        }
        let page = ok(rig.wait(&owner, seq, Some(cursor), 1000).await?);
        assert!(has_channels(&page), "{page}");
        assert!(preview_rooms(&page).is_empty(), "refresh, not replay: {page}");
        let fresh = page["preview_seq"].as_u64().unwrap();
        let quiet = ok(rig.wait(&owner, seq, Some(fresh), 200).await?);
        assert!(!has_channels(&quiet));
        // A cursor from before a restart is older than the retained log too.
        rig.restart().await?;
        let page = ok(rig.wait(&owner, seq, Some(fresh), 1000).await?);
        assert!(has_channels(&page), "{page}");
        // And so is one the host never issued.
        let page = ok(rig.wait(&owner, seq, Some(u64::MAX >> 12), 1000).await?);
        assert!(has_channels(&page), "{page}");
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

// ---------- C4: stills ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn still_must_be_complete_jpeg() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let _a = rig.media(&owner, VOICE, video(21)).await?;
        let _b = rig.media(&owner, VOICE, video(22)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let presence = rig.presence(&owner, VOICE).await?;
        let (ga, gb) = (generation_of(&presence, 21), generation_of(&presence, 22));
        let sos = segment(0xda, &[1, 1, 0, 0, 0x3f, 0]);
        let data = vec![0x12, 0x34, 0xff, 0x00, 0x56];
        let eoi = vec![0xff, 0xd9];
        let good = jpeg(&[sof(0xc0, 320, 180), sos.clone(), data.clone(), eoi.clone()]);
        // SOI 2 + SOF 13 + COM (4 + n) + SOS 10 + data 5 + EOI 2 = 49,153.
        let mut padded = jpeg(&[sof(0xc0, 320, 180), segment(0xfe, &[0; 49_153 - 36])]);
        padded.extend_from_slice(&[sos.clone(), data.clone(), eoi.clone()].concat());
        assert_eq!(padded.len(), 49_153);
        for (name, bad) in [
            ("no SOS", jpeg(&[sof(0xc0, 320, 180), eoi.clone()])),
            ("scan before the frame header", jpeg(&[sos.clone(), data.clone(), sof(0xc0, 320, 180), eoi.clone()])),
            ("two frame headers", jpeg(&[sof(0xc0, 320, 180), sof(0xc0, 320, 180), sos.clone(), data.clone(), eoi.clone()])),
            ("no EOI", jpeg(&[sof(0xc0, 320, 180), sos.clone(), data.clone()])),
            ("bytes after EOI", [good.clone(), vec![0]].concat()),
            ("restart marker outside a scan", jpeg(&[sof(0xc0, 320, 180), vec![0xff, 0xd0], sos.clone(), data.clone(), eoi.clone()])),
            ("SOS directly followed by EOI", jpeg(&[sof(0xc0, 320, 180), sos.clone(), eoi.clone()])),
            ("321 x 180", jpeg(&[sof(0xc0, 321, 180), sos.clone(), data.clone(), eoi.clone()])),
            ("49,153 bytes", padded),
        ] {
            let reply = rig.put_still(&owner, VOICE, 21, ga, &bad).await?;
            assert_eq!(reply["error"], "invalid_request", "{name}: {reply}");
        }
        let not_base64 = rig
            .preview(&owner, json!({"op":"put_still","channel":VOICE,"track":21,"generation":ga,"jpeg":"not base64!"}))
            .await?;
        denied(&not_base64, "invalid_request");
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        // A real baseline frame and a real progressive one (several scans).
        ok(rig.put_still(&owner, VOICE, 21, ga, BASELINE).await?);
        ok(rig.put_still(&owner, VOICE, 22, gb, PROGRESSIVE).await?);
        assert_eq!(rig.hooks.preview_still_bytes(), BASELINE.len() + PROGRESSIVE.len());
        let stills = rig.stills(&owner, VOICE).await?;
        let jpegs: Vec<&str> = stills["stills"].as_array().unwrap().iter().map(|s| s["jpeg"].as_str().unwrap()).collect();
        assert_eq!(jpegs, [STANDARD.encode(BASELINE), STANDARD.encode(PROGRESSIVE)]);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn still_bytes_evicted_at_expiry() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        let first = rig.stills(&owner, VOICE).await?["stills"][0]["captured_at"].as_i64().unwrap();
        assert_eq!(first, rig.now());
        assert_eq!(rig.hooks.preview_still_bytes(), BASELINE.len());
        let (seq, cursor) = rig.cursors(&owner).await?;
        rig.advance(40_000);
        // The sweep evicts the bytes and tells readers.
        let page = ok(rig.wait(&owner, seq, Some(cursor), 5_000).await?);
        assert_eq!(preview_rooms(&page), [VOICE]);
        assert_eq!(rig.hooks.preview_still_bytes(), 0, "memory accounting drops");
        assert!(still_refs(&rig.presence(&owner, VOICE).await?).is_empty());
        assert_eq!(rig.stills(&owner, VOICE).await?["stills"], json!([]));
        // The next upload is announced as a new still at a new time.
        let cursor = page["preview_seq"].as_u64().unwrap();
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        let page = ok(rig.wait(&owner, seq, Some(cursor), 1000).await?);
        assert_eq!(preview_rooms(&page), [VOICE]);
        let again = rig.stills(&owner, VOICE).await?["stills"][0]["captured_at"].as_i64().unwrap();
        assert_eq!(again, first + 40_000);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

fn web_hooks(hooks: product::PresenceHooks) -> product::PresenceHooks {
    hooks.with_web(noise_relay::web::WebConfig::new(
        Some("127.0.0.1:0".parse().unwrap()),
        None,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn still_upload_rate_limited_per_publication() -> Result<()> {
    bounded(async {
        let rig = Rig::with(web_hooks).await?;
        let owner = rig.owner_session.clone();
        let addr = rig.http_addr().await?;
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        let upload = |jpeg: &[u8]| {
            json!({"op":"put_still","channel":VOICE,"track":21,"generation":generation,"jpeg":STANDARD.encode(jpeg)})
        };
        let (status, _, body) = http(addr, &owner, "voice_preview", upload(BASELINE), None).await?;
        assert_eq!((status, body["ok"].clone()), (200, json!(true)));
        rig.advance(3_500);
        let (status, head, body) = http(addr, &owner, "voice_preview", upload(PROGRESSIVE), None).await?;
        assert_eq!(status, 429);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "rate_limited");
        assert_eq!(body["retry_after_ms"], 6_500);
        assert!(head.contains("\r\nretry-after: 7"), "{head}");
        assert!(head.contains("cache-control: no-store"));
        assert_eq!(rig.hooks.preview_still_bytes(), BASELINE.len(), "stores nothing");
        // After 10 s an upload is accepted, and it replaces the frame.
        rig.advance(6_500);
        let (status, _, body) = http(addr, &owner, "voice_preview", upload(PROGRESSIVE), None).await?;
        assert_eq!((status, body["ok"].clone()), (200, json!(true)));
        assert_eq!(rig.hooks.preview_still_bytes(), PROGRESSIVE.len(), "one frame per publication");
        let stills = rig.stills(&owner, VOICE).await?;
        assert_eq!(stills["stills"].as_array().unwrap().len(), 1);
        // The native API carries the same refusal.
        rig.advance(1_000);
        let native = rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?;
        assert_eq!(native, json!({"ok":false,"error":"rate_limited","retry_after_ms":9_000}));
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

// ---------- C5: viewers ----------

fn free_udp_port() -> Result<SocketAddr> {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0")?;
    Ok(socket.local_addr()?)
}

/// An SDP offer that watches `track` (AV1) and a browser peer that never
/// takes part in ICE: the gateway answers and joins upstream, nothing more.
fn silent_offer(track: u8) -> Result<Value> {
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
    let mid = api.add_media(MediaKind::Video, Flow::RecvOnly, None, None, None);
    let (offer, _pending) = api.apply().context("offer")?;
    let map = noise_relay::rtc::TrackMap {
        mid: mid.to_string(),
        track,
        generation: None,
        direction: noise_relay::rtc::Direction::Watch,
        kind: noise_relay::rtc::Kind::Video,
        codec: Some(noise_relay::rtc::Codec::Av1),
        audio_source: None,
    };
    Ok(json!({"channel": VOICE, "sdp": offer.to_sdp_string(), "tracks": [map]}))
}

/// Open the private, pinned local worker endpoint as the rendition service
/// does and publish rendition track 245 of `source`.
async fn rendition_worker(rig: &Rig, source: u8, generation: u64) -> Result<Client> {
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
            Some(&rig.owner_session),
            "media",
            json!({"channel":VOICE,
                "role":{"kind":"video","codec":"av1","track":245,"format":{"width":320,"height":180,"fps":15,"color":"sdr"}},
                "worker":{"operator":operator,"source":source,"generation":generation,"input_size":[640,360]}}),
        )
        .await?;
    ok(reply);
    Ok(local)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewers_count_live_receive_peers_once_per_member() -> Result<()> {
    bounded(async {
        let rtc = free_udp_port()?;
        let rig = Rig::with(move |hooks| web_hooks(hooks).with_rtc_addr(rtc)).await?;
        let owner = rig.owner_session.clone();
        let (a, _) = rig.member("Ann").await?;
        let (b, _) = rig.member("Ben").await?;
        let (c, _) = rig.member("Cat").await?;
        let _source = rig.media(&owner, VOICE, video(21)).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        let _rendition = rendition_worker(&rig, 21, generation).await?;
        let viewers = |p: &Value| track_of(p, 21)["viewers"].as_u64();
        assert_eq!(viewers(&rig.presence(&owner, VOICE).await?), Some(0));
        // Two peers of one member (the source and its rendition), one of
        // another member: 2.
        let a_source = rig.media(&a, VOICE, watch(&[21])).await?;
        let _a_rendition = rig.media(&a, VOICE, watch(&[245])).await?;
        let _b_source = rig.media(&b, VOICE, watch(&[21])).await?;
        let seen = presence_until(&rig, &owner, VOICE, |p| viewers(p) == Some(2)).await?;
        assert_eq!(track_of(&seen, 245).get("viewers"), None, "renditions count for their source");
        // An accepted browser offer whose peer never connects is not counted.
        let addr = rig.http_addr().await?;
        let (status, _, answer) = http(addr, &c, "rtc", silent_offer(21)?, None).await?;
        assert_eq!(status, 200);
        assert_eq!(answer["ok"], true, "{answer}");
        sleep(Duration::from_millis(500)).await;
        assert_eq!(viewers(&rig.presence(&owner, VOICE).await?), Some(2));
        // One of Ann's two peers closing keeps her counted.
        a_source.close();
        sleep(Duration::from_millis(300)).await;
        assert_eq!(viewers(&rig.presence(&owner, VOICE).await?), Some(2));
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewers_drop_on_last_watch_close_in_call() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (member, member_id) = rig.member("Member").await?;
        let _source = rig.media(&owner, VOICE, video(21)).await?;
        let _mic = rig.media(&member, VOICE, mic(11)).await?;
        let viewing = rig.media(&member, VOICE, watch(&[21])).await?;
        let viewers = |p: &Value| track_of(p, 21)["viewers"].as_u64();
        presence_until(&rig, &owner, VOICE, |p| viewers(p) == Some(1)).await?;
        let (seq, cursor) = rig.cursors(&owner).await?;
        viewing.close();
        let page = ok(rig.wait(&owner, seq, Some(cursor), 5_000).await?);
        assert_eq!(preview_rooms(&page), [VOICE], "an invalidation is sent");
        let after = presence_until(&rig, &owner, VOICE, |p| viewers(p) == Some(0)).await?;
        assert!(
            after["voice_members"].as_array().unwrap().iter().any(|m| m == member_id),
            "still in the call: {after}"
        );
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

// ---------- C6: history ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_rows_are_durable_system_messages() -> Result<()> {
    bounded(async {
        let mut rig = Rig::new().await?;
        let (room, _) = rig.private_room("crew-voice").await?;
        let guests = rig.role("guests").await?;
        rig.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":guests,"allow":["view_channels"],"deny":[]}),
        )
        .await?;
        let (member, member_id) = rig.member("Member").await?;
        rig.assign(guests, member_id).await?;
        rig.heartbeat(&member, "web", Some(room)).await?;
        let live = rig.media(&member, room, video(21)).await?;
        rig.rows_until(room, |rows| rows.iter().any(|r| r["kind"] == "live")).await?;
        live.close();
        rig.rows_until(room, |rows| rows.iter().any(|r| r["kind"] == "stream_end")).await?;
        // The member loses the room (and with it any right to post there):
        // the rows stay the system's.
        rig.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":guests,"allow":[],"deny":[]}),
        )
        .await?;
        // The leave writes no row (rc.8: joins and leaves are not written).
        let _ = rig.leave(&member, "web").await;
        sleep(Duration::from_millis(300)).await;
        let rows = rig.rows_until(room, |rows| rows.len() == 2).await?;
        let kinds: Vec<&str> = rows.iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["live", "stream_end"]);
        for row in &rows {
            assert_eq!(row["author_id"], Value::Null, "the system author: {row}");
            assert_eq!(row["event"]["member_id"], member_id, "{row}");
        }
        assert_eq!(rows[0]["event"]["track"], 21);
        assert_eq!(rows[0]["event"]["room_id"], room);
        assert_eq!(rows[1]["event"]["generation"], rows[0]["event"]["generation"]);
        // A refreshed reader and a reader after a host restart: identical.
        let refreshed = rig.rows(&rig.owner_session, room).await?;
        assert_eq!(refreshed, rows);
        rig.restart().await?;
        let restarted = rig.rows(&rig.owner_session, room).await?;
        assert_eq!(restarted, rows);
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_rows_only_for_streams_across_occupancies() -> Result<()> {
    bounded(async {
        let mut rig = Rig::new().await?;
        let (member, member_id) = rig.member("Member").await?;
        // A join, replayed by heartbeats: one occupancy, no row (rc.8).
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let first = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).unwrap();
        for _ in 0..3 {
            rig.heartbeat(&member, "web", Some(VOICE)).await?;
        }
        // A microphone reconnect: the microphone carried the occupancy, so
        // its close retires it; the lease keeps the member listed, with a
        // second occupancy, which the client's heartbeats carry on.
        let microphone = rig.media(&member, VOICE, mic(11)).await?;
        ok(rig.set_muted(&member, VOICE, true, first, "web").await?);
        microphone.close();
        retired(&rig, &member, first, "web").await?;
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let second = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).unwrap();
        assert!(second > first, "{second} after {first}");
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        assert_eq!(occupancy_of(&rig.presence(&member, VOICE).await?, member_id), Some(second));
        // A publication: one went-live row and one end row.
        let live = rig.media(&member, VOICE, video(21)).await?;
        rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "live")).await?;
        live.close();
        rig.rows_until(VOICE, |rows| rows.len() == 2).await?;
        rig.leave(&member, "web").await?;
        // Restarts replay nothing; the next join is a third occupancy, and
        // no row.
        rig.restart().await?;
        rig.restart().await?;
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let third = occupancy_of(&rig.presence(&member, VOICE).await?, member_id).unwrap();
        assert!(third > second);
        let rows = rig.rows_until(VOICE, |rows| rows.len() == 2).await?;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(rig.rows(&rig.owner_session, VOICE).await?, rows, "nothing more");
        let kinds: Vec<&str> = rows.iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["live", "stream_end"]);
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_end_duration_from_host_times() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let started = rig.now();
        let live = rig.media(&owner, VOICE, video(21)).await?;
        rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "live")).await?;
        rig.advance(4_321_000);
        live.close();
        let rows = rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "stream_end")).await?;
        let end = &rows.iter().find(|r| r["kind"] == "stream_end").unwrap()["event"];
        assert_eq!(end["started_at_ms"], started);
        assert_eq!(end["ended_at_ms"], started + 4_321_000);
        assert_eq!(end["duration_ms"], 4_321_000);
        assert_eq!(end["track"], 21);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn went_live_row_in_room() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let mut role = video(21);
        role["title"] = "Starfall".into();
        let _live = rig.media(&owner, VOICE, role).await?;
        let presence = rig.presence(&owner, VOICE).await?;
        let generation = generation_of(&presence, 21);
        assert_eq!(track_of(&presence, 21)["title"], "Starfall");
        let rows = rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "live")).await?;
        let row = rows.iter().find(|r| r["kind"] == "live").unwrap();
        let owner_id = ok(rig.call(&owner, "account", json!({"op":"whoami"})).await?)["member_id"].clone();
        assert_eq!(
            row["event"],
            json!({"member_id": owner_id, "room_id": VOICE, "track": 21, "generation": generation, "title": "Starfall"})
        );
        // Besides the stock go-live row in #general (after its settle).
        let deadline = Instant::now() + WAIT;
        loop {
            let general = ok(rig
                .call(&owner, "history", json!({"op":"sync","channel_id":accounts::GENERAL_TEXT}))
                .await?);
            if general["messages"].as_array().unwrap().iter().any(|m| m["kind"] == "live") {
                break;
            }
            ensure!(Instant::now() < deadline, "no go-live row in #general: {general}");
            sleep(Duration::from_millis(50)).await;
        }
        // A title longer than 128 characters is refused.
        let client = Client::connect(rig.host()).await?;
        let mut long = video(22);
        long["title"] = "x".repeat(129).into();
        let reply = client
            .call(Some(&owner), "media", json!({"channel":VOICE,"role":long}))
            .await?;
        denied(&reply, "invalid_request");
        client.close();
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

// ---------- Flag and transport ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_preview_flag_off_is_stock() -> Result<()> {
    bounded(async {
        let rig = Rig::with(|hooks| hooks.with_voice_preview(false)).await?;
        let owner = rig.owner_session.clone();
        let unknown_area = rig.call(&owner, "no_such_area", json!({"op":"stills","channel":VOICE})).await?;
        denied(&unknown_area, "invalid_request");
        for command in [
            json!({"op":"stills","channel":VOICE}),
            json!({"op":"set_previews","channel":VOICE,"enabled":true}),
            json!({"op":"set_muted","channel":VOICE,"muted":true,"occupancy":1,"client_id":"web"}),
            json!({"op":"put_still","channel":VOICE,"track":21,"generation":1,"jpeg":STANDARD.encode(BASELINE)}),
        ] {
            assert_eq!(rig.preview(&owner, command).await?, unknown_area, "the area is unsupported");
        }
        let unknown_field = rig
            .call(&owner, "events", json!({"op":"wait","since":0,"timeout_ms":100,"bogus":1}))
            .await?;
        let page = rig.wait(&owner, 0, Some(1), 100).await?;
        assert_eq!(page, unknown_field, "preview_since is an unknown field");
        let page = ok(rig.wait(&owner, 0, None, 100).await?);
        assert_eq!(page.get("preview_seq"), None);
        // A title is an unknown field too.
        let client = Client::connect(rig.host()).await?;
        let mut titled = video(22);
        titled["title"] = "Starfall".into();
        let mut bogus = video(22);
        bogus["bogus"] = 1.into();
        let a = client.call(Some(&owner), "media", json!({"channel":VOICE,"role":titled})).await?;
        let b = client.call(Some(&owner), "media", json!({"channel":VOICE,"role":bogus})).await?;
        assert_eq!(a, b);
        assert_eq!(a["ok"], false);
        client.close();
        // Joins, leaves, a stream and its end: no rows and no fields.
        let (member, _) = rig.member("Member").await?;
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let _mic = rig.media(&member, VOICE, mic(11)).await?;
        let live = rig.media(&owner, VOICE, video(21)).await?;
        let presence = rig.presence(&owner, VOICE).await?;
        assert_eq!(presence.get("voice_preview"), None);
        let track = track_of(&presence, 21);
        assert_eq!((track.get("viewers"), track.get("title")), (None, None));
        sleep(Duration::from_millis(2_000)).await;
        live.close();
        rig.leave(&member, "web").await?;
        sleep(Duration::from_millis(500)).await;
        assert!(rig.rows(&owner, VOICE).await?.is_empty());
        let db = rig.db()?;
        let open: i64 = db.query_row("SELECT count(*) FROM voice_activity_open", [], |r| r.get(0))?;
        assert_eq!(open, 0, "no span opened");
        let system: i64 = db.query_row(
            "SELECT count(*) FROM history_messages WHERE author_id IS NULL AND channel_id = ?1",
            [VOICE],
            |r| r.get(0),
        )?;
        assert_eq!(system, 0, "no activity row");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_replies_no_store_and_pin() -> Result<()> {
    bounded(async {
        let rig = Rig::with(web_hooks).await?;
        let owner = rig.owner_session.clone();
        let addr = rig.http_addr().await?;
        let pin = ok(rig.call(&owner, "account", json!({"op":"whoami"})).await?)["server_pin"]
            .as_str()
            .context("server pin")?
            .to_owned();
        rig.heartbeat(&owner, "web", Some(VOICE)).await?;
        let occupancy = occupancy_of(&rig.presence(&owner, VOICE).await?, 1).unwrap_or(1);
        let requests = [
            ("presence", json!({"channel":VOICE})),
            ("voice_preview", json!({"op":"stills","channel":VOICE})),
            ("voice_preview", json!({"op":"set_previews","channel":VOICE,"enabled":true})),
            ("voice_preview", json!({"op":"set_muted","channel":VOICE,"muted":false,"occupancy":occupancy,"client_id":"web"})),
            ("voice_preview", json!({"op":"put_still","channel":VOICE,"track":21,"generation":1,"jpeg":STANDARD.encode(BASELINE)})),
            ("events", json!({"op":"wait","since":0,"timeout_ms":100,"preview_since":1})),
        ];
        for (area, command) in &requests {
            let (status, head, _) = http(addr, &owner, area, command.clone(), Some(&pin)).await?;
            assert_eq!(status, 200, "{area} {command}");
            assert!(head.contains("cache-control: no-store"), "{area}: {head}");
        }
        // A stored frame and a stills read that carries it: 200, no-store.
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        let (status, head, body) = http(
            addr,
            &owner,
            "voice_preview",
            json!({"op":"put_still","channel":VOICE,"track":21,"generation":generation,"jpeg":STANDARD.encode(BASELINE)}),
            Some(&pin),
        )
        .await?;
        assert_eq!((status, &body["ok"]), (200, &json!(true)), "{body}");
        assert!(head.contains("cache-control: no-store"), "{head}");
        let (status, head, body) =
            http(addr, &owner, "voice_preview", requests[1].1.clone(), Some(&pin)).await?;
        assert_eq!(status, 200);
        assert_eq!(body["result"]["stills"][0]["jpeg"], STANDARD.encode(BASELINE), "{body}");
        assert!(head.contains("cache-control: no-store"), "{head}");
        for (area, command) in [&requests[0], &requests[1], &requests[5]] {
            let (status, head, body) =
                http(addr, &owner, area, command.clone(), Some("not-this-host")).await?;
            assert_eq!(status, 409, "{area}");
            assert_eq!(body["error"], "server_identity_changed");
            assert!(head.contains("cache-control: no-store"));
        }
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

// ---------- Round-1 privacy rules ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn consent_defaults_off() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        let presence = rig.presence(&owner, VOICE).await?;
        assert_eq!(part(&presence)["version"], 1);
        assert_eq!(part(&presence)["allow_stills"], false);
        let generation = generation_of(&presence, 21);
        denied(&rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?, "forbidden");
        assert_eq!(rig.stills(&owner, VOICE).await?["stills"], json!([]));
        rig.consent(&owner, VOICE, true).await?;
        assert_eq!(part(&rig.presence(&owner, VOICE).await?)["allow_stills"], true);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        assert_eq!(rig.stills(&owner, VOICE).await?["stills"].as_array().unwrap().len(), 1);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn still_cap_four_root_publications() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        rig.consent(&owner, VOICE, true).await?;
        let mut sessions = Vec::new();
        for track in 21..=25u8 {
            sessions.push(rig.media(&owner, VOICE, video(track)).await?);
            sleep(Duration::from_millis(5)).await;
        }
        let presence = rig.presence(&owner, VOICE).await?;
        for track in 21..=25u8 {
            let generation = generation_of(&presence, track);
            ok(rig.put_still(&owner, VOICE, track, generation, BASELINE).await?);
        }
        let refs = still_refs(&rig.presence(&owner, VOICE).await?);
        let tracks: Vec<u64> = refs.iter().map(|(t, _)| *t).collect();
        assert_eq!(tracks, [21, 22, 23, 24], "the first four, in publication order");
        let stills = rig.stills(&owner, VOICE).await?;
        let tracks: Vec<u64> = stills["stills"].as_array().unwrap().iter().map(|s| s["track"].as_u64().unwrap()).collect();
        assert_eq!(tracks, [21, 22, 23, 24]);
        // At most 128 occupants, in roster order. Seed the 129 guests directly
        // in the store so this occupant-cap test stays independent of the
        // per-IP `account.join` rate limit.
        let invite = rig
            .owner("account", json!({"op":"create_invite","expires_at":hour_from_now(),"max_uses":200}))
            .await?["invite"]
            .as_str()
            .unwrap()
            .to_owned();
        let guest_sessions: Vec<String> = {
            let mut db = product::open_store(&rig.dir, false)?;
            let mut out = Vec::with_capacity(129);
            for i in 0..129 {
                let session = random_secret();
                let cmd: accounts::Command = serde_json::from_value(json!({
                    "op": "join",
                    "invite": invite,
                    "join_secret": session,
                    "display_name": format!("Guest {i}"),
                }))?;
                accounts::execute(&mut db, None, cmd)?;
                out.push(session);
            }
            out
        };
        for session in guest_sessions {
            rig.heartbeat(&session, "web", Some(VOICE)).await?;
        }
        let presence = rig.presence(&owner, VOICE).await?;
        let roster: Vec<Value> = presence["voice_members"].as_array().unwrap().clone();
        assert!(roster.len() > 128);
        let listed: Vec<Value> = part(&presence)["members"].as_array().unwrap().iter().map(|m| m["member_id"].clone()).collect();
        assert_eq!(listed, roster[..128]);
        drop(sessions);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_stamps_captured_at() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        rig.advance(1_234);
        ok(rig
            .preview(
                &owner,
                json!({"op":"put_still","channel":VOICE,"track":21,"generation":generation,
                    "jpeg":STANDARD.encode(BASELINE),"captured_at":42}),
            )
            .await?);
        let stills = rig.stills(&owner, VOICE).await?;
        assert_eq!(stills["stills"][0]["captured_at"], T0 + 1_234);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stills_only_own_live_publication() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (member, _) = rig.member("Member").await?;
        rig.consent(&owner, VOICE, true).await?;
        rig.consent(&member, VOICE, true).await?;
        let first = rig.media(&owner, VOICE, video(21)).await?;
        let old = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        // Another member's publication.
        denied(&rig.put_still(&member, VOICE, 21, old, BASELINE).await?, "forbidden");
        // A track that is not live, and a generation that is not the live one.
        denied(&rig.put_still(&owner, VOICE, 22, old, BASELINE).await?, "forbidden");
        denied(&rig.put_still(&owner, VOICE, 21, old + 1_000, BASELINE).await?, "forbidden");
        let beyond = rig
            .preview(&owner, json!({"op":"put_still","channel":VOICE,"track":1_021,"generation":old,
                "jpeg":STANDARD.encode(BASELINE)}))
            .await?;
        denied(&beyond, "forbidden");
        ok(rig.put_still(&owner, VOICE, 21, old, BASELINE).await?);
        // An ended generation: the replacement's still is a new one, and the
        // old generation is refused.
        first.close();
        let _second = rig.media(&owner, VOICE, video(21)).await?;
        let new = generation_of(
            &presence_until(&rig, &owner, VOICE, |p| {
                track_of(p, 21)["generation"].as_u64().is_some_and(|g| g != old)
            })
            .await?,
            21,
        );
        assert!(still_refs(&rig.presence(&owner, VOICE).await?).is_empty(), "withdrawn");
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        denied(&rig.put_still(&owner, VOICE, 21, old, BASELINE).await?, "forbidden");
        ok(rig.put_still(&owner, VOICE, 21, new, BASELINE).await?);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_fields_omitted() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (member, member_id) = rig.member("Member").await?;
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let _microphone = rig.media(&member, VOICE, mic(11)).await?;
        let entry = entry_of(&rig.presence(&member, VOICE).await?, member_id);
        assert!(entry["occupancy"].as_u64().is_some());
        assert_eq!(entry.get("muted"), None, "no muted before a report");
        assert_eq!(entry.get("speaking"), None, "no speaking without an audio level");
        // Audio levels as the browser gateway reports them (RFC 6464, dBov).
        let feed = |level: i8, packets: usize| {
            for _ in 0..packets {
                rig.hooks.preview_audio_level(VOICE, 11, level);
            }
        };
        let speaking = |p: &Value| entry_of(p, member_id).get("speaking").cloned();
        let deadline = Instant::now() + WAIT;
        let seen = loop {
            feed(-20, 5);
            let presence = rig.presence(&member, VOICE).await?;
            if speaking(&presence) == Some(json!(true)) || Instant::now() > deadline {
                break presence;
            }
            sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(speaking(&seen), Some(json!(true)), "{seen}");
        // Quiet packets (below -50 dBov): speech ends after the hangover.
        let deadline = Instant::now() + WAIT;
        let quiet = loop {
            feed(-90, 5);
            let presence = rig.presence(&member, VOICE).await?;
            if speaking(&presence) == Some(json!(false)) || Instant::now() > deadline {
                break presence;
            }
            sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(speaking(&quiet), Some(json!(false)), "{quiet}");
        // Never speaking while muted, however loud.
        let occupancy = entry["occupancy"].as_u64().unwrap();
        ok(rig.set_muted(&member, VOICE, true, occupancy, "web").await?);
        for _ in 0..20 {
            feed(-10, 5);
            let presence = rig.presence(&member, VOICE).await?;
            let entry = entry_of(&presence, member_id);
            assert_eq!(entry["muted"], true);
            assert_ne!(entry.get("speaking"), Some(&json!(true)), "{presence}");
            sleep(Duration::from_millis(25)).await;
        }
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

// ---------- Review 1 repros (round 2) ----------

/// A call on its own connection, in the background.
async fn spawn_call(
    rig: &Rig,
    session: &str,
    area: &'static str,
    command: Value,
) -> Result<JoinHandle<Result<Value>>> {
    let client = Client::connect(rig.host()).await?;
    let session = session.to_owned();
    Ok(tokio::spawn(async move {
        let reply = client.call(Some(&session), area, command).await;
        client.close();
        reply
    }))
}

const MAX_SAFE: u64 = (1u64 << 53) - 1;

/// Blocker 1: a withdrawal is in force in memory before it commits, and
/// concurrent toggles land in memory in commit order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stills_obey_committed_consent_during_concurrent_toggles() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let owner_id = rig.member_id(&owner).await?;
        let (reader, _) = rig.member("Reader").await?;
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        assert_eq!(rig.stills(&reader, VOICE).await?["stills"].as_array().unwrap().len(), 1);
        // The withdrawal is held at its commit.
        let held = rig.holds.arm("consent_committed");
        let disable = spawn_call(
            &rig,
            &owner,
            "voice_preview",
            json!({"op":"set_previews","channel":VOICE,"enabled":false}),
        )
        .await?;
        assert!(held.reached(WAIT).await, "the withdrawal reached its commit");
        // No reader gets the frame once the withdrawal committed.
        assert!(still_refs(&rig.presence(&reader, VOICE).await?).is_empty());
        assert_eq!(rig.stills(&reader, VOICE).await?["stills"], json!([]));
        assert_eq!(rig.hooks.preview_still_bytes(), 0, "the bytes are gone");
        // An opposite toggle meanwhile: it lands after the withdrawal.
        let enable = spawn_call(
            &rig,
            &owner,
            "voice_preview",
            json!({"op":"set_previews","channel":VOICE,"enabled":true}),
        )
        .await?;
        let _ = timeout(Duration::from_millis(500), async {
            while !enable.is_finished() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        held.release();
        ok(timeout(WAIT, disable).await???);
        ok(timeout(WAIT, enable).await???);
        let presence = rig.presence(&owner, VOICE).await?;
        let rows: i64 = rig.db()?.query_row(
            "SELECT count(*) FROM voice_preview_consent WHERE member_id = ?1 AND channel_id = ?2",
            [owner_id, VOICE],
            |r| r.get(0),
        )?;
        assert_eq!(rows, 1, "the last commit was the grant");
        assert_eq!(part(&presence)["allow_stills"], true, "memory follows the commits");
        assert_eq!(rig.stills(&reader, VOICE).await?["stills"], json!([]), "not restored");
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 2: presence and stills are authorised again as the reply leaves,
/// and a frame is stored only for a publication still live when it lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_rechecks_room_grant_and_publication() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (room, _) = rig.private_room("crew-voice").await?;
        let readers = rig.role("readers").await?;
        let (reader, reader_id) = rig.member("Reader").await?;
        rig.assign(readers, reader_id).await?;
        let live = rig.media(&owner, room, video(21)).await?;
        rig.consent(&owner, room, true).await?;
        let generation = generation_of(&rig.presence(&owner, room).await?, 21);
        ok(rig.put_still(&owner, room, 21, generation, BASELINE).await?);
        for (area, command) in [
            ("presence", json!({"channel": room})),
            ("voice_preview", json!({"op":"stills","channel":room})),
        ] {
            rig.owner("account", json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":readers,"allow":["view_channels"],"deny":[]}))
                .await?;
            ok(rig.call(&reader, area, command.clone()).await?);
            let held = rig.holds.arm("access_checked");
            let call = spawn_call(&rig, &reader, area, command.clone()).await?;
            assert!(held.reached(WAIT).await, "{area}: past its first check");
            rig.owner("account", json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":readers,"allow":[],"deny":[]}))
                .await?;
            held.release();
            denied(&timeout(WAIT, call).await???, "forbidden");
        }
        // An upload validated while its publication was live, stored after
        // the publication ended: refused, nothing kept.
        rig.advance(10_000);
        let held = rig.holds.arm("put_checked");
        let put = spawn_call(
            &rig,
            &owner,
            "voice_preview",
            json!({"op":"put_still","channel":room,"track":21,"generation":generation,
                "jpeg":STANDARD.encode(PROGRESSIVE)}),
        )
        .await?;
        assert!(held.reached(WAIT).await, "the upload passed its checks");
        live.close();
        let deadline = Instant::now() + WAIT;
        while rig.hooks.preview_still_bytes() != 0 {
            ensure!(Instant::now() < deadline, "the publication never ended");
            sleep(Duration::from_millis(20)).await;
        }
        held.release();
        denied(&timeout(WAIT, put).await???, "forbidden");
        assert_eq!(rig.hooks.preview_still_bytes(), 0, "no frame of an ended publication");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 4: activity rows obey the room's retention and storage limit;
/// no key table outlives them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_activity_metadata_obeys_room_retention() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let real_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as i64;
        rig.clock.store(real_now - 2 * 3_600_000, Ordering::SeqCst);
        let (member, _) = rig.member("Member").await?;
        rig.media(&member, VOICE, video(21)).await?.close();
        rig.rows_until(VOICE, |rows| rows.len() == 2).await?;
        ok(product::local_admin(&rig.dir, json!({"op":"set_storage","retention_secs":3_600})).await?);
        assert!(rig.rows(&owner, VOICE).await?.is_empty(), "expired with the room's chat");
        let db = rig.db()?;
        let keys: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'voice_activity_rows'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(keys, 0, "no per-row key table outlives retention");
        let open: i64 = db.query_row("SELECT count(*) FROM voice_activity_open", [], |r| r.get(0))?;
        assert_eq!(open, 0);
        // At the storage limit: no row and no span.
        ok(product::local_admin(&rig.dir, json!({"op":"set_storage","max_total_bytes":1})).await?);
        rig.clock.store(real_now, Ordering::SeqCst);
        let _live = rig.media(&member, VOICE, video(22)).await?;
        sleep(Duration::from_millis(300)).await;
        let open: i64 = db.query_row("SELECT count(*) FROM voice_activity_open", [], |r| r.get(0))?;
        assert_eq!(open, 0, "no span opens at the limit");
        let system: i64 = db.query_row(
            "SELECT count(*) FROM history_messages WHERE author_id IS NULL AND channel_id = ?1",
            [VOICE],
            |r| r.get(0),
        )?;
        assert_eq!(system, 0);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 5: losing a role (unassigned or deleted) tells the reader to
/// refresh, and nothing of the room follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn role_unassign_and_delete_notify_revoked_preview_readers() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (room, _) = rig.private_room("crew-voice").await?;
        let _live = rig.media(&owner, room, video(21)).await?;
        rig.consent(&owner, room, true).await?;
        let generation = generation_of(&rig.presence(&owner, room).await?, 21);
        ok(rig.put_still(&owner, room, 21, generation, BASELINE).await?);
        for (name, deleted) in [("unassigned", false), ("deleted", true)] {
            let role = rig.role(&format!("readers-{name}")).await?;
            rig.owner("account", json!({"op":"set_channel_overrides","channel_id":room,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}))
                .await?;
            let (reader, reader_id) = rig.member(&format!("Reader {name}")).await?;
            rig.assign(role, reader_id).await?;
            assert_eq!(rig.stills(&reader, room).await?["stills"].as_array().unwrap().len(), 1);
            let (seq, cursor) = rig.cursors(&reader).await?;
            let command = if deleted {
                json!({"op":"delete_role","role_id":role})
            } else {
                json!({"op":"unassign_role","role_id":role,"member_id":reader_id})
            };
            rig.owner("account", command).await?;
            denied(&rig.call(&reader, "presence", json!({"channel":room})).await?, "forbidden");
            denied(&rig.preview(&reader, json!({"op":"stills","channel":room})).await?, "forbidden");
            let page = ok(rig.wait(&reader, seq, Some(cursor), 1_000).await?);
            assert!(has_channels(&page), "{name}: {page}");
            assert!(preview_rooms(&page).is_empty(), "{name}: {page}");
            assert!(
                page["events"].as_array().unwrap().iter().all(|e| e["channel_id"] != room),
                "{name}: {page}"
            );
        }
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 6: a wait that settles its host part late never moves `seq` past
/// a host event it did not deliver.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_wake_keeps_concurrent_host_events_replayable() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        for (case, point) in [("woken", "events_preview_woken"), ("pending", "events_host_checked")] {
            let (seq, cursor) = rig.cursors(&owner).await?;
            if case == "pending" {
                // A preview event is already waiting for this cursor.
                rig.consent(&owner, VOICE, true).await?;
            }
            let held = rig.holds.arm(point);
            let wait = spawn_call(
                &rig,
                &owner,
                "events",
                json!({"op":"wait","since":seq,"timeout_ms":10_000,"preview_since":cursor}),
            )
            .await?;
            if case == "woken" {
                sleep(Duration::from_millis(200)).await;
                rig.consent(&owner, VOICE, true).await?;
            }
            assert!(held.reached(WAIT).await, "{case}: the wait reached {point}");
            let id = format!("race-{case}");
            rig.owner(
                "history",
                json!({"op":"send_message","channel_id":accounts::GENERAL_TEXT,"client_message_id":id,"body":"hi"}),
            )
            .await?;
            sleep(Duration::from_millis(100)).await;
            held.release();
            let page = ok(timeout(WAIT, wait).await???);
            let chat = |page: &Value| {
                page["events"]
                    .as_array()
                    .is_some_and(|e| e.iter().any(|e| e["kind"] == "chat"))
            };
            if !chat(&page) {
                let next = page["seq"].as_u64().unwrap();
                let preview_next = page["preview_seq"].as_u64().unwrap();
                let more = ok(rig.wait(&owner, next, Some(preview_next), 1_000).await?);
                assert!(chat(&more), "{case}: the chat was skipped: {page} then {more}");
            }
            rig.consent(&owner, VOICE, false).await?;
        }
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 7: rows the host acknowledged are durable at the acknowledgement,
/// a clean stop writes what is queued, and a stream's end is the stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clean_stop_preserves_acknowledged_activity_and_actual_end_times() -> Result<()> {
    bounded(async {
        let mut rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (member, member_id) = rig.member("Member").await?;
        // The background writer is held: acknowledged rows must not need it.
        let held = rig.holds.arm("rows_dequeue");
        rig.heartbeat(&member, "web", Some(VOICE)).await?;
        let kinds = |rows: &[Value]| -> Vec<String> {
            rows.iter().map(|r| r["kind"].as_str().unwrap().to_owned()).collect()
        };
        // A join and a leave write nothing (rc.8).
        assert!(kinds(&rig.rows(&owner, VOICE).await?).is_empty(), "at the ack");
        rig.leave(&member, "web").await?;
        assert!(kinds(&rig.rows(&owner, VOICE).await?).is_empty());
        // A stream whose rows wait for the background writer, then a stop.
        let live = rig.media(&member, VOICE, video(21)).await?;
        let _ = held.reached(Duration::from_secs(2)).await;
        let host = rig.host.take().context("host")?;
        rig.owner.close();
        let stopping = tokio::spawn(host.stop());
        sleep(Duration::from_millis(300)).await;
        held.release();
        timeout(WAIT, stopping).await???;
        drop(live);
        rig.advance(3_600_000);
        rig.start_host(|hooks| hooks).await?;
        let rows = rig.rows_until(VOICE, |rows| rows.len() >= 2).await?;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(rig.rows(&owner, VOICE).await?, rows, "nothing more");
        assert_eq!(kinds(&rows), ["live", "stream_end"]);
        let mut keys = BTreeSet::new();
        for row in &rows {
            assert_eq!(row["event"]["member_id"], member_id);
            assert!(keys.insert(row["kind"].as_str().unwrap().to_owned()), "once: {row}");
        }
        let end = &rows[1]["event"];
        assert_eq!(end["ended_at_ms"], end["started_at_ms"], "ended at the stop, not the restart");
        // A stream that runs 5 s, then a clean stop and a start an hour later.
        let started = rig.now();
        let _live = rig.media(&owner, VOICE, video(22)).await?;
        rig.rows_until(VOICE, |rows| rows.len() == 3).await?;
        rig.advance(5_000);
        rig.stop_host().await?;
        rig.advance(3_600_000);
        rig.start_host(|hooks| hooks).await?;
        let rows = rig.rows_until(VOICE, |rows| rows.len() == 4).await?;
        let end = &rows[3]["event"];
        assert_eq!(rows[3]["kind"], "stream_end");
        assert_eq!(end["started_at_ms"], started);
        assert_eq!(end["ended_at_ms"], started + 5_000, "the stop time");
        assert_eq!(end["duration_ms"], 5_000);
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

/// Blocker 8: speaking belongs to one microphone's own levels, measured
/// after its occupancy began.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replacement_mic_has_unknown_speaking_until_its_own_levels() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let (ann, ann_id) = rig.member("Ann").await?;
        let (ben, ben_id) = rig.member("Ben").await?;
        let speaking = |p: &Value, member| entry_of(p, member).get("speaking").cloned();
        let ann_mic = rig.media(&ann, VOICE, mic(11)).await?;
        presence_until(&rig, &ann, VOICE, |p| occupancy_of(p, ann_id).is_some()).await?;
        let deadline = Instant::now() + WAIT;
        loop {
            for _ in 0..5 {
                rig.hooks.preview_audio_level(VOICE, 11, -20);
            }
            if speaking(&rig.presence(&ann, VOICE).await?, ann_id) == Some(json!(true)) {
                break;
            }
            ensure!(Instant::now() < deadline, "Ann never spoke");
            sleep(Duration::from_millis(20)).await;
        }
        ann_mic.close();
        presence_until(&rig, &ann, VOICE, |p| occupancy_of(p, ann_id).is_none()).await?;
        // Ben's microphone takes the same track number: Ann's levels are not his.
        let _ben_mic = rig.media(&ben, VOICE, mic(11)).await?;
        presence_until(&rig, &ben, VOICE, |p| occupancy_of(p, ben_id).is_some()).await?;
        let until = Instant::now() + Duration::from_millis(720);
        while Instant::now() < until {
            let presence = rig.presence(&ben, VOICE).await?;
            assert_eq!(speaking(&presence, ben_id), None, "Ben inherited Ann's levels: {presence}");
            sleep(Duration::from_millis(40)).await;
        }
        // Ann rejoins by lease: a new occupancy, nothing known of its speech.
        rig.heartbeat(&ann, "web", Some(VOICE)).await?;
        let presence = rig.presence(&ann, VOICE).await?;
        assert!(occupancy_of(&presence, ann_id).is_some());
        assert_eq!(speaking(&presence, ann_id), None, "{presence}");
        // Ben's own levels make him speaking.
        let deadline = Instant::now() + WAIT;
        loop {
            for _ in 0..5 {
                rig.hooks.preview_audio_level(VOICE, 11, -20);
            }
            if speaking(&rig.presence(&ben, VOICE).await?, ben_id) == Some(json!(true)) {
                break;
            }
            ensure!(Instant::now() < deadline, "Ben never spoke");
            sleep(Duration::from_millis(20)).await;
        }
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 9: a scan must carry entropy-coded data; fill bytes and restart
/// markers are not data.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn still_scan_requires_entropy_data_not_only_markers() -> Result<()> {
    bounded(async {
        let rig = Rig::with(web_hooks).await?;
        let owner = rig.owner_session.clone();
        let addr = rig.http_addr().await?;
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        let sos = segment(0xda, &[1, 1, 0, 0, 0x3f, 0]);
        let eoi = vec![0xff, 0xd9];
        for (name, bad) in [
            ("a fill byte only", jpeg(&[sof(0xc0, 320, 180), sos.clone(), vec![0xff], eoi.clone()])),
            ("RST0 only", jpeg(&[sof(0xc0, 320, 180), sos.clone(), vec![0xff, 0xd0], eoi.clone()])),
        ] {
            let native = rig.put_still(&owner, VOICE, 21, generation, &bad).await?;
            assert_eq!(native["error"], "invalid_request", "{name}: {native}");
            let (_, _, body) = http(
                addr,
                &owner,
                "voice_preview",
                json!({"op":"put_still","channel":VOICE,"track":21,"generation":generation,"jpeg":STANDARD.encode(&bad)}),
                None,
            )
            .await?;
            assert_eq!(body["error"], "invalid_request", "{name} over HTTP: {body}");
            assert_eq!(rig.hooks.preview_still_bytes(), 0, "{name}");
        }
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 10: with the flag off, `null` preview fields are unknown fields
/// too, and a flag-off run leaves saved activity for the next flag-on run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flag_off_preserves_stock_wire_and_saved_activity() -> Result<()> {
    bounded(async {
        let mut rig = Rig::with(|hooks| hooks.with_voice_preview(false)).await?;
        let owner = rig.owner_session.clone();
        let owner_id = rig.member_id(&owner).await?;
        let bogus = rig
            .call(&owner, "events", json!({"op":"wait","since":0,"timeout_ms":100,"bogus":null}))
            .await?;
        let null = rig
            .call(&owner, "events", json!({"op":"wait","since":0,"timeout_ms":100,"preview_since":null}))
            .await?;
        assert_eq!(null, bogus, "preview_since: null is an unknown field");
        let client = Client::connect(rig.host()).await?;
        let mut titled = video(22);
        titled["title"] = Value::Null;
        let mut other = video(22);
        other["bogus"] = Value::Null;
        let a = client.call(Some(&owner), "media", json!({"channel":VOICE,"role":titled})).await?;
        let b = client.call(Some(&owner), "media", json!({"channel":VOICE,"role":other})).await?;
        assert_eq!(a, b, "title: null is an unknown field");
        assert_eq!(a["ok"], false);
        client.close();
        // A span a flag-on host left open (it died) survives a flag-off run.
        rig.stop_host().await?;
        rig.db()?.execute(
            "INSERT INTO voice_activity_open (room_id, member_id, occupancy, kind, started_at_ms, detail)
             VALUES (?1, ?2, '21:99', 'live', ?3, ?4)",
            rusqlite::params![
                VOICE,
                owner_id,
                T0 - 60_000,
                json!({"member_id": owner_id, "room_id": VOICE, "track": 21, "generation": 99}).to_string()
            ],
        )?;
        rig.start_host(|hooks| hooks).await?;
        rig.stop_host().await?;
        rig.start_host(|hooks| hooks.with_voice_preview(true)).await?;
        let rows = rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "stream_end")).await?;
        let end = &rows.iter().find(|r| r["kind"] == "stream_end").unwrap()["event"];
        assert_eq!(end["generation"], 99);
        assert_eq!(end["started_at_ms"], T0 - 60_000);
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

/// Blocker 11: a presence reply's revision describes its own live snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_revision_matches_live_snapshot_under_viewer_change() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (viewer, _) = rig.member("Viewer").await?;
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        let before = rig.presence(&owner, VOICE).await?;
        assert_eq!(track_of(&before, 21)["viewers"], 0);
        let (seq, cursor) = rig.cursors(&owner).await?;
        let held = rig.holds.arm("presence_live_captured");
        let presence = spawn_call(&rig, &owner, "presence", json!({"channel": VOICE})).await?;
        assert!(held.reached(WAIT).await, "the presence took its first look");
        // The watch is counted (and published) at admission; its reply
        // waits for the room's roster, which the held presence holds.
        let watcher = Client::connect(rig.host()).await?;
        let joining = tokio::spawn(async move {
            let reply = watcher
                .call(Some(&viewer), "media", json!({"channel": VOICE, "role": watch(&[21])}))
                .await;
            (watcher, reply)
        });
        let page = ok(rig.wait(&owner, seq, Some(cursor), 5_000).await?);
        assert_eq!(preview_rooms(&page), [VOICE], "the viewer change is published");
        held.release();
        let reply = ok(timeout(WAIT, presence).await???);
        let (_watching, joined) = timeout(WAIT, joining).await??;
        ok(joined?);
        let viewers = track_of(&reply, 21)["viewers"].as_u64().unwrap();
        if viewers == 0 {
            assert_eq!(rev(&reply), rev(&before), "an old snapshot under a new rev: {reply}");
        } else {
            assert!(rev(&reply) > rev(&before), "{reply}");
        }
        let after = rig.presence(&owner, VOICE).await?;
        assert_eq!(track_of(&after, 21)["viewers"], 1);
        if viewers == 1 {
            assert_eq!(rev(&after), rev(&reply), "the same content, the same rev");
        }
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 12: a publication the room saw, however short, has its rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn observed_short_publication_records_room_live_and_end() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let live = rig.media(&owner, VOICE, video(21)).await?;
        live.close();
        let rows = rig
            .rows_until(VOICE, |rows| {
                rows.iter().any(|r| r["kind"] == "live") && rows.iter().any(|r| r["kind"] == "stream_end")
            })
            .await?;
        let went = &rows.iter().find(|r| r["kind"] == "live").unwrap()["event"];
        let end = &rows.iter().find(|r| r["kind"] == "stream_end").unwrap()["event"];
        assert_eq!(went["track"], 21);
        assert_eq!(end["generation"], went["generation"]);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 13: every occupancy id and revision was reserved in the database
/// before it was issued, and none passes the JavaScript safe-integer limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allocator_never_issues_unreserved_or_unsafe_occupancies() -> Result<()> {
    bounded(async {
        let mut rig = Rig::with(|hooks| hooks.with_preview_block(16)).await?;
        let (member, member_id) = rig.member("Member").await?;
        let reserved = |rig: &Rig| -> Result<u64> {
            Ok(rig.db()?.query_row(
                "SELECT reserved FROM voice_preview_counter WHERE id = 1",
                [],
                |r| r.get::<_, i64>(0),
            )? as u64)
        };
        // Refills fail: the host runs dry instead of issuing unreserved values.
        rig.holds.fail("refill", true);
        // A join is acknowledged only with an occupancy its client owns;
        // once no reserved value is left it is refused (retryable).
        let mut seen = Vec::new();
        let mut busy = false;
        let mut refused = false;
        for i in 0..64 {
            let client = format!("client-{i}");
            let joined = rig.try_heartbeat(&member, &client, Some(VOICE)).await?;
            if joined["ok"] != true {
                denied(&joined, "server_busy");
                refused = true;
                break;
            }
            let reply = rig.call(&member, "presence", json!({"channel": VOICE})).await?;
            if reply["error"] == "server_busy" {
                busy = true;
                continue;
            }
            let presence = ok(reply);
            seen.push(rev(&presence));
            let id = occupancy_of(&presence, member_id)
                .with_context(|| format!("acknowledged join {i} has no occupancy: {presence}"))?;
            seen.push(id);
            let muted = rig.set_muted(&member, VOICE, true, id, &client).await?;
            assert!(
                muted["ok"] == true || muted["error"] == "server_busy",
                "the joining client owns occupancy {id}: {muted}"
            );
        }
        assert!(busy && refused, "the host never ran dry: {seen:?}");
        let mark = reserved(&rig)?;
        assert!(seen.iter().all(|v| *v <= mark), "unreserved values {seen:?} past {mark}");
        rig.holds.fail("refill", false);
        rig.restart().await?;
        rig.heartbeat(&member, "after", Some(VOICE)).await?;
        let presence = rig.presence(&member, VOICE).await?;
        let id = occupancy_of(&presence, member_id).context("an id")?;
        let highest = *seen.iter().max().unwrap();
        assert!(id > highest && rev(&presence) > highest, "{id} after {highest}");
        // Near the ceiling: never past it.
        rig.stop_host().await?;
        rig.db()?.execute(
            "UPDATE voice_preview_counter SET reserved = ?1 WHERE id = 1",
            [(MAX_SAFE - 12) as i64],
        )?;
        rig.start_host(|hooks| hooks).await?;
        let mut busy = false;
        for i in 0..64 {
            let joined = rig.try_heartbeat(&member, &format!("top-{i}"), Some(VOICE)).await?;
            if joined["ok"] != true {
                denied(&joined, "server_busy");
                busy = true;
                break;
            }
            let reply = rig.call(&member, "presence", json!({"channel": VOICE})).await?;
            if reply["error"] == "server_busy" {
                busy = true;
                break;
            }
            let presence = ok(reply);
            assert!(rev(&presence) <= MAX_SAFE, "{presence}");
            if let Some(id) = occupancy_of(&presence, member_id) {
                assert!(id <= MAX_SAFE && id > MAX_SAFE - 12, "{id}");
            }
        }
        assert!(busy, "the host never refused at the ceiling");
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

/// Blocker 14: still life and the upload interval run on the monotonic
/// clock; a wall-clock adjustment moves neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_intervals_ignore_wall_clock_adjustments() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        // The wall clock goes back an hour while 40 s pass: the still expires.
        rig.jump_utc(-3_600_000);
        rig.advance(40_000);
        assert_eq!(rig.stills(&owner, VOICE).await?["stills"], json!([]));
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        let stored = rig.stills(&owner, VOICE).await?;
        assert_eq!(stored["stills"][0]["captured_at"], rig.now(), "stamped on the UTC clock");
        // The wall clock jumps a minute ahead, no time passes: still limited.
        rig.jump_utc(60_000);
        let refused = rig.put_still(&owner, VOICE, 21, generation, PROGRESSIVE).await?;
        assert_eq!(refused, json!({"ok":false,"error":"rate_limited","retry_after_ms":10_000}));
        assert_eq!(rig.hooks.preview_still_bytes(), BASELINE.len(), "the still is kept");
        assert_eq!(rig.stills(&owner, VOICE).await?["stills"], stored["stills"]);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// Blocker 16 (deviation 7): an integer track or generation that names no
/// live publication is forbidden, whatever its range; a non-integer is
/// invalid.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn put_still_uses_forbidden_for_out_of_range_integer_tracks() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.consent(&owner, VOICE, true).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        let put = |track: Value, generation: Value| {
            json!({"op":"put_still","channel":VOICE,"track":track,"generation":generation,
                "jpeg":STANDARD.encode(BASELINE)})
        };
        for (track, generation, code) in [
            (json!(256), json!(generation), "forbidden"),
            (json!(-1), json!(generation), "forbidden"),
            (json!(1_000_000_000_000u64), json!(generation), "forbidden"),
            (json!(21), json!(-1), "forbidden"),
            (json!(1.5), json!(generation), "invalid_request"),
            (json!(21), json!(1.5), "invalid_request"),
        ] {
            let reply = rig.preview(&owner, put(track.clone(), generation.clone())).await?;
            assert_eq!(reply["error"], code, "track {track} generation {generation}: {reply}");
        }
        assert_eq!(rig.hooks.preview_still_bytes(), 0);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// The reserved allocator high-water mark in the database.
fn reserved_mark(rig: &Rig) -> Result<u64> {
    Ok(rig.db()?.query_row(
        "SELECT reserved FROM voice_preview_counter WHERE id = 1",
        [],
        |r| r.get::<_, i64>(0),
    )? as u64)
}

/// Activity rows of `kind` in the general voice room's saved history.
fn saved_rows(rig: &Rig, kind: &str) -> Result<i64> {
    Ok(rig.db()?.query_row(
        "SELECT count(*) FROM history_messages WHERE channel_id = ?1 AND kind = ?2",
        rusqlite::params![VOICE, kind],
        |r| r.get(0),
    )?)
}

/// Keep Phase 2 of a stop open: a presence read, admitted on its own
/// connection, held at `access_checked` until the hold is released.
async fn held_read(rig: &Rig, session: &str) -> Result<(Held, JoinHandle<Result<Value>>)> {
    let held = rig.holds.arm("access_checked");
    let reader = Client::connect(rig.host()).await?;
    let session = session.to_owned();
    let pending = tokio::spawn(async move {
        let reply = reader
            .call(Some(&session), "presence", json!({"channel": VOICE}))
            .await;
        reader.close();
        reply
    });
    ensure!(held.reached(WAIT).await, "the presence read never reached its hold");
    Ok((held, pending))
}

/// Ask the host to stop (the operator command) and see its acknowledgement:
/// Phase 1 has begun.
async fn request_stop(rig: &Rig) -> Result<()> {
    let stopped = ok(product::local_admin(&rig.dir, json!({"op": "stop"})).await?);
    ensure!(stopped["state"] == "stopping", "{stopped}");
    Ok(())
}

/// Final review blocker 1: the previews' background writes (the allocator's
/// refill and the activity row writer) follow WP4's rule for host-owned
/// background work. A commit they attempt once Phase 1 began rolls back,
/// even while an admitted request still holds Phase 2 open; the clean stop's
/// own flush then writes the row the writer gave up, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_background_commit_cancels_in_phase_one() -> Result<()> {
    bounded(async {
        // The allocator's refill, held in its commit.
        {
            let barrier = CommitBarrier::default();
            let hook = barrier.hook();
            let mut rig = Rig::with(move |hooks| {
                hooks.with_preview_block(16).with_before_commit(hook.clone())
            })
            .await?;
            let (member, _) = rig.member("Member").await?;
            let before = reserved_mark(&rig)?;
            rig.holds.trigger("refill_write", &barrier);
            let mut joins = 0;
            while !barrier.reached(Duration::from_millis(500)).await {
                ensure!(joins < 8, "the refill never started");
                rig.heartbeat(&member, &format!("client-{joins}"), Some(VOICE)).await?;
                joins += 1;
            }
            let (read, pending) = held_read(&rig, &member).await?;
            request_stop(&rig).await?;
            // Phase 1 has begun; the refill is still at its commit.
            assert_eq!(reserved_mark(&rig)?, before, "the refill committed before its gate");
            // The stop's flush holds the writer before it compacts the
            // allocator and lowers the mark (WP14). It queues behind the
            // refill, so the refill's commit disposition is final there,
            // however late that commit came (round 2: the lowering masked a
            // late commit from the final mark).
            let flush = rig.holds.arm("stop_flush");
            barrier.release();
            read.release();
            ensure!(flush.reached(WAIT).await, "the stop never flushed");
            assert_eq!(reserved_mark(&rig)?, before, "the refill committed after Phase 1");
            flush.release();
            let _ = timeout(WAIT, pending).await;
            rig.stop_host().await?;
            assert!(reserved_mark(&rig)? <= before, "the stop raised the mark");
        }
        // The row writer's first attempt at a went-live row, held in its
        // commit.
        {
            let barrier = CommitBarrier::default();
            let hook = barrier.hook();
            let mut rig = Rig::with(move |hooks| hooks.with_before_commit(hook.clone())).await?;
            let owner = rig.owner_session.clone();
            rig.holds.trigger("rows_write", &barrier);
            let live = rig.media(&owner, VOICE, video(21)).await?;
            ensure!(barrier.reached(WAIT).await, "the row writer never wrote");
            let (read, pending) = held_read(&rig, &owner).await?;
            request_stop(&rig).await?;
            barrier.release();
            sleep(Duration::from_millis(300)).await;
            assert_eq!(saved_rows(&rig, "live")?, 0, "the row writer committed in Phase 2");
            read.release();
            let _ = timeout(WAIT, pending).await;
            drop(live);
            rig.stop_host().await?;
            // The stop's flush (after Phase 2) wrote the row, and its end.
            assert_eq!(saved_rows(&rig, "live")?, 1);
            assert_eq!(saved_rows(&rig, "stream_end")?, 1);
        }
        Ok(())
    })
    .await
}

/// Final review blocker 2: the stop's activity flush has a deadline. With
/// Phase 2 held past its grace (so the health flush is skipped) and the
/// flush's end-row commit held, the host still reaches Phase 3a and closes
/// its connections within the shutdown budget, and the held commit cannot
/// land once released: the next start closes the span instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_voice_flush_cannot_hold_phase_three() -> Result<()> {
    bounded(async {
        let barrier = CommitBarrier::default();
        let hook = barrier.hook();
        let mut rig = Rig::with(move |hooks| hooks.with_before_commit(hook.clone())).await?;
        let owner = rig.owner_session.clone();
        let live = rig.media(&owner, VOICE, video(21)).await?;
        rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "live"))
            .await?;
        let (read, pending) = held_read(&rig, &owner).await?;
        rig.holds.trigger("stop_flush", &barrier);
        let asked = Instant::now();
        request_stop(&rig).await?;
        ensure!(barrier.reached(WAIT).await, "the stop never flushed");
        // The media session lives until Phase 3b closes it with code 5.
        let closed = timeout(Duration::from_secs(8), live.conn.closed())
            .await
            .context("the host never closed its connections while its flush was held")?;
        let took = asked.elapsed();
        match &closed {
            quinn::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(u64::from(close.error_code), 5, "{closed:?}");
            }
            other => panic!("closed by {other:?}, not by the stop"),
        }
        // Phase 2's grace (2 s) and the flush's budget (2 s), with slack.
        assert!(took < Duration::from_millis(6_000), "Phase 3 began after {took:?}");
        barrier.release();
        read.release();
        let _ = timeout(WAIT, pending).await;
        drop(live);
        rig.stop_host().await?;
        assert_eq!(saved_rows(&rig, "stream_end")?, 0, "the held flush committed after Phase 3a");
        let open: i64 =
            rig.db()?
                .query_row("SELECT count(*) FROM voice_activity_open", [], |r| r.get(0))?;
        assert_eq!(open, 1, "the live span stays open for the next start");
        rig.start_host(|hooks| hooks).await?;
        let rows = rig.rows_until(VOICE, |rows| rows.len() == 2).await?;
        let kinds: Vec<&str> = rows.iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["live", "stream_end"]);
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

/// Final review blocker 3: a join the allocator cannot give an occupancy is
/// refused (retryable `server_busy`), and no reconcile afterwards gives the
/// refused member an occupancy no client owns. A retried join gets one its
/// client owns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn join_refuses_when_no_reserved_occupancy_is_left() -> Result<()> {
    bounded(async {
        let rig = Rig::with(|hooks| hooks.with_preview_block(16)).await?;
        let (other, _) = rig.member("Other").await?;
        let (joiner, joiner_id) = rig.member("Joiner").await?;
        // Refills fail; another member's joins use every reserved value.
        rig.holds.fail("refill", true);
        for i in 0..64 {
            let reply = rig.try_heartbeat(&other, &format!("other-{i}"), Some(VOICE)).await?;
            if reply["ok"] != true {
                denied(&reply, "server_busy");
            }
        }
        // A first, listen-only heartbeat from a different member.
        let reply = rig.try_heartbeat(&joiner, "joiner-web", Some(VOICE)).await?;
        let acknowledged = reply["ok"] == true;
        if !acknowledged {
            denied(&reply, "server_busy");
        }
        // Refills work again; presence answers once the rooms have values.
        rig.holds.fail("refill", false);
        let deadline = Instant::now() + WAIT;
        let presence = loop {
            let reply = rig.call(&rig.owner_session, "presence", json!({"channel": VOICE})).await?;
            if reply["ok"] == true {
                break reply;
            }
            denied(&reply, "server_busy");
            ensure!(Instant::now() < deadline, "presence stayed busy");
            sleep(Duration::from_millis(50)).await;
        };
        match occupancy_of(&presence, joiner_id) {
            Some(id) => {
                assert!(acknowledged, "occupancy {id} for a refused join");
                // Without a second heartbeat, the joining client owns it.
                ok(rig.set_muted(&joiner, VOICE, true, id, "joiner-web").await?);
            }
            None => assert!(!acknowledged, "an acknowledged join has no occupancy"),
        }
        // The retried join is acknowledged with an occupancy its client owns.
        rig.heartbeat(&joiner, "joiner-web", Some(VOICE)).await?;
        let presence = presence_until(&rig, &joiner, VOICE, |p| {
            occupancy_of(p, joiner_id).is_some()
        })
        .await?;
        let id = occupancy_of(&presence, joiner_id).unwrap();
        ok(rig.set_muted(&joiner, VOICE, false, id, "joiner-web").await?);
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP11 with WP7: a replayed invite join (the same join secret) answers
/// `retried: true` and changes nothing anyone sees: no `members` event and
/// no room preview revision, while the first join still publishes `members`
/// (since WP14 item 7, no join moves a preview revision).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_join_publishes_no_roster_or_preview_change() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let before = rev(&rig.presence(&owner, VOICE).await?);
        let invite = rig
            .owner(
                "account",
                json!({"op":"create_invite","expires_at":hour_from_now(),"max_uses":5}),
            )
            .await?["invite"]
            .as_str()
            .context("invite")?
            .to_owned();
        let secret = random_secret();
        let join = json!({"op":"join","invite":invite,"join_secret":secret,"display_name":"Mara"});
        let (seq, cursor) = rig.cursors(&owner).await?;
        let first = ok(rig.owner.call(None, "account", join.clone()).await?);
        assert_eq!(first["retried"], false);
        let page = ok(rig.wait(&owner, seq, Some(cursor), 1_000).await?);
        let kinds: Vec<&str> = page["events"]
            .as_array()
            .context("events")?
            .iter()
            .filter_map(|e| e["kind"].as_str())
            .collect();
        assert!(kinds.contains(&"members"), "a first join changes the roster: {page}");
        // WP14 item 7 (C1): a join changes no room's access, so no preview
        // revision moves even for a first join; the roster event above is
        // the positive control that this join published.
        let joined = rev(&rig.presence(&owner, VOICE).await?);
        assert_eq!(joined, before, "a join moves no room's preview revision");

        let (seq, cursor) = rig.cursors(&owner).await?;
        let again = ok(rig.owner.call(None, "account", join).await?);
        assert_eq!(again["retried"], true);
        assert_eq!(again["member_id"], first["member_id"]);
        let page = ok(rig.wait(&owner, seq, Some(cursor), 300).await?);
        assert_eq!(page["events"], json!([]), "a replayed join publishes nothing: {page}");
        assert_eq!(page["seq"], seq);
        assert_eq!(page["preview_seq"], cursor);
        assert_eq!(
            rev(&rig.presence(&owner, VOICE).await?),
            joined,
            "a replayed join leaves every room's preview revision"
        );
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn production_serve_enables_previews_and_streaming_by_default() -> Result<()> {
    bounded(async {
        ensure!(
            std::env::var_os(product::ENV_VOICE_PREVIEW).is_none()
                && std::env::var_os(product::ENV_STREAMING).is_none(),
            "test expects {} and {} to be unset in the environment",
            product::ENV_VOICE_PREVIEW,
            product::ENV_STREAMING,
        );
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let mut db = product::open_store(&dir, true)?;
        let invite = accounts::bootstrap(&mut db)?["invite"]
            .as_str()
            .context("owner invite")?
            .to_owned();
        drop(db);
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(&dir)?)?;
        let addr = endpoint.local_addr()?;
        let owned = dir.clone();
        let serving = endpoint.clone();
        let task = tokio::spawn(async move { product::serve(serving, &owned, None).await });
        let host = Host {
            dir,
            endpoint,
            addr,
            task,
        };
        let owner = Client::connect(&host).await?;
        ensure!(
            product::request(&owner.conn, b"PING").await? == b"PONG",
            "host not ready"
        );
        let session = random_secret();
        ok(owner
            .call(
                None,
                "account",
                json!({"op":"join","invite":invite,"join_secret":session,"display_name":"Host"}),
            )
            .await?);
        let presence = ok(owner
            .call(Some(&session), "presence", json!({"channel": VOICE}))
            .await?);
        assert_eq!(
            presence["voice_preview"]["version"], 1,
            "production host serves room previews by default: {presence}"
        );
        assert_eq!(
            presence["streaming_version"], 1,
            "production host serves streaming v1 by default: {presence}"
        );
        let stills = ok(owner
            .call(
                Some(&session),
                "voice_preview",
                json!({"op": "stills", "channel": VOICE}),
            )
            .await?);
        assert!(stills["preview_rev"].is_u64(), "stills reply: {stills}");
        let preview = ok(owner
            .call(
                Some(&session),
                "streaming",
                json!({
                    "op": "preview",
                    "channel": VOICE,
                    "width": 1920,
                    "height": 1080,
                    "fps": 60,
                    "codec": "av1",
                    "requested_kbps": 10_000,
                }),
            )
            .await?);
        assert_eq!(preview["codec"], "av1", "streaming preview: {preview}");
        assert_eq!(preview["grant_kbps"], 0, "streaming preview: {preview}");
        owner.close();
        host.stop().await
    })
    .await
}

/// RC17 blocker regression with room previews enabled: after a clean restart
/// (before any host event is emitted), `events.wait(since: 0)` bootstraps
/// immediately to a non-zero cursor, subsequent waits park cleanly, a
/// reconnecting client with pre-restart cursors resets and gets `channels`
/// once then parks, and preview invalidations wake the parked idle wait even
/// while host `seq` has not moved past its initial cursor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_idle_wait_parks_and_delivers_preview_invalidations() -> Result<()> {
    bounded(async {
        let mut rig = Rig::with(|hooks| {
            hooks.set_pause_maintenance(true);
            hooks
        })
        .await?;
        let owner = rig.owner_session.clone();
        for i in 0..3 {
            rig.owner(
                "history",
                json!({"op":"send_message","channel_id":accounts::GENERAL_TEXT,"client_message_id":format!("pre-{i}"),"body":"before restart"}),
            )
            .await?;
        }
        let (old_seq, old_preview_seq) = rig.cursors(&owner).await?;

        // Clean restart: fresh EventBus (no host events yet) and bumped preview floor.
        rig.restart().await?;

        // 1. New client fast bootstrap (`since: 0`, no `preview_since`).
        let t0 = Instant::now();
        let boot = ok(rig.wait(&owner, 0, None, 5_000).await?);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "first-request bootstrap must return immediately, took {:?}",
            t0.elapsed()
        );
        let seq = boot["seq"].as_u64().context("seq")?;
        let pseq = boot["preview_seq"].as_u64().context("preview_seq")?;
        assert!(seq > 0, "fresh host must hand out a non-zero cursor: {boot}");
        assert!(pseq > old_preview_seq, "restarted preview floor advances past prior run");
        assert_eq!(boot["events"], json!([]));

        // 2. Follow-up wait parks cleanly instead of spinning.
        let t1 = Instant::now();
        let idle = ok(rig.wait(&owner, seq, Some(pseq), 700).await?);
        assert!(
            t1.elapsed() >= Duration::from_millis(500),
            "idle wait after bootstrap must park, returned in {:?}",
            t1.elapsed()
        );
        assert_eq!(idle["seq"].as_u64(), Some(seq), "{idle}");
        assert_eq!(idle["preview_seq"].as_u64(), Some(pseq), "{idle}");
        assert_eq!(idle["events"], json!([]));

        // 3. Reconnecting client with stale pre-restart cursors resets once with `channels`, then parks.
        assert!(old_seq > seq, "pre-restart seq ({old_seq}) should exceed fresh bus head ({seq})");
        let t2 = Instant::now();
        let reconnect = ok(rig.wait(&owner, old_seq, Some(old_preview_seq), 5_000).await?);
        assert!(
            t2.elapsed() < Duration::from_secs(2),
            "reconnect with stale cursors must answer promptly, took {:?}",
            t2.elapsed()
        );
        assert_eq!(reconnect["seq"].as_u64(), Some(seq), "{reconnect}");
        assert_eq!(reconnect["preview_seq"].as_u64(), Some(pseq), "{reconnect}");
        assert!(
            reconnect["events"]
                .as_array()
                .context("events")?
                .iter()
                .any(|e| e["kind"] == "channels"),
            "trimmed preview cursor after restart must emit channels refresh: {reconnect}"
        );

        let t3 = Instant::now();
        let after_reconnect = ok(rig.wait(&owner, seq, Some(pseq), 700).await?);
        assert!(
            t3.elapsed() >= Duration::from_millis(500),
            "wait after reconnect reset must park, returned in {:?}",
            t3.elapsed()
        );
        assert_eq!(after_reconnect["seq"].as_u64(), Some(seq), "{after_reconnect}");
        assert_eq!(after_reconnect["preview_seq"].as_u64(), Some(pseq), "{after_reconnect}");

        // 4. Preview invalidation wakes a parked idle wait while host `seq` is still at its initial cursor.
        let waiter = {
            let client = Client::connect(rig.host()).await?;
            let session = owner.clone();
            tokio::spawn(async move {
                let reply = client
                    .call(
                        Some(&session),
                        "events",
                        json!({"op":"wait","since":seq,"timeout_ms":5_000,"preview_since":pseq}),
                    )
                    .await;
                client.close();
                reply
            })
        };
        sleep(Duration::from_millis(200)).await;
        assert!(!waiter.is_finished(), "preview wait must stay parked while idle");
        let t4 = Instant::now();
        rig.consent(&owner, VOICE, true).await?;
        let woken = ok(timeout(WAIT, waiter).await???);
        assert!(
            t4.elapsed() < Duration::from_secs(2),
            "preview invalidation must wake parked wait promptly, took {:?}",
            t4.elapsed()
        );
        assert_eq!(woken["seq"].as_u64(), Some(seq), "preview invalidation does not move host seq: {woken}");
        assert_eq!(preview_rooms(&woken), [VOICE], "{woken}");
        let moved_pseq = woken["preview_seq"].as_u64().context("preview_seq")?;
        assert!(moved_pseq > pseq, "preview cursor must advance: {woken}");

        // 5. After preview invalidation (still zero host events), the next wait still parks cleanly.
        let t5 = Instant::now();
        let idle_again = ok(rig.wait(&owner, seq, Some(moved_pseq), 700).await?);
        assert!(
            t5.elapsed() >= Duration::from_millis(500),
            "wait after preview wake must still park, returned in {:?}",
            t5.elapsed()
        );
        assert_eq!(idle_again["seq"].as_u64(), Some(seq), "{idle_again}");
        assert_eq!(idle_again["preview_seq"].as_u64(), Some(moved_pseq), "{idle_again}");
        assert_eq!(idle_again["events"], json!([]));

        // 6. First host event after restart advances host `seq` without moving `preview_seq`.
        rig.owner(
            "history",
            json!({"op":"send_message","channel_id":accounts::GENERAL_TEXT,"client_message_id":"post-1","body":"after restart"}),
        )
        .await?;
        let chat = ok(rig.wait(&owner, seq, Some(moved_pseq), 1_000).await?);
        assert_eq!(chat["seq"].as_u64(), Some(seq + 1), "{chat}");
        assert_eq!(chat["preview_seq"].as_u64(), Some(moved_pseq), "{chat}");
        assert!(
            chat["events"]
                .as_array()
                .context("events")?
                .iter()
                .any(|e| e["kind"] == "chat"),
            "first post-restart host event must be delivered: {chat}"
        );

        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

#[path = "voice_preview/release.rs"]
mod release;
