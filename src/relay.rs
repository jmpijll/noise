use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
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
#[cfg(feature = "replay-timing")]
pub(crate) mod replay_timing;
use crate::identity::RoomKey;
use crate::{
    bandwidth::{Bandwidth, Viewer},
    control,
};

const VERSION: &[u8; 4] = b"NS01";
pub(crate) const DEFAULT_MAX_PEERS: usize = 64;
const MAX_SUBSCRIPTIONS: usize = control::MAX_TRACKS;
const PREFIX_LEN: usize = VERSION.len() + 32;
pub const MAX_PACKET: usize = 1100;
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
use frame::{FIRST_KEYFRAME_GRACE, FRAME_BUDGET};
const KEYFRAME_RETRY: Duration = Duration::from_millis(100);
/// Minimum interval between keyframe notifications delivered to one publisher,
/// coalescing bursts across viewers while never dropping pending requests.
const PUBLISHER_KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);
// Help establish motion after a cold keyframe while both TCP legs ramp up.
// Established viewers handle subsequent loss with their own receiver feedback.
const STARTUP_REPAIR_WINDOW: Duration = Duration::from_millis(500);
const MIN_IN_FLIGHT_SLOTS: usize = 16;
const DEFAULT_IN_FLIGHT_SLOTS: usize = 24;
const MAX_IN_FLIGHT_SLOTS: usize = 64;
const RELAY_WAIT_SLOTS: usize = 16;
const MIN_FORWARD_FLOOR: Duration = Duration::from_millis(25);
const MAX_DELTA_READ_BUDGET: Duration = Duration::from_millis(200);
const MAX_KEYFRAME_READ_BUDGET: Duration = Duration::from_millis(325);
const MAX_DELTA_FORWARD_AGE: Duration = Duration::from_millis(225);
const MAX_KEYFRAME_FORWARD_AGE: Duration = Duration::from_millis(350);

/// Rate-aware per-viewer in-flight frame slots for the relay -> viewer hop.
/// Scales with the watched tracks' requested bitrate (capped at 64, never below
/// 16 per track or 24 when rate is not yet known).
pub(crate) fn in_flight_slots(rate_kbps: Option<u32>, tracks: usize) -> usize {
    let by_rate = match rate_kbps {
        Some(kbps) => (kbps as usize / 625).clamp(MIN_IN_FLIGHT_SLOTS, MAX_IN_FLIGHT_SLOTS),
        None => DEFAULT_IN_FLIGHT_SLOTS,
    };
    let by_tracks = tracks
        .max(1)
        .saturating_mul(MIN_IN_FLIGHT_SLOTS)
        .min(MAX_IN_FLIGHT_SLOTS);
    by_rate.max(by_tracks)
}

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
    direct_viewer: bool,
    in_flight: Arc<Semaphore>,
    wait_slots: Arc<Semaphore>,
    slot_capacity: Arc<AtomicUsize>,
    startup: Arc<Startup>,
    // Retaining this handle prevents reuse of the publisher's stable_id.
    bound_audio: Option<(Connection, Option<Connection>)>,
    /// Video payload counter for the owner health page; `None` for host-local
    /// rendition workers, the browser gateway's leg (the gateway counts what
    /// it actually sends) and calibration rooms. One relaxed add per frame.
    egress: Option<&'static crate::health::EgressMeter>,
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

fn grow_slot_capacity(capacity: &AtomicUsize, sem: &Semaphore, target: usize) {
    let target = target.clamp(MIN_IN_FLIGHT_SLOTS, MAX_IN_FLIGHT_SLOTS);
    let mut cur = capacity.load(Ordering::Relaxed);
    while target > cur {
        match capacity.compare_exchange_weak(cur, target, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => {
                sem.add_permits(target - cur);
                return;
            }
            Err(actual) => cur = actual,
        }
    }
}

// A gateway estimate covers only WebRTC legs. Don't constrain an
// unmeasured direct receiver to another receiver's link.
fn downstream_hint(has_direct_viewer: bool, estimate: impl FnOnce() -> Option<u32>) -> u32 {
    if has_direct_viewer { 0 } else { estimate().unwrap_or_default() }
}

#[derive(Clone, Copy)]
struct FrameMeta {
    accepted_at: Instant,
    now: Instant,
    keyframe: Option<bool>,
    frame_id: u64,
    kf_batch: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteOutcome {
    Confirmed,
    Unconfirmed,
    Failed,
}

fn delta_read_budget(min_rtt: Duration) -> Duration {
    // Loopback/LAN stays at 75 ms; WAN links earn up to ~3 extra RTT rounds
    // for multi-round deltas on an app-limited cwnd, capped at 200 ms.
    let wan = min_rtt
        .saturating_mul(3)
        .saturating_add(Duration::from_millis(25));
    FRAME_BUDGET.max(wan).min(MAX_DELTA_READ_BUDGET)
}

fn keyframe_read_budget(min_rtt: Duration) -> Duration {
    let base = FRAME_BUDGET + FIRST_KEYFRAME_GRACE;
    let wan = min_rtt
        .saturating_mul(4)
        .saturating_add(Duration::from_millis(25));
    base.max(wan).min(MAX_KEYFRAME_READ_BUDGET)
}

fn forward_deadline(
    accepted_at: Instant,
    now: Instant,
    first: bool,
    keyframe: Option<bool>,
    bytes: usize,
    min_rtt: Duration,
    cwnd: u64,
) -> Instant {
    if first {
        let anchored = accepted_at + FRAME_BUDGET + FIRST_KEYFRAME_GRACE;
        let floor = now + FRAME_BUDGET;
        return anchored
            .max(floor)
            .min(accepted_at + MAX_KEYFRAME_FORWARD_AGE);
    }
    if keyframe == Some(true) {
        let extra = frame::keyframe_extra_budget(bytes, min_rtt, cwnd, FRAME_BUDGET);
        let anchored = accepted_at + FRAME_BUDGET + extra;
        let floor = now + MIN_FORWARD_FLOOR + extra;
        let ceiling = if extra.is_zero() {
            MAX_DELTA_FORWARD_AGE
        } else {
            MAX_KEYFRAME_FORWARD_AGE
        };
        return anchored.max(floor).min(accepted_at + ceiling);
    }
    let anchored = accepted_at + FRAME_BUDGET;
    let floor = now + MIN_FORWARD_FLOOR;
    anchored.max(floor).min(accepted_at + MAX_DELTA_FORWARD_AGE)
}

fn apply_write_startup(
    startup: &Startup,
    establishing: bool,
    first: bool,
    keyframe: Option<bool>,
    frame_id: u64,
    outcome: WriteOutcome,
) -> bool {
    if establishing {
        if outcome == WriteOutcome::Confirmed {
            startup.state.store(PLAYING, Ordering::Relaxed);
        } else if first {
            // Another keyframe can succeed before this write times out. Never
            // unlock deltas on an unconfirmed or failed first keyframe.
            let _ = startup.state.compare_exchange(
                SENDING_FIRST,
                WAITING,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }
    match outcome {
        WriteOutcome::Failed => keyframe.is_some() && startup.loss(frame_id),
        WriteOutcome::Confirmed => establishing,
        // An ACK-only timeout after finish() already reset the stream to bound
        // memory; do not feed it into startup repair loops.
        WriteOutcome::Unconfirmed => false,
    }
}

impl Subscriber {
    fn grow_slots(&self, target: usize) {
        grow_slot_capacity(&self.slot_capacity, &self.in_flight, target);
    }

    fn forward(
        &self,
        data: &Bytes,
        meta: FrameMeta,
        writes: &mut JoinSet<(WriteOutcome, bool, Option<u64>)>,
    ) -> Forward {
        if meta.keyframe.is_some() {
            self.startup
                .repair_until
                .get_or_init(|| Instant::now() + STARTUP_REPAIR_WINDOW);
        }
        if meta.keyframe == Some(false) && self.startup.state.load(Ordering::Relaxed) == WAITING {
            return Forward::NeedsKeyframe;
        }
        let first = meta.keyframe == Some(true)
            && self
                .startup
                .state
                .compare_exchange(WAITING, SENDING_FIRST, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
        let slot = self.in_flight.clone().try_acquire_owned().ok();
        // When all in-flight slots are momentarily busy, apply bounded
        // backpressure up to `deadline` instead of dropping immediately into
        // `Forward::Full` and causing a sequence gap.
        let waiter = if slot.is_none() && !first {
            match self.wait_slots.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => return Forward::Full,
            }
        } else {
            None
        };
        let startup = self.startup.clone();
        if meta.keyframe == Some(true) && startup.active() {
            startup.anchor.fetch_max(meta.frame_id, Ordering::Relaxed);
        }
        let establishing =
            meta.keyframe == Some(true) && startup.state.load(Ordering::Relaxed) != PLAYING;
        let conn = self.connection.clone();
        let data = data.clone();
        let egress = self.egress;
        let slots = self.in_flight.clone();
        let path = self.connection.stats().path;
        let deadline = forward_deadline(
            meta.accepted_at,
            meta.now,
            first,
            meta.keyframe,
            data.len(),
            path.min_rtt,
            path.cwnd,
        );
        writes.spawn(async move {
            let result = async {
                let _slot = match slot {
                    Some(slot) => slot,
                    None => {
                        let acquired = timeout_at(deadline, slots.acquire_owned()).await??;
                        drop(waiter);
                        acquired
                    }
                };
                let len = data.len();
                let delivered = frame::send_with_hint(&conn, data, deadline, meta.keyframe).await?;
                if delivered == frame::ForwardOutcome::Confirmed
                    && let Some(egress) = egress
                {
                    egress.add(len);
                }
                Ok::<_, anyhow::Error>(delivered)
            }
            .await;
            let outcome = match result {
                Ok(frame::ForwardOutcome::Confirmed) => WriteOutcome::Confirmed,
                Ok(frame::ForwardOutcome::Unconfirmed) => WriteOutcome::Unconfirmed,
                Err(_) => WriteOutcome::Failed,
            };
            let check_repair = apply_write_startup(
                &startup,
                establishing,
                first,
                meta.keyframe,
                meta.frame_id,
                outcome,
            );
            (outcome, check_repair, meta.kf_batch)
        });
        Forward::Queued
    }
}

/// Coordinates keyframe requests for one publisher across viewers and clears
/// coalesced pending requests when a keyframe is successfully forwarded to
/// every current video subscriber, while preserving retries after that frame.
struct KeyframeSignal {
    requested: AtomicU64,
    satisfied: AtomicU64,
    notify: watch::Sender<u64>,
}

impl KeyframeSignal {
    fn new() -> (Arc<Self>, watch::Receiver<u64>) {
        let (notify, rx) = watch::channel(0);
        (
            Arc::new(Self {
                requested: AtomicU64::new(0),
                satisfied: AtomicU64::new(0),
                notify,
            }),
            rx,
        )
    }

    fn request(&self) {
        let seq = self.requested.fetch_add(1, Ordering::AcqRel) + 1;
        self.notify.send_replace(seq);
    }

    fn snapshot(&self) -> u64 {
        self.requested.load(Ordering::Acquire)
    }

    fn pending(&self) -> Option<u64> {
        let req = self.snapshot();
        (req > self.satisfied.load(Ordering::Acquire)).then_some(req)
    }

    fn mark_satisfied(&self, seq: u64) {
        self.satisfied.fetch_max(seq, Ordering::AcqRel);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BatchOutcome {
    Pending,
    Succeeded(u64),
    Failed,
}

struct KeyframeForwardBatch {
    request_seq: u64,
    remaining: usize,
    all_ok: bool,
}

impl KeyframeForwardBatch {
    fn new(request_seq: u64, queued: usize) -> Self {
        Self {
            request_seq,
            remaining: queued,
            all_ok: true,
        }
    }

    fn complete(&mut self, ok: bool) -> BatchOutcome {
        if !ok {
            self.all_ok = false;
        }
        self.remaining = self.remaining.saturating_sub(1);
        if self.remaining > 0 {
            BatchOutcome::Pending
        } else if self.all_ok {
            BatchOutcome::Succeeded(self.request_seq)
        } else {
            BatchOutcome::Failed
        }
    }
}

pub(crate) struct Room {
    channel: i64,
    bandwidth: Arc<Mutex<Bandwidth>>,
    publishers: Mutex<HashMap<u8, (bool, Arc<KeyframeSignal>)>>,
    subscribers: [ArcSwap<Vec<Subscriber>>; 256],
    active: Arc<Semaphore>,
    egress: Option<&'static crate::health::EgressMeter>,
    metrics: Option<&'static crate::health::StreamMetrics>,
}

/// Callback invoked with the updated track list on in-place subscription changes.
pub(crate) type SubscribeHook = Box<dyn Fn(&[u8]) + Send + Sync>;

pub(crate) struct Membership {
    room: Arc<Room>,
    id: usize,
    viewer: Viewer,
    role: Role,
    /// Whether this member's video counts as egress (see `register`).
    counted: bool,
    keyframe: Option<(Arc<KeyframeSignal>, watch::Receiver<u64>)>,
    frame_slots: Arc<Semaphore>,
    wait_slots: Arc<Semaphore>,
    slot_capacity: Arc<AtomicUsize>,
    fixed_subscriptions: bool,
    /// Told the new track list when this watcher changes its subscriptions
    /// in place (the host's live-peer record and viewer counts follow).
    on_subscribe: Option<SubscribeHook>,
    /// When `true`, the host drops incoming audio datagrams for this publisher
    /// instead of forwarding them to subscribers (server-mute).
    server_muted: Option<Arc<AtomicBool>>,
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
        Self::with_max_peers(channel, bandwidth, DEFAULT_MAX_PEERS)
    }

    pub(crate) fn with_max_peers(
        channel: i64,
        bandwidth: Arc<Mutex<Bandwidth>>,
        max_peers: usize,
    ) -> Self {
        Self {
            channel,
            bandwidth,
            publishers: Mutex::new(HashMap::new()),
            subscribers: std::array::from_fn(|_| ArcSwap::from_pointee(Vec::new())),
            active: Arc::new(Semaphore::new(max_peers.max(1))),
            egress: None,
            metrics: None,
        }
    }

    /// Count video payload delivered to this room's viewers in `meter`.
    pub(crate) fn counting(mut self, meter: &'static crate::health::EgressMeter) -> Self {
        self.egress = Some(meter);
        self
    }

    /// Record relay drop counters in `metrics` for the owner health page.
    pub(crate) fn with_metrics(mut self, metrics: &'static crate::health::StreamMetrics) -> Self {
        self.metrics = Some(metrics);
        self
    }

    fn desired_slots_for(&self, bw: &Bandwidth, tracks: &[u8]) -> usize {
        let mut total = 0u32;
        let mut any = false;
        for &track in tracks {
            if let Some(kbps) = bw.requested(self.channel, track) {
                total = total.saturating_add(kbps);
                any = true;
            }
        }
        in_flight_slots(any.then_some(total), tracks.len())
    }

    /// `counted`: whether video this member watches is egress. Not for a
    /// host-local rendition worker or the browser gateway's own leg.
    pub(crate) fn register(
        self: &Arc<Self>,
        connection: &Connection,
        role: Role,
        viewer: Viewer,
        counted: bool,
    ) -> Result<Membership> {
        let slot = self
            .active
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("server busy"))?;
        let mut keyframe = None;
        let mut initial_slots = DEFAULT_IN_FLIGHT_SLOTS;
        if let Role::WatchFrames(tracks) = &role {
            let bw = self.bandwidth.lock().unwrap();
            initial_slots = self.desired_slots_for(&bw, tracks);
        }
        let frame_slots = Arc::new(Semaphore::new(initial_slots));
        let wait_slots = Arc::new(Semaphore::new(RELAY_WAIT_SLOTS));
        let slot_capacity = Arc::new(AtomicUsize::new(initial_slots));
        match &role {
            Role::Publish(track) | Role::PublishFrames(track) | Role::PublishVideo(track) => {
                let mut publishers = self.publishers.lock().unwrap();
                ensure!(!publishers.contains_key(track), "track already in use");
                let (kf_signal, rx) = KeyframeSignal::new();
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
                    kf_signal.request();
                }
                publishers.insert(*track, (frames, kf_signal.clone()));
                // A committed rate belonged to the previous publication.
                self.bandwidth
                    .lock()
                    .unwrap()
                    .published(self.channel, *track);
                keyframe = Some((kf_signal, rx));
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
                    self.add(
                        *track,
                        connection,
                        frames,
                        &frame_slots,
                        &wait_slots,
                        &slot_capacity,
                        None,
                        counted,
                    );
                }
            }
        }
        Ok(Membership {
            room: self.clone(),
            id: connection.stable_id(),
            viewer,
            role,
            counted,
            keyframe,
            frame_slots,
            wait_slots,
            slot_capacity,
            fixed_subscriptions: false,
            on_subscribe: None,
            server_muted: None,
            _slot: slot,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        &self,
        track: u8,
        connection: &Connection,
        frames: bool,
        slots: &Arc<Semaphore>,
        wait_slots: &Arc<Semaphore>,
        slot_capacity: &Arc<AtomicUsize>,
        bound_audio: Option<(Connection, Option<Connection>)>,
        counted: bool,
    ) {
        let subscriber = Subscriber {
            connection: connection.clone(),
            frames,
            direct_viewer: frames && counted,
            in_flight: slots.clone(),
            wait_slots: wait_slots.clone(),
            slot_capacity: slot_capacity.clone(),
            startup: Arc::default(),
            bound_audio,
            egress: self.egress.filter(|_| frames && counted),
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
            publisher.request();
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

impl Membership {
    pub(crate) fn freeze_subscriptions(&mut self) {
        self.fixed_subscriptions = true;
    }

    /// Call `hook` with the new track list after each in-place
    /// subscription change.
    pub(crate) fn on_subscribe(&mut self, hook: SubscribeHook) {
        self.on_subscribe = Some(hook);
    }

    /// Attach a live server-mute flag to an audio publisher; while `true`, the
    /// host stops forwarding its mic datagrams to subscribers.
    pub(crate) fn set_server_muted(&mut self, flag: Arc<AtomicBool>) {
        self.server_muted = Some(flag);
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
            &self.wait_slots,
            &self.slot_capacity,
            Some((source.clone(), video.cloned())),
            false,
        );
    }
}

impl Drop for Membership {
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
    VideoUpdate {
        track: u8,
        requested: u32,
        applied: u32,
    },
}
type KeyframeWait = (quinn::SendStream, PublisherWait);

impl Membership {
    async fn control(&mut self, connection: &Connection) -> Result<()> {
        let signal = self.keyframe.take();
        let (requests, mut waiting) = tokio::sync::mpsc::channel::<KeyframeWait>(1);
        let room = self.room.clone();
        let reply_to_keyframes = async {
            let Some((kf_signal, mut signal)) = signal else {
                return std::future::pending::<Result<()>>().await;
            };
            let mut changes = room.bandwidth.lock().unwrap().changes();
            let mut last_keyframe_delivered: Option<Instant> = None;
            while let Some((mut tx, request)) = waiting.recv().await {
                let reply = loop {
                    if signal.has_changed()? {
                        signal.borrow_and_update();
                    }
                    changes.borrow_and_update();
                    let pending_seq = kf_signal.pending();
                    let next_kf_at =
                        last_keyframe_delivered.map(|at| at + PUBLISHER_KEYFRAME_INTERVAL);
                    let kf_ready = next_kf_at.is_none_or(|until| Instant::now() >= until);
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
                            let emit_kf = pending_seq.is_some() && kf_ready;
                            if emit_kf || rate != applied {
                                let mut reply = vec![u8::from(emit_kf)];
                                reply.extend_from_slice(&rate.to_be_bytes());
                                break Some((reply, pending_seq.filter(|_| emit_kf)));
                            }
                        }
                        PublisherWait::Keyframe if pending_seq.is_some() && kf_ready => {
                            break Some((b"OK".to_vec(), pending_seq));
                        }
                        _ => {}
                    }
                    tokio::select! {
                        biased;
                        _ = tx.stopped() => break None,
                        changed = signal.changed() => { changed?; }
                        changed = changes.changed(), if matches!(request, PublisherWait::VideoUpdate { .. }) => changed?,
                        _ = tokio::time::sleep_until(next_kf_at.unwrap_or_else(Instant::now)), if pending_seq.is_some() && !kf_ready => {}
                    }
                };
                let Some((reply, emitted_seq)) = reply else {
                    continue;
                };
                let delivered = timeout(control::IO_TIMEOUT, async {
                    tx.write_all(&reply).await?;
                    tx.finish()?;
                    Ok::<_, anyhow::Error>(tx.stopped().await?.is_none())
                })
                .await;
                if matches!(delivered, Ok(Ok(true)))
                    && let Some(seq) = emitted_seq
                {
                    kf_signal.mark_satisfied(seq);
                    last_keyframe_delivered = Some(Instant::now());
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
                        let desired = {
                            let mut bw = self.room.bandwidth.lock().unwrap();
                            bw.watch(self.id, self.viewer, self.room.channel, &next);
                            self.room.desired_slots_for(&bw, &next)
                        };
                        grow_slot_capacity(&self.slot_capacity, &self.frame_slots, desired);
                    }
                    for &track in next.iter().filter(|t| !current.contains(t)) {
                        self.room.add(
                            track,
                            connection,
                            frames,
                            &self.frame_slots,
                            &self.wait_slots,
                            &self.slot_capacity,
                            None,
                            self.counted,
                        );
                    }
                    *current = next;
                    if let Some(hook) = &self.on_subscribe {
                        hook(current);
                    }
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
                    [control::VIEWER_HINT] | [control::VIEWER_HINT, 1],
                ) => {
                    let direct = self.room.subscribers[*track as usize]
                        .load().iter().any(|s| s.direct_viewer);
                    let (grant, gateway) = {
                        let mut bw = self.room.bandwidth.lock().unwrap();
                        let grant = bw.allocation(self.room.channel, *track).map_or(0, |a| a.effective_kbps);
                        (grant, bw.gateway.upgrade())
                    };
                    // Browser watch legs otherwise probe only from rates already
                    // delivered, so a raised grant would climb one probe at a time.
                    // Old clients also poll in Manual mode. Only the extended
                    // Auto request may trigger a temporary cut and drain.
                    let adaptive = !direct && message.len() == 2;
                    let estimate = gateway.and_then(|gateway| {
                        gateway.viewer_hint(self.room.channel, *track, grant, adaptive)
                    });
                    let hint = downstream_hint(direct, || estimate);
                    // A viewer hint is advisory. A cancelled read must not tear
                    // down the publisher or hold up its keyframe requests.
                    if let Ok(Ok(())) = timeout(Duration::from_millis(250), tx.write_all(&hint.to_be_bytes())).await {
                        let _ = tx.finish();
                    }
                    continue;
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

async fn read_relay_frame(
    mut stream: quinn::RecvStream,
    track: u8,
    encoded: bool,
    frame_id: u64,
    base_deadline: Instant,
    keyframe_deadline: Instant,
) -> Result<Bytes> {
    if !encoded || frame_id == 1 {
        let read_deadline = if encoded {
            keyframe_deadline
        } else {
            base_deadline
        };
        let data = timeout_at(read_deadline, stream.read_to_end(frame::MAX_FRAME)).await??;
        ensure!(
            data.len() >= 2 && data[0] == track,
            "invalid frame track or length"
        );
        return Ok(Bytes::from(data));
    }
    // Inspect the 4-byte header prefix within the base deadline so subsequent
    // large keyframes earn the bounded keyframe read budget while deltas and
    // malformed streams stay strictly bounded to FRAME_BUDGET.
    let mut header = [0u8; 4];
    let mut filled = 0usize;
    let mut eof = false;
    timeout_at(base_deadline, async {
        while filled < header.len() {
            match stream.read(&mut header[filled..]).await? {
                Some(0) | None => {
                    eof = true;
                    break;
                }
                Some(n) => filled += n,
            }
        }
        Ok::<_, quinn::ReadError>(())
    })
    .await??;
    ensure!(
        filled >= 2 && header[0] == track,
        "invalid frame track or length"
    );
    if eof {
        return Ok(Bytes::copy_from_slice(&header[..filled]));
    }
    let read_deadline = if frame::video_keyframe_prefix(&header[..filled]) {
        keyframe_deadline
    } else {
        base_deadline
    };
    let rest =
        timeout_at(read_deadline, stream.read_to_end(frame::MAX_FRAME - filled)).await??;
    let mut data = Vec::with_capacity(filled + rest.len());
    data.extend_from_slice(&header[..filled]);
    data.extend_from_slice(&rest);
    Ok(Bytes::from(data))
}

async fn relay_frames(
    connection: &Connection,
    track: u8,
    room: &Room,
    encoded: bool,
    keyframe_signal: Option<Arc<KeyframeSignal>>,
) -> Result<()> {
    let mut reads = JoinSet::new();
    let mut writes = JoinSet::new();
    let mut kf_batches: HashMap<u64, KeyframeForwardBatch> = HashMap::new();
    let mut read_drops = 0u64;
    let mut full_drops = 0u64;
    let mut delivery_drops = 0u64;
    let mut unconfirmed_deliveries = 0u64;
    let mut received = 0u64;
    let mut accepting = true;
    let mut next_keyframe_request = Instant::now() + KEYFRAME_RETRY;
    let mut repair_loss = false;
    let mut track_slots_target = DEFAULT_IN_FLIGHT_SLOTS;
    let mut next_slot_check = Instant::now();
    while accepting || !reads.is_empty() || !writes.is_empty() {
        tokio::select! {
            result = connection.accept_uni(), if accepting && reads.len() < 8 => {
                let stream = match result { Ok(s) => s, Err(_) => { accepting = false; continue; } };
                let accepted_at = Instant::now();
                let pub_min_rtt = connection.stats().path.min_rtt;
                let base_deadline = accepted_at + delta_read_budget(pub_min_rtt);
                let keyframe_deadline = accepted_at + keyframe_read_budget(pub_min_rtt);
                let frame_id = stream.id().index() + 1;
                reads.spawn(async move {
                    let data = read_relay_frame(
                        stream,
                        track,
                        encoded,
                        frame_id,
                        base_deadline,
                        keyframe_deadline,
                    )
                    .await;
                    (data, accepted_at, frame_id)
                });
            }
            Some(result) = reads.join_next(), if !reads.is_empty() => {
                let (data, accepted_at, frame_id) = result?;
                let Ok(data) = data else {
                    read_drops += 1;
                    if let Some(m) = room.metrics {
                        m.inc_relay_read_drops();
                    }
                    if encoded {
                        for target in room.subscribers[track as usize].load().iter().filter(|s| s.frames) {
                            repair_loss |= target.startup.loss(frame_id);
                        }
                    }
                    continue;
                };
                received += 1;
                let now = Instant::now();
                if now >= next_slot_check {
                    next_slot_check = now + Duration::from_secs(1);
                    let req = room.bandwidth.lock().unwrap().requested(room.channel, track);
                    track_slots_target = in_flight_slots(req, 1);
                }
                let keyframe = if encoded { frame::video_keyframe(&data) } else { None };
                let track_kf = keyframe == Some(true) && keyframe_signal.is_some();
                // Snapshot requested generation BEFORE loading subscribers so any
                // subscriber that joined and incremented `requested <= kf_snap`
                // is guaranteed to be included in `subscribers` below.
                let kf_snap = if track_kf {
                    keyframe_signal.as_ref().and_then(|s| s.pending()).unwrap_or(0)
                } else {
                    0
                };
                let kf_batch = (track_kf && kf_snap > 0).then_some(frame_id);
                let subscribers = room.subscribers[track as usize].load();
                let mut needs_keyframe = false;
                let mut kf_queued = 0usize;
                let mut kf_failed = false;
                let meta = FrameMeta {
                    accepted_at,
                    now,
                    keyframe,
                    frame_id,
                    kf_batch,
                };
                for target in subscribers.iter().filter(|s| s.frames) {
                    if target.slot_capacity.load(Ordering::Relaxed) < track_slots_target {
                        target.grow_slots(track_slots_target);
                    }
                    match target.forward(&data, meta, &mut writes) {
                        Forward::Queued => {
                            if kf_batch.is_some() {
                                kf_queued += 1;
                            }
                        }
                        Forward::NeedsKeyframe => {
                            needs_keyframe = true;
                            if kf_batch.is_some() {
                                kf_failed = true;
                            }
                        }
                        Forward::Full => {
                            full_drops += 1;
                            if let Some(m) = room.metrics {
                                m.inc_relay_full_drops();
                            }
                            repair_loss |= encoded && target.startup.loss(frame_id);
                            if kf_batch.is_some() {
                                kf_failed = true;
                            }
                        }
                    }
                }
                if let Some(batch_id) = kf_batch
                    && kf_queued > 0
                    && !kf_failed
                {
                    kf_batches.insert(batch_id, KeyframeForwardBatch::new(kf_snap, kf_queued));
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
                let (outcome, check_repair, kf_batch) = result?;
                match outcome {
                    WriteOutcome::Confirmed => {}
                    WriteOutcome::Unconfirmed => {
                        unconfirmed_deliveries += 1;
                        if let Some(m) = room.metrics {
                            m.inc_relay_unconfirmed_deliveries();
                        }
                    }
                    WriteOutcome::Failed => {
                        delivery_drops += 1;
                        if let Some(m) = room.metrics {
                            m.inc_relay_delivery_drops();
                        }
                    }
                }
                if let Some(batch_id) = kf_batch
                    && let Some(batch) = kf_batches.get_mut(&batch_id)
                {
                    // Only confirmed delivery satisfies a coalesced keyframe request.
                    match batch.complete(outcome == WriteOutcome::Confirmed) {
                        BatchOutcome::Pending => {}
                        BatchOutcome::Succeeded(seq) => {
                            kf_batches.remove(&batch_id);
                            if let Some(signal) = &keyframe_signal {
                                signal.mark_satisfied(seq);
                            }
                        }
                        BatchOutcome::Failed => {
                            kf_batches.remove(&batch_id);
                        }
                    }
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
    let dropped = read_drops + full_drops + delivery_drops;
    eprintln!(
        "track={track} frames_received={received} frame_read_or_delivery_failures={dropped} (read={read_drops} full={full_drops} delivery={delivery_drops} unconfirmed={unconfirmed_deliveries})"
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
                false,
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
    mut membership: Membership,
) -> Result<()> {
    let room = membership.room.clone();
    let result = async {
        let role = membership.role.clone();
        let server_muted = membership.server_muted.clone();
        let keyframe_signal = membership.keyframe.as_ref().map(|(signal, _)| signal.clone());
        let media = async {
            match &role {
                Role::Publish(track) => {
                    let mut packets = 0u64;
                    let mut send_errors = 0u64;
                    #[cfg(feature = "replay-timing")]
                    let mut timing = replay_timing::Timing::local(connection, *track, 0);
                    while let Ok(packet) = connection.read_datagram().await {
                        ensure!(
                            (2..=MAX_PACKET).contains(&packet.len()) && packet[0] == *track,
                            "invalid packet"
                        );
                        packets += 1;
                        #[cfg(feature = "replay-timing")]
                        if let Some(timing) = timing.as_mut() {
                            timing.arrival();
                        }
                        if server_muted
                            .as_ref()
                            .is_some_and(|flag| flag.load(Ordering::Acquire))
                        {
                            continue;
                        }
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
                    relay_frames(
                        connection,
                        *track,
                        &room,
                        matches!(role, Role::PublishVideo(_)),
                        keyframe_signal,
                    )
                    .await,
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
    serve_room(endpoint, key, room).await
}

pub async fn serve_with_metrics(
    endpoint: Endpoint,
    key: RoomKey,
    budget: Option<u32>,
    metrics: &'static crate::health::StreamMetrics,
) {
    let room = Arc::new(
        Room::new(0, Arc::new(Mutex::new(Bandwidth::new(budget)))).with_metrics(metrics),
    );
    serve_room(endpoint, key, room).await
}

async fn serve_room(endpoint: Endpoint, key: RoomKey, room: Arc<Room>) {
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
    fn direct_watchers_are_not_throttled_by_a_lone_browser() {
        assert_eq!(downstream_hint(true, || Some(2_000)), 0);
        assert_eq!(downstream_hint(false, || Some(2_000)), 2_000);
        assert_eq!(downstream_hint(false, || None), 0);
    }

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

    #[test]
    fn keyframe_signal_clears_coalesced_duplicate_after_forward_and_preserves_later_retries() {
        let (signal, mut rx) = KeyframeSignal::new();
        assert_eq!(signal.pending(), None);

        // Viewer 1 requests a keyframe and the publisher receives it immediately.
        signal.request();
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();
        let first_seq = signal.pending().expect("first request pending");
        signal.mark_satisfied(first_seq);
        assert_eq!(signal.pending(), None);

        // Viewer 2 requests during the 500 ms cooldown before the keyframe arrives.
        signal.request();
        let dup_seq = signal.pending().expect("second request coalesced");
        assert_eq!(dup_seq, 2);

        // Publisher's keyframe arrives and snapshots `requested == 2` before
        // forwarding to both viewers; once both writes succeed, the coalesced
        // duplicate is cleared so no redundant 500 ms request fires.
        let snap = signal.snapshot();
        assert_eq!(snap, 2);
        signal.mark_satisfied(snap);
        assert_eq!(signal.pending(), None);

        // A retry arriving AFTER that keyframe snapshot (e.g. lost on downlink)
        // advances `requested` past `satisfied` and MUST be preserved.
        signal.request();
        assert_eq!(signal.pending(), Some(3));
        // Late completion of an older snapshot cannot erase the newer retry.
        signal.mark_satisfied(snap);
        assert_eq!(signal.pending(), Some(3));
    }

    #[test]
    fn keyframe_forward_batch_requires_all_subscribers_to_succeed() {
        let mut ok_batch = KeyframeForwardBatch::new(7, 2);
        assert_eq!(ok_batch.complete(true), BatchOutcome::Pending);
        assert_eq!(ok_batch.complete(true), BatchOutcome::Succeeded(7));

        let mut partial_fail = KeyframeForwardBatch::new(9, 2);
        assert_eq!(partial_fail.complete(true), BatchOutcome::Pending);
        assert_eq!(partial_fail.complete(false), BatchOutcome::Failed);

        let mut early_fail = KeyframeForwardBatch::new(11, 2);
        assert_eq!(early_fail.complete(false), BatchOutcome::Pending);
        assert_eq!(early_fail.complete(true), BatchOutcome::Failed);
    }

    #[test]
    fn read_budgets_keep_lan_tight_and_bound_wan_multi_round_transfers() {
        let ms = Duration::from_millis;
        assert_eq!(delta_read_budget(ms(1)), FRAME_BUDGET);
        assert_eq!(delta_read_budget(ms(10)), FRAME_BUDGET);
        assert_eq!(delta_read_budget(ms(40)), ms(145));
        assert_eq!(delta_read_budget(ms(60)), MAX_DELTA_READ_BUDGET);
        assert_eq!(delta_read_budget(ms(120)), MAX_DELTA_READ_BUDGET);

        assert_eq!(keyframe_read_budget(ms(1)), FRAME_BUDGET + FIRST_KEYFRAME_GRACE);
        assert_eq!(keyframe_read_budget(ms(40)), FRAME_BUDGET + FIRST_KEYFRAME_GRACE);
        assert_eq!(keyframe_read_budget(ms(60)), ms(265));
        assert_eq!(keyframe_read_budget(ms(120)), MAX_KEYFRAME_READ_BUDGET);
    }

    #[test]
    fn forward_deadline_anchors_deltas_to_accept_time_and_caps_total_residence() {
        let accepted = Instant::now();
        let ms = Duration::from_millis;
        // Fast loopback read (1 ms): deltas stay anchored to accepted + 75 ms.
        assert_eq!(
            forward_deadline(accepted, accepted + ms(1), false, Some(false), 118_000, ms(1), 64 * 1024),
            accepted + FRAME_BUDGET
        );
        // After a slow WAN read (90 ms), deltas get only the tight 25 ms write floor,
        // capped at MAX_DELTA_FORWARD_AGE (225 ms from accept).
        assert_eq!(
            forward_deadline(accepted, accepted + ms(90), false, Some(false), 118_000, ms(40), 64 * 1024),
            accepted + ms(115)
        );
        assert_eq!(
            forward_deadline(accepted, accepted + ms(210), false, Some(false), 118_000, ms(80), 64 * 1024),
            accepted + MAX_DELTA_FORWARD_AGE
        );
        // First keyframe stays at accepted + 225 ms on fast read and caps at 350 ms.
        assert_eq!(
            forward_deadline(accepted, accepted + ms(1), true, Some(true), 64 * 1024, ms(1), 64 * 1024),
            accepted + FRAME_BUDGET + FIRST_KEYFRAME_GRACE
        );
        assert_eq!(
            forward_deadline(accepted, accepted + ms(310), true, Some(true), 500_000, ms(120), 24 * 1024),
            accepted + MAX_KEYFRAME_FORWARD_AGE
        );
        // Subsequent small keyframe stays strictly anchored at 75 ms on loopback.
        assert_eq!(
            forward_deadline(accepted, accepted + ms(1), false, Some(true), 64 * 1024 + 8, ms(1), 64 * 1024),
            accepted + FRAME_BUDGET
        );
        // Subsequent 180 KB keyframe scales with cwnd rounds and min_rtt, capped at 350 ms total.
        assert_eq!(
            forward_deadline(accepted, accepted + ms(1), false, Some(true), 180_000, ms(1), 64 * 1024),
            accepted + ms(144)
        );
        assert_eq!(
            forward_deadline(accepted, accepted + ms(1), false, Some(true), 180_000, ms(30), 24 * 1024),
            accepted + FRAME_BUDGET + FIRST_KEYFRAME_GRACE
        );
        assert_eq!(
            forward_deadline(accepted, accepted + ms(220), false, Some(true), 500_000, ms(120), 24 * 1024),
            accepted + MAX_KEYFRAME_FORWARD_AGE
        );
    }

    #[test]
    fn unconfirmed_delivery_never_unlocks_startup_or_triggers_loss_loop() {
        let startup = Startup::default();
        startup
            .repair_until
            .set(Instant::now() + STARTUP_REPAIR_WINDOW)
            .unwrap();
        startup.state.store(SENDING_FIRST, Ordering::Relaxed);
        startup.anchor.store(1, Ordering::Relaxed);

        // Unconfirmed first keyframe reverts SENDING_FIRST -> WAITING (does NOT
        // unlock PLAYING) and does NOT record startup.loss.
        assert!(!apply_write_startup(
            &startup,
            true,
            true,
            Some(true),
            1,
            WriteOutcome::Unconfirmed
        ));
        assert_eq!(startup.state.load(Ordering::Relaxed), WAITING);
        assert!(!startup.take_repair());

        // Confirmed keyframe unlocks PLAYING and wakes repair check.
        startup.state.store(SENDING_FIRST, Ordering::Relaxed);
        assert!(apply_write_startup(
            &startup,
            true,
            true,
            Some(true),
            2,
            WriteOutcome::Confirmed
        ));
        assert_eq!(startup.state.load(Ordering::Relaxed), PLAYING);

        // Unconfirmed delta does NOT trigger startup.loss, whereas Failed delta DOES.
        assert!(!apply_write_startup(
            &startup,
            false,
            false,
            Some(false),
            3,
            WriteOutcome::Unconfirmed
        ));
        assert!(!startup.take_repair());
        assert!(apply_write_startup(
            &startup,
            false,
            false,
            Some(false),
            4,
            WriteOutcome::Failed
        ));
        assert!(startup.take_repair());

        let metrics = crate::health::StreamMetrics::default();
        metrics.inc_relay_unconfirmed_deliveries();
        let snap = metrics.snapshot();
        assert_eq!(snap.relay_unconfirmed_deliveries, 1);
        assert_eq!(snap.relay_delivery_drops, 0);
    }
}
