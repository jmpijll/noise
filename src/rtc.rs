//! Opt-in WebRTC gateway: browsers publish and watch Opus/VP8 media through
//! native relay sessions on this host.
//!
//! The gateway holds no authority of its own. For every browser it opens
//! ordinary native QUIC connections to the host's product endpoint and joins
//! them with the browser's session token, so the product's existing access
//! check admits each published track and the watch set. When the host closes
//! any of those connections (permission loss, sign-out, shutdown), the whole
//! WebRTC session is torn down. One UDP socket serves every browser; str0m runs
//! in ICE-lite mode with a single host candidate at the advertised address.
pub mod media;
mod bwe;
mod native;
mod pending;
mod sdp;
mod session;
mod shard;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    net::SocketAddr,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use bytes::{Bytes, BytesMut};
use quinn::{Connection, Endpoint};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    bwe::{Bitrate, BweKind},
    change::SdpOffer,
    format::Codec as SdpCodec,
    media::{Direction as Flow, Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid, Pt},
    net::{Protocol, Receive},
};
use tokio::{
    net::UdpSocket,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::{AbortHandle, JoinSet},
    time::timeout,
};

use crate::{control, frame};

use self::bwe::*;
use self::native::*;
use self::pending::*;
use self::sdp::*;
use self::session::*;
use self::shard::*;

/// Largest accepted SDP offer.
pub const MAX_SDP: usize = 64 * 1024;
/// Largest number of mapped m-lines in one browser session.
pub const MAX_ENTRIES: usize = control::MAX_TRACKS;
/// Largest number of published tracks (one native connection each).
pub const MAX_PUBLISH: usize = 8;
const UDP_BUFFER: usize = 2048;
const UDP_SLAB_SIZE: usize = 64 * 1024;
const COMMAND_QUEUE: usize = 2048;
const CONTROL_QUEUE: usize = 1024;
/// Incoming UDP datagrams per shard, kept apart from [`CONTROL_QUEUE`] so a
/// media burst can never drop or delay `Add`/`Close`/`Keyframe`/`Target`/`ViewerBwe`.
const DATAGRAM_QUEUE: usize = 2048;
/// Largest number of source addresses `demux` remembers between route changes.
const PEER_ROUTE_CACHE: usize = 4096;
const PUBLISH_QUEUE: usize = 128;
/// Bounded video publish queue (at 120 fps, 32 frames is ~266 ms, and each
/// unit also carries an enqueue timestamp bounded by [`FRAME_DEADLINE`]).
const PUBLISH_VIDEO_QUEUE: usize = 32;
const VIDEO_IN_FLIGHT: usize = 24;
const MAX_VIDEO_IN_FLIGHT: usize = 48;
const WATCH_READS: usize = 48;
const BATCH_LIMIT: usize = 64;
const MAX_IMMEDIATE_STEPS: usize = 64;
const KEYFRAME_REQUESTS: usize = 4;
const SEND_BUFFER_VIDEO_MIN: usize = 1024;
const SEND_BUFFER_VIDEO_DEFAULT: usize = 2048;
const SEND_BUFFER_VIDEO_MAX: usize = 4096;
const SEND_BUFFER_VIDEO_MS: usize = 750;
// str0m 0.26 counts complete segments behind a missing frame here.
// Packet storage for fragmented keyframes has a separate bound. Keep
// about 250 ms at 60 fps, with extra room for HEVC slice boundaries.
const REORDER_VIDEO_SEGMENTS: usize = 15;
/// Allow NACK retransmissions up to 35% of sent bytes so 10–20% loss links can
/// recover frames instead of str0m's 15% default clearing all queued resends.
const VIDEO_RTX_RATIO_CAP: f32 = 0.35;
const DEFAULT_BWE_INITIAL_KBPS: u32 = 20_000;
const DEFAULT_BWE_DESIRED_KBPS: u32 = 30_000;
const MAX_BWE_DESIRED_KBPS: u32 = 100_000;
const BWE_HEADROOM_NUM: u64 = 90;
const BWE_HEADROOM_DEN: u64 = 100;
const BWE_PROBE_NUM: u64 = 100;
const BWE_PROBE_DEN: u64 = 100;
/// Only treat a raw BWE dip as congestion when it drops more than this percent
/// (normal TWCC jitter on an empty queue must not ratchet the publisher down).
const BWE_DECREASE_TRIGGER_PCT: u64 = 5;
const BWE_CONGESTION_QUEUE_DELAY: Duration = Duration::from_millis(50);
const MIN_BWE_FEEDBACK_KBPS: u32 = 250;
const RELEASE_REMB_KBPS: u32 = 50_000;
const REMB_HYSTERESIS_PCT: u32 = 5;
const MAX_PACER_QUEUE_AGE: Duration = Duration::from_millis(250);
const POST_KEYFRAME_SHED_GRACE: Duration = Duration::from_millis(150);
const POST_KEYFRAME_SHED_WINDOW: Duration = Duration::from_millis(500);
const KEYFRAME_DRAIN_BUDGET_MIN: Duration = Duration::from_millis(150);
const KEYFRAME_DRAIN_BUDGET_MAX: Duration = Duration::from_millis(600);
const SHED_KEYFRAME_INTERVAL: Duration = Duration::from_secs(1);
const DEFAULT_INITIAL_STUN_TIMEOUT: Duration = Duration::from_secs(4);
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const FRAME_DEADLINE: Duration = Duration::from_millis(250);
const FRAME_READ: Duration = Duration::from_secs(1);
/// Hold a native frame that overtook an earlier one at most this long.
const REORDER_WAIT: Duration = Duration::from_millis(40);
/// Initial window and fallback limit for large buffered pictures.
const REORDER_HELD: usize = 8;
const HOUSEKEEPING: Duration = Duration::from_millis(50);
/// Coalesce key frame requests for one watched track.
const KEYFRAME_COALESCE: Duration = Duration::from_millis(250);
/// Repeat an unanswered key frame request: long enough for RTT + browser
/// keyframe encode so startup does not trigger a burst of back-to-back keyframes.
const KEYFRAME_RETRY: Duration = Duration::from_millis(400);
/// Coalesce upstream PLI requests sent to a browser publisher per mid.
const PUBLISH_PLI_COALESCE: Duration = Duration::from_millis(400);
/// Minimum spacing since the previous PLI / watch keyframe request on a track
/// before the first-loss bypass may fire without coalescing.
const KEYFRAME_BYPASS_COOLDOWN: Duration = Duration::from_secs(1);
/// How often a browser video publisher asks the host for its effective rate.
const TARGET_POLL: Duration = Duration::from_millis(500);
/// Repeat an unchanged cap this often: RTCP can be lost.
const REMB_REFRESH: Duration = Duration::from_secs(1);
const DEFAULT_VIDEO_START_KBPS: u32 = 8_000;
/// Cap `x-google-start-bitrate` when a browser publisher explicitly requests a
/// high video target (e.g. 15–30 Mbps for 1440p60/4K60).
const MAX_VIDEO_START_KBPS: u32 = 30_000;
/// Room left for each published audio track: REMB caps the whole connection.
const AUDIO_ALLOWANCE_KBPS: u32 = 128;

/// Stable error codes. `Denied` carries the product's own error code verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// SDP too large or unparsable, or the track map does not match its m-lines.
    InvalidOffer,
    /// An m-line offers neither Opus (audio) nor VP8 (video).
    UnsupportedCodec,
    /// The session limit is reached.
    ServerBusy,
    /// The native endpoint could not be reached or did not answer in time.
    UpstreamUnavailable,
    /// The host refused a native media join, e.g. `unauthenticated`, `forbidden`, `track_busy`.
    Denied(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidOffer => "invalid_offer",
            Self::UnsupportedCodec => "unsupported_codec",
            Self::ServerBusy => "server_busy",
            Self::UpstreamUnavailable => "upstream_unavailable",
            Self::Denied(code) => code,
        })
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The browser sends (`sendonly` m-line) to this native track.
    Publish,
    /// The browser receives (`recvonly` m-line) this native track.
    Watch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Opus, 48 kHz.
    Audio,
    /// VP8 (default) or AV1, 90 kHz.
    Video,
}

pub use media::Codec;

/// Publisher-declared origin of an audio track. The host resolves game audio
/// against live video published by the same session in the same channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AudioSource {
    Microphone,
    Game { video_track: u8 },
    Soundboard,
}

/// Maps one m-line of the browser offer to one native relay track.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackMap {
    pub mid: String,
    pub track: u8,
    /// Pin a watch to the publication seen in channel presence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    pub direction: Direction,
    pub kind: Kind,
    /// Opt-in codec; absent means Opus for audio and VP8 for video.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<Codec>,
    /// Only valid on an audio publication. Older senders leave it unspecified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_source: Option<AudioSource>,
}

impl TrackMap {
    /// The codec this m-line carries, if `codec` suits `kind`.
    pub fn checked_codec(&self) -> Option<Codec> {
        match (self.kind, self.codec) {
            (Kind::Audio, None | Some(Codec::Opus)) => Some(Codec::Opus),
            (Kind::Video, None | Some(Codec::Vp8)) => Some(Codec::Vp8),
            (Kind::Video, Some(c @ (Codec::Av1 | Codec::H264 | Codec::H265 | Codec::Vp9))) => {
                Some(c)
            }
            _ => None,
        }
    }

    /// The codec this m-line carries. Opus for an audio map with a video codec,
    /// which `Gateway::answer` rejects as `invalid_offer`.
    pub fn selected_codec(&self) -> Codec {
        self.checked_codec().unwrap_or(match self.kind {
            Kind::Audio => Codec::Opus,
            Kind::Video => Codec::Vp8,
        })
    }
}

pub struct Offer {
    pub session: String,
    /// Authenticated member id, when known, so multiple browser tabs/sessions
    /// for one member share the same pending-offer cap.
    pub member_id: Option<i64>,
    pub channel: i64,
    pub sdp: String,
    pub tracks: Vec<TrackMap>,
    pub video_target_kbps: Option<u32>,
    /// Total requested bitrate (decimal kbps) of watched video tracks, when
    /// known from the host bandwidth tracker, used to size BWE and buffers.
    pub watch_video_kbps: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Answer {
    pub sdp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch_id: Option<u64>,
}

/// What the host learns from browser sessions for room previews (UX work
/// package 7): a watch peer whose connection is up, and the RFC 6464 audio
/// level of each packet a browser microphone publishes. Both name the host's
/// own media leg by the `peer` id of its media join reply, so a level is never
/// attributed to another publication that later reuses the track number.
pub trait MediaObserver: Send + Sync {
    /// The browser side of the watch leg the host admitted as `peer` has
    /// connected.
    fn receiving(&self, peer: u64);
    /// One audio packet's level in dBov (0 loudest, -127 silence) on the
    /// microphone leg the host admitted as `peer`.
    fn audio_level(&self, peer: u64, level: i8);
    /// A level for the open microphone publishing `track` in `channel`, as
    /// the gateway would report it for that leg (host test hooks).
    fn track_level(&self, _channel: i64, _track: u8, _level: i8) {}
}

/// A slot for the host's [`MediaObserver`], filled once the host exists.
#[derive(Clone, Default)]
pub struct Observer(Arc<std::sync::OnceLock<Arc<dyn MediaObserver>>>);

impl Observer {
    pub fn set(&self, observer: Arc<dyn MediaObserver>) {
        let _ = self.0.set(observer);
    }

    pub(crate) fn get(&self) -> Option<Arc<dyn MediaObserver>> {
        self.0.get().cloned()
    }
}

impl std::fmt::Debug for Observer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.get().is_some() { "Observer(set)" } else { "Observer(unset)" })
    }
}

/// A browser in a call holds three connections (its microphone, one receiver
/// for everyone else's microphones, and one shared receiver for all soundboard
/// tracks), one more while it is live, one for each stream it watches, and one
/// for the stream audio it listens to (one stream at a time). A replaced
/// connection that the browser did not close cleanly keeps its slot until ICE
/// times out (about 15 s). The old cap of 16 ran out with four people, two of
/// them live; 64 covers about ten with two streams. `NOISE_RTC_MAX_CONNECTIONS`
/// overrides it, up to [`MAX_SESSIONS_LIMIT`].
pub const DEFAULT_MAX_SESSIONS: usize = 64;
/// The highest `NOISE_RTC_MAX_CONNECTIONS` the host accepts.
pub const MAX_SESSIONS_LIMIT: usize = 1024;
/// Maximum unconnected (pending ICE/DTLS) offers a single member may hold at
/// once, preventing one member from pinning every global slot for the connect
/// timeout while still allowing a browser joining a busy room to open mic,
/// audio watch, and several stream watches concurrently.
pub const DEFAULT_MAX_PENDING_PER_MEMBER: usize = 6;

#[derive(Clone, Debug)]
pub struct RtcConfig {
    /// The single UDP socket for all browsers.
    pub listen: SocketAddr,
    /// The advertised host candidate, e.g. the manually forwarded public address.
    pub public: SocketAddr,
    /// Browser media connections admitted at once; an offer beyond it gets
    /// `server_busy`. See [`DEFAULT_MAX_SESSIONS`].
    pub max_sessions: usize,
    /// Maximum unconnected (pending ICE/DTLS) offers per member at once; when
    /// at the cap, the member's oldest unconnected session is closed to make
    /// room for the new offer. Released as soon as ICE+DTLS completes or the
    /// session ends.
    pub max_pending_per_member: usize,
    /// Tear down a session that receives no UDP for this long.
    pub idle_timeout: Duration,
    /// Tear down a session whose ICE and DTLS have not completed in this time.
    pub connect_timeout: Duration,
    /// Tear down a session that never receives even an initial STUN packet
    /// within this shorter window (clamped to `connect_timeout`).
    pub initial_stun_timeout: Duration,
    /// Operator's shared video upload budget. A sender can request less.
    pub video_budget_kbps: Option<u32>,
    /// Reachability probe tokens (owner health page): a datagram that proves
    /// a live token gets the same-size reply. See `health::PROBE_MAGIC`.
    pub probes: Option<Arc<crate::health::ProbeTokens>>,
    /// Video payload delivered to browsers (owner health page). Counted only
    /// for a frame the send order admits and the RTP writer accepts.
    pub egress: Option<&'static crate::health::EgressMeter>,
    /// Video transport diagnostics (owner health page).
    pub metrics: Option<&'static crate::health::StreamMetrics>,
    /// Room previews: receive peers and microphone levels.
    pub observer: Option<Observer>,
    /// Streaming v1: the allocator gets the offer's own
    /// `video_target_kbps`, not the copy capped to the budget that the
    /// SDP carries, so an over-budget request shows as limited.
    pub uncapped_request: bool,
}

impl RtcConfig {
    pub fn new(listen: SocketAddr, public: SocketAddr) -> Self {
        Self {
            listen,
            public,
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_pending_per_member: DEFAULT_MAX_PENDING_PER_MEMBER,
            idle_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(15),
            initial_stun_timeout: DEFAULT_INITIAL_STUN_TIMEOUT,
            video_budget_kbps: None,
            probes: None,
            egress: None,
            metrics: None,
            observer: None,
            uncapped_request: false,
        }
    }
}

/// How the gateway reaches the host's native product endpoint.
pub struct Upstream {
    /// A client endpoint whose default config pins the host identity.
    pub endpoint: Endpoint,
    pub addr: SocketAddr,
    pub server_name: String,
}

#[derive(Clone)]
pub struct Gateway {
    inner: Arc<Inner>,
}

struct PublicAddress {
    addr: SocketAddr,
    verified: Option<Instant>,
}

impl PublicAddress {
    // Apply the deadline at read time too. A stalled refresh must not
    // extend the life of a retired candidate for offers or health probes.
    fn current(&self, now: Instant) -> SocketAddr {
        if self.verified.is_some_and(|at| now.duration_since(at) >= Duration::from_secs(24 * 3600)) {
            return ([0, 0, 0, 0], self.addr.port()).into();
        }
        self.addr
    }

    fn stale(&self, now: Instant) -> bool {
        self.verified.is_some_and(|at| now.duration_since(at) >= Duration::from_secs(15 * 60))
    }
}

#[test]
fn a_failed_dns_refresh_warns_then_expires_even_during_another_lookup() {
    let now = Instant::now();
    let addr: SocketAddr = "93.184.216.34:47991".parse().unwrap();
    let dns = PublicAddress { addr, verified: Some(now) };
    let fixed = PublicAddress { addr, verified: None };
    let at = |s| now + Duration::from_secs(s);
    assert!(!dns.stale(at(899)));
    assert!(dns.stale(at(900)));
    assert_eq!(dns.current(at(86399)), addr);
    assert!(dns.current(at(86400)).ip().is_unspecified());
    assert_eq!(dns.current(at(86400)).port(), addr.port());
    assert_eq!(fixed.current(at(172800)), addr);
    assert!(!fixed.stale(at(172800)));
}

struct Inner {
    config: RtcConfig,
    // Sampled once per offer, never on the packet path.
    public: RwLock<PublicAddress>,
    upstream: Upstream,
    local: SocketAddr,
    shards: Arc<[ShardHandle]>,
    ufrag_shards: Arc<RwLock<HashMap<String, usize>>>,
    track_bwe: Arc<Mutex<TrackBwe>>,
    permits: Arc<Semaphore>,
    pending_by_member: PendingMap,
    next_id: AtomicU64,
    drivers: Vec<AbortHandle>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Dropping the drivers drops every session, which closes their
        // native connections and stops their tasks.
        for driver in &self.drivers {
            driver.abort();
        }
    }
}

struct DecodedMedia {
    track: u8,
    kind: Kind,
    codec: Codec,
    keyframe: bool,
    sequence: u8,
    rtp_time: u32,
    payload: Arc<[u8]>,
}

impl DecodedMedia {
    fn from_media(media: &media::Media) -> Self {
        Self {
            track: media.track,
            kind: media.kind,
            codec: media.codec,
            keyframe: media.keyframe,
            sequence: media.sequence,
            rtp_time: media.rtp_time,
            payload: Arc::from(&media.payload[..]),
        }
    }
}

struct MediaCmd {
    id: u64,
    media: DecodedMedia,
}

/// One UDP datagram `demux` routed to a shard.
struct DatagramCmd {
    source: SocketAddr,
    data: Bytes,
}

enum ControlCmd {
    Add(Box<Session>),
    Keyframe {
        id: u64,
        mid: Mid,
    },
    /// The host's effective rate for a browser-published video track.
    Target {
        id: u64,
        mid: Mid,
        kbps: u32,
    },
    /// Wake a browser video publisher to pull updated viewer BWE from `TrackBwe`.
    ViewerBwe {
        id: u64,
    },
    Close {
        id: u64,
    },
}

impl Gateway {
    /// Refresh probe headroom and read feedback under one lock so that
    /// another watch cannot apply a cut between the two decisions.
    pub(crate) fn viewer_hint(&self, channel: i64, track: u8, grant: u32, adaptive: bool) -> Option<u32> {
        self.inner.track_bwe.lock().unwrap().relay_hint((channel, track), grant, adaptive, Instant::now())
    }

    pub async fn bind(config: RtcConfig, upstream: Upstream) -> Result<Gateway> {
        anyhow::ensure!(
            (1..=MAX_SESSIONS_LIMIT).contains(&config.max_sessions),
            "max_sessions must be between 1 and {MAX_SESSIONS_LIMIT}"
        );
        anyhow::ensure!(
            config.max_pending_per_member >= 1,
            "max_pending_per_member must be at least 1"
        );
        let raw = socket2::Socket::new(
            socket2::Domain::for_address(config.listen),
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        raw.set_nonblocking(true)?;
        if config.listen.is_ipv6() && config.listen.ip().is_unspecified() {
            let _ = raw.set_only_v6(false);
        }
        let _ = raw.set_recv_buffer_size(4 * 1024 * 1024);
        let _ = raw.set_send_buffer_size(4 * 1024 * 1024);
        raw.bind(&config.listen.into())?;
        let socket = Arc::new(UdpSocket::from_std(raw.into())?);
        let local = socket.local_addr()?;
        let mut config = config;
        if config.public.port() == 0 {
            // Advertise the bound port when only the address was configured.
            config.public.set_port(local.port());
        }
        let num_shards = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .clamp(1, 4);
        let mut handles = Vec::with_capacity(num_shards);
        let mut receivers = Vec::with_capacity(num_shards);
        for _ in 0..num_shards {
            let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
            let (datagram_tx, datagram_rx) = mpsc::channel(DATAGRAM_QUEUE);
            let (media_tx, media_rx) = mpsc::channel(COMMAND_QUEUE);
            handles.push(ShardHandle {
                control: control_tx,
                datagram: datagram_tx,
                media: media_tx,
            });
            receivers.push((control_rx, datagram_rx, media_rx));
        }
        let shards: Arc<[ShardHandle]> = Arc::from(handles);
        let peer_shards: Arc<PeerShards> = Arc::default();
        let ufrag_shards: Arc<RwLock<HashMap<String, usize>>> = Arc::default();
        let track_bwe: Arc<Mutex<TrackBwe>> = Arc::default();
        let mut drivers = Vec::with_capacity(num_shards + 1);
        for (shard_idx, (control_rx, datagram_rx, media_rx)) in receivers.into_iter().enumerate() {
            drivers.push(
                tokio::spawn(drive_shard(
                    shard_idx,
                    socket.clone(),
                    config.clone(),
                    control_rx,
                    datagram_rx,
                    media_rx,
                    peer_shards.clone(),
                    ufrag_shards.clone(),
                    track_bwe.clone(),
                    shards.clone(),
                ))
                .abort_handle(),
            );
        }
        drivers.push(
            tokio::spawn(demux(
                socket,
                config.clone(),
                peer_shards,
                ufrag_shards.clone(),
                shards.clone(),
            ))
            .abort_handle(),
        );
        Ok(Gateway {
            inner: Arc::new(Inner {
                public: RwLock::new(PublicAddress { addr: config.public, verified: None }),
                permits: Arc::new(Semaphore::new(config.max_sessions)),
                pending_by_member: Arc::default(),
                config,
                upstream,
                local,
                shards,
                ufrag_shards,
                track_bwe,
                next_id: AtomicU64::new(1),
                drivers,
            }),
        })
    }

    /// Configured global session ceiling (`NOISE_RTC_MAX_CONNECTIONS`).
    pub fn max_sessions(&self) -> usize {
        self.inner.config.max_sessions
    }

    /// The advertised (public) address browsers are given.
    pub fn public_addr(&self) -> SocketAddr {
        self.inner.public.read().unwrap().current(Instant::now())
    }

    pub(crate) fn dns_stale(&self) -> bool {
        self.inner.public.read().unwrap().stale(Instant::now())
    }

    /// Renew the timestamp even when a successful lookup returns the same IP.
    pub(crate) fn dns_answer(&self, addr: SocketAddr, checked: Instant) {
        debug_assert!(addr.is_ipv4() && addr.port() != 0 && !addr.ip().is_multicast());
        *self.inner.public.write().unwrap() = PublicAddress {
            addr,
            verified: (!addr.ip().is_unspecified()).then_some(checked),
        };
    }

    /// Change the candidate for future offers without rebinding the socket.
    /// An unspecified address suspends new offers until DNS recovers.
    pub fn set_public_addr(&self, address: SocketAddr) -> Result<()> {
        anyhow::ensure!(
            address.is_ipv4() == self.inner.local.is_ipv4()
                && !address.ip().is_multicast() && address.port() != 0,
            "invalid WebRTC candidate"
        );
        *self.inner.public.write().unwrap() = PublicAddress { addr: address, verified: None };
        Ok(())
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local
    }

    /// Local port of the gateway's loopback client endpoint to the host:
    /// the relay recognizes the gateway's own legs by it.
    pub fn upstream_port(&self) -> Option<u16> {
        self.inner.upstream.endpoint.local_addr().ok().map(|a| a.port())
    }

    /// Browser sessions that are active or being set up.
    pub fn sessions(&self) -> usize {
        self.inner.config.max_sessions - self.inner.permits.available_permits()
    }

    /// Admit a browser offer: join the native sessions it maps, then answer.
    pub async fn answer(&self, offer: Offer) -> Result<Answer> {
        self.answer_with_voice(offer, None).await
    }

    pub(crate) async fn answer_with_voice(&self, offer: Offer, voice_id: Option<&str>) -> Result<Answer> {
        validate(&offer)?;
        let public = self.public_addr();
        if public.ip().is_unspecified() {
            return Err(Error::UpstreamUnavailable.into());
        }
        let parsed = SdpOffer::from_sdp_string(&offer.sdp).map_err(|_| Error::InvalidOffer)?;
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let shard_idx = (id as usize) % self.inner.shards.len();
        let shard = &self.inner.shards[shard_idx];
        let (pending_permit, evicted) = PendingGuard::acquire_or_evict(
            &self.inner.pending_by_member,
            PendingKey::from_offer(&offer),
            id,
            shard_idx,
            self.inner.config.max_pending_per_member,
        );
        for &(evict_shard, evict_id) in &evicted {
            let _ = self.inner.shards[evict_shard]
                .control
                .send(ControlCmd::Close { id: evict_id })
                .await;
        }
        let permit = match self.inner.permits.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) if !evicted.is_empty() => timeout(
                Duration::from_millis(250),
                self.inner.permits.clone().acquire_owned(),
            )
            .await
            .map_err(|_| Error::ServerBusy)?
            .map_err(|_| Error::ServerBusy)?,
            Err(_) => return Err(Error::ServerBusy.into()),
        };
        // Negotiate first: an incompatible browser registers no native track.
        let host_budget = self.inner.config.video_budget_kbps;
        let video_target = match (offer.video_target_kbps, host_budget) {
            (Some(request), Some(budget)) => Some(request.min(budget)),
            (request, budget) => request.or(budget),
        };
        let watch_video_kbps = offer.watch_video_kbps.or_else(|| {
            let bwe = self.inner.track_bwe.lock().unwrap();
            let mut total = 0u32;
            let mut any = false;
            for t in offer
                .tracks
                .iter()
                .filter(|t| t.direction == Direction::Watch && t.kind == Kind::Video)
            {
                if let Some(kbps) = bwe.requested_for((offer.channel, t.track)) {
                    total = total.saturating_add(kbps);
                    any = true;
                }
            }
            any.then_some(total)
        });
        // What the relay's allocator is asked for (see `uncapped_request`).
        let allocator_request = if self.inner.config.uncapped_request {
            offer.video_target_kbps.or(host_budget)
        } else {
            video_target
        };
        let startup_target = offer
            .video_target_kbps
            .unwrap_or(DEFAULT_VIDEO_START_KBPS)
            .min(host_budget.unwrap_or(u32::MAX));
        let mut session = Session::new(
            id,
            offer.channel,
            permit,
            Some(pending_permit),
            &offer.tracks,
            &offer.sdp,
            host_budget,
            watch_video_kbps,
        );
        let sdp = session.negotiate(public, parsed, &offer.tracks, video_target)?;
        let local_ufrag = extract_ice_ufrag_from_sdp(&sdp);
        session.local_ufrag = local_ufrag.clone();
        let native = self.join_all(&offer, voice_id).await?;
        if session
            .pending_permit
            .as_ref()
            .is_some_and(PendingGuard::is_evicted)
        {
            for conn in native.connections() {
                conn.close(0u8.into(), b"browser offer superseded");
            }
            return Err(Error::ServerBusy.into());
        }
        session.observer = self.inner.config.observer.as_ref().and_then(Observer::get);
        session.metrics = self.inner.config.metrics;
        // From here on the session owns the connections and closes them on drop.
        let watch_id = native.watch_id;
        session.start(
            native,
            &offer.tracks,
            shard,
            allocator_request,
            startup_target,
            host_budget,
        );
        // Register the publisher's requested bitrate synchronously before
        // returning the answer so any viewer offering immediately afterwards
        // bootstraps BWE at the stream's requested rate instead of the default.
        let pub_tracks = session.published_video_tracks.clone();
        let pub_req = session
            .cap
            .as_ref()
            .and_then(|c| (c.request > 0).then_some(c.request));
        if !pub_tracks.is_empty() {
            let mut bwe = self.inner.track_bwe.lock().unwrap();
            for &(track, _) in &pub_tracks {
                bwe.register_publisher(offer.channel, track, id, pub_req);
            }
        }
        let mut ufrag_guard =
            UfragGuard::insert(self.inner.ufrag_shards.clone(), local_ufrag, shard_idx);
        if shard
            .control
            .send(ControlCmd::Add(Box::new(session)))
            .await
            .is_err()
        {
            if !pub_tracks.is_empty() {
                let mut bwe = self.inner.track_bwe.lock().unwrap();
                for &(track, _) in &pub_tracks {
                    bwe.unregister_publisher(offer.channel, track, id);
                }
            }
            return Err(Error::UpstreamUnavailable.into());
        }
        ufrag_guard.disarm();
        Ok(Answer { sdp, watch_id })
    }

    async fn join_all(&self, offer: &Offer, voice_id: Option<&str>) -> Result<Native> {
        let up = &self.inner.upstream;
        let mut joins = JoinSet::new();
        let watched: Vec<u8> = offer
            .tracks
            .iter()
            .filter(|t| t.direction == Direction::Watch)
            .map(|t| t.track)
            .collect();
        for (index, entry) in offer.tracks.iter().enumerate() {
            if entry.direction == Direction::Publish {
                let kind = match entry.kind {
                    Kind::Audio => "audio",
                    Kind::Video => "video",
                };
                let codec = entry.selected_codec().name();
                let mut role = json!({"kind":kind,"track":entry.track,"codec":codec});
                if let Some(source) = entry.audio_source {
                    role["audio_source"] = json!(source);
                }
                if entry.kind == Kind::Audio && let Some(id) = voice_id {
                    role["voice_id"] = json!(id);
                }
                joins.spawn(join(
                    up.endpoint.clone(),
                    up.addr,
                    up.server_name.clone(),
                    offer.session.clone(),
                    offer.channel,
                    role,
                    Some(index),
                ));
            }
        }
        if !watched.is_empty() {
            let mut role = json!({"kind":"watch","tracks":watched});
            let publications: Vec<_> = offer
                .tracks
                .iter()
                .filter_map(|t| {
                    t.generation
                        .map(|generation| json!({"track":t.track,"generation":generation}))
                })
                .collect();
            if !publications.is_empty() {
                role["publications"] = publications.into();
            }
            joins.spawn(join(
                up.endpoint.clone(),
                up.addr,
                up.server_name.clone(),
                offer.session.clone(),
                offer.channel,
                role,
                None,
            ));
        }
        let mut native = Native::default();
        let mut failure: Option<Error> = None;
        while let Some(result) = joins.join_next().await {
            match result
                .map_err(|_| Error::UpstreamUnavailable)
                .and_then(|r| r)
            {
                Ok((Some(index), conn, peer, _)) => {
                    native.publish.push((index, conn));
                    if let Some(peer) = peer {
                        native.publish_peers.insert(index, peer);
                    }
                }
                Ok((None, conn, peer, watch_id)) => {
                    native.watch = Some(conn);
                    native.watch_peer = peer;
                    native.watch_id = watch_id;
                }
                // Report a policy denial in preference to a transport failure.
                Err(e) => {
                    if !matches!(failure, Some(Error::Denied(_))) {
                        failure = Some(e);
                    }
                }
            }
        }
        if let Some(error) = failure {
            for conn in native.connections() {
                conn.close(0u8.into(), b"browser session refused");
            }
            return Err(error.into());
        }
        Ok(native)
    }
}
