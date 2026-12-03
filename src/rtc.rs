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

use std::{
    collections::{HashMap, HashSet},
    fmt,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use bytes::Bytes;
use quinn::{Connection, Endpoint};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    bwe::Bitrate,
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

/// Largest accepted SDP offer.
pub const MAX_SDP: usize = 64 * 1024;
/// Largest number of mapped m-lines in one browser session.
pub const MAX_ENTRIES: usize = control::MAX_TRACKS;
/// Largest number of published tracks (one native connection each).
pub const MAX_PUBLISH: usize = 8;
const UDP_BUFFER: usize = 2048;
const COMMAND_QUEUE: usize = 2048;
const PUBLISH_QUEUE: usize = 128;
const VIDEO_IN_FLIGHT: usize = 24;
const WATCH_READS: usize = 24;
const BATCH_LIMIT: usize = 64;
const KEYFRAME_REQUESTS: usize = 4;
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const FRAME_DEADLINE: Duration = Duration::from_millis(250);
const FRAME_READ: Duration = Duration::from_secs(1);
/// Hold a native frame that overtook an earlier one at most this long.
const REORDER_WAIT: Duration = Duration::from_millis(40);
/// Most frames held per watched track while waiting for a missing one.
const REORDER_HELD: usize = 8;
const HOUSEKEEPING: Duration = Duration::from_millis(50);
/// Coalesce key frame requests for one watched track.
const KEYFRAME_COALESCE: Duration = Duration::from_millis(100);
/// Repeat an unanswered key frame request: one lost request must not freeze a track.
const KEYFRAME_RETRY: Duration = Duration::from_millis(150);
/// How often a browser video publisher asks the host for its effective rate.
const TARGET_POLL: Duration = Duration::from_millis(500);
/// Repeat an unchanged cap this often: RTCP can be lost.
const REMB_REFRESH: Duration = Duration::from_secs(1);
const DEFAULT_VIDEO_START_KBPS: u32 = 8_000;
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
    pub channel: i64,
    pub sdp: String,
    pub tracks: Vec<TrackMap>,
    pub video_target_kbps: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Answer {
    pub sdp: String,
}

#[derive(Clone, Debug)]
pub struct RtcConfig {
    /// The single UDP socket for all browsers.
    pub listen: SocketAddr,
    /// The advertised host candidate, e.g. the manually forwarded public address.
    pub public: SocketAddr,
    pub max_sessions: usize,
    /// Tear down a session that receives no UDP for this long.
    pub idle_timeout: Duration,
    /// Tear down a session whose ICE and DTLS have not completed in this time.
    pub connect_timeout: Duration,
    /// Operator's shared video upload budget. A sender can request less.
    pub video_budget_kbps: Option<u32>,
}

impl RtcConfig {
    pub fn new(listen: SocketAddr, public: SocketAddr) -> Self {
        Self {
            listen,
            public,
            max_sessions: 16,
            idle_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(15),
            video_budget_kbps: None,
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

struct Inner {
    config: RtcConfig,
    upstream: Upstream,
    local: SocketAddr,
    commands: mpsc::Sender<Command>,
    permits: Arc<Semaphore>,
    next_id: AtomicU64,
    driver: AbortHandle,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Dropping the driver drops every session, which closes their
        // native connections and stops their tasks.
        self.driver.abort();
    }
}

enum Command {
    Add(Box<Session>),
    Media {
        id: u64,
        media: media::Media,
    },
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
    Close {
        id: u64,
    },
}

impl Gateway {
    pub async fn bind(config: RtcConfig, upstream: Upstream) -> Result<Gateway> {
        anyhow::ensure!(config.max_sessions > 0, "max_sessions must be positive");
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
        let socket = UdpSocket::from_std(raw.into())?;
        let local = socket.local_addr()?;
        let mut config = config;
        if config.public.port() == 0 {
            // Advertise the bound port when only the address was configured.
            config.public.set_port(local.port());
        }
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let driver = tokio::spawn(drive(socket, config.clone(), receiver)).abort_handle();
        Ok(Gateway {
            inner: Arc::new(Inner {
                permits: Arc::new(Semaphore::new(config.max_sessions)),
                config,
                upstream,
                local,
                commands,
                next_id: AtomicU64::new(1),
                driver,
            }),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local
    }

    /// Browser sessions that are active or being set up.
    pub fn sessions(&self) -> usize {
        self.inner.config.max_sessions - self.inner.permits.available_permits()
    }

    /// Admit a browser offer: join the native sessions it maps, then answer.
    pub async fn answer(&self, offer: Offer) -> Result<Answer> {
        validate(&offer)?;
        let parsed = SdpOffer::from_sdp_string(&offer.sdp).map_err(|_| Error::InvalidOffer)?;
        let permit = self
            .inner
            .permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ServerBusy)?;
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        // Negotiate first: an incompatible browser registers no native track.
        let host_budget = self.inner.config.video_budget_kbps;
        let video_target = match (offer.video_target_kbps, host_budget) {
            (Some(request), Some(budget)) => Some(request.min(budget)),
            (request, budget) => request.or(budget),
        };
        let startup_target = offer
            .video_target_kbps
            .unwrap_or(DEFAULT_VIDEO_START_KBPS)
            .min(host_budget.unwrap_or(u32::MAX));
        let mut session = Session::new(id, permit, &offer.tracks);
        let sdp = session.negotiate(
            self.inner.config.public,
            parsed,
            &offer.tracks,
            video_target,
        )?;
        let native = self.join_all(&offer).await?;
        // From here on the session owns the connections and closes them on drop.
        session.start(
            native,
            &offer.tracks,
            &self.inner.commands,
            video_target,
            startup_target,
            host_budget,
        );
        self.inner
            .commands
            .send(Command::Add(Box::new(session)))
            .await
            .map_err(|_| Error::UpstreamUnavailable)?;
        Ok(Answer { sdp })
    }

    async fn join_all(&self, offer: &Offer) -> Result<Native> {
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
                Ok((Some(index), conn)) => native.publish.push((index, conn)),
                Ok((None, conn)) => native.watch = Some(conn),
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

fn merge_fmtp(sec: &mut Vec<String>, pt: &str, desired: &[(&str, String)]) {
    let prefix = format!("a=fmtp:{pt} ");
    if let Some(line) = sec.iter_mut().find(|l| l.starts_with(&prefix)) {
        let existing = line[prefix.len()..].trim();
        let mut params: Vec<(String, Option<String>)> = existing
            .split(';')
            .filter_map(|p| {
                let p = p.trim();
                if p.is_empty() {
                    return None;
                }
                if let Some((k, v)) = p.split_once('=') {
                    Some((k.trim().to_owned(), Some(v.trim().to_owned())))
                } else {
                    Some((p.to_owned(), None))
                }
            })
            .collect();
        for (k, v) in desired {
            if let Some(slot) = params.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
                slot.1 = Some(v.clone());
            } else {
                params.push(((*k).to_owned(), Some(v.clone())));
            }
        }
        let joined = params
            .into_iter()
            .map(|(k, v)| match v {
                Some(val) => format!("{k}={val}"),
                None => k,
            })
            .collect::<Vec<_>>()
            .join(";");
        *line = format!("{prefix}{joined}");
    } else {
        let rtpmap = format!("a=rtpmap:{pt} ");
        let Some(at) = sec.iter().position(|line| line.starts_with(&rtpmap)) else {
            return;
        };
        let joined = desired
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(";");
        sec.insert(at + 1, format!("{prefix}{joined}"));
    }
}

fn set_bandwidth(sec: &mut Vec<String>, max_kbps: u32) {
    let line = format!("b=AS:{max_kbps}");
    if let Some(existing) = sec.iter_mut().find(|l| l.starts_with("b=AS:")) {
        *existing = line;
        return;
    }
    let at = sec
        .iter()
        .enumerate()
        .skip(1)
        .take_while(|(_, l)| {
            l.starts_with("i=") || l.starts_with("c=") || l.starts_with("b=")
        })
        .last()
        .map(|(i, _)| i + 1)
        .unwrap_or(1);
    sec.insert(at, line);
}

/// Tune Opus and video `a=fmtp` lines in the SDP answer for low-latency high-quality
/// speech, full stereo music/game/soundboard fidelity, and crisp high-bitrate screen shares.
fn tune_sdp(sdp: &str, tracks: &[TrackMap], video_target_kbps: Option<u32>) -> String {
    let mut sections: Vec<Vec<String>> = vec![Vec::new()];
    for line in sdp.lines().filter(|line| !line.is_empty()) {
        if line.starts_with("m=") {
            sections.push(vec![line.to_owned()]);
        } else if let Some(last) = sections.last_mut() {
            last.push(line.to_owned());
        }
    }
    for sec in sections.iter_mut().skip(1) {
        let mid = sec
            .iter()
            .find_map(|l| l.strip_prefix("a=mid:"))
            .map(str::trim);
        let Some(entry) = mid.and_then(|m| tracks.iter().find(|t| t.mid == m)) else {
            continue;
        };
        if sec.first().is_some_and(|l| l.starts_with("m=audio ")) {
            let opus_pt = sec.iter().find_map(|l| {
                let rest = l.strip_prefix("a=rtpmap:")?;
                let (pt, codec) = rest.split_once(' ')?;
                codec
                    .to_ascii_lowercase()
                    .starts_with("opus/")
                    .then(|| pt.to_owned())
            });
            let Some(pt) = opus_pt else { continue };
            let stereo_high = matches!(
                entry.audio_source,
                Some(AudioSource::Game { .. } | AudioSource::Soundboard)
            ) || entry.direction == Direction::Watch;
            let desired: Vec<(&str, String)> = if stereo_high {
                vec![
                    ("minptime", "10".into()),
                    ("useinbandfec", "1".into()),
                    ("stereo", "1".into()),
                    ("sprop-stereo", "1".into()),
                    ("maxaveragebitrate", "192000".into()),
                ]
            } else {
                vec![
                    ("minptime", "10".into()),
                    ("useinbandfec", "1".into()),
                    ("maxaveragebitrate", "128000".into()),
                ]
            };
            merge_fmtp(sec, &pt, &desired);
        } else if sec.first().is_some_and(|l| l.starts_with("m=video "))
            && entry.direction == Direction::Publish
        {
            let codec_prefix = format!("{}/", entry.selected_codec().name());
            let video_pts: Vec<String> = sec
                .iter()
                .filter_map(|l| {
                    let rest = l.strip_prefix("a=rtpmap:")?;
                    let (pt, codec) = rest.split_once(' ')?;
                    codec
                        .to_ascii_lowercase()
                        .starts_with(&codec_prefix)
                        .then(|| pt.to_owned())
                })
                .collect();
            if video_pts.is_empty() {
                continue;
            }
            let (start_kbps, min_kbps, max_kbps) = match video_target_kbps {
                Some(budget) => {
                    let max_kbps = budget.max(300);
                    let start_kbps = max_kbps.clamp(300, DEFAULT_VIDEO_START_KBPS);
                    let min_kbps = (max_kbps / 4).clamp(150, 1_500).min(start_kbps);
                    (start_kbps, min_kbps, max_kbps)
                }
                None => (DEFAULT_VIDEO_START_KBPS, 1_500, 100_000),
            };
            set_bandwidth(sec, max_kbps);
            let desired = vec![
                ("x-google-start-bitrate", start_kbps.to_string()),
                ("x-google-min-bitrate", min_kbps.to_string()),
                ("x-google-max-bitrate", max_kbps.to_string()),
            ];
            for pt in &video_pts {
                merge_fmtp(sec, pt, &desired);
            }
        }
    }
    let mut tuned = sections
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\r\n");
    tuned.push_str("\r\n");
    tuned
}

#[derive(Default)]
struct Native {
    publish: Vec<(usize, Connection)>,
    watch: Option<Connection>,
}

impl Native {
    fn connections(&self) -> Vec<Connection> {
        self.publish
            .iter()
            .map(|(_, c)| c.clone())
            .chain(self.watch.clone())
            .collect()
    }
}

async fn join(
    endpoint: Endpoint,
    addr: SocketAddr,
    server_name: String,
    session: String,
    channel: i64,
    role: Value,
    index: Option<usize>,
) -> std::result::Result<(Option<usize>, Connection), Error> {
    let connecting = endpoint
        .connect(addr, &server_name)
        .map_err(|_| Error::UpstreamUnavailable)?;
    let conn = timeout(JOIN_TIMEOUT, connecting)
        .await
        .map_err(|_| Error::UpstreamUnavailable)?
        .map_err(|_| Error::UpstreamUnavailable)?;
    let request = json!({"session":session,"request":{"area":"media","command":{"channel":channel,"role":role}}});
    let request = serde_json::to_vec(&request).expect("JSON value is serializable");
    let reply = match timeout(JOIN_TIMEOUT, crate::product::request(&conn, &request)).await {
        Ok(Ok(reply)) => reply,
        _ => {
            conn.close(0u8.into(), b"join failed");
            return Err(Error::UpstreamUnavailable);
        }
    };
    let reply: Value = serde_json::from_slice(&reply).unwrap_or(Value::Null);
    if reply["ok"] == true {
        Ok((index, conn))
    } else {
        conn.close(0u8.into(), b"join refused");
        let code = reply["error"].as_str().unwrap_or("request_failed");
        Err(Error::Denied(code.to_owned()))
    }
}

/// Reject maps that do not describe exactly the offered m-lines.
fn validate(offer: &Offer) -> std::result::Result<(), Error> {
    let tracks = &offer.tracks;
    let ok = offer.sdp.len() <= MAX_SDP
        && (1..=MAX_ENTRIES).contains(&tracks.len())
        && tracks
            .iter()
            .filter(|t| t.direction == Direction::Publish)
            .count()
            <= MAX_PUBLISH
        && tracks.iter().all(|t| {
            (1..=16).contains(&t.mid.len()) && t.mid.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        && tracks.iter().map(|t| &t.mid).collect::<HashSet<_>>().len() == tracks.len()
        && tracks
            .iter()
            .map(|t| (t.direction, t.track))
            .collect::<HashSet<_>>()
            .len()
            == tracks.len()
        && tracks.iter().all(|t| {
            t.checked_codec().is_some()
                && (t.generation.is_none() || t.direction == Direction::Watch)
                && (t.audio_source.is_none()
                    || (t.kind == Kind::Audio && t.direction == Direction::Publish))
        });
    if !ok {
        return Err(Error::InvalidOffer);
    }
    // A browser sends with any codec the answer allows on an m-line, so a
    // session that publishes video negotiates only that video codec.
    let published: HashSet<Codec> = tracks
        .iter()
        .filter(|t| t.direction == Direction::Publish && t.kind == Kind::Video)
        .map(TrackMap::selected_codec)
        .collect();
    if published.len() > 1
        || published.iter().any(|codec| {
            tracks
                .iter()
                .any(|t| t.kind == Kind::Video && t.selected_codec() != *codec)
        })
    {
        return Err(Error::UnsupportedCodec);
    }
    let sections = sdp_sections(&offer.sdp).ok_or(Error::InvalidOffer)?;
    let matches = sections.len() == tracks.len()
        && sections.iter().all(|(mid, kind, direction)| {
            tracks
                .iter()
                .any(|t| &t.mid == mid && t.kind == *kind && t.direction == *direction)
        });
    if matches {
        Ok(())
    } else {
        Err(Error::InvalidOffer)
    }
}

/// The (mid, kind, browser direction) of every m-line, or None when any
/// m-line is not a unidirectional audio or video section with a mid.
fn sdp_sections(sdp: &str) -> Option<Vec<(String, Kind, Direction)>> {
    let mut sections: Vec<(Option<String>, Kind, Option<Direction>)> = Vec::new();
    for line in sdp.lines().map(|l| l.trim_end_matches('\r')) {
        if let Some(media) = line.strip_prefix("m=") {
            let kind = match media.split(' ').next() {
                Some("audio") => Kind::Audio,
                Some("video") => Kind::Video,
                _ => return None,
            };
            sections.push((None, kind, None));
        } else if let Some(section) = sections.last_mut() {
            if let Some(mid) = line.strip_prefix("a=mid:") {
                section.0.get_or_insert_with(|| mid.to_owned());
            } else if line == "a=sendonly" {
                section.2 = Some(Direction::Publish);
            } else if line == "a=recvonly" {
                section.2 = Some(Direction::Watch);
            } else if line == "a=sendrecv" || line == "a=inactive" {
                return None;
            }
        }
    }
    sections
        .into_iter()
        .map(|(mid, kind, direction)| Some((mid?, kind, direction?)))
        .collect()
}

enum Route {
    Publish {
        kind: Kind,
        codec: Codec,
        tx: mpsc::Sender<Bytes>,
        track: u8,
        /// Next native frame sequence for video.
        sequence: u8,
    },
    Watch {
        track: u8,
    },
}

struct Outgoing {
    mid: Mid,
    pt: Pt,
    order: Order,
    codec: media::Codec,
    last_request: Option<Instant>,
}

/// What to do with one native unit for one browser viewer.
#[derive(Debug, PartialEq, Eq)]
enum Admit {
    /// Write it at this extended, strictly increasing RTP time.
    Send(u64),
    /// Drop it; `true` when the viewer needs a fresh key frame to continue.
    Drop(bool),
}

/// Per-viewer ordering state of one watched track.
#[derive(Debug)]
struct Order {
    kind: Kind,
    /// Last extended RTP time, so 32-bit wraparound keeps media time monotonic.
    last: Option<u64>,
    /// Next expected video frame sequence.
    expected: Option<u8>,
    /// Video waits for a key frame at the start and after any gap: deltas
    /// without their references cannot be decoded.
    started: bool,
}

impl Order {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            last: None,
            expected: None,
            started: kind == Kind::Audio,
        }
    }

    fn admit(&mut self, keyframe: bool, sequence: u8, rtp_time: u32) -> Admit {
        let video = self.kind == Kind::Video;
        if video {
            if keyframe
                && self
                    .last
                    .is_some_and(|last| rtp_time.wrapping_sub(last as u32) as i32 <= 0)
            {
                return Admit::Drop(false);
            }
            if let Some(expected) = self.expected {
                if !keyframe && (sequence.wrapping_sub(expected) as i8) < 0 {
                    // Older than a frame already handled: reordered or duplicate.
                    return Admit::Drop(false);
                }
                if sequence != expected {
                    // Frames were lost upstream or in a full queue.
                    self.started = false;
                }
            }
            self.expected = Some(sequence.wrapping_add(1));
            if !self.started && !keyframe {
                return Admit::Drop(true);
            }
        }
        let time = match self.last {
            None => u64::from(rtp_time) + (1 << 32),
            Some(last) => {
                let delta = rtp_time.wrapping_sub(last as u32) as i32;
                if delta <= 0 {
                    // Never move the RTP clock backwards. A skipped video
                    // frame breaks prediction until the next key frame.
                    if video {
                        self.started = false;
                    }
                    return Admit::Drop(video);
                }
                last + delta as u64
            }
        };
        self.last = Some(time);
        self.started = true;
        Admit::Send(time)
    }
}

struct Session {
    id: u64,
    rtc: Rtc,
    routes: HashMap<Mid, Route>,
    outgoing: HashMap<u8, Outgoing>,
    watch_control: Option<mpsc::Sender<u8>>,
    connections: Vec<Connection>,
    tasks: Vec<AbortHandle>,
    created: Instant,
    last_input: Instant,
    next: Instant,
    connected: bool,
    dead: bool,
    /// Present when the session publishes video that negotiated goog-remb.
    cap: Option<RateCap>,
    /// Coalesce upstream PLI requests sent to a browser publisher per mid.
    last_publish_pli: HashMap<Mid, Instant>,
    pending_repair: Vec<Mid>,
    send_blocked: u64,
    send_errors: u64,
    last_send_warning: Option<Instant>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.rtc.disconnect();
        for conn in &self.connections {
            conn.close(0u8.into(), b"browser session ended");
        }
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Session {
    fn new(id: u64, permit: OwnedSemaphorePermit, tracks: &[TrackMap]) -> Self {
        let now = Instant::now();
        let video = |codec| {
            tracks
                .iter()
                .any(|t| t.kind == Kind::Video && t.selected_codec() == codec)
        };
        let mut config = str0m::RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_ice_lite(true)
            .set_reordering_size_video(512)
            .set_reordering_size_audio(32)
            .set_send_buffer_video(2048)
            .set_send_buffer_audio(128)
            .clear_codecs()
            .enable_opus(true, false)
            .enable_vp8(video(Codec::Vp8))
            .enable_vp9(video(Codec::Vp9))
            .enable_h265(video(Codec::H265))
            .enable_av1(video(Codec::Av1));
        if video(Codec::H264) {
            for (pt, rtx, mode, profile) in [
                (114, 115, true, 0x640034),
                (37, 38, false, 0x640034),
                (123, 119, true, 0x4d0034),
                (35, 36, false, 0x4d0034),
                (108, 109, true, 0x42e034),
                (124, 120, false, 0x42e034),
                (127, 121, true, 0x420034),
                (125, 107, false, 0x420034),
            ] {
                config
                    .codec_config()
                    .add_h264(pt.into(), Some(rtx.into()), mode, profile);
            }
        }
        let rtc = config.build(now);
        Self {
            id,
            rtc,
            routes: HashMap::new(),
            outgoing: HashMap::new(),
            watch_control: None,
            connections: Vec::new(),
            tasks: Vec::new(),
            created: now,
            last_input: now,
            next: now,
            connected: false,
            dead: false,
            cap: None,
            last_publish_pli: HashMap::new(),
            pending_repair: Vec::new(),
            send_blocked: 0,
            send_errors: 0,
            last_send_warning: None,
            _permit: permit,
        }
    }

    fn negotiate(
        &mut self,
        public: SocketAddr,
        offer: SdpOffer,
        tracks: &[TrackMap],
        video_target_kbps: Option<u32>,
    ) -> std::result::Result<String, Error> {
        let candidate = Candidate::host(public, "udp").map_err(|_| Error::UpstreamUnavailable)?;
        self.rtc.add_local_candidate(candidate);
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|_| Error::InvalidOffer)?;
        for entry in tracks {
            let mid = Mid::from(entry.mid.as_str());
            let media = self.rtc.media(mid).ok_or(Error::InvalidOffer)?;
            let (kind, flow) = (media.kind(), media.direction());
            let expected_kind = match entry.kind {
                Kind::Audio => MediaKind::Audio,
                Kind::Video => MediaKind::Video,
            };
            let expected_flow = match entry.direction {
                Direction::Publish => Flow::RecvOnly,
                Direction::Watch => Flow::SendOnly,
            };
            if kind != expected_kind || flow != expected_flow {
                return Err(Error::InvalidOffer);
            }
            let wire = entry.selected_codec();
            let codec = match wire {
                Codec::Opus => SdpCodec::Opus,
                Codec::Vp8 => SdpCodec::Vp8,
                Codec::Av1 => SdpCodec::Av1,
                Codec::H264 => SdpCodec::H264,
                Codec::H265 => SdpCodec::H265,
                Codec::Vp9 => SdpCodec::Vp9,
            };
            let pt = self
                .rtc
                .writer(mid)
                .and_then(|w| {
                    w.payload_params()
                        .find(|p| p.spec().codec == codec)
                        .map(|p| p.pt())
                })
                .ok_or(Error::UnsupportedCodec)?;
            if entry.direction == Direction::Publish && entry.kind == Kind::Video {
                let remb = self
                    .rtc
                    .writer(mid)
                    .is_some_and(|w| w.payload_params().any(|p| p.pt() == pt && p.fb_remb()));
                let cap = self.cap.get_or_insert_with(RateCap::default);
                cap.mids.push(mid);
                if remb && cap.feedback_mid.is_none() {
                    cap.feedback_mid = Some(mid);
                }
            }
            if entry.direction == Direction::Watch {
                let order = Order::new(entry.kind);
                self.outgoing.insert(
                    entry.track,
                    Outgoing {
                        mid,
                        pt,
                        order,
                        codec: wire,
                        last_request: None,
                    },
                );
                self.routes.insert(mid, Route::Watch { track: entry.track });
            }
        }
        Ok(tune_sdp(&answer.to_sdp_string(), tracks, video_target_kbps))
    }

    fn start(
        &mut self,
        native: Native,
        tracks: &[TrackMap],
        commands: &mpsc::Sender<Command>,
        request_kbps: Option<u32>,
        startup_kbps: u32,
        host_budget_kbps: Option<u32>,
    ) {
        let id = self.id;
        if request_kbps.is_none() {
            self.cap = None;
        }
        if let (Some(cap), Some(request)) = (&mut self.cap, request_kbps) {
            cap.request = request;
            cap.startup = startup_kbps;
            cap.host_budget = host_budget_kbps;
            cap.audio = AUDIO_ALLOWANCE_KBPS
                * tracks
                    .iter()
                    .filter(|t| t.direction == Direction::Publish && t.kind == Kind::Audio)
                    .count() as u32;
            cap.mids.sort();
        }
        let now = Instant::now();
        // Connection limits count from the moment the browser has its answer.
        self.created = now;
        self.last_input = now;
        self.connections = native.connections();
        for (index, conn) in native.publish {
            let entry = &tracks[index];
            let mid = Mid::from(entry.mid.as_str());
            let (tx, rx) = mpsc::channel(PUBLISH_QUEUE);
            let route = Route::Publish {
                kind: entry.kind,
                codec: entry.selected_codec(),
                tx,
                track: entry.track,
                sequence: 0,
            };
            self.routes.insert(mid, route);
            let commands = commands.clone();
            let task = match entry.kind {
                Kind::Audio => tokio::spawn(publish_audio(conn, rx, id, commands)),
                Kind::Video => {
                    let keyframes =
                        tokio::spawn(native_keyframes(conn.clone(), id, mid, commands.clone()));
                    self.tasks.push(keyframes.abort_handle());
                    if let Some(cap) = self.cap.as_ref().filter(|cap| cap.mids.contains(&mid)) {
                        let targets = tokio::spawn(native_targets(
                            conn.clone(),
                            cap.request,
                            id,
                            mid,
                            commands.clone(),
                        ));
                        self.tasks.push(targets.abort_handle());
                    }
                    tokio::spawn(publish_video(conn, rx, id, commands))
                }
            };
            self.tasks.push(task.abort_handle());
        }
        if let Some(conn) = native.watch {
            let (tx, rx) = mpsc::channel(KEYFRAME_REQUESTS);
            self.watch_control = Some(tx);
            let allowed: HashMap<u8, Kind> = self
                .outgoing
                .iter()
                .map(|(track, out)| (*track, out.order.kind))
                .collect();
            let task = tokio::spawn(watch(conn, rx, allowed, id, commands.clone()));
            self.tasks.push(task.abort_handle());
        }
    }

    /// Drive timers and drain output. Returns false when the session must end.
    fn pump(&mut self, socket: &UdpSocket, config: &RtcConfig) -> bool {
        let now = Instant::now();
        if self.dead
            || (!self.connected && now - self.created > config.connect_timeout)
            || now - self.last_input > config.idle_timeout
            || self.connections.iter().any(|c| c.close_reason().is_some())
        {
            return false;
        }
        if self.next <= now {
            if self.rtc.handle_input(Input::Timeout(now)).is_err() {
                return false;
            }
            self.drain(socket);
            if self.dead || !self.rtc.is_alive() {
                return false;
            }
        }
        if self.connected {
            self.apply_cap(now);
        }
        if self.connected {
            // Repeat unanswered requests: one lost request must not freeze a track.
            let stalled: Vec<u8> = self
                .outgoing
                .iter()
                .filter(|(_, out)| {
                    !out.order.started
                        && out.last_request.is_none_or(|at| now - at >= KEYFRAME_RETRY)
                })
                .map(|(track, _)| *track)
                .collect();
            for track in stalled {
                self.want_keyframe(track);
            }
        }
        self.drain(socket);
        !self.dead && self.rtc.is_alive()
    }

    /// Tell the browser promptly: RTCP BYE and DTLS close_notify.
    fn finish(&mut self, socket: &UdpSocket) {
        if self.rtc.is_alive() && self.rtc.close().is_ok() {
            self.drain(socket);
        }
    }

    fn drain(&mut self, socket: &UdpSocket) {
        loop {
            match self.rtc.poll_output() {
                Err(_) => {
                    self.dead = true;
                    break;
                }
                Ok(Output::Timeout(at)) => {
                    self.next = at;
                    if let Some(mid) = self.pending_repair.pop() {
                        self.request_keyframe(mid);
                        continue;
                    }
                    break;
                }
                Ok(Output::Transmit(t)) => {
                    // Drop on a full socket buffer, as the network would.
                    if let Err(error) = socket.try_send_to(&t.contents, t.destination) {
                        if error.kind() == std::io::ErrorKind::WouldBlock {
                            self.send_blocked += 1;
                        } else {
                            self.send_errors += 1;
                        }
                        let now = Instant::now();
                        if self
                            .last_send_warning
                            .is_none_or(|at| now - at >= Duration::from_secs(5))
                        {
                            eprintln!(
                                "RTC session {} UDP send failed ({error}), blocked={}, other={}",
                                self.id, self.send_blocked, self.send_errors
                            );
                            self.last_send_warning = Some(now);
                        }
                    }
                }
                Ok(Output::Event(event)) => self.event(event),
            }
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.connected = true;
                // Pictures sent before DTLS completed were dropped.
                let video: Vec<u8> = self
                    .outgoing
                    .iter()
                    .filter(|(_, out)| out.order.kind == Kind::Video)
                    .map(|(track, _)| *track)
                    .collect();
                for track in video {
                    self.want_keyframe(track);
                }
            }
            // The browser closed the peer connection (DTLS close_notify).
            Event::Closed => self.dead = true,
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => self.dead = true,
            Event::MediaData(data) => {
                let Some(Route::Publish {
                    kind,
                    codec,
                    tx,
                    track,
                    sequence,
                }) = self.routes.get_mut(&data.mid)
                else {
                    return;
                };
                let received = match data.params.spec().codec {
                    SdpCodec::Opus => Codec::Opus,
                    SdpCodec::Vp8 => Codec::Vp8,
                    SdpCodec::Av1 => Codec::Av1,
                    SdpCodec::H264 => Codec::H264,
                    SdpCodec::H265 => Codec::H265,
                    SdpCodec::Vp9 => Codec::Vp9,
                    _ => return,
                };
                if received != *codec {
                    return;
                }
                let rtp_time = data.time.numer() as u32;
                let mut repair = false;
                let encoded = match kind {
                    Kind::Audio => media::encode_audio(*track, rtp_time, &data.data),
                    Kind::Video => {
                        if !data.contiguous {
                            // Packets were lost before this frame: skip a
                            // sequence number so native viewers resynchronise.
                            *sequence = sequence.wrapping_add(1);
                            repair = true;
                        }
                        let keyframe = data.is_keyframe();
                        let frame = *sequence;
                        *sequence = sequence.wrapping_add(1);
                        media::encode_video_codec(*codec, *track, frame, rtp_time, keyframe, &data.data)
                    }
                };
                // Late media is worthless: drop rather than queue without bound.
                // A dropped frame leaves a sequence gap that viewers detect.
                if !encoded.is_ok_and(|unit| tx.try_send(unit).is_ok()) && *kind == Kind::Video {
                    repair = true;
                }
                if repair && !self.pending_repair.contains(&data.mid) {
                    self.pending_repair.push(data.mid);
                }
            }
            Event::KeyframeRequest(request) => {
                if let Some(Route::Watch { track }) = self.routes.get(&request.mid) {
                    let track = *track;
                    // The browser lost a picture: it needs a key frame even if
                    // this gateway forwarded everything in order.
                    self.want_keyframe(track);
                }
            }
            _ => {}
        }
    }

    /// Ask the native publisher of `track` for a key frame, coalesced.
    fn want_keyframe(&mut self, track: u8) {
        let (Some(out), Some(control)) = (self.outgoing.get_mut(&track), &self.watch_control)
        else {
            return;
        };
        let now = Instant::now();
        if out
            .last_request
            .is_none_or(|at| now - at >= KEYFRAME_COALESCE)
        {
            out.last_request = Some(now);
            let _ = control.try_send(track);
        }
    }

    /// Record the host's rate for one published video track.
    fn set_target(&mut self, mid: Mid, kbps: u32) {
        if let Some(cap) = &mut self.cap {
            cap.targets.insert(mid, kbps);
            self.apply_cap(Instant::now());
        }
    }

    /// Send the browser the connection-wide REMB the host allocation implies.
    fn apply_cap(&mut self, now: Instant) {
        let Some(cap) = &self.cap else { return };
        let Some(kbps) = cap.decide(now) else { return };
        // A browser applies REMB to its whole send rate, whichever SSRC it
        // names, so one report on the first video stream carries the total.
        let Some(mid) = cap.feedback_mid else { return };
        let mut api = self.rtc.direct_api();
        // The receive stream exists once the browser's SSRC is known.
        if let Some(stream) = api.stream_rx_by_mid(mid, None) {
            stream.request_remb(Bitrate::kbps(u64::from(kbps)));
            if let Some(cap) = &mut self.cap {
                cap.sent = Some((kbps, now));
            }
        }
    }

    /// Ask the browser publishing `mid` for a key frame, coalesced to avoid PLI storms.
    fn request_keyframe(&mut self, mid: Mid) {
        let now = Instant::now();
        if self
            .last_publish_pli
            .get(&mid)
            .is_some_and(|at| now - *at < KEYFRAME_COALESCE)
        {
            return;
        }
        if let Some(mut writer) = self.rtc.writer(mid) {
            self.last_publish_pli.insert(mid, now);
            let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
        }
    }

    /// Forward one native unit. Units the gateway dropped earlier show up as
    /// a sequence gap, which `Order` turns into a key frame wait.
    fn send(&mut self, unit: media::Media) {
        if !self.connected {
            return;
        }
        let Some(out) = self.outgoing.get_mut(&unit.track) else {
            return;
        };
        if out.order.kind != unit.kind || out.codec != unit.codec {
            return;
        }
        let time = match out.order.admit(unit.keyframe, unit.sequence, unit.rtp_time) {
            Admit::Send(time) => time,
            Admit::Drop(want) => {
                if want {
                    self.want_keyframe(unit.track);
                }
                return;
            }
        };
        let frequency = match unit.kind {
            Kind::Audio => Frequency::FORTY_EIGHT_KHZ,
            Kind::Video => Frequency::NINETY_KHZ,
        };
        let (mid, pt) = (out.mid, out.pt);
        if let Some(writer) = self.rtc.writer(mid) {
            let time = MediaTime::new(time, frequency);
            let _ = writer.write(pt, Instant::now(), time, &unit.payload[..]);
        }
    }
}

async fn drive(socket: UdpSocket, config: RtcConfig, mut commands: mpsc::Receiver<Command>) {
    let mut sessions: HashMap<u64, Session> = HashMap::new();
    let mut peer_index: HashMap<SocketAddr, u64> = HashMap::new();
    let mut buffer = vec![0u8; UDP_BUFFER];
    let mut next_housekeeping = Instant::now() + HOUSEKEEPING;

    let remove =
        |id, sessions: &mut HashMap<u64, Session>, peers: &mut HashMap<SocketAddr, u64>| {
            if let Some(mut session) = sessions.remove(&id) {
                session.finish(&socket);
                peers.retain(|_, owner| *owner != id);
            }
        };
    let drain = |id, sessions: &mut HashMap<u64, Session>, peers: &mut HashMap<SocketAddr, u64>| {
        if let Some(session) = sessions.get_mut(&id) {
            session.drain(&socket);
            if session.dead || !session.rtc.is_alive() {
                remove(id, sessions, peers);
            }
        }
    };
    let handle_datagram = |buf: &[u8],
                           source,
                           sessions: &mut HashMap<u64, Session>,
                           peers: &mut HashMap<SocketAddr, u64>| {
        let now = Instant::now();
        let Ok(contents) = buf.try_into() else { return };
        let input = Input::Receive(
            now,
            Receive {
                proto: Protocol::Udp,
                source,
                destination: config.public,
                contents,
            },
        );
        let owner = peers
            .get(&source)
            .copied()
            .filter(|id| sessions.get(id).is_some_and(|s| s.rtc.accepts(&input)))
            .or_else(|| {
                sessions
                    .iter()
                    .find(|(_, s)| s.rtc.accepts(&input))
                    .map(|(&id, _)| id)
            });
        if let Some(id) = owner {
            let session = sessions.get_mut(&id).unwrap();
            peers.insert(source, id);
            session.last_input = now;
            if session.rtc.handle_input(input).is_err() {
                remove(id, sessions, peers);
            } else {
                drain(id, sessions, peers);
            }
        }
    };
    let handle_command =
        |cmd, sessions: &mut HashMap<u64, Session>, peers: &mut HashMap<SocketAddr, u64>| {
            let id = match cmd {
                Command::Add(session) => {
                    let id = session.id;
                    sessions.insert(id, *session);
                    id
                }
                Command::Media { id, media } => {
                    if let Some(s) = sessions.get_mut(&id) {
                        s.send(media);
                    }
                    id
                }
                Command::Target { id, mid, kbps } => {
                    if let Some(s) = sessions.get_mut(&id) {
                        s.set_target(mid, kbps);
                    }
                    id
                }
                Command::Keyframe { id, mid } => {
                    if let Some(s) = sessions.get_mut(&id) {
                        s.request_keyframe(mid);
                    }
                    id
                }
                Command::Close { id } => return remove(id, sessions, peers),
            };
            drain(id, sessions, peers);
        };

    loop {
        let now = Instant::now();
        let full_sweep = now >= next_housekeeping;
        if full_sweep {
            next_housekeeping = now + HOUSEKEEPING;
        }
        sessions.retain(|id, session| {
            if (full_sweep || session.next <= now) && !session.pump(&socket, &config) {
                session.finish(&socket);
                peer_index.retain(|_, owner| owner != id);
                return false;
            }
            true
        });

        let now = Instant::now();
        let wake = sessions
            .values()
            .map(|s| s.next)
            .min()
            .unwrap_or(next_housekeeping)
            .min(next_housekeeping)
            .max(now);
        enum Step {
            Datagram(usize, SocketAddr),
            Command(Command),
            Timer,
            Stop,
        }
        let step = tokio::select! {
            received = socket.recv_from(&mut buffer) => match received {
                Ok((n, source)) => Step::Datagram(n, source),
                // Windows reports ICMP port unreachable as a receive error.
                Err(_) => Step::Timer,
            },
            command = commands.recv() => command.map_or(Step::Stop, Step::Command),
            _ = tokio::time::sleep_until(wake.into()) => Step::Timer,
        };
        match step {
            Step::Stop => break,
            Step::Timer => {}
            Step::Datagram(n, source) => {
                handle_datagram(&buffer[..n], source, &mut sessions, &mut peer_index);
                for _ in 1..BATCH_LIMIT {
                    match socket.try_recv_from(&mut buffer) {
                        Ok((n, src)) => {
                            handle_datagram(&buffer[..n], src, &mut sessions, &mut peer_index)
                        }
                        Err(_) => break,
                    }
                }
            }
            Step::Command(cmd) => {
                handle_command(cmd, &mut sessions, &mut peer_index);
                for _ in 1..BATCH_LIMIT {
                    match commands.try_recv() {
                        Ok(c) => handle_command(c, &mut sessions, &mut peer_index),
                        Err(_) => break,
                    }
                }
            }
        }
    }
}

async fn closed(commands: &mpsc::Sender<Command>, id: u64) {
    let _ = commands.send(Command::Close { id }).await;
}

async fn publish_audio(
    conn: Connection,
    mut rx: mpsc::Receiver<Bytes>,
    id: u64,
    commands: mpsc::Sender<Command>,
) {
    loop {
        tokio::select! {
            packet = rx.recv() => match packet {
                Some(packet) => { let _ = conn.send_datagram(packet); }
                None => break,
            },
            _ = conn.closed() => break,
        }
    }
    closed(&commands, id).await;
}

async fn publish_video(
    conn: Connection,
    mut rx: mpsc::Receiver<Bytes>,
    id: u64,
    commands: mpsc::Sender<Command>,
) {
    let mut sends = JoinSet::new();
    loop {
        tokio::select! {
            unit = rx.recv() => match unit {
                Some(unit) if sends.len() < VIDEO_IN_FLIGHT => {
                    let conn = conn.clone();
                    sends.spawn(async move {
                        frame::send_video(&conn, unit, tokio::time::Instant::now() + FRAME_DEADLINE).await
                    });
                }
                Some(_) => {}
                None => break,
            },
            Some(_) = sends.join_next(), if !sends.is_empty() => {}
            _ = conn.closed() => break,
        }
    }
    closed(&commands, id).await;
}

/// Poll the host's effective rate for a browser video track. Membership
/// changes are not pushed to publishers, so this is how joins and leaves
/// reach the browser's encoder.
async fn native_targets(
    conn: Connection,
    request_kbps: u32,
    id: u64,
    mid: Mid,
    commands: mpsc::Sender<Command>,
) {
    while let Ok(kbps) = control::video_target(&conn, request_kbps).await {
        let _ = commands.try_send(Command::Target { id, mid, kbps });
        tokio::time::sleep(TARGET_POLL).await;
    }
}

/// The connection-wide rate cap for a browser's published video.
#[derive(Debug, Default)]
struct RateCap {
    /// Account for every published video track, including those without RTCP REMB.
    mids: Vec<Mid>,
    feedback_mid: Option<Mid>,
    /// Requested kbps per video track.
    request: u32,
    /// Startup kbps per unwatched video track.
    startup: u32,
    host_budget: Option<u32>,
    /// Allowance for the session's published audio.
    audio: u32,
    /// The host's effective kbps per video mid.
    targets: HashMap<Mid, u32>,
    /// The last REMB sent and when.
    sent: Option<(u32, Instant)>,
}

impl RateCap {
    /// Refresh the session-wide ceiling when every published video track has a grant.
    fn decide(&self, now: Instant) -> Option<u32> {
        if self.targets.len() != self.mids.len() || self.mids.is_empty() {
            return None;
        }
        let mut granted = 0u32;
        let mut startup = 0u32;
        for &kbps in self.targets.values() {
            if kbps == 0 {
                startup = startup.saturating_add(self.startup);
            } else {
                granted = granted.saturating_add(kbps);
            }
        }
        let room = self.host_budget.unwrap_or(u32::MAX).saturating_sub(granted);
        let total = granted
            .saturating_add(startup.min(room))
            .saturating_add(self.audio);
        match self.sent {
            Some((last, at)) if last == total && now - at < REMB_REFRESH => None,
            _ => Some(total),
        }
    }
}

/// Forward the relay's requests for a fresh picture to the browser as PLI.
async fn native_keyframes(conn: Connection, id: u64, mid: Mid, commands: mpsc::Sender<Command>) {
    while control::next_keyframe(&conn).await.is_ok() {
        let _ = commands.try_send(Command::Keyframe { id, mid });
    }
}

/// Restores native frame order per track. Each frame has its own stream, so
/// a large key frame can finish after the small delta behind it.
#[derive(Default)]
struct Reorder {
    next: Option<u8>,
    last_rtp: Option<u32>,
    held: Vec<(Instant, media::Media)>,
}

impl Reorder {
    fn push(&mut self, unit: media::Media, now: Instant) -> Vec<media::Media> {
        if unit.keyframe
            && self
                .last_rtp
                .is_some_and(|last| unit.rtp_time.wrapping_sub(last) as i32 <= 0)
        {
            return Vec::new();
        }
        if self.next.is_none() && !unit.keyframe {
            // A small delta can overtake its first independent frame. Keep
            // nearby deltas available without committing to their sequence.
            if !self.held.iter().any(|(_, h)| h.sequence == unit.sequence) {
                if self.held.len() == REORDER_HELD {
                    self.held.remove(0);
                }
                self.held.push((now, unit));
            }
            return Vec::new();
        }
        let ahead = self.next.map(|next| unit.sequence.wrapping_sub(next) as i8);
        if unit.keyframe && ahead.is_none_or(|distance| distance < 0) {
            // A fresh RTP timestamp disambiguates a gap of over 127 frames.
            self.held.retain(|(_, h)| {
                h.rtp_time.wrapping_sub(unit.rtp_time) as i32 > 0
                    && h.sequence.wrapping_sub(unit.sequence) as i8 > 0
            });
            self.next = Some(unit.sequence);
        } else if ahead.is_some_and(|distance| distance < 0) {
            return Vec::new();
        }
        if self.held.iter().any(|(_, h)| h.sequence == unit.sequence) {
            return Vec::new();
        }
        self.held.push((now, unit));
        if self.held.len() > REORDER_HELD {
            self.skip();
        }
        self.release()
    }

    /// Give up on a missing frame once a later one waited long enough; the
    /// sequence gap then makes viewers wait for a key frame.
    fn expire(&mut self, now: Instant) -> Vec<media::Media> {
        if self.next.is_none() {
            self.held.retain(|(at, _)| now - *at < REORDER_WAIT);
            return Vec::new();
        }
        if self.held.iter().any(|(at, _)| now - *at >= REORDER_WAIT) {
            self.skip();
        }
        self.release()
    }

    fn deadline(&self) -> Option<Instant> {
        self.held.iter().map(|(at, _)| *at + REORDER_WAIT).min()
    }

    fn skip(&mut self) {
        let next = self.next.unwrap_or(0);
        self.next = self
            .held
            .iter()
            .map(|(_, unit)| unit.sequence)
            .min_by_key(|sequence| sequence.wrapping_sub(next));
    }

    fn release(&mut self) -> Vec<media::Media> {
        let mut out = Vec::new();
        while let Some(next) = self.next
            && let Some(index) = self.held.iter().position(|(_, u)| u.sequence == next)
        {
            let unit = self.held.swap_remove(index).1;
            self.last_rtp = Some(unit.rtp_time);
            out.push(unit);
            self.next = Some(next.wrapping_add(1));
        }
        out
    }
}

async fn watch(
    conn: Connection,
    mut keyframes: mpsc::Receiver<u8>,
    allowed: HashMap<u8, Kind>,
    id: u64,
    commands: mpsc::Sender<Command>,
) {
    let accept = |raw: Bytes, kind: Kind| {
        media::decode(raw)
            .ok()
            .filter(|m| m.kind == kind && allowed.get(&m.track) == Some(&kind))
    };
    let mut reads = JoinSet::new();
    let mut requests = JoinSet::new();
    let mut order: HashMap<u8, Reorder> = HashMap::new();
    loop {
        let deadline = order.values().filter_map(Reorder::deadline).min();
        tokio::select! {
            datagram = conn.read_datagram() => match datagram {
                Ok(raw) => if let Some(media) = accept(raw, Kind::Audio) {
                    let _ = commands.try_send(Command::Media { id, media });
                },
                Err(_) => break,
            },
            stream = conn.accept_uni(), if reads.len() < WATCH_READS => match stream {
                Ok(mut stream) => {
                    reads.spawn(async move { timeout(FRAME_READ, stream.read_to_end(frame::MAX_FRAME)).await });
                }
                Err(_) => break,
            },
            Some(read) = reads.join_next(), if !reads.is_empty() => {
                if let Ok(Ok(Ok(raw))) = read
                    && let Some(media) = accept(Bytes::from(raw), Kind::Video)
                {
                    let track = order.entry(media.track).or_default();
                    for media in track.push(media, Instant::now()) {
                        let _ = commands.try_send(Command::Media { id, media });
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now).into()), if deadline.is_some() => {
                let now = Instant::now();
                for track in order.values_mut() {
                    for media in track.expire(now) {
                        let _ = commands.try_send(Command::Media { id, media });
                    }
                }
            }
            Some(track) = keyframes.recv() => {
                if requests.len() < KEYFRAME_REQUESTS {
                    let conn = conn.clone();
                    requests.spawn(async move { let _ = control::request_keyframe(&conn, track).await; });
                }
            }
            Some(_) = requests.join_next(), if !requests.is_empty() => {}
        }
    }
    closed(&commands, id).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtp_time_extends_across_wraparound_and_never_goes_back() {
        let mut audio = Order::new(Kind::Audio);
        let near_wrap = u32::MAX - 959;
        let Admit::Send(first) = audio.admit(false, 0, near_wrap) else {
            panic!()
        };
        let Admit::Send(second) = audio.admit(false, 0, near_wrap.wrapping_add(960)) else {
            panic!()
        };
        let Admit::Send(third) = audio.admit(false, 0, near_wrap.wrapping_add(1920)) else {
            panic!()
        };
        assert_eq!((second - first, third - second), (960, 960));
        // A late packet or a repeated time is dropped, never written backwards.
        assert_eq!(
            audio.admit(false, 0, near_wrap.wrapping_add(960)),
            Admit::Drop(false)
        );
        assert_eq!(
            audio.admit(false, 0, near_wrap.wrapping_add(1920)),
            Admit::Drop(false)
        );
        let Admit::Send(fourth) = audio.admit(false, 0, near_wrap.wrapping_add(2880)) else {
            panic!()
        };
        assert_eq!(fourth - third, 960);
    }

    #[test]
    fn video_waits_for_key_frames_and_drops_reordered_frames() {
        let mut video = Order::new(Kind::Video);
        // A fresh viewer skips deltas until a key frame.
        assert_eq!(video.admit(false, 10, 1000), Admit::Drop(true));
        assert!(matches!(video.admit(true, 11, 4000), Admit::Send(_)));
        assert!(matches!(video.admit(false, 12, 7000), Admit::Send(_)));
        // Frame 14 overtook frame 13: 14 is sent only after a key frame, and
        // the late 13 is never written behind it.
        assert_eq!(video.admit(false, 14, 13000), Admit::Drop(true));
        assert_eq!(video.admit(false, 13, 10000), Admit::Drop(false));
        assert_eq!(video.admit(false, 15, 16000), Admit::Drop(true));
        assert!(matches!(video.admit(true, 16, 19000), Admit::Send(_)));
        // Sequence wraps modulo 256.
        let mut video = Order::new(Kind::Video);
        assert!(matches!(video.admit(true, 255, 0), Admit::Send(_)));
        assert!(matches!(video.admit(false, 0, 3000), Admit::Send(_)));
        // A frame whose time does not advance breaks the chain.
        assert_eq!(video.admit(false, 1, 3000), Admit::Drop(true));
        assert_eq!(video.admit(false, 2, 6000), Admit::Drop(true));
    }

    fn frame(sequence: u8) -> media::Media {
        media::Media {
            track: 3,
            kind: Kind::Video,
            codec: Codec::Vp8,
            keyframe: false,
            sequence,
            rtp_time: u32::from(sequence) * 3000,
            payload: Bytes::from_static(&[1]),
        }
    }

    fn sequences(units: Vec<media::Media>) -> Vec<u8> {
        units.into_iter().map(|u| u.sequence).collect()
    }

    #[test]
    fn a_late_first_keyframe_and_a_fresh_keyframe_after_sequence_wrap_can_start_playback() {
        let now = Instant::now();
        let mut reorder = Reorder::default();
        let mut viewer = Order::new(Kind::Video);
        let mut key = frame(30);
        key.keyframe = true;
        assert!(reorder.push(frame(31), now).is_empty());
        let ready = reorder.push(key.clone(), now);
        assert_eq!(
            ready.iter().map(|u| u.sequence).collect::<Vec<_>>(),
            [30, 31]
        );
        for u in ready {
            assert!(matches!(
                viewer.admit(u.keyframe, u.sequence, u.rtp_time),
                Admit::Send(_)
            ));
        }
        let mut recovery = frame(200);
        recovery.keyframe = true;
        assert_eq!(sequences(reorder.push(recovery.clone(), now)), [200]);
        assert!(matches!(
            viewer.admit(true, recovery.sequence, recovery.rtp_time),
            Admit::Send(_)
        ));
        assert!(reorder.push(key.clone(), now).is_empty());
        assert_eq!(
            viewer.admit(true, key.sequence, key.rtp_time),
            Admit::Drop(false)
        );
    }

    #[test]
    fn reorder_restores_frame_order_and_bounds_waiting() {
        let start = Instant::now();
        let mut order = Reorder::default();
        let mut first = frame(254);
        first.keyframe = true;
        assert_eq!(sequences(order.push(first, start)), [254]);
        // 0 overtakes 255 (a large key frame): held, then both in order.
        assert!(order.push(frame(0), start).is_empty());
        assert_eq!(order.deadline(), Some(start + REORDER_WAIT));
        assert_eq!(sequences(order.push(frame(255), start)), [255, 0]);
        // Duplicates and late frames are dropped.
        assert!(order.push(frame(255), start).is_empty());
        // A lost frame stops holding back later ones after REORDER_WAIT.
        assert!(order.push(frame(2), start).is_empty());
        assert!(order.push(frame(3), start).is_empty());
        assert!(order.expire(start + REORDER_WAIT / 2).is_empty());
        assert_eq!(sequences(order.expire(start + REORDER_WAIT)), [2, 3]);
        assert!(order.push(frame(1), start).is_empty());
        // Holding is bounded.
        for sequence in 6..6 + REORDER_HELD as u8 {
            assert!(order.push(frame(sequence), start).is_empty());
        }
        assert_eq!(
            sequences(order.push(frame(14), start)),
            (6..=14).collect::<Vec<_>>()
        );
    }

    #[test]
    fn browser_plis_coalesce_per_track() {
        let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let mut session = Session::new(0, permit, &[]);
        let (control, mut requests) = mpsc::channel(4);
        session.watch_control = Some(control);
        for (mid, track) in [(Mid::from("a"), 1), (Mid::from("b"), 2)] {
            session.routes.insert(mid, Route::Watch { track });
            session.outgoing.insert(
                track,
                Outgoing {
                    mid,
                    pt: Pt::from(96),
                    order: Order::new(Kind::Video),
                    codec: Codec::Vp8,
                    last_request: None,
                },
            );
            let request = str0m::media::KeyframeRequest {
                mid,
                rid: None,
                kind: KeyframeRequestKind::Pli,
            };
            session.event(Event::KeyframeRequest(request));
            session.event(Event::KeyframeRequest(request));
            assert_eq!(requests.try_recv(), Ok(track));
            assert_eq!(requests.try_recv(), Err(mpsc::error::TryRecvError::Empty));
        }
    }

    #[test]
    fn rate_cap_follows_the_host_allocation() {
        let start = Instant::now();
        let (a, b) = (Mid::from("a"), Mid::from("b"));
        let mut cap = RateCap {
            mids: vec![a, b],
            request: 2_000,
            startup: 2_000,
            audio: 128,
            ..Default::default()
        };
        // Wait for both tracks. Even when the grant equals the entire budget,
        // tell a newly joined browser its limit.
        assert_eq!(cap.decide(start), None);
        cap.targets.insert(a, 2_000);
        cap.targets.insert(b, 2_000);
        assert_eq!(cap.decide(start), Some(4_128));
        // A budget split: the aggregate of both tracks plus audio.
        cap.targets.insert(b, 600);
        assert_eq!(cap.decide(start), Some(2_728));
        cap.sent = Some((2_728, start));
        assert_eq!(cap.decide(start + REMB_REFRESH / 2), None);
        assert_eq!(cap.decide(start + REMB_REFRESH), Some(2_728));
        // An unwatched track keeps its startup rate.
        cap.targets.insert(a, 0);
        assert_eq!(cap.decide(start + REMB_REFRESH), Some(2_728));
        // Update and periodically refresh the restored grant.
        cap.targets.insert(a, 2_000);
        cap.targets.insert(b, 2_000);
        assert_eq!(cap.decide(start), Some(4_128));
        cap.sent = Some((4_128, start));
        assert_eq!(cap.decide(start + REMB_REFRESH * 5), Some(4_128));
    }

    #[test]
    fn sdp_sections_require_unidirectional_media_with_mids() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=sendonly\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:1\r\na=recvonly\r\n";
        assert_eq!(
            sdp_sections(sdp),
            Some(vec![
                ("0".into(), Kind::Audio, Direction::Publish),
                ("1".into(), Kind::Video, Direction::Watch)
            ])
        );
        assert_eq!(sdp_sections(&sdp.replace("a=sendonly", "a=sendrecv")), None);
        assert_eq!(sdp_sections(&sdp.replace("a=mid:1\r\n", "")), None);
        assert_eq!(
            sdp_sections("v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n"),
            None
        );
    }

    #[test]
    fn h264_level_52_offer_negotiates_all_profiles_and_packetization_modes() {
        let mut config = str0m::RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs();
        for (i, profile) in [0x640034, 0x4d0034, 0x42e034, 0x420034]
            .into_iter()
            .enumerate()
        {
            for mode in [false, true] {
                let pt = 96 + i as u8 * 4 + u8::from(mode) * 2;
                config
                    .codec_config()
                    .add_h264(pt.into(), Some((pt + 1).into()), mode, profile);
            }
        }
        let mut browser = config.build(Instant::now());
        let addr = "127.0.0.1:9000".parse().unwrap();
        browser.add_local_candidate(Candidate::host(addr, "udp").unwrap());
        let mut api = browser.sdp_api();
        let mid = api.add_media(MediaKind::Video, Flow::SendOnly, None, None, None);
        let (offer, _) = api.apply().unwrap();
        let tracks = [TrackMap {
            mid: mid.to_string(),
            track: 1,
            generation: None,
            direction: Direction::Publish,
            kind: Kind::Video,
            codec: Some(Codec::H264),
            audio_source: None,
        }];
        let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let mut session = Session::new(1, permit, &tracks);
        let answer = session.negotiate(addr, offer, &tracks, None).unwrap();
        for profile in ["640034", "4d0034", "42e034", "420034"] {
            for mode in [0, 1] {
                assert!(
                    answer
                        .lines()
                        .any(|line| line.contains(&format!("profile-level-id={profile}"))
                            && line.contains(&format!("packetization-mode={mode}"))),
                    "{answer}"
                );
            }
        }
    }

    #[test]
    fn sdp_tuning_inserts_vp8_fmtp_before_candidates_in_the_last_section() {
        let tracks = [TrackMap {
            mid: "1".into(),
            track: 1,
            generation: None,
            direction: Direction::Publish,
            kind: Kind::Video,
            codec: Some(Codec::Vp8),
            audio_source: None,
        }];
        let lines = [
            "v=0",
            "m=audio 9 UDP/TLS/RTP/SAVPF 111",
            "a=mid:0",
            "a=rtpmap:111 opus/48000/2",
            "m=video 9 UDP/TLS/RTP/SAVPF 96",
            "a=mid:1",
            "a=rtpmap:96 VP8/90000",
            "a=candidate:1 1 UDP 1 127.0.0.1 9000 typ host",
            "a=end-of-candidates",
            "",
            "",
        ];
        for eol in ["\r\n", "\n"] {
            let tuned = tune_sdp(&lines.join(eol), &tracks, None);
            assert!(tuned.ends_with("\r\n"));
            let mut expected = lines[..9].to_vec();
            expected.insert(5, "b=AS:100000");
            expected.insert(8, "a=fmtp:96 x-google-start-bitrate=8000;x-google-min-bitrate=1500;x-google-max-bitrate=100000");
            expected.push("");
            assert_eq!(tuned, expected.join("\r\n"));
        }
    }

    #[test]
    fn sdp_tuning_sets_low_latency_voice_stereo_game_and_video_bitrate_hints() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=rtpmap:111 opus/48000/2\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:2\r\na=rtpmap:96 AV1/90000\r\na=fmtp:96 profile=0\r\n";
        let tracks = vec![
            TrackMap {
                mid: "0".into(),
                track: 1,
                generation: None,
                direction: Direction::Publish,
                kind: Kind::Audio,
                codec: Some(Codec::Opus),
                audio_source: Some(AudioSource::Microphone),
            },
            TrackMap {
                mid: "1".into(),
                track: 2,
                generation: None,
                direction: Direction::Publish,
                kind: Kind::Audio,
                codec: Some(Codec::Opus),
                audio_source: Some(AudioSource::Game { video_track: 3 }),
            },
            TrackMap {
                mid: "2".into(),
                track: 3,
                generation: None,
                direction: Direction::Publish,
                kind: Kind::Video,
                codec: Some(Codec::Av1),
                audio_source: None,
            },
        ];
        let tuned = tune_sdp(sdp, &tracks, None);
        assert!(tuned.contains("maxaveragebitrate=128000"));
        assert!(tuned.contains("stereo=1;sprop-stereo=1;maxaveragebitrate=192000"));
        assert!(tuned.contains("b=AS:100000\r\n"));
        assert!(tuned.contains("a=fmtp:96 profile=0;x-google-start-bitrate=8000;x-google-min-bitrate=1500;x-google-max-bitrate=100000"));

        let budgeted = tune_sdp(sdp, &tracks, Some(2_000));
        assert!(budgeted.contains("b=AS:2000\r\n"));
        assert!(budgeted.contains("a=fmtp:96 profile=0;x-google-start-bitrate=2000;x-google-min-bitrate=500;x-google-max-bitrate=2000"));

        let uhd = tune_sdp(sdp, &tracks, Some(30_000));
        assert!(uhd.contains("b=AS:30000\r\n"));
        assert!(uhd.contains("a=fmtp:96 profile=0;x-google-start-bitrate=8000;x-google-min-bitrate=1500;x-google-max-bitrate=30000"));
    }
}
