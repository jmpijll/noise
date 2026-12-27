//! Native account, history and media requests on the pinned Noise QUIC endpoint.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use quinn::{Connection, Endpoint};
use rusqlite::{Connection as Db, OpenFlags};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
    time::{Instant, timeout, timeout_at},
};

use crate::{
    accounts,
    bandwidth::Bandwidth,
    client::playback::{AudioWatch, Publication},
    history,
    relay::{self, Role, Room},
};

mod background;
mod browser_media;
mod health_api;
mod password_work;
mod renditions;
mod soundboard;
mod streaming;
mod voice_preview;

mod admin;
mod attachments;
mod db;
mod dispatch;
mod events;
mod gates;
mod media;
mod presence;
mod push;
mod runtime;
mod serve;
pub mod setup;
#[cfg(test)]
mod tests;

pub use admin::*;
use attachments::*;
pub use db::*;
use dispatch::*;
pub(crate) use events::*;
use gates::*;
use media::*;
use presence::*;
pub use serve::*;

pub use streaming::ENV as ENV_STREAMING;
pub use voice_preview::ENV as ENV_VOICE_PREVIEW;

pub use password_work::{
    JOIN_BURST, JOIN_RATE_PER_MINUTE, JOIN_REFILL, PREVIEW_BURST, PREVIEW_RATE_PER_MINUTE,
    PREVIEW_REFILL,
};

fn env_enabled_for_value(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

fn env_enabled_default_on(var: &str) -> bool {
    env_enabled_for_value(std::env::var_os(var).as_deref())
}

fn invalid_request() -> anyhow::Error {
    anyhow!("invalid request")
}

fn forbidden() -> anyhow::Error {
    accounts::Denied::Forbidden.into()
}

pub const MAX_REQUEST: usize = 128 * 1024;
/// Only preview stills, avatar/emoji images and the owner health overview
/// with its bounded relay and client histories may exceed [`MAX_REQUEST`].
pub const MAX_RESPONSE: usize = 512 * 1024;
/// Largest request body for commands carrying a full-size avatar image
/// (`account.set_profile`), matching [`MAX_RESPONSE`].
pub const MAX_LARGE_REQUEST: usize = MAX_RESPONSE;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

fn allows_large_request(data: &[u8]) -> bool {
    matches!(
        request_label(data).as_str(),
        "account.set_profile" | "account.create_emoji"
    )
}

fn allows_large_response(request: &[u8]) -> bool {
    let label = request_label(request);
    label.starts_with("voice_preview.")
        || matches!(
            label.as_str(),
            "account.get_member_avatar" | "account.get_emoji" | "health.overview"
        )
}

pub fn read_request(input: impl std::io::Read) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    input
        .take((MAX_LARGE_REQUEST + 1) as u64)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() <= MAX_REQUEST
            || (data.len() <= MAX_LARGE_REQUEST && allows_large_request(&data)),
        "request exceeds limit"
    );
    Ok(data)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    session: Option<String>,
    request: Request,
}

#[derive(Deserialize)]
#[serde(
    tag = "area",
    content = "command",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Request {
    Account(accounts::Command),
    History(history::Command),
    Media(MediaJoin),
    VideoFormat {
        channel: i64,
        source: Publication,
        format: renditions::Format,
    },
    Admin(Operator),
    Presence {
        channel: i64,
    },
    Rtc(browser_media::Signal),
    Rendition(renditions::Request),
    Soundboard(SoundboardRequest),
    Typing(TypingRequest),
    Events(EventsRequest),
    Gifs(GifRequest),
    /// Owner health page and reachability requests (`product/health_api.rs`).
    Health(health_api::Command),
    /// Room previews (`product/voice_preview.rs`), on unless `NOISE_VOICE_PREVIEW=0`.
    VoicePreview(voice_preview::Command),
    /// Streaming v1 (`product/streaming.rs`), on unless `NOISE_STREAMING_V1=0` (needs room previews).
    Streaming(streaming::Command),
    /// Cross-server DM portable identity binding & canonical DM routing (`cross_dm.rs`).
    CrossDm(crate::cross_dm::Command),
    Push(push::Command),
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum GifRequest {
    Status,
    Trending {
        #[serde(default)]
        page: Option<u32>,
        #[serde(default)]
        per_page: Option<u32>,
    },
    Search {
        #[serde(default)]
        query: String,
        #[serde(default)]
        page: Option<u32>,
        #[serde(default)]
        per_page: Option<u32>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum SoundboardRequest {
    Play { channel_id: i64, clip_id: i64 },
    Stop { channel_id: i64 },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum TypingRequest {
    Set { channel_id: i64 },
    List { channel_id: i64 },
}

/// An optional field that tells `null` from absent: absent is `None`
/// (with `#[serde(default)]`), present is `Some`, `null` included.
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum EventsRequest {
    Wait {
        #[serde(default)]
        since: u64,
        #[serde(default)]
        timeout_ms: Option<u64>,
        /// The preview cursor (on unless `NOISE_VOICE_PREVIEW=0`). Present,
        /// even as `null`, it is a preview field: refused when previews are off.
        #[serde(default, deserialize_with = "present")]
        preview_since: Option<Option<u64>>,
    },
}

#[derive(serde::Serialize)]
struct HostListeners {
    native: std::net::SocketAddr,
    native_transport: crate::transport::NativeTransport,
    http: Option<std::net::SocketAddr>,
    https: Option<std::net::SocketAddr>,
    https_certificate: Option<crate::web::CertificateWindow>,
    webrtc_udp: Option<std::net::SocketAddr>,
}

/// Injectable presence clock, commit-boundary, revocation-boundary, sweep,
/// reconciliation pause and history concurrency
/// hooks for deterministic integration tests. Production hosts use
/// [`PresenceHooks::default`].
/// Startup hook invoked at named points of `product::serve` (tests).
pub type StartupHook = Arc<dyn Fn(&'static str, &Path) + Send + Sync>;

#[doc(hidden)]
#[derive(Clone)]
pub struct PresenceHooks {
    #[cfg(test)]
    push_relay: Option<(std::net::SocketAddr, tokio_rustls::TlsConnector)>,
    clock_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    skip_reconcile: Arc<AtomicBool>,
    skipped_room_reconciles: Arc<AtomicUsize>,
    skipped_all_reconciles: Arc<AtomicUsize>,
    before_commit: Option<Arc<dyn Fn() + Send + Sync>>,
    after_commit: Option<Arc<dyn Fn() + Send + Sync>>,
    before_changes_lock: Option<Arc<dyn Fn() + Send + Sync>>,
    sweep_interval: Option<Duration>,
    web: Option<crate::web::WebConfig>,
    klipy: Option<(String, String)>,
    patient_sweep_attempts: Arc<AtomicUsize>,
    impatient_sweep_attempts: Arc<AtomicUsize>,
    /// Room previews on or off regardless of `NOISE_VOICE_PREVIEW`.
    /// `None` reads `NOISE_VOICE_PREVIEW` (production); [`Default`] sets
    /// `Some(false)` so test-hook hosts stay deterministically stock unless
    /// opted in with [`Self::with_voice_preview`].
    voice_preview: Option<bool>,
    /// The previews' UTC clock (still times, expiry, upload limits).
    preview_clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
    /// Bytes of stored stills.
    still_bytes: Arc<AtomicUsize>,
    /// Runs after a presence reply's snapshot, before the reply returns.
    after_presence_snapshot: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The browser gateway's media reports (room previews), reachable from
    /// tests as the gateway reaches them.
    media_observer: crate::rtc::Observer,
    /// The browser gateway's UDP socket, instead of `NOISE_RTC_ADDR`.
    rtc_addr: Option<std::net::SocketAddr>,
    /// Room previews' monotonic clock (still expiry, upload interval,
    /// stream durations), instead of the process's own.
    preview_elapsed: Option<voice_preview::Clock>,
    /// Named hold points in room preview operations (tests).
    preview_pause: Option<voice_preview::Pause>,
    /// Room previews' allocator block, instead of the production size.
    preview_block: Option<u64>,
    pause_maintenance: Arc<AtomicBool>,
    history_hook: Option<Arc<history::HookFn>>,
    event_capacity: usize,
    wait_subscribed: Option<Arc<dyn Fn() + Send + Sync>>,
    maintenance_tick: Arc<tokio::sync::Notify>,
    maintenance_runs: Arc<AtomicUsize>,
    /// Streaming v1 on or off regardless of `NOISE_STREAMING_V1`.
    /// `None` reads `NOISE_STREAMING_V1` (production); [`Default`] sets
    /// `Some(false)` so test-hook hosts stay deterministically stock unless
    /// opted in with [`Self::with_streaming`].
    streaming: Option<bool>,
    /// Decoder reports streaming v1 retains.
    decoder_reports: Arc<AtomicUsize>,
    /// The rendition service's FFmpeg, instead of `NOISE_RENDITION_FFMPEG`.
    rendition_ffmpeg: Option<PathBuf>,
    /// Called (blocking) at named startup points of `serve`: `"locked"` right
    /// after `host.lock` is taken, `"admin_port"` right before the operator
    /// port is published.
    startup: Option<StartupHook>,
    /// Override `NOISE_ATTACHMENT_KBPS` for this host (tests).
    attachment_kbps: Option<u32>,
}

impl Default for PresenceHooks {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            push_relay: None,
            clock_ms: Arc::new(accounts::workspace_presence::clock_ms),
            skip_reconcile: Arc::new(AtomicBool::new(false)),
            skipped_room_reconciles: Arc::new(AtomicUsize::new(0)),
            skipped_all_reconciles: Arc::new(AtomicUsize::new(0)),
            before_commit: None,
            after_commit: None,
            before_changes_lock: None,
            sweep_interval: None,
            web: None,
            klipy: None,
            patient_sweep_attempts: Arc::new(AtomicUsize::new(0)),
            impatient_sweep_attempts: Arc::new(AtomicUsize::new(0)),
            voice_preview: Some(false),
            preview_clock: None,
            still_bytes: Arc::new(AtomicUsize::new(0)),
            after_presence_snapshot: None,
            media_observer: crate::rtc::Observer::default(),
            rtc_addr: None,
            preview_elapsed: None,
            preview_pause: None,
            preview_block: None,
            pause_maintenance: Arc::new(AtomicBool::new(false)),
            history_hook: None,
            event_capacity: EVENT_RING_CAPACITY,
            wait_subscribed: None,
            maintenance_tick: Arc::new(tokio::sync::Notify::new()),
            maintenance_runs: Arc::new(AtomicUsize::new(0)),
            streaming: Some(false),
            decoder_reports: Arc::new(AtomicUsize::new(0)),
            rendition_ffmpeg: None,
            startup: None,
            attachment_kbps: None,
        }
    }
}

impl PresenceHooks {
    /// Production defaults: read feature toggles from the process environment.
    fn from_env() -> Self {
        Self {
            voice_preview: None,
            streaming: None,
            ..Self::default()
        }
    }

    pub fn with_clock(clock_ms: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            clock_ms,
            ..Self::default()
        }
    }

    pub fn with_before_commit(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.before_commit = Some(hook);
        self
    }

    pub fn with_after_commit(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.after_commit = Some(hook);
        self
    }

    /// See the `startup` field: `"locked"` and `"admin_port"`.
    pub fn with_startup(mut self, hook: StartupHook) -> Self {
        self.startup = Some(hook);
        self
    }

    pub fn with_before_changes_lock(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.before_changes_lock = Some(hook);
        self
    }

    pub fn with_sweep_interval(mut self, interval: Duration) -> Self {
        self.sweep_interval = Some(interval);
        self
    }

    pub fn with_web(mut self, config: crate::web::WebConfig) -> Self {
        self.web = Some(config);
        self
    }

    pub fn with_attachment_kbps(mut self, kbps: u32) -> Self {
        self.attachment_kbps = Some(kbps);
        self
    }

    pub fn with_klipy(mut self, api_key: String, base_url: String) -> Self {
        self.klipy = Some((api_key, base_url));
        self
    }

    /// Turn room previews on or off for this host, whatever the environment.
    pub fn with_voice_preview(mut self, enabled: bool) -> Self {
        self.voice_preview = Some(enabled);
        self
    }

    /// The UTC millisecond clock room previews stamp and expire stills by.
    pub fn with_preview_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        self.preview_clock = Some(clock);
        self
    }

    /// Run `hook` after each presence reply has taken its snapshot.
    pub fn with_after_presence_snapshot(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.after_presence_snapshot = Some(hook);
        self
    }

    /// Serve the browser gateway on `addr` (a concrete loopback port), as
    /// `NOISE_RTC_ADDR` does.
    pub fn with_rtc_addr(mut self, addr: std::net::SocketAddr) -> Self {
        self.rtc_addr = Some(addr);
        self
    }

    /// The monotonic millisecond clock room previews expire stills, space
    /// uploads and time streams by (the UTC clock only stamps them).
    pub fn with_preview_elapsed(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        self.preview_elapsed = Some(clock);
        self
    }

    /// Call `hook` at named points of room preview operations; it may block
    /// to hold the operation there, and `false` fails the step where the
    /// point allows it. Points: `access_checked` (presence and stills, after
    /// the first access check), `presence_live_captured` (presence, after
    /// its first live-media capture), `put_checked` (an upload, after its
    /// checks, before it is stored), `consent_committed` (`set_previews`,
    /// after its commit), `events_host_checked` and `events_preview_woken`
    /// (a preview-following wait, before it settles the host's part),
    /// `rows_dequeue` (the activity row writer, before it takes rows) and
    /// `refill` (the allocator's reservation write; `false` fails it).
    pub fn with_preview_pause(mut self, hook: Arc<dyn Fn(&'static str) -> bool + Send + Sync>) -> Self {
        self.preview_pause = Some(hook);
        self
    }

    /// Reserve room preview values in blocks of `block` (tests).
    pub fn with_preview_block(mut self, block: u64) -> Self {
        self.preview_block = Some(block);
        self
    }

    /// Turn streaming v1 on or off for this host, whatever the environment
    /// (it also needs room previews).
    pub fn with_streaming(mut self, enabled: bool) -> Self {
        self.streaming = Some(enabled);
        self
    }

    /// Report a microphone packet's RFC 6464 level (dBov, negative) as the
    /// browser gateway does for the open microphone publishing `track` in
    /// room `channel`.
    pub fn preview_audio_level(&self, channel: i64, track: u8, level: i8) {
        if let Some(observer) = self.media_observer.get() {
            observer.track_level(channel, track, level);
        }
    }

    /// Bytes of still frames the host holds in memory.
    pub fn preview_still_bytes(&self) -> usize {
        self.still_bytes.load(Ordering::Acquire)
    }

    pub fn with_history_hook(mut self, hook: Arc<history::HookFn>) -> Self {
        self.history_hook = Some(hook);
        self
    }

    /// A smaller event ring (tests: overrun it with one commit).
    pub fn with_event_capacity(mut self, capacity: usize) -> Self {
        self.event_capacity = capacity;
        self
    }

    /// Called by a live event wait once it is subscribed and about to block.
    pub fn with_wait_subscribed(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.wait_subscribed = Some(hook);
        self
    }

    /// Runs one background maintenance pass now, paused or not (tests).
    pub fn tick_maintenance(&self) {
        self.maintenance_tick.notify_one();
    }

    /// Background maintenance passes completed (committed or deferred).
    pub fn maintenance_runs(&self) -> usize {
        self.maintenance_runs.load(Ordering::Acquire)
    }

    pub fn set_pause_maintenance(&self, pause: bool) {
        self.pause_maintenance.store(pause, Ordering::Release);
    }

    /// Run the rendition service with `ffmpeg`, as
    /// `NOISE_RENDITION_FFMPEG` does.
    pub fn with_rendition_ffmpeg(mut self, ffmpeg: PathBuf) -> Self {
        self.rendition_ffmpeg = Some(ffmpeg);
        self
    }

    /// Decoder reports streaming v1 holds in memory (one per occupancy
    /// that reported at most).
    pub fn streaming_decoder_reports(&self) -> usize {
        self.decoder_reports.load(Ordering::Relaxed)
    }

    pub fn set_skip_reconcile(&self, skip: bool) {
        self.skip_reconcile.store(skip, Ordering::Release);
    }

    pub fn skipped_room_reconciles(&self) -> usize {
        self.skipped_room_reconciles.load(Ordering::Acquire)
    }

    pub fn skipped_all_reconciles(&self) -> usize {
        self.skipped_all_reconciles.load(Ordering::Acquire)
    }

    pub fn patient_sweep_attempts(&self) -> usize {
        self.patient_sweep_attempts.load(Ordering::Acquire)
    }

    pub fn impatient_sweep_attempts(&self) -> usize {
        self.impatient_sweep_attempts.load(Ordering::Acquire)
    }

    fn now_ms(&self) -> i64 {
        (self.clock_ms)()
    }
}

tokio::task_local! {
    /// Per-request counter of SQLite commits that passed `sqlite3_commit_hook`
    /// for the currently executing interactive request, bound to that request's
    /// `InFlightGuard` so Phase 3 waits for the reply to flush before closing.
    static CURRENT_REQUEST_COMMITS: Arc<AtomicUsize>;
    /// Per-request flag set inside `accounts::authenticate` when a session
    /// token actually resolves to an active member. Read by the web transport
    /// so unauthenticated requests carrying a junk `session` field cannot
    /// release their per-IP pre-auth slot.
    static CURRENT_REQUEST_AUTHENTICATED: Arc<AtomicBool>;
}

struct Product {
    push: Option<Arc<push::Service>>,
    listeners: HostListeners,
    ignored_forwarding: Arc<AtomicBool>,
    requests: Arc<RequestGate>,
    commit_gate: Arc<CommitGate>,
    /// All host-owned background tasks (`presence_expiry`, `presence_sweep`,
    /// `maintenance`, `announce_live`, `LiveRegistration::drop` room syncs).
    /// Closed (`None`) during shutdown so no new task can spawn once shutdown
    /// begins, then drained/aborted and joined before `serve` returns.
    background: Mutex<Option<JoinSet<()>>>,
    server_pin: String,
    server_pin_bytes: crate::identity::Fingerprint,
    /// Exclusive state-directory lock (`host.lock`), explicitly taken and
    /// dropped by `serve_until_with_hooks` as its final step after
    /// `commit_gate.cancel()` has locked out all future SQLite commits.
    /// Independent of `Arc<Product>` refcounts so a straggling blocking
    /// closure past Phase 3c's drain deadline never blocks an immediate
    /// restart.
    host_lock: Mutex<Option<std::fs::File>>,
    directory: PathBuf,
    local_addr: std::net::SocketAddr,
    path: PathBuf,
    read_stats: db::CheckoutStats,
    write_stats: db::CheckoutStats,
    /// Interactive WAL-read-only pool (8 to 16 connections, opened with
    /// `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`). Never used for
    /// `BEGIN IMMEDIATE`, so waiting writers can never starve roster reads or
    /// microphone admission.
    read_queue: Arc<Semaphore>,
    read_jobs: Arc<Semaphore>,
    read_connections: Arc<Mutex<Vec<Db>>>,
    read_interrupts: Arc<Mutex<Vec<rusqlite::InterruptHandle>>>,
    /// Bounded queue (`WRITE_QUEUE_SLOTS` = 64) + single in-process writer
    /// slot (`Semaphore(1)`, FIFO fair) + 1 cached write connection. At most
    /// one blocking thread and one SQLite connection ever waits on SQLite's
    /// write lock.
    write_queue: Arc<Semaphore>,
    writer_slot: Arc<Semaphore>,
    write_connection: Arc<Mutex<Option<Db>>>,
    write_interrupt: Arc<Mutex<Option<rusqlite::InterruptHandle>>>,
    write_commits: Arc<AtomicU64>,
    wal_checkpoint_notify: Arc<tokio::sync::Notify>,
    /// Event waits and presence reconciliation read through their own slots
    /// and read-only connections, so a wake-up of every listener never takes
    /// the interactive read or write slots.
    event_jobs: Arc<Semaphore>,
    event_connections: Arc<Mutex<Vec<Db>>>,
    event_interrupts: Arc<Mutex<Vec<rusqlite::InterruptHandle>>>,
    /// Cached per-channel read-state snapshot validated by `(latest_seq, change_seq)`
    /// so `events.wait` fan-out computes shared channel state once per wake.
    channel_read_cache: Arc<Mutex<HashMap<i64, history::ChannelReadSnapshot>>>,
    /// Whole-state permission snapshot for fan-out paths (`events.wait`,
    /// presence), keyed by the store's permission generation: every change
    /// to a table resolution reads (by this host, another process or raw
    /// SQL) gives a new generation in its own transaction, so a lookup never
    /// answers from a superseded state.
    perm_cache: Arc<accounts::permissions::PermissionCache>,
    passwords: password_work::PasswordWork,
    preview_limits: password_work::IpRateLimit,
    join_limits: password_work::IpRateLimit,
    changes: Mutex<()>,
    live: Mutex<HashMap<usize, Live>>,
    presence: Mutex<PresenceTracker>,
    presence_gate: Mutex<()>,
    presence_hooks: PresenceHooks,
    rooms: Mutex<HashMap<i64, Weak<Room>>>,
    room_max_peers: usize,
    bandwidth: Arc<Mutex<Bandwidth>>,
    backfill: tokio::sync::Mutex<Instant>,
    backfill_kbps: u32,
    upload_pacer: UploadPacer,
    attachment_pace: tokio::sync::Mutex<Instant>,
    attachment_kbps: u32,
    admin_key: String,
    renditions: Option<renditions::Service>,
    events: Arc<EventBus>,
    /// Held across `tx.commit()` + `events.emit_batch(...)` so event order in
    /// `EventBus` strictly matches SQLite commit order under concurrent writers.
    commit_publish: Arc<Mutex<()>>,
    health: health_api::HealthState,
    typing: Arc<Mutex<HashMap<i64, HashMap<i64, TypingEntry>>>>,
    typing_limits: Mutex<HashMap<Vec<u8>, VecDeque<i64>>>,
    soundboard: soundboard::SoundboardState,
    klipy: crate::klipy::KlipyClient,
    /// Per-member server-mute flags shared with live audio publishers (`relay.rs`).
    /// Leaf lock — never acquired before any other lock.
    server_muted: Mutex<HashMap<i64, Arc<AtomicBool>>>,
    /// Ephemeral voice-channel invites and rate-limit windows. Leaf lock.
    voice_invites: Mutex<VoiceInviteState>,
    /// Per-member rate limiter for mutating `cross_dm` commands. Leaf lock.
    cross_dm_limits: Mutex<crate::cross_dm::RateLimiter>,
    /// Room previews (on unless `NOISE_VOICE_PREVIEW=0`); `None` keeps the
    /// stock host.
    preview: Option<Arc<voice_preview::State>>,
    /// Streaming v1 (on unless `NOISE_STREAMING_V1=0`, with previews); `None`
    /// keeps the stock host.
    streaming: Option<Arc<streaming::State>>,
}

pub(super) struct TypingEntry {
    pub(super) until: Instant,
    pub(super) last_emit_ms: i64,
}

pub async fn request(conn: &Connection, bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        bytes.len() <= MAX_REQUEST
            || (bytes.len() <= MAX_LARGE_REQUEST && allows_large_request(bytes)),
        "request exceeds limit"
    );
    timeout(IO_TIMEOUT, async {
        let (mut tx, mut rx) = conn.open_bi().await?;
        if background::wire_bulk(bytes) {
            tx.set_priority(background::PRIORITY)?;
        }
        tx.write_all(bytes).await?;
        tx.finish()?;
        Ok(rx.read_to_end(MAX_RESPONSE).await?)
    })
    .await?
}
