use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, anyhow, bail, ensure};
use arc_swap::ArcSwap;
use bytes::Bytes;
use quinn::{Connection, Endpoint, Incoming};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    task::JoinSet,
    time::{Instant, timeout, timeout_at},
};

use crate::frame;
use crate::identity::RoomKey;
use crate::{
    bandwidth::{Bandwidth, Viewer},
    control,
};

const VERSION: &[u8; 4] = b"NS01";
const MAX_PEERS: usize = 64;
const MAX_SUBSCRIPTIONS: usize = control::MAX_TRACKS;
const PREFIX_LEN: usize = VERSION.len() + 32;
pub const MAX_PACKET: usize = 1100;
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
use frame::FIRST_KEYFRAME_GRACE;
const KEYFRAME_RETRY: Duration = Duration::from_millis(100);
// Help establish motion after a cold keyframe while both TCP legs ramp up.
// Established viewers handle subsequent loss with their own receiver feedback.
const STARTUP_REPAIR_WINDOW: Duration = Duration::from_millis(500);

#[derive(Clone, Debug)]
pub enum Role {
    Publish(u8),
    Watch(Vec<u8>),
    PublishFrames(u8),
    /// Publish codec-framed video with random-access hints. PublishFrames
    /// remains opaque, including data that happens to resemble a codec header.
    PublishVideo(u8),
    WatchFrames(Vec<u8>),
}

impl Role {
    fn parse(request: &[u8], key: &RoomKey) -> Result<Self> {
        ensure!(
            request.len() > PREFIX_LEN && request.starts_with(VERSION),
            "bad handshake"
        );
        ensure!(
            bool::from(request[VERSION.len()..PREFIX_LEN].ct_eq(key)),
            "bad credential"
        );
        match &request[PREFIX_LEN..] {
            [1, track] => Ok(Self::Publish(*track)),
            [3, track] => Ok(Self::PublishFrames(*track)),
            [5, track] => Ok(Self::PublishVideo(*track)),
            [kind @ (2 | 4), tracks @ ..] if (1..=MAX_SUBSCRIPTIONS).contains(&tracks.len()) => {
                let mut tracks = tracks.to_vec();
                tracks.sort_unstable();
                tracks.dedup();
                Ok(if *kind == 2 {
                    Self::Watch(tracks)
                } else {
                    Self::WatchFrames(tracks)
                })
            }
            _ => bail!("invalid track request"),
        }
    }

    fn request(&self, key: &RoomKey) -> Vec<u8> {
        let mut data = Vec::from(VERSION.as_slice());
        data.extend_from_slice(key);
        match self {
            Self::Publish(track) => data.extend_from_slice(&[1, *track]),
            Self::PublishFrames(track) => data.extend_from_slice(&[3, *track]),
            Self::PublishVideo(track) => data.extend_from_slice(&[5, *track]),
            Self::Watch(tracks) | Self::WatchFrames(tracks) => {
                data.push(if matches!(self, Self::Watch(_)) { 2 } else { 4 });
                data.extend_from_slice(tracks);
            }
        }
        data
    }
}

#[derive(Clone)]
struct Subscriber {
    connection: Connection,
    frames: bool,
    in_flight: Arc<Semaphore>,
    startup: Arc<Startup>,
    // Retaining this handle prevents reuse of the publisher's stable_id.
    bound_audio: Option<(Connection, Option<Connection>)>,
}

#[derive(Default)]
struct Startup {
    state: AtomicU8,
    repair_until: OnceLock<Instant>,
    anchor: AtomicU64,
    lost: AtomicU64,
}

impl Startup {
    fn active(&self) -> bool {
        self.repair_until
            .get()
            .is_some_and(|&until| Instant::now() < until)
    }

    fn loss(&self, frame_id: u64) -> bool {
        if self.active() {
            self.lost.fetch_max(frame_id, Ordering::Relaxed);
            return true;
        }
        false
    }

    fn take_repair(&self) -> bool {
        if !self.active() || self.state.load(Ordering::Relaxed) == SENDING_FIRST {
            return false;
        }
        let lost = self.lost.swap(0, Ordering::Relaxed);
        lost != 0 && lost >= self.anchor.load(Ordering::Relaxed)
    }
}

const WAITING: u8 = 0;
const SENDING_FIRST: u8 = 1;
const PLAYING: u8 = 2;

enum Forward {
    Queued,
    NeedsKeyframe,
    Full,
}

impl Subscriber {
    fn forward(
        &self,
        data: &Bytes,
        deadline: Instant,
        keyframe: Option<bool>,
        frame_id: u64,
        writes: &mut JoinSet<(Result<()>, bool)>,
    ) -> Forward {
        if keyframe.is_some() {
            self.startup
                .repair_until
                .get_or_init(|| Instant::now() + STARTUP_REPAIR_WINDOW);
        }
        if keyframe == Some(false) && self.startup.state.load(Ordering::Relaxed) == WAITING {
            return Forward::NeedsKeyframe;
        }
        let first = keyframe == Some(true)
            && self
                .startup
                .state
                .compare_exchange(WAITING, SENDING_FIRST, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
        let slot = self.in_flight.clone().try_acquire_owned().ok();
        if slot.is_none() && !first {
            return Forward::Full;
        }
        let startup = self.startup.clone();
        if keyframe == Some(true) && startup.active() {
            startup.anchor.fetch_max(frame_id, Ordering::Relaxed);
        }
        let establishing =
            keyframe == Some(true) && startup.state.load(Ordering::Relaxed) != PLAYING;
        let conn = self.connection.clone();
        let data = data.clone();
        let slots = self.in_flight.clone();
        let deadline = if first {
            deadline + FIRST_KEYFRAME_GRACE
        } else {
            deadline
        };
        writes.spawn(async move {
            let result = async {
                // Only a cold track's first keyframe may wait for a slot.
                let _slot = match slot {
                    Some(slot) => slot,
                    None => timeout_at(deadline, slots.acquire_owned()).await??,
                };
                frame::send_with_hint(&conn, data, deadline, keyframe).await
            }
            .await;
            if establishing {
                if result.is_ok() {
                    startup.state.store(PLAYING, Ordering::Relaxed);
                } else if first {
                    // Another keyframe can succeed before this write times out.
                    let _ = startup.state.compare_exchange(
                        SENDING_FIRST,
                        WAITING,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                }
            }
            let check_repair = if result.is_err() {
                keyframe.is_some() && startup.loss(frame_id)
            } else {
                // Always wake the relay when the first send completes. A
                // concurrent loss may still be pending behind SENDING_FIRST.
                establishing
            };
            (result, check_repair)
        });
        Forward::Queued
    }
}

pub(crate) struct Room {
    channel: i64,
    bandwidth: Arc<Mutex<Bandwidth>>,
    publishers: Mutex<HashMap<u8, (bool, watch::Sender<()>)>>,
    subscribers: [ArcSwap<Vec<Subscriber>>; 256],
    active: Arc<Semaphore>,
}

pub(crate) struct Membership<'a> {
    room: &'a Room,
    id: usize,
    viewer: Viewer,
    role: Role,
    keyframe: Option<watch::Receiver<()>>,
    frame_slots: Arc<Semaphore>,
    fixed_subscriptions: bool,
    _slot: OwnedSemaphorePermit,
}

impl Room {
    pub(crate) fn has_video_viewer(&self, track: u8) -> bool {
        self.subscribers[track as usize]
            .load()
            .iter()
            .any(|peer| peer.frames)
    }

    pub(crate) fn new(channel: i64, bandwidth: Arc<Mutex<Bandwidth>>) -> Self {
        Self {
            channel,
            bandwidth,
            publishers: Mutex::new(HashMap::new()),
            subscribers: std::array::from_fn(|_| ArcSwap::from_pointee(Vec::new())),
            active: Arc::new(Semaphore::new(MAX_PEERS)),
        }
    }

    pub(crate) fn register(
        &self,
        connection: &Connection,
        role: Role,
        viewer: Viewer,
    ) -> Result<Membership<'_>> {
        let slot = self
            .active
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("server busy"))?;
        let mut keyframe = None;
        let frame_slots = Arc::new(Semaphore::new(16));
        match &role {
            Role::Publish(track) | Role::PublishFrames(track) | Role::PublishVideo(track) => {
                let mut publishers = self.publishers.lock().unwrap();
                ensure!(!publishers.contains_key(track), "track already in use");
                let (tx, rx) = watch::channel(());
                let frames = !matches!(role, Role::Publish(_));
                if matches!(role, Role::PublishVideo(_)) {
                    // A completion from the previous publisher must not unlock
                    // this publisher's deltas for a viewer who stayed subscribed.
                    self.subscribers[*track as usize].rcu(|previous| {
                        let mut next = previous.as_ref().clone();
                        for viewer in &mut next {
                            viewer.startup = Arc::default();
                        }
                        next
                    });
                }
                if self.subscribers[*track as usize]
                    .load()
                    .iter()
                    .any(|s| !frames || s.frames)
                {
                    tx.send_replace(());
                }
                publishers.insert(*track, (frames, tx));
                keyframe = Some(rx);
            }
            Role::Watch(tracks) | Role::WatchFrames(tracks) => {
                let frames = matches!(role, Role::WatchFrames(_));
                if frames {
                    self.bandwidth.lock().unwrap().watch(
                        connection.stable_id(),
                        viewer,
                        self.channel,
                        tracks,
                    );
                }
                for track in tracks {
                    self.add(*track, connection, frames, &frame_slots, None);
                }
            }
        }
        Ok(Membership {
            room: self,
            id: connection.stable_id(),
            viewer,
            role,
            keyframe,
            frame_slots,
            fixed_subscriptions: false,
            _slot: slot,
        })
    }

    fn add(
        &self,
        track: u8,
        connection: &Connection,
        frames: bool,
        slots: &Arc<Semaphore>,
        bound_audio: Option<(Connection, Option<Connection>)>,
    ) {
        let subscriber = Subscriber {
            connection: connection.clone(),
            frames,
            in_flight: slots.clone(),
            startup: Arc::default(),
            bound_audio,
        };
        self.subscribers[track as usize].rcu(|old| {
            let mut next = old.as_ref().clone();
            next.push(subscriber.clone());
            next
        });
        self.request_keyframe(track, subscriber.frames);
    }

    fn request_keyframe(&self, track: u8, viewer_frames: bool) -> bool {
        if let Some((frames, publisher)) = self.publishers.lock().unwrap().get(&track)
            && (!frames || viewer_frames)
        {
            publisher.send_replace(());
            true
        } else {
            false
        }
    }

    fn remove(&self, track: u8, id: usize) {
        self.subscribers[track as usize].rcu(|old| {
            old.iter()
                .filter(|s| s.connection.stable_id() != id)
                .cloned()
                .collect::<Vec<_>>()
        });
    }
}

impl Membership<'_> {
    pub(crate) fn freeze_subscriptions(&mut self) {
        self.fixed_subscriptions = true;
    }

    pub(crate) fn bind_audio(
        &mut self,
        conn: &Connection,
        track: u8,
        source: &Connection,
        video: Option<&Connection>,
    ) {
        self.role = Role::Watch(vec![track]);
        self.freeze_subscriptions();
        self.room.add(
            track,
            conn,
            false,
            &self.frame_slots,
            Some((source.clone(), video.cloned())),
        );
    }
}

impl Drop for Membership<'_> {
    fn drop(&mut self) {
        match &self.role {
            Role::Publish(track) | Role::PublishFrames(track) | Role::PublishVideo(track) => {
                let mut publishers = self.room.publishers.lock().unwrap();
                self.room
                    .bandwidth
                    .lock()
                    .unwrap()
                    .unpublish(self.room.channel, *track);
                publishers.remove(track);
            }
            Role::Watch(tracks) | Role::WatchFrames(tracks) => {
                for track in tracks {
                    self.room.remove(*track, self.id);
                }
                self.room.bandwidth.lock().unwrap().leave(self.id);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum PublisherWait {
    Keyframe,
    KeyframeTarget(u8, u32),
    VideoUpdate {
        track: u8,
        requested: u32,
        applied: u32,
    },
}
type KeyframeWait = (quinn::SendStream, PublisherWait);

impl Membership<'_> {
    async fn control(&mut self, connection: &Connection) -> Result<()> {
        let signal = self.keyframe.take();
        let (requests, mut waiting) = tokio::sync::mpsc::channel::<KeyframeWait>(1);
        let room = self.room;
        let reply_to_keyframes = async {
            let Some(mut signal) = signal else {
                return std::future::pending::<Result<()>>().await;
            };
            let mut changes = room.bandwidth.lock().unwrap().changes();
            let mut pending_keyframe = false;
            while let Some((mut tx, request)) = waiting.recv().await {
                let reply = loop {
                    if signal.has_changed()? {
                        signal.borrow_and_update();
                        pending_keyframe = true;
                    }
                    changes.borrow_and_update();
                    match request {
                        PublisherWait::VideoUpdate {
                            track,
                            requested,
                            applied,
                        } => {
                            let rate = room.bandwidth.lock().unwrap().offer(
                                room.channel,
                                track,
                                requested,
                            );
                            if pending_keyframe || rate != applied {
                                let mut reply = vec![u8::from(pending_keyframe)];
                                reply.extend_from_slice(&rate.to_be_bytes());
                                break Some(reply);
                            }
                        }
                        PublisherWait::KeyframeTarget(track, requested) if pending_keyframe => {
                            let rate = room.bandwidth.lock().unwrap().offer(
                                room.channel,
                                track,
                                requested,
                            );
                            break Some(rate.to_be_bytes().to_vec());
                        }
                        PublisherWait::Keyframe if pending_keyframe => break Some(b"OK".to_vec()),
                        _ => {}
                    }
                    tokio::select! {
                        biased;
                        _ = tx.stopped() => break None,
                        changed = signal.changed() => { changed?; pending_keyframe = true; }
                        changed = changes.changed(), if matches!(request, PublisherWait::VideoUpdate { .. }) => changed?,
                    }
                };
                let Some(reply) = reply else { continue };
                let delivered = timeout(control::IO_TIMEOUT, async {
                    tx.write_all(&reply).await?;
                    tx.finish()?;
                    Ok::<_, anyhow::Error>(tx.stopped().await?.is_none())
                })
                .await;
                if matches!(delivered, Ok(Ok(true))) {
                    pending_keyframe = false;
                }
            }
            Ok(())
        };
        tokio::select! {
            result = reply_to_keyframes => result,
            result = self.control_requests(connection, requests) => result,
        }
    }

    async fn control_requests(
        &mut self,
        connection: &Connection,
        requests: tokio::sync::mpsc::Sender<KeyframeWait>,
    ) -> Result<()> {
        loop {
            let (mut tx, mut rx) = connection.accept_bi().await?;
            let message =
                timeout(control::IO_TIMEOUT, rx.read_to_end(control::MAX_TRACKS + 1)).await??;
            let frames = matches!(self.role, Role::WatchFrames(_));
            let allowed = match (&mut self.role, message.as_slice()) {
                (
                    Role::Watch(current) | Role::WatchFrames(current),
                    [control::SUBSCRIBE, tracks @ ..],
                ) if !self.fixed_subscriptions => {
                    let mut next = tracks.to_vec();
                    next.sort_unstable();
                    next.dedup();
                    for &track in current.iter().filter(|t| !next.contains(t)) {
                        self.room.remove(track, self.id);
                    }
                    if frames {
                        self.room.bandwidth.lock().unwrap().watch(
                            self.id,
                            self.viewer,
                            self.room.channel,
                            &next,
                        );
                    }
                    for &track in next.iter().filter(|t| !current.contains(t)) {
                        self.room
                            .add(track, connection, frames, &self.frame_slots, None);
                    }
                    *current = next;
                    true
                }
                (Role::Watch(tracks) | Role::WatchFrames(tracks), [control::KEYFRAME, track]) => {
                    tracks.contains(track) && {
                        // A viewer with no picture retries periodically. Its
                        // first keyframe may still be crossing the socket.
                        let underway =
                            self.room.subscribers[*track as usize]
                                .load()
                                .iter()
                                .any(|s| {
                                    s.connection.stable_id() == self.id
                                        && s.startup.state.load(Ordering::Relaxed) == SENDING_FIRST
                                });
                        underway || self.room.request_keyframe(*track, frames)
                    }
                }
                (
                    Role::Publish(_) | Role::PublishFrames(_) | Role::PublishVideo(_),
                    [control::NEXT_KEYFRAME],
                ) => {
                    match requests.try_send((tx, PublisherWait::Keyframe)) {
                        Ok(()) => continue,
                        Err(e) => tx = e.into_inner().0,
                    };
                    false
                }
                (
                    Role::PublishFrames(track) | Role::PublishVideo(track),
                    [control::NEXT_KEYFRAME_TARGET, rate @ ..],
                ) if rate.len() == 4 => {
                    let requested = u32::from_be_bytes(rate.try_into()?);
                    match requests.try_send((tx, PublisherWait::KeyframeTarget(*track, requested)))
                    {
                        Ok(()) => continue,
                        Err(e) => tx = e.into_inner().0,
                    }
                    false
                }
                (
                    Role::PublishFrames(track) | Role::PublishVideo(track),
                    [control::NEXT_VIDEO_UPDATE, rates @ ..],
                ) if rates.len() == 8 => {
                    let request = PublisherWait::VideoUpdate {
                        track: *track,
                        requested: u32::from_be_bytes(rates[..4].try_into()?),
                        applied: u32::from_be_bytes(rates[4..].try_into()?),
                    };
                    match requests.try_send((tx, request)) {
                        Ok(()) => continue,
                        Err(e) => tx = e.into_inner().0,
                    }
                    false
                }
                (
                    Role::PublishFrames(track) | Role::PublishVideo(track),
                    [control::VIDEO_TARGET, rate @ ..],
                ) if rate.len() == 4 => {
                    let requested = u32::from_be_bytes(rate.try_into()?);
                    let effective = self.room.bandwidth.lock().unwrap().offer(
                        self.room.channel,
                        *track,
                        requested,
                    );
                    timeout(control::IO_TIMEOUT, tx.write_all(&effective.to_be_bytes())).await??;
                    tx.finish()?;
                    continue;
                }
                _ => false,
            };
            timeout(
                control::IO_TIMEOUT,
                tx.write_all(if allowed { b"OK" } else { b"NO" }),
            )
            .await??;
            tx.finish()?;
        }
    }
}

async fn relay_frames(
    connection: &Connection,
    track: u8,
    room: &Room,
    encoded: bool,
) -> Result<()> {
    let mut reads = JoinSet::new();
    let mut writes = JoinSet::new();
    let mut dropped = 0u64;
    let mut received = 0u64;
    let mut accepting = true;
    let mut next_keyframe_request = Instant::now() + KEYFRAME_RETRY;
    let mut repair_loss = false;
    while accepting || !reads.is_empty() || !writes.is_empty() {
        tokio::select! {
            result = connection.accept_uni(), if accepting && reads.len() < 8 => {
                let mut stream = match result { Ok(s) => s, Err(_) => { accepting = false; continue; } };
                let deadline = Instant::now() + Duration::from_millis(75);
                let frame_id = stream.id().index() + 1;
                let read_deadline = if encoded && frame_id == 1 { deadline + FIRST_KEYFRAME_GRACE } else { deadline };
                reads.spawn(async move {
                    let data = async {
                        let data = timeout_at(read_deadline, stream.read_to_end(frame::MAX_FRAME)).await??;
                        ensure!(data.len() >= 2 && data[0] == track, "invalid frame track or length");
                        Ok::<_, anyhow::Error>(Bytes::from(data))
                    }.await;
                    (data, deadline, frame_id)
                });
            }
            Some(result) = reads.join_next(), if !reads.is_empty() => {
                let (data, deadline, frame_id) = result?;
                let Ok(data) = data else {
                    dropped += 1;
                    if encoded {
                        for target in room.subscribers[track as usize].load().iter().filter(|s| s.frames) {
                            repair_loss |= target.startup.loss(frame_id);
                        }
                    }
                    continue;
                };
                received += 1;
                let keyframe = if encoded { frame::video_keyframe(&data) } else { None };
                let mut needs_keyframe = false;
                for target in room.subscribers[track as usize].load().iter().filter(|s| s.frames) {
                    match target.forward(&data, deadline, keyframe, frame_id, &mut writes) {
                        Forward::Queued => {}
                        Forward::NeedsKeyframe => needs_keyframe = true,
                        Forward::Full => {
                            dropped += 1;
                            repair_loss |= encoded && target.startup.loss(frame_id);
                        }
                    }
                }
                // If the first keyframe was lost on either leg, a new viewer
                // may receive no video at all. Retry even without viewer feedback.
                if needs_keyframe && Instant::now() >= next_keyframe_request {
                    room.request_keyframe(track, true);
                    repair_loss = false;
                    next_keyframe_request = Instant::now() + KEYFRAME_RETRY;
                }
            }
            Some(result) = writes.join_next(), if !writes.is_empty() => {
                let (sent, check_repair) = result?;
                if sent.is_err() {
                    dropped += 1;
                }
                repair_loss |= check_repair;
            }
            _ = tokio::time::sleep_until(next_keyframe_request), if repair_loss => {
                // The first picture can arrive after some of its dependent
                // frames have already expired. Request a fresh reference as
                // soon as the relay knows, without waiting for viewer reordering.
                let mut needs_repair = false;
                for subscriber in room.subscribers[track as usize].load().iter() {
                    needs_repair |= subscriber.startup.take_repair();
                }
                if needs_repair {
                    room.request_keyframe(track, true);
                    next_keyframe_request = Instant::now() + KEYFRAME_RETRY;
                }
                repair_loss = false;
            }
        }
    }
    eprintln!(
        "track={track} frames_received={received} frame_read_or_delivery_failures={}",
        dropped
    );
    Ok(())
}

async fn serve_peer(
    incoming: Incoming,
    room: Arc<Room>,
    key: RoomKey,
    pending: OwnedSemaphorePermit,
) -> Result<()> {
    let deadline = Instant::now() + JOIN_TIMEOUT;
    let connection = timeout_at(deadline, incoming).await??;
    let handshake = timeout_at(deadline, async {
        let (send, mut recv) = connection.accept_bi().await?;
        let request = recv.read_to_end(PREFIX_LEN + 1 + MAX_SUBSCRIPTIONS).await?;
        let membership = if request == b"PING" {
            None
        } else {
            let role = Role::parse(&request, &key)?;
            Some(room.register(
                &connection,
                role,
                Viewer::Calibration(connection.stable_id()),
            )?)
        };
        Ok::<_, anyhow::Error>((send, membership))
    })
    .await;
    drop(pending);
    let (mut reply, membership) = match handshake {
        Ok(Ok(accepted)) => accepted,
        _ => {
            connection.close(1u8.into(), b"join rejected");
            return Ok(());
        }
    };

    let Some(membership) = membership else {
        timeout_at(deadline, reply.write_all(b"PONG")).await??;
        reply.finish()?;
        let _ = timeout_at(deadline, reply.stopped()).await;
        return Ok(());
    };
    timeout_at(deadline, reply.write_all(b"OK")).await??;
    reply.finish()?;
    let role = membership.role.clone();
    let result = run_session(&connection, membership).await;
    let stats = connection.stats();
    eprintln!(
        "calibration_peer={role:?} tx_packets={} tx_lost={} congestion_events={} cwnd_bytes={} rtt_us={} path_mtu={}",
        stats.udp_tx.datagrams,
        stats.path.lost_packets,
        stats.path.congestion_events,
        stats.path.cwnd,
        stats.path.rtt.as_micros(),
        stats.path.current_mtu
    );
    result
}

pub(crate) async fn run_session(
    connection: &Connection,
    mut membership: Membership<'_>,
) -> Result<()> {
    let room = membership.room;
    let result = async {
        let role = membership.role.clone();
        let media = async {
            match &role {
                Role::Publish(track) => {
                    let mut packets = 0u64;
                    let mut send_errors = 0u64;
                    while let Ok(packet) = connection.read_datagram().await {
                        ensure!(
                            (2..=MAX_PACKET).contains(&packet.len()) && packet[0] == *track,
                            "invalid packet"
                        );
                        packets += 1;
                        for target in room.subscribers[*track as usize].load().iter() {
                            if let Some((source, video)) = &target.bound_audio
                                && (source.stable_id() != connection.stable_id() || video.as_ref().is_some_and(|v| v.close_reason().is_some())) {
                                continue;
                            }
                            if target.connection.send_datagram(packet.clone()).is_err() {
                                send_errors += 1;
                            }
                        }
                    }
                    eprintln!(
                        "track={track} datagrams_received={packets} send_errors={send_errors}"
                    );
                    Ok(())
                }
                Role::PublishFrames(track) | Role::PublishVideo(track) =>
                    relay_frames(connection, *track, room, matches!(role, Role::PublishVideo(_))).await,
                Role::Watch(_) | Role::WatchFrames(_) => tokio::select! {
                    _ = connection.closed() => Ok(()),
                    Ok(_) = connection.read_datagram() => bail!("subscriber sent media"),
                    Ok(_) = connection.accept_uni() => bail!("subscriber sent media"),
                },
            }
        };
        tokio::pin!(media);
        tokio::select! {
            result = &mut media => result,
            result = membership.control(connection) => {
                if matches!(connection.close_reason(),Some(quinn::ConnectionError::ApplicationClosed(ref close)) if close.error_code == 0u8.into()) {
                    media.await
                } else { result }
            },
        }
    }
    .await;
    if result.is_err() && connection.close_reason().is_none() {
        connection.close(2u8.into(), b"invalid session data");
    } else {
        connection.close(0u8.into(), b"session ended");
    }
    result
}

pub async fn serve(endpoint: Endpoint, key: RoomKey) {
    serve_with_budget(endpoint, key, None).await
}

pub async fn serve_with_budget(endpoint: Endpoint, key: RoomKey, budget: Option<u32>) {
    let room = Arc::new(Room::new(0, Arc::new(Mutex::new(Bandwidth::new(budget)))));
    let slots = Arc::new(Semaphore::new(16));
    let mut sessions = JoinSet::new();
    while let Some(incoming) = endpoint.accept().await {
        while sessions.try_join_next().is_some() {}
        if !incoming.remote_address_validated() && incoming.may_retry() {
            let _ = incoming.retry();
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let room = room.clone();
        sessions.spawn(async move {
            let _ = serve_peer(incoming, room, key, slot).await;
        });
    }
    sessions.shutdown().await;
}

/// Complete the room join before a sender can publish or a receiver is ready.
pub async fn join(connection: &Connection, role: &Role, key: &RoomKey) -> Result<()> {
    timeout(JOIN_TIMEOUT, async {
        let (mut send, mut recv) = connection.open_bi().await?;
        send.write_all(&role.request(key)).await?;
        send.finish()?;
        ensure!(recv.read_to_end(2).await? == b"OK", "join rejected");
        Ok(())
    })
    .await
    .map_err(|_| anyhow!("room join timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_follow_the_affected_subscriptions_latest_reference() {
        let recipient = Startup::default();
        assert!(!recipient.loss(1));
        recipient
            .repair_until
            .set(Instant::now() + STARTUP_REPAIR_WINDOW)
            .unwrap();
        recipient.anchor.store(4, Ordering::Relaxed);
        recipient.state.store(SENDING_FIRST, Ordering::Relaxed);
        assert!(recipient.loss(5));
        assert!(!recipient.take_repair());
        recipient.state.store(PLAYING, Ordering::Relaxed);
        assert!(recipient.take_repair());
        assert!(!recipient.take_repair());
        recipient.anchor.store(9, Ordering::Relaxed);
        assert!(recipient.loss(8));
        assert!(!recipient.take_repair());
        assert!(recipient.loss(9));
        assert!(recipient.take_repair());
    }
}
