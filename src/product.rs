//! Native account, history and media requests on the pinned Noise QUIC endpoint.
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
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
mod password_work;
mod renditions;
mod soundboard;

pub const MAX_REQUEST: usize = 128 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

pub fn read_request(input: impl std::io::Read) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    input
        .take((MAX_REQUEST + 1) as u64)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= MAX_REQUEST, "request exceeds limit");
    Ok(data)
}

fn database(path: &Path, create: bool) -> Result<Db> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Db::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(3))?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(db)
}

pub fn open_store(directory: &Path, create: bool) -> Result<Db> {
    // Keep calibration room credentials outside the product authorization path.
    crate::identity::server_config(directory)?;
    let db = database(&directory.join("noise.sqlite3"), create)?;
    if create {
        db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    }
    db.pragma_update(None, "journal_mode", "WAL")?;
    accounts::schema(&db)?;
    history::schema(&db)?;
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(include_str!("product/upload_access.sql"))?;
    tx.commit()?;
    Ok(db)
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

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum EventsRequest {
    Wait {
        #[serde(default)]
        since: u64,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ServerEvent {
    Chat { channel_id: i64 },
    Presence { channel_id: i64 },
    Channels,
    Members,
    Soundboard { channel_id: i64, clip_id: Option<i64> },
    Typing { channel_id: i64, member_id: i64 },
    Superseded { member_id: i64 },
}

struct EventBus {
    seq: AtomicU64,
    ring: Mutex<VecDeque<(u64, ServerEvent)>>,
    tx: tokio::sync::broadcast::Sender<(u64, ServerEvent)>,
}

impl EventBus {
    fn new() -> Self {
        let (tx, _) = tokio::sync::broadcast::channel(256);
        Self {
            seq: AtomicU64::new(0),
            ring: Mutex::new(VecDeque::with_capacity(128)),
            tx,
        }
    }

    fn emit(&self, event: ServerEvent) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut ring = self.ring.lock().unwrap();
            if ring.len() >= 128 {
                ring.pop_front();
            }
            ring.push_back((seq, event.clone()));
        }
        let _ = self.tx.send((seq, event));
        seq
    }

    fn latest(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }

    fn since(&self, after: u64) -> Vec<(u64, ServerEvent)> {
        let ring = self.ring.lock().unwrap();
        ring.iter()
            .filter(|(seq, _)| *seq > after)
            .cloned()
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Operator {
    Account(accounts::AdminCommand),
    Host(HostCommand),
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum HostCommand {
    Status,
    Stop,
    SetStorage {
        max_file_bytes: Option<u64>,
        max_total_bytes: Option<u64>,
        retention_secs: Option<u64>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaJoin {
    channel: i64,
    role: MediaRole,
    worker: Option<WorkerJoin>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerJoin {
    operator: String,
    source: u8,
    generation: Option<u64>,
    input_size: Option<[u16; 2]>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum MediaRole {
    Listen {
        source: AudioWatch,
    },
    Audio {
        track: u8,
        codec: Option<AudioCodec>,
        audio_source: Option<crate::rtc::AudioSource>,
        video_generation: Option<u64>,
    },
    Video {
        track: u8,
        codec: Option<VideoCodec>,
        format: Option<renditions::Format>,
    },
    Watch {
        tracks: Vec<u8>,
        #[serde(default)]
        publications: Vec<Publication>,
        #[serde(default)]
        until_publisher_ends: bool,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AudioCodec {
    Opus,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum VideoCodec {
    Vp8,
    Av1,
    H264,
    #[serde(alias = "h265")]
    Hevc,
    Vp9,
}

impl MediaRole {
    fn codec(&self) -> Option<&'static str> {
        match self {
            Self::Audio {
                codec: Some(AudioCodec::Opus),
                ..
            } => Some("opus"),
            Self::Video {
                codec: Some(codec), ..
            } => Some(match codec {
                VideoCodec::Vp8 => "vp8",
                VideoCodec::Av1 => "av1",
                VideoCodec::H264 => "h264",
                VideoCodec::Hevc => "h265",
                VideoCodec::Vp9 => "vp9",
            }),
            _ => None,
        }
    }
}

impl MediaRole {
    fn into_role(self) -> Result<Role> {
        Ok(match self {
            Self::Listen { .. } => Role::Watch(Vec::new()),
            Self::Audio { track, .. } => Role::Publish(track),
            Self::Video {
                track,
                codec: Some(VideoCodec::Vp8 | VideoCodec::Av1 | VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Vp9),
                ..
            } => Role::PublishVideo(track),
            Self::Video { track, .. } => Role::PublishFrames(track),
            Self::Watch { mut tracks, .. } => {
                ensure!(
                    tracks.len() <= crate::control::MAX_TRACKS,
                    accounts::Denied::InvalidInput("tracks")
                );
                tracks.sort_unstable();
                tracks.dedup();
                Role::WatchFrames(tracks)
            }
        })
    }
}

#[derive(Clone)]
struct Live {
    connection: Connection,
    source_registration: Option<usize>,
    watched_registrations: Vec<usize>,
    generation: u64,
    session: String,
    channel: i64,
    member: i64,
    track: Option<(u8, &'static str)>,
    codec: Option<&'static str>,
    format: Option<renditions::Format>,
    rendition_of: Option<u8>,
    audio_source: Option<crate::rtc::AudioSource>,
}

impl Live {
    fn describe_track<'a>(&self, peers: impl Iterator<Item = &'a Live>) -> Option<Value> {
        let (id, kind) = self.track?;
        let mut value = json!({"track":id,"generation":self.generation,"kind":kind,"codec":self.codec,"member_id":self.member,
            "format":self.format,"rendition_of":self.rendition_of});
        if kind == "video" {
            let source = self.rendition_of.unwrap_or(id);
            value["game_audio_track"] = json!(
                peers
                    .filter(|p| p.channel == self.channel
                        && p.session == self.session
                        && p.connection.close_reason().is_none()
                        && p.audio_source
                            == Some(crate::rtc::AudioSource::Game {
                                video_track: source
                            }))
                    .find_map(|p| p.track.map(|(id, _)| id))
            );
        } else if let Some(source) = self.audio_source {
            value["audio_kind"] = json!(match source {
                crate::rtc::AudioSource::Microphone => "microphone",
                crate::rtc::AudioSource::Game { .. } => "game",
                crate::rtc::AudioSource::Soundboard => "soundboard",
            });
        }
        Some(value)
    }
}

fn resolve_audio(
    peers: &HashMap<usize, Live>,
    channel: i64,
    watch: AudioWatch,
) -> Result<(&Live, Option<&Live>)> {
    let active = |publication: Publication, kind| {
        peers
            .values()
            .find(|p| {
                p.channel == channel
                    && p.track == Some((publication.track, kind))
                    && p.generation == publication.generation
                    && p.connection.close_reason().is_none()
            })
            .ok_or(accounts::Denied::InvalidInput("source_unavailable"))
    };
    let audio = active(watch.audio(), "audio")?;
    ensure!(
        audio.codec == Some("opus"),
        accounts::Denied::InvalidInput("audio_codec")
    );
    let video = match watch {
        AudioWatch::Microphone { .. } => {
            ensure!(
                audio.audio_source == Some(crate::rtc::AudioSource::Microphone),
                accounts::Denied::InvalidInput("audio_source")
            );
            None
        }
        AudioWatch::Game { video, .. } => {
            let published = active(video, "video")?;
            ensure!(
                published.session == audio.session
                    && audio.audio_source
                        == Some(crate::rtc::AudioSource::Game {
                            video_track: published.rendition_of.unwrap_or(video.track)
                        }),
                accounts::Denied::InvalidInput("audio_source")
            );
            Some(published)
        }
        AudioWatch::Soundboard { .. } => {
            ensure!(
                audio.audio_source == Some(crate::rtc::AudioSource::Soundboard),
                accounts::Denied::InvalidInput("audio_source")
            );
            None
        }
    };
    Ok((audio, video))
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

struct Product {
    listeners: HostListeners,
    shutdown: tokio::sync::Notify,
    server_pin: String,
    host_lock: Arc<std::fs::File>,
    directory: PathBuf,
    local_addr: std::net::SocketAddr,
    path: PathBuf,
    jobs: Arc<Semaphore>,
    passwords: password_work::PasswordWork,
    connections: Arc<Mutex<Vec<Db>>>,
    changes: Arc<tokio::sync::Mutex<()>>,
    live: Mutex<HashMap<usize, Live>>,
    rooms: Mutex<HashMap<i64, Weak<Room>>>,
    bandwidth: Arc<Mutex<Bandwidth>>,
    backfill: tokio::sync::Mutex<Instant>,
    backfill_kbps: u32,
    admin_key: String,
    renditions: Option<renditions::Service>,
    events: EventBus,
    typing: Mutex<HashMap<i64, HashMap<i64, Instant>>>,
    soundboard: soundboard::SoundboardState,
    klipy: crate::klipy::KlipyClient,
}

impl Product {
    pub(crate) fn emit(&self, event: ServerEvent) {
        self.events.emit(event);
    }

    fn typing_members(&self, channel: i64) -> Vec<i64> {
        let now = Instant::now();
        let mut map = self.typing.lock().unwrap();
        let Some(entries) = map.get_mut(&channel) else {
            return Vec::new();
        };
        entries.retain(|_, until| *until > now);
        let mut ids: Vec<i64> = entries.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    fn mark_typing(&self, channel: i64, member: i64) -> Vec<i64> {
        let now = Instant::now();
        let mut map = self.typing.lock().unwrap();
        let entries = map.entry(channel).or_default();
        entries.retain(|_, until| *until > now);
        entries.insert(member, now + Duration::from_secs(5));
        let mut ids: Vec<i64> = entries.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    fn clear_typing(&self, channel: i64, member: i64) {
        let mut map = self.typing.lock().unwrap();
        if let Some(entries) = map.get_mut(&channel) {
            entries.remove(&member);
        }
    }

    fn evict_member_media(&self, member: i64) {
        let peers: Vec<_> = self
            .live
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.member == member)
            .cloned()
            .collect();
        for peer in peers {
            peer.connection
                .close(4u8.into(), b"active on another device");
        }
    }
    async fn with_db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = self
            .jobs
            .clone()
            .try_acquire_owned()
            .context("server busy")?;
        let path = self.path.clone();
        let pool = self.connections.clone();
        let host_lock = self.host_lock.clone();
        tokio::task::spawn_blocking(move || {
            let _hold_until_commit = host_lock;
            let _slot = slot;
            let cached = pool.lock().unwrap().pop();
            let mut db = match cached {
                Some(db) => db,
                None => database(&path, false)?,
            };
            let result = work(&mut db);
            pool.lock().unwrap().push(db);
            result
        })
        .await?
    }

    fn room(&self, channel: i64) -> Arc<Room> {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.retain(|_, weak| weak.strong_count() != 0);
        let entry = rooms.entry(channel).or_default();
        if let Some(room) = entry.upgrade() {
            return room;
        }
        let room = Arc::new(Room::new(channel, self.bandwidth.clone()));
        *entry = Arc::downgrade(&room);
        room
    }

    async fn change(
        &self,
        action: impl FnOnce(&mut Db) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        // Serialize changes with admission, and close revoked media sessions
        // before acknowledging the change. Packet forwarding takes no DB locks.
        let guard = self.changes.clone().lock_owned().await;
        let peers: Vec<_> = self.live.lock().unwrap().values().cloned().collect();
        self.with_db(move |db| {
            let _guard = guard;
            let response = action(db)?;
            for peer in peers {
                if access(db, &peer.session, peer.channel).is_err() {
                    peer.connection.close(4u8.into(), b"channel access ended");
                }
            }
            Ok(response)
        })
        .await
    }

    async fn media(
        &self,
        conn: &Connection,
        reply: &mut quinn::SendStream,
        session: String,
        join: MediaJoin,
        admission: &mut Admission,
        local_admin: bool,
    ) -> Result<()> {
        let channel = join.channel;
        let worker = join.worker.as_ref();
        if let Some(worker) = worker {
            ensure!(
                local_admin
                    && bool::from(worker.operator.as_bytes().ct_eq(self.admin_key.as_bytes())),
                accounts::Denied::Forbidden
            );
        }
        let format = match &join.role {
            MediaRole::Video { format, .. } => *format,
            _ => None,
        };
        if let Some(format) = format {
            format.check()?;
        }
        let game_parent = match &join.role {
            MediaRole::Audio {
                video_generation: Some(generation),
                audio_source: Some(crate::rtc::AudioSource::Game { video_track }),
                codec: Some(AudioCodec::Opus),
                ..
            } => Some(Publication {
                track: *video_track,
                generation: *generation,
            }),
            MediaRole::Audio {
                video_generation: Some(_),
                ..
            } => return Err(accounts::Denied::InvalidInput("audio_source").into()),
            _ => None,
        };
        let audio_source = match &join.role {
            MediaRole::Audio {
                track,
                audio_source,
                ..
            } => {
                ensure!(
                    *audio_source
                        != Some(crate::rtc::AudioSource::Game {
                            video_track: *track
                        }),
                    accounts::Denied::InvalidInput("audio_source")
                );
                *audio_source
            }
            _ => None,
        };
        let codec = join.role.codec();
        let publications = match &join.role {
            MediaRole::Watch {
                tracks,
                publications,
                ..
            } => {
                ensure!(
                    publications.len() <= crate::control::MAX_TRACKS
                        && publications.iter().all(|p| tracks.contains(&p.track)),
                    accounts::Denied::InvalidInput("tracks")
                );
                publications.clone()
            }
            _ => Vec::new(),
        };
        let follow_source = match &join.role {
            MediaRole::Watch {
                tracks,
                until_publisher_ends: true,
                ..
            } => {
                ensure!(tracks.len() == 1, accounts::Denied::InvalidInput("tracks"));
                Some(tracks[0])
            }
            _ => None,
        };
        let audio_watch = match &join.role {
            MediaRole::Listen { source } => Some(*source),
            _ => None,
        };
        let role = join.role.into_role()?;
        let guard = self.changes.lock().await;
        let token = session.clone();
        let member = self.with_db(move |db| access(db, &token, channel)).await?;
        admission.promote()?;
        let track = match role {
            Role::Publish(n) => Some((n, "audio")),
            Role::PublishFrames(n) | Role::PublishVideo(n) => Some((n, "video")),
            _ => None,
        };
        let room = self.room(channel);
        let viewer = if worker.is_some() {
            crate::bandwidth::Viewer::LocalRendition
        } else {
            crate::bandwidth::Viewer::session(&session)
        };
        // Include the subscribed sources in the authorized join response so
        // a new viewer can prepare its decoder while the first frame travels.
        let mut joined = json!({"channel":channel});
        if matches!(role, Role::PublishVideo(_) | Role::PublishFrames(_)) {
            joined["keyframe_target"] = true.into();
            joined["video_updates"] = true.into();
        }
        if let Role::WatchFrames(tracks) = &role {
            let peers = self.live.lock().unwrap();
            joined["tracks"] = peers
                .values()
                .filter(|p| {
                    p.channel == channel
                        && p.connection.close_reason().is_none()
                        && p.track.is_some_and(|(id, _)| tracks.contains(&id))
                })
                .filter_map(|p| p.describe_track(peers.values()))
                .collect::<Vec<_>>()
                .into();
        }
        if matches!(audio_source, Some(crate::rtc::AudioSource::Game { .. })) {
            ensure!(
                !self
                    .live
                    .lock()
                    .unwrap()
                    .values()
                    .any(|p| p.channel == channel
                        && p.session == session
                        && p.connection.close_reason().is_none()
                        && p.audio_source == audio_source),
                "track already in use"
            );
        }
        let membership =
            {
                let mut peers = self.live.lock().unwrap();
                let worker_parent = if let Some(worker) = worker {
                    let original = peers
                        .values()
                        .find(|p| {
                            p.channel == channel
                                && p.session == session
                                && p.track == Some((worker.source, "video"))
                                && p.rendition_of.is_none()
                                && p.connection.close_reason().is_none()
                                && Some(p.generation) == worker.generation
                                && p.format.map(|f| [f.width, f.height]) == worker.input_size
                        })
                        .ok_or(accounts::Denied::InvalidInput("source_unavailable"))?;
                    Some(original.connection.stable_id())
                } else {
                    None
                };
                if let Some((id, _)) = track {
                    ensure!(
                        !peers.values().any(|peer| peer.channel == channel
                            && peer.track.is_some_and(|(t, _)| t == id)),
                        "track already in use"
                    );
                }
                let mut source_registration = follow_source
                    .map(|track| {
                        peers
                            .iter()
                            .find_map(|(&id, p)| {
                                (p.channel == channel
                                    && p.track == Some((track, "video"))
                                    && p.connection.close_reason().is_none())
                                .then_some(id)
                            })
                            .ok_or(accounts::Denied::InvalidInput("source_unavailable"))
                    })
                    .transpose()?;
                if let Some(id) = source_registration {
                    joined["tracks"] = json!([peers[&id].describe_track(peers.values())]);
                }
                source_registration = source_registration.or(worker_parent);
                if let Some(video) = game_parent {
                    let original = peers
                        .values()
                        .find(|p| {
                            p.channel == channel
                                && p.session == session
                                && p.track == Some((video.track, "video"))
                                && p.rendition_of.is_none()
                                && p.generation == video.generation
                                && p.connection.close_reason().is_none()
                        })
                        .ok_or(accounts::Denied::InvalidInput("source_unavailable"))?;
                    source_registration = Some(original.connection.stable_id());
                    joined["bound_game_video"] = json!(video);
                }
                let bound = audio_watch
                    .map(|watch| resolve_audio(&peers, channel, watch))
                    .transpose()?;
                let mut watched_registrations = Vec::with_capacity(publications.len());
                for publication in &publications {
                    let source = peers
                        .values()
                        .find(|p| {
                            p.channel == channel
                                && p.track.is_some_and(|(id, _)| id == publication.track)
                                && p.generation == publication.generation
                                && p.connection.close_reason().is_none()
                        })
                        .ok_or(accounts::Denied::InvalidInput("source_unavailable"))?;
                    watched_registrations.push(source.connection.stable_id());
                }
                let mut membership = room.register(conn, role, viewer)?;
                if source_registration.is_some() || !watched_registrations.is_empty() {
                    membership.freeze_subscriptions();
                }
                if let Some((audio, video)) = bound {
                    source_registration = Some(audio.connection.stable_id());
                    if let Some(video) = video {
                        watched_registrations.push(video.connection.stable_id());
                    }
                    membership.bind_audio(
                        conn,
                        audio.track.unwrap().0,
                        &audio.connection,
                        video.map(|v| &v.connection),
                    );
                }
                // Opaque to clients, fresh across host restarts, and exact in JSON
                // clients that represent numbers with IEEE-754 doubles.
                let generation = if track.is_some() {
                    let nonce: [u8; 8] = ring::rand::generate(&ring::rand::SystemRandom::new())
                        .map_err(|_| anyhow!("generating publication identity"))?
                        .expose();
                    u64::from_le_bytes(nonce) >> 11
                } else {
                    0
                };
                if codec == Some("av1") && format.is_some() && worker.is_none() {
                    joined["format_generation"] = generation.into();
                }
                peers.insert(
                    conn.stable_id(),
                    Live {
                        connection: conn.clone(),
                        source_registration,
                        watched_registrations,
                        generation,
                        session,
                        channel,
                        member,
                        track,
                        codec,
                        format,
                        audio_source,
                        rendition_of: worker.map(|w| w.source),
                    },
                );
                membership
            };
        let id = conn.stable_id();
        let _registration = LiveRegistration { product: self, id };
        drop(guard);
        self.emit(ServerEvent::Presence { channel_id: channel });
        write_reply(reply, Ok(joined)).await?;
        relay::run_session(conn, membership).await
    }
}

fn access(db: &Db, session: &str, channel: i64) -> Result<i64> {
    let member = accounts::authenticate(db, session)?;
    accounts::require_channel(db, member, channel, "voice")?;
    Ok(member)
}

struct LiveRegistration<'a> {
    product: &'a Product,
    id: usize,
}

impl Drop for LiveRegistration<'_> {
    fn drop(&mut self) {
        // Close bound viewers before another admission can reuse this track.
        let mut peers = self.product.live.lock().unwrap();
        let ended = peers.remove(&self.id);
        let ended_channel = ended.as_ref().map(|p| p.channel);
        if ended.is_some_and(|p| p.track.is_some()) {
            for peer in peers.values().filter(|peer| {
                peer.source_registration == Some(self.id)
                    || peer.watched_registrations.contains(&self.id)
            }) {
                peer.connection.close(0u8.into(), b"source ended");
            }
        }
        drop(peers);
        if let Some(channel_id) = ended_channel {
            self.product.emit(ServerEvent::Presence { channel_id });
        }
    }
}

fn response_bytes(response: Result<Value>) -> Vec<u8> {
    let value = match response {
        Ok(value) => json!({"ok":true,"result":value}),
        Err(error) => {
            // Domain errors contain user-readable policy reasons. Keep storage,
            // serialization and transport internals out of network responses.
            let message = if let Some(code) = error.downcast_ref::<accounts::Denied>() {
                code.to_string()
            } else if let Some(code) = error.downcast_ref::<history::Denied>() {
                code.to_string()
            } else if let Some(code) = error.downcast_ref::<crate::rtc::Error>() {
                match code {
                    crate::rtc::Error::Denied(reason) => reason.clone(),
                    _ => code.to_string(),
                }
            } else {
                match error.to_string().as_str() {
                    "server busy" => "server_busy",
                    "authentication rate limited" => "rate_limited",
                    "invalid request" => "invalid_request",
                    "unsupported browser codec" => "unsupported_codec",
                    "browser media disabled" => "browser_media_disabled",
                    "renditions disabled" => "renditions_disabled",
                    "unsupported rendition source" => "unsupported_rendition_source",
                    "rendition unavailable" | "rendition join failed" => "rendition_unavailable",
                    "track already in use" => "track_busy",
                    _ => "request_failed",
                }
                .into()
            };
            json!({"ok":false,"error":message})
        }
    };
    let mut bytes = serde_json::to_vec(&value).expect("JSON value is serializable");
    if bytes.len() > MAX_REQUEST {
        bytes = br#"{"ok":false,"error":"response exceeds limit"}"#.to_vec();
    }
    bytes
}

async fn write_reply(tx: &mut quinn::SendStream, response: Result<Value>) -> Result<()> {
    timeout(IO_TIMEOUT, tx.write_all(&response_bytes(response))).await??;
    tx.finish()?;
    Ok(())
}

struct Admission {
    pending: Option<OwnedSemaphorePermit>,
    pool: Arc<Semaphore>,
    admitted: Option<OwnedSemaphorePermit>,
    deadline: Instant,
}

impl Admission {
    fn promote(&mut self) -> Result<()> {
        if self.admitted.is_none() {
            self.admitted = Some(
                self.pool
                    .clone()
                    .try_acquire_owned()
                    .context("server busy")?,
            );
            self.pending.take();
        }
        Ok(())
    }
}

async fn peer(
    product: Arc<Product>,
    conn: Connection,
    local_admin: bool,
    mut admission: Admission,
) -> Result<()> {
    loop {
        let (mut tx, request) = {
            let read = async {
                let (tx, mut rx) = conn.accept_bi().await?;
                let data = timeout(IO_TIMEOUT, rx.read_to_end(MAX_REQUEST)).await??;
                Ok::<_, anyhow::Error>((tx, data))
            };
            if admission.pending.is_some() {
                timeout_at(admission.deadline, read).await??
            } else {
                read.await?
            }
        };
        if request == b"PING" {
            timeout(IO_TIMEOUT, tx.write_all(b"PONG")).await??;
            tx.finish()?;
            continue;
        }
        let Ok(Envelope { session, request }) = serde_json::from_slice(&request) else {
            write_reply(&mut tx, Err(anyhow!("invalid request"))).await?;
            continue;
        };
        if let Request::History(command) = &request
            && background::bulk(command)
        {
            tx.set_priority(background::PRIORITY)?;
        }
        let is_preview = matches!(
            request,
            Request::Account(accounts::Command::PreviewInvite { .. })
        );
        let stop_requested = matches!(request, Request::Admin(Operator::Host(HostCommand::Stop)));
        let result = if let Request::Media(join) = request {
            if let Some(session) = session {
                match product
                    .media(&conn, &mut tx, session, join, &mut admission, local_admin)
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(e) if conn.close_reason().is_some() => return Err(e),
                    Err(e) => Err(e),
                }
            } else {
                Err(accounts::Denied::Unauthenticated.into())
            }
        } else {
            dispatch(
                &product,
                Envelope { session, request },
                local_admin,
                conn.remote_address().ip(),
            )
            .await
        };
        if !is_preview && result.is_ok() {
            // Return an already committed operation even if all persistent
            // session slots filled while it ran. The initial deadline remains.
            let _ = admission.promote();
        }
        let stop_authorized = stop_requested && result.is_ok();
        let written = write_reply(&mut tx, result).await;
        if stop_authorized {
            // Let the local operator receive the acknowledgment before closing its endpoint.
            // A disconnected operator still initiated an authenticated shutdown.
            if written.is_ok() {
                let _ = timeout(IO_TIMEOUT, tx.stopped()).await;
            }
            product.shutdown.notify_one();
            return written;
        }
        written?;
    }
}

async fn dispatch(
    product: &Arc<Product>,
    Envelope { session, request }: Envelope,
    local_admin: bool,
    origin: std::net::IpAddr,
) -> Result<Value> {
    match request {
        Request::Account(command) => {
            use accounts::Command::*;
            let password_slot = if matches!(
                command,
                SignIn { .. } | Upgrade { .. } | RedeemReset { .. } | Recover { .. }
            ) {
                Some(product.passwords.admit(origin, Instant::now())?)
            } else {
                None
            };
            let revokes = matches!(
                command,
                SignOut
                    | Recover { .. }
                    | RedeemReset { .. }
                    | UnassignRole { .. }
                    | RevokeChannel { .. }
                    | DeleteRole { .. }
                    | RemoveMember { .. }
            );
            let is_heartbeat = matches!(command, OnlineMembers { .. });
            let heartbeat_voice = match &command {
                OnlineMembers { voice_channel, .. } => *voice_channel,
                _ => None,
            };
            let channel_mut = matches!(
                command,
                CreateChannel { .. }
                    | CreateSection { .. }
                    | SetChannelSection { .. }
                    | SetChannelIcon { .. }
                    | GrantChannel { .. }
                    | RevokeChannel { .. }
                    | OpenDm { .. }
                    | CreateEmoji { .. }
                    | DeleteEmoji { .. }
                    | CommitSoundboardUpload { .. }
                    | DeleteSoundboardClip { .. }
            );
            let member_mut = matches!(
                command,
                SetProfile { .. }
                    | SetModerator { .. }
                    | AssignRole { .. }
                    | UnassignRole { .. }
                    | RemoveMember { .. }
                    | Join { .. }
            );
            let whoami = matches!(command, Whoami);
            let server_pin = whoami.then(|| product.server_pin.clone());
            let execute = move |db: &mut Db| {
                let _permit = password_slot;
                let actor_for_evict = if is_heartbeat {
                    session
                        .as_deref()
                        .and_then(|s| accounts::authenticate(db, s).ok())
                } else {
                    None
                };
                let mut result = accounts::execute(db, session.as_deref(), command)?;
                if let Some(pin) = server_pin {
                    result["server_pin"] = pin.into();
                    result["media_audio_sources"] = true.into();
                    result["features"] = json!([
                        "single_active_client",
                        "soundboard",
                        "emojis",
                        "dms",
                        "reactions",
                        "edit_message",
                        "typing",
                        "events"
                    ]);
                }
                if let Some(actor_id) = actor_for_evict
                    && result["evicted_other"] == true
                {
                    result["_evicted_member_id"] = actor_id.into();
                }
                Ok(result)
            };
            let mut reply = if revokes {
                product.change(execute).await
            } else {
                product.with_db(execute).await
            }?;
            if let Some(evicted_member) = reply
                .as_object_mut()
                .and_then(|obj| obj.remove("_evicted_member_id"))
                .and_then(|v| v.as_i64())
            {
                product.evict_member_media(evicted_member);
                product.emit(ServerEvent::Superseded {
                    member_id: evicted_member,
                });
            }
            if channel_mut {
                product.emit(ServerEvent::Channels);
            }
            if member_mut {
                product.emit(ServerEvent::Members);
            }
            if let Some(ch) = heartbeat_voice {
                product.emit(ServerEvent::Presence { channel_id: ch });
            }
            Ok(reply)
        }
        Request::Admin(command) => {
            if local_admin
                && session
                    .as_deref()
                    .is_some_and(|s| bool::from(s.as_bytes().ct_eq(product.admin_key.as_bytes())))
            {
                match command {
                    Operator::Account(command) => {
                        product.change(move |db| accounts::admin(db, command)).await
                    }
                    Operator::Host(HostCommand::Status) => {
                        let storage = product.with_db(history::operator_policy).await?;
                        let certificate_valid_now =
                            product.listeners.https_certificate.map(|c| c.valid_now());
                        Ok(
                            json!({"state":"running", "process_id":std::process::id(), "listeners":product.listeners, "https_certificate_valid_now":certificate_valid_now, "storage":storage}),
                        )
                    }
                    Operator::Host(HostCommand::Stop) => Ok(json!({"state":"stopping"})),
                    Operator::Host(HostCommand::SetStorage {
                        max_file_bytes,
                        max_total_bytes,
                        retention_secs,
                    }) => {
                        product
                            .with_db(move |db| {
                                Ok(serde_json::to_value(history::configure(
                                    db,
                                    history::ConfigUpdate {
                                        max_file_bytes,
                                        max_total_bytes,
                                        retention_secs: retention_secs
                                            .map(|s| (s > 0).then_some(s)),
                                        ..Default::default()
                                    },
                                )?)?)
                            })
                            .await
                    }
                }
            } else {
                Err(accounts::Denied::Forbidden.into())
            }
        }
        Request::Presence { channel } => {
            let _guard = product.changes.lock().await;
            match product
                .with_db(move |db| {
                    let tx = db.transaction()?;
                    let member = access(&tx, session.as_deref().unwrap_or(""), channel)?;
                    let occupants = accounts::workspace_presence::voice_members(&tx, channel)?;
                    Ok((member, occupants))
                })
                .await
            {
                Err(e) => Err(e),
                Ok((member, mut voice_members)) => {
                    let peers = product.live.lock().unwrap();
                    let peers = peers
                        .values()
                        .filter(|p| p.channel == channel && p.connection.close_reason().is_none());
                    let members: std::collections::BTreeSet<_> =
                        peers.clone().map(|p| p.member).collect();
                    voice_members.extend(
                        peers
                            .clone()
                            .filter(|p| p.audio_source == Some(crate::rtc::AudioSource::Microphone))
                            .map(|p| p.member),
                    );
                    let tracks: Vec<_> = peers
                        .clone()
                        .filter_map(|p| {
                            let (id, kind) = p.track?;
                            let mut track = p.describe_track(peers.clone())?;
                            if p.member == member
                                && kind == "video"
                                && let Some(allocation) =
                                    product.bandwidth.lock().unwrap().allocation(channel, id)
                            {
                                track["allocation"] = json!(allocation);
                            }
                            Some(track)
                        })
                        .collect();
                    let active_soundboard = product.soundboard.active_json(channel);
                    Ok(
                        json!({"channel":channel,"members":members,"voice_members":voice_members,"tracks":tracks,"soundboard":active_soundboard}),
                    )
                }
            }
        }
        Request::History(mut command) => {
            // Serialize bulk transfers while a call is active. Check access
            // after the pacing wait so a queued download observes revocation.
            let live = !product.live.lock().unwrap().is_empty();
            let chunk_hint = matches!(
                command,
                history::Command::StartUpload { .. } | history::Command::UploadChunk { .. }
            );
            let mut pace = if live && background::bulk(&command) {
                background::limit_response(&mut command);
                Some(
                    timeout(Duration::from_secs(2), async {
                        let gate = product.backfill.lock().await;
                        tokio::time::sleep_until(*gate).await;
                        gate
                    })
                    .await
                    .map_err(|_| anyhow!("server busy"))?,
                )
            } else {
                None
            };
            let upload_bytes = if let history::Command::UploadChunk { ref data_b64, .. } = command {
                data_b64.len()
            } else {
                0
            };
            let chat_event_channel = match &command {
                history::Command::SendMessage { channel_id, .. }
                | history::Command::EditMessage { channel_id, .. }
                | history::Command::DeleteMessage { channel_id, .. }
                | history::Command::ToggleReaction { channel_id, .. } => Some(*channel_id),
                _ => None,
            };
            let clear_typing_send = matches!(command, history::Command::SendMessage { .. });
            let mut value = product
                .with_db(move |db| history::execute(db, session.as_deref(), command))
                .await?;
            if let Some(channel_id) = chat_event_channel {
                if clear_typing_send
                    && let Some(author) = value["message"]["author_id"].as_i64()
                {
                    product.clear_typing(channel_id, author);
                }
                product.emit(ServerEvent::Chat { channel_id });
            }
            if chunk_hint {
                value["max_chunk_bytes"] = if live {
                    background::LIVE_CHUNK
                } else {
                    history::MAX_CHUNK_BYTES
                }
                .into();
            }
            if let Some(next) = pace.as_mut() {
                let bytes = upload_bytes + serde_json::to_vec(&value)?.len();
                **next = Instant::now()
                    + Duration::from_secs_f64(
                        bytes as f64 * 0.008 / f64::from(product.backfill_kbps),
                    );
            }
            Ok(value)
        }
        Request::VideoFormat {
            channel,
            source,
            format,
        } => renditions::update_source_format(product, session, channel, source, format).await,
        Request::Rendition(request) => renditions::request(product, session, request).await,
        Request::Soundboard(cmd) => {
            let token = session
                .clone()
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            match cmd {
                SoundboardRequest::Play {
                    channel_id,
                    clip_id,
                } => {
                    let t = token.clone();
                    let member = product
                        .with_db(move |db| access(db, &t, channel_id))
                        .await?;
                    soundboard::play(product, token, member, channel_id, clip_id).await
                }
                SoundboardRequest::Stop { channel_id } => {
                    product
                        .with_db(move |db| access(db, &token, channel_id))
                        .await?;
                    let stopped = product.soundboard.stop(product, channel_id);
                    Ok(json!({"stopped": stopped, "channel_id": channel_id}))
                }
            }
        }
        Request::Typing(cmd) => {
            let token = session
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            let (channel_id, set) = match cmd {
                TypingRequest::Set { channel_id } => (channel_id, true),
                TypingRequest::List { channel_id } => (channel_id, false),
            };
            let member = product
                .with_db(move |db| {
                    let m = accounts::authenticate(db, &token)?;
                    accounts::require_chat_channel(db, m, channel_id)?;
                    Ok(m)
                })
                .await?;
            let members = if set {
                let list = product.mark_typing(channel_id, member);
                product.emit(ServerEvent::Typing {
                    channel_id,
                    member_id: member,
                });
                list
            } else {
                product.typing_members(channel_id)
            };
            Ok(json!({"channel_id": channel_id, "member_ids": members}))
        }
        Request::Events(EventsRequest::Wait { since, timeout_ms }) => {
            let token = session
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            let _member = product
                .with_db(move |db| accounts::authenticate(db, &token))
                .await?;
            let wait_ms = timeout_ms.unwrap_or(10_000).clamp(100, 15_000);
            let mut rx = product.events.tx.subscribe();
            let missed = product.events.since(since);
            if !missed.is_empty() {
                let latest = missed.last().map(|(s, _)| *s).unwrap_or(since);
                let events: Vec<_> = missed.into_iter().map(|(_, e)| e).collect();
                return Ok(json!({"seq": latest, "events": events}));
            }
            let current = product.events.latest();
            if since == 0 || since > current {
                return Ok(json!({"seq": current, "events": []}));
            }
            match timeout(Duration::from_millis(wait_ms), rx.recv()).await {
                Ok(Ok((seq, ev))) => {
                    let mut events = vec![ev];
                    let mut latest = seq;
                    while let Ok((s, e)) = rx.try_recv() {
                        latest = s;
                        events.push(e);
                        if events.len() >= 32 {
                            break;
                        }
                    }
                    Ok(json!({"seq": latest, "events": events}))
                }
                _ => Ok(json!({"seq": product.events.latest(), "events": []})),
            }
        }
        Request::Gifs(cmd) => {
            let token = session
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            let member = product
                .with_db(move |db| accounts::authenticate(db, &token))
                .await?;
            match cmd {
                GifRequest::Status => Ok(product.klipy.status()),
                GifRequest::Trending { page, per_page } => {
                    product
                        .klipy
                        .trending(member, page.unwrap_or(1), per_page.unwrap_or(24))
                        .await
                }
                GifRequest::Search {
                    query,
                    page,
                    per_page,
                } => {
                    product
                        .klipy
                        .search(member, &query, page.unwrap_or(1), per_page.unwrap_or(24))
                        .await
                }
            }
        }
        Request::Media(_) | Request::Rtc(_) => Err(accounts::Denied::Forbidden.into()),
    }
}

pub async fn serve(endpoint: Endpoint, directory: &Path, budget: Option<u32>) -> Result<()> {
    serve_with_transport(
        endpoint,
        crate::transport::NativeTransport::Udp,
        directory,
        budget,
    )
    .await
}

/// `mode` must match the carrier used to construct the public endpoint.
pub async fn serve_with_transport(
    endpoint: Endpoint,
    mode: crate::transport::NativeTransport,
    directory: &Path,
    budget: Option<u32>,
) -> Result<()> {
    serve_until(endpoint, mode, directory, budget, std::future::pending()).await
}

/// Keep the state lock through network shutdown for either an operator stop
/// or a process signal. In-flight database transactions hold their own reference.
pub async fn serve_until(
    endpoint: Endpoint,
    mode: crate::transport::NativeTransport,
    directory: &Path,
    budget: Option<u32>,
    shutdown: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("host.lock"))?;
    lock.try_lock()
        .context("another Noise host is using this state directory")?;
    let db = open_store(directory, false)
        .context("opening Noise store; run bootstrap once before hosting")?;
    db.execute("DELETE FROM workspace_presence", [])?;
    db.execute("DELETE FROM active_member_clients", [])?;
    let backfill_kbps = std::env::var("NOISE_BACKGROUND_KBPS")
        .ok()
        .map(|s| s.parse::<u32>())
        .transpose()?
        .unwrap_or(1000);
    ensure!(backfill_kbps > 0, "NOISE_BACKGROUND_KBPS must be positive");
    let loopback = crate::transport::NativeTransport::Udp;
    let local = loopback.server(
        "127.0.0.1:0".parse()?,
        crate::identity::server_config_for(directory, loopback)?,
    )?;
    let renditions = renditions::Service::from_env(local.local_addr()?, directory)?;
    let web = crate::web::WebConfig::from_env()?;
    // The browser gateway connects from inside this process. Keep its media
    // on local UDP and use the same member-only handler as the public socket.
    let browser_endpoint = if web.is_some()
        && std::env::var_os("NOISE_RTC_ADDR").is_some()
        && mode == crate::transport::NativeTransport::Tcp
    {
        Some(loopback.server(
            "127.0.0.1:0".parse()?,
            crate::identity::server_config_for(directory, loopback)?,
        )?)
    } else {
        None
    };
    let browser_addr = browser_endpoint
        .as_ref()
        .unwrap_or(&endpoint)
        .local_addr()?;
    let gateway = browser_media::bind(web.is_some(), browser_addr, directory, budget).await?;
    let web = match web {
        Some(config) => Some(config.bind().await?),
        None => None,
    };
    let listeners = HostListeners {
        native: endpoint.local_addr()?,
        native_transport: mode,
        http: web.as_ref().and_then(crate::web::WebServer::http_addr),
        https: web.as_ref().and_then(crate::web::WebServer::https_addr),
        https_certificate: web
            .as_ref()
            .and_then(crate::web::WebServer::certificate_window),
        webrtc_udp: gateway.as_ref().map(|gateway| gateway.local_addr()),
    };
    if let Some(address) = listeners.https {
        println!(
            "Direct HTTPS listener ready at {address} with a currently valid certificate chain"
        );
    }
    let product = Arc::new(Product {
        listeners,
        shutdown: tokio::sync::Notify::new(),
        server_pin: crate::invite::format_pin(&crate::identity::fingerprint(
            &directory.join("client"),
        )?),
        host_lock: Arc::new(lock),
        directory: directory.to_path_buf(),
        local_addr: local.local_addr()?,
        path: directory.join("noise.sqlite3"),
        jobs: Arc::new(Semaphore::new(4)),
        passwords: password_work::PasswordWork::new(),
        connections: Arc::new(Mutex::new(vec![db])),
        changes: Arc::new(tokio::sync::Mutex::new(())),
        live: Mutex::default(),
        rooms: Mutex::default(),
        bandwidth: Arc::new(Mutex::new(Bandwidth::new(budget))),
        backfill: tokio::sync::Mutex::new(Instant::now()),
        backfill_kbps,
        admin_key: admin_key(directory)?,
        renditions,
        events: EventBus::new(),
        typing: Mutex::default(),
        soundboard: soundboard::SoundboardState::default(),
        klipy: crate::klipy::KlipyClient::from_env(),
    });
    let web_product = product.clone();
    let web_listener = async move {
        let Some(server) = web else {
            return std::future::pending::<Result<()>>().await;
        };
        server
            .run_with_peer(
                Some(web_product.server_pin.parse()?),
                move |origin, data| {
                    let product = web_product.clone();
                    let gateway = gateway.clone();
                    async move {
                        let result = match serde_json::from_slice(&data) {
                            Ok(Envelope {
                                session,
                                request: Request::Rtc(offer),
                            }) => {
                                browser_media::answer(&product, gateway.as_deref(), session, offer)
                                    .await
                            }
                            Ok(envelope) => dispatch(&product, envelope, false, origin).await,
                            Err(_) => Err(anyhow!("invalid request")),
                        };
                        response_bytes(result)
                    }
                },
                std::future::pending(),
            )
            .await
    };
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    std::io::Write::write_all(&mut file, local.local_addr()?.port().to_string().as_bytes())?;
    file.persist(directory.join("admin.port"))?;
    let maintenance = async {
        let mut timer = tokio::time::interval(Duration::from_secs(30));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut was_low = false;
        loop {
            timer.tick().await;
            match product.with_db(history::maintain).await {
                Ok(report) => {
                    if report.storage_warning && !was_low {
                        eprintln!("Host storage is approaching its payload quota");
                    }
                    was_low = report.storage_warning;
                }
                Err(_) => eprintln!("Host storage maintenance deferred"),
            }
        }
    };
    let serve_browser_media = async {
        if let Some(ep) = browser_endpoint {
            accept(ep, product.clone(), false, loopback).await;
        } else {
            std::future::pending().await
        }
    };
    tokio::select! {
        result = web_listener => result?,
        () = accept(endpoint.clone(), product.clone(), false, mode) => {},
        () = serve_browser_media => {},
        () = accept(local.clone(), product.clone(), true, loopback) => {},
        () = maintenance => {},
        () = product.shutdown.notified() => {},
        result = shutdown => result?,
    }
    product.soundboard.stop_all();
    endpoint.close(5u8.into(), b"server stopping");
    local.close(5u8.into(), b"server stopping");
    tokio::join!(endpoint.wait_idle(), local.wait_idle());
    drop((endpoint, local));
    Ok(())
}

fn admin_key(directory: &Path) -> Result<String> {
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

pub async fn local_admin(directory: &Path, command: Value) -> Result<Value> {
    ensure!(
        host_running(directory)?,
        "start the Noise host before using admin"
    );
    let port: u16 = std::fs::read_to_string(directory.join("admin.port"))
        .context("start the Noise host before using admin")?
        .trim()
        .parse()?;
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
        IO_TIMEOUT,
        endpoint.connect(address, crate::identity::SERVER_NAME)?,
    )
    .await??;
    let payload =
        json!({"session":admin_key(directory)?, "request":{"area":"admin","command":command}});
    let response = request(&conn, &serde_json::to_vec(&payload)?).await?;
    endpoint.close(0u8.into(), b"done");
    Ok(serde_json::from_slice(&response)?)
}

async fn accept(
    endpoint: Endpoint,
    product: Arc<Product>,
    local_admin: bool,
    carrier: crate::transport::NativeTransport,
) {
    let slots = Arc::new(Semaphore::new(16));
    let active = Arc::new(Semaphore::new(64));
    let mut tasks = JoinSet::new();
    while let Some(incoming) = endpoint.accept().await {
        while tasks.try_join_next().is_some() {}
        // The TCP carrier reads only from an established, return-routable
        // socket. QUIC Retry verifies return routability on UDP.
        if carrier == crate::transport::NativeTransport::Udp
            && !incoming.remote_address_validated()
            && incoming.may_retry()
        {
            let _ = incoming.retry();
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let product = product.clone();
        let admission = Admission {
            pending: Some(slot),
            pool: active.clone(),
            admitted: None,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        tasks.spawn(async move {
            if let Ok(Ok(conn)) = timeout_at(admission.deadline, incoming).await {
                let _ = peer(product, conn, local_admin, admission).await;
            }
        });
    }
    tasks.shutdown().await;
}

pub async fn request(conn: &Connection, bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(bytes.len() <= MAX_REQUEST, "request exceeds limit");
    timeout(IO_TIMEOUT, async {
        let (mut tx, mut rx) = conn.open_bi().await?;
        if background::wire_bulk(bytes) {
            tx.set_priority(background::PRIORITY)?;
        }
        tx.write_all(bytes).await?;
        tx.finish()?;
        Ok(rx.read_to_end(MAX_REQUEST).await?)
    })
    .await?
}
