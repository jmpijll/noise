use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use quinn::{Connection, Endpoint};
use serde_json::{Value, json};
use tokio::{task::JoinHandle, time::Instant};

use crate::{accounts, client::publish::member_request, identity, rtc::media, transport};

use super::{Product, ServerEvent, voice_preview};

/// Maximum concurrent overlapping soundboard playbacks in one voice channel.
pub(crate) const MAX_CONCURRENT_PER_CHANNEL: usize = 8;
/// Dedicated high track numbers reserved for soundboard playbacks (15 slots so
/// 8 concurrent clips plus recently-draining tails never collide).
pub(crate) const SOUNDBOARD_TRACK_START: u8 = 240;
pub(crate) const SOUNDBOARD_TRACK_END: u8 = 254;

pub(super) fn reserved_track(track: u8) -> bool {
    (SOUNDBOARD_TRACK_START..=SOUNDBOARD_TRACK_END).contains(&track)
}

/// Per-member sliding-window rate limit for soundboard plays.
const MEMBER_RATE_WINDOW: Duration = Duration::from_secs(5);
const MEMBER_RATE_LIMIT: usize = 10;
/// How long a pre-connected loopback connection waits for a playback. The host
/// drops a connection that sends no request within 5 s of connecting.
const SPARE_MAX_AGE: Duration = Duration::from_secs(3);
const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Opus chunks a playback reads per database visit. Upload chunks are at most
/// 64 KiB, so one read holds at most 1 MiB; typical clips load in one read.
const CHUNK_BATCH: u32 = 16;

pub(super) struct ActiveClip {
    pub id: u64,
    pub clip_id: i64,
    pub name: String,
    pub emoji: String,
    pub triggered_by: i64,
    pub track: u8,
    pub generation: u64,
    pub last_rtp: Arc<AtomicU32>,
    pub conn: Option<Connection>,
    pub task: Option<JoinHandle<()>>,
}

pub(super) struct SoundboardState {
    active: Mutex<HashMap<i64, Vec<ActiveClip>>>,
    next_id: AtomicU64,
    rate_limits: Mutex<HashMap<i64, VecDeque<Instant>>>,
    clock_origin: Instant,
    /// Last RTP timestamp `(rtp_time, wall_time)` sent on each `(channel, track)`
    /// so persistent soundboard receivers always see strictly monotonic audio RTP
    /// clocks across sequential clips on a reused track.
    track_clocks: Mutex<HashMap<(i64, u8), (u32, Instant)>>,
    /// The loopback QUIC client every playback connects through: one UDP
    /// socket and one read of the host identity for the host's lifetime
    /// instead of one per clip.
    loopback: Mutex<Loopback>,
}

enum Loopback {
    Idle,
    Ready(LoopbackClient),
    /// The host is stopping: no new loopback endpoint or connection.
    Closed,
}

struct LoopbackClient {
    endpoint: Endpoint,
    /// The next playback's connection, started by the previous playback, so
    /// presses in a burst do not wait for a whole QUIC handshake. Each playback still gets its own connection: the host ends
    /// a soundboard track with the connection that admitted it.
    spare: Option<Spare>,
}

/// A loopback connection being made ahead of use, and when it started.
type Spare = JoinHandle<Option<(Connection, Instant)>>;

impl LoopbackClient {
    /// Close the endpoint and any spare; the returned spare task is to be awaited.
    fn close(self, code: u8, reason: &[u8]) -> Option<Spare> {
        self.endpoint.close(code.into(), reason);
        self.spare.inspect(|spare| spare.abort())
    }
}

impl Default for SoundboardState {
    fn default() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            rate_limits: Mutex::new(HashMap::new()),
            clock_origin: Instant::now(),
            track_clocks: Mutex::new(HashMap::new()),
            loopback: Mutex::new(Loopback::Idle),
        }
    }
}

fn clip_json(a: &ActiveClip) -> Value {
    json!({
        "clip_id": a.clip_id,
        "name": a.name,
        "emoji": a.emoji,
        "triggered_by": a.triggered_by,
        "track": a.track,
        "generation": a.generation,
    })
}

impl SoundboardState {
    /// Every committed active playback in `channel`, in start order.
    pub fn active_list_json(&self, channel: i64) -> Value {
        let map = self.active.lock().unwrap();
        let items: Vec<Value> = map
            .get(&channel)
            .into_iter()
            .flat_map(|list| list.iter())
            .filter(|a| a.task.is_some())
            .map(clip_json)
            .collect();
        Value::Array(items)
    }

    /// Choose a strictly increasing 48 kHz RTP starting timestamp for `(channel, track)`.
    fn next_start_rtp(&self, channel: i64, track: u8, now: Instant) -> u32 {
        let mut clocks = self.track_clocks.lock().unwrap();
        match clocks.entry((channel, track)) {
            std::collections::hash_map::Entry::Vacant(v) => {
                let rtp = (now
                    .saturating_duration_since(self.clock_origin)
                    .as_millis() as u64)
                    .wrapping_mul(48) as u32;
                v.insert((rtp, now));
                rtp
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let (prev_rtp, prev_at) = *o.get();
                // Advance by elapsed wall time (48 kHz), clamped to [40 ms, 1 hour]
                // so receivers see a natural talkspurt gap and signed 32-bit RTP
                // deltas stay strictly positive across long idle intervals.
                let elapsed_ms = now.saturating_duration_since(prev_at).as_millis() as u64;
                let gap = elapsed_ms
                    .saturating_mul(48)
                    .clamp(1920, 48_000 * 3600) as u32;
                let rtp = prev_rtp.wrapping_add(gap);
                o.insert((rtp, now));
                rtp
            }
        }
    }

    /// Record the furthest RTP timestamp sent on `(channel, track)`.
    fn record_last_rtp(&self, channel: i64, track: u8, rtp: u32, now: Instant) {
        let mut clocks = self.track_clocks.lock().unwrap();
        match clocks.entry((channel, track)) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((rtp, now));
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let (prev_rtp, _) = *o.get();
                if rtp.wrapping_sub(prev_rtp) as i32 > 0 {
                    o.insert((rtp, now));
                }
            }
        }
    }

    /// Forget the RTP clocks of a deleted channel.
    pub fn forget_channel(&self, channel: i64) {
        self.track_clocks.lock().unwrap().retain(|(c, _), _| *c != channel);
    }

    /// Stop every active soundboard playback in `channel`.
    pub fn stop(&self, product: &Product, channel: i64) -> bool {
        let removed = self.active.lock().unwrap().remove(&channel);
        let Some(clips) = removed else {
            return false;
        };
        if clips.is_empty() {
            return false;
        }
        let now = Instant::now();
        for clip in clips {
            self.record_last_rtp(channel, clip.track, clip.last_rtp.load(Ordering::Relaxed), now);
            if let Some(conn) = clip.conn {
                conn.close(0u8.into(), b"soundboard stopped");
            }
            if let Some(task) = clip.task {
                task.abort();
            }
        }
        product.emit(ServerEvent::Soundboard {
            channel_id: channel,
            clip_id: None,
        });
        true
    }

    /// The shared loopback endpoint (created on first use) and the spare
    /// connection started for this playback, if any.
    fn loopback(
        &self,
        product: &Product,
        connect_addr: SocketAddr,
    ) -> Result<(Endpoint, Option<Spare>)> {
        let mut loopback = self.loopback.lock().unwrap();
        match &mut *loopback {
            Loopback::Ready(client) => return Ok((client.endpoint.clone(), client.spare.take())),
            Loopback::Closed => return Err(anyhow!("server stopping")),
            Loopback::Idle => {}
        }
        // The host's local endpoint is always UDP (`renditions` connects the same way).
        let mode = transport::NativeTransport::Udp;
        let config = identity::pinned_client_config_for(
            identity::fingerprint(&product.directory.join("client"))
                .context("loading loopback client identity")?,
            mode,
        )?;
        let endpoint = mode.client(connect_addr, config)?;
        *loopback = Loopback::Ready(LoopbackClient {
            endpoint: endpoint.clone(),
            spare: None,
        });
        Ok((endpoint, None))
    }

    /// Start connecting the next playback's connection, unless one is on its way.
    fn prefetch_spare(&self, connect_addr: SocketAddr) {
        let mut loopback = self.loopback.lock().unwrap();
        let Loopback::Ready(client) = &mut *loopback else {
            return;
        };
        if client.spare.is_some() {
            return;
        }
        let endpoint = client.endpoint.clone();
        client.spare = Some(tokio::spawn(async move {
            let started = Instant::now();
            let connecting = endpoint.connect(connect_addr, identity::SERVER_NAME).ok()?;
            let conn = tokio::time::timeout(LOOPBACK_CONNECT_TIMEOUT, connecting)
                .await
                .ok()?
                .ok()?;
            Some((conn, started))
        }));
    }

    /// Forget a loopback endpoint that failed to connect so the next playback
    /// binds a fresh one. Playbacks still using it keep their connections.
    fn discard_loopback(&self, failed: &Endpoint) {
        let mut loopback = self.loopback.lock().unwrap();
        if let Loopback::Ready(client) = &*loopback
            && same_endpoint(&client.endpoint, failed)
            && let Loopback::Ready(client) = std::mem::replace(&mut *loopback, Loopback::Idle)
        {
            // Not `close`: that would cut the playbacks still on this endpoint.
            // Dropping the handle lets it end once they finish.
            if let Some(spare) = client.spare {
                spare.abort();
            }
        }
    }

    pub async fn stop_all(&self) {
        let loopback = std::mem::replace(&mut *self.loopback.lock().unwrap(), Loopback::Closed);
        if let Loopback::Ready(client) = loopback
            && let Some(spare) = client.close(5, b"server stopping")
            && let Ok(Some((conn, _))) = spare.await
        {
            conn.close(5u8.into(), b"server stopping");
        }
        let clips: Vec<ActiveClip> = {
            let mut map = self.active.lock().unwrap();
            map.drain().flat_map(|(_, list)| list).collect()
        };
        let mut handles = Vec::new();
        for clip in clips {
            if let Some(conn) = clip.conn {
                conn.close(5u8.into(), b"server stopping");
            }
            if let Some(task) = clip.task {
                task.abort();
                handles.push(task);
            }
        }
        for handle in handles {
            let _ = handle.await;
        }
    }

    /// Enforce per-member sliding-window play rate limit; returns `Err(retry_after_ms)`
    /// when `member` has reached [`MEMBER_RATE_LIMIT`] plays within [`MEMBER_RATE_WINDOW`].
    fn check_rate_limit(&self, member: i64, now: Instant) -> std::result::Result<(), u64> {
        let mut limits = self.rate_limits.lock().unwrap();
        let cutoff = now.checked_sub(MEMBER_RATE_WINDOW);
        let queue = limits.entry(member).or_default();
        while let Some(&front) = queue.front() {
            if cutoff.is_some_and(|c| front <= c) {
                queue.pop_front();
            } else {
                break;
            }
        }
        if queue.len() >= MEMBER_RATE_LIMIT {
            let retry_after_ms = queue
                .front()
                .map(|&oldest| {
                    oldest
                        .checked_add(MEMBER_RATE_WINDOW)
                        .map_or(1_000, |until| until.saturating_duration_since(now).as_millis() as u64)
                })
                .unwrap_or(1_000)
                .max(1);
            return Err(retry_after_ms);
        }
        queue.push_back(now);
        // Opportunistically drop empty buckets for inactive members.
        if limits.len() > 256 {
            limits.retain(|_, q| !q.is_empty());
        }
        Ok(())
    }

    /// Atomically enforce the per-channel concurrency cap and reserve a free
    /// soundboard track. Preserves the host's global lock order: `product.live`
    /// before `soundboard.active`.
    fn reserve_slot(
        &self,
        product: &Product,
        channel: i64,
        member: i64,
        clip_id: i64,
        name: String,
        emoji: String,
    ) -> Result<(u64, u8)> {
        let peers = product.live.lock().unwrap();
        let mut map = self.active.lock().unwrap();
        let list = map.entry(channel).or_default();
        if list.len() >= MAX_CONCURRENT_PER_CHANNEL {
            return Err(accounts::Denied::Conflict("soundboard_limit").into());
        }
        let track = (SOUNDBOARD_TRACK_START..=SOUNDBOARD_TRACK_END)
            .find(|&t| {
                !list.iter().any(|a| a.track == t)
                    && !peers.values().any(|p| {
                        p.channel == channel && p.track.is_some_and(|(id, _)| id == t)
                    })
            })
            .ok_or_else(|| anyhow::Error::from(accounts::Denied::Conflict("soundboard_limit")))?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        list.push(ActiveClip {
            id,
            clip_id,
            name,
            emoji,
            triggered_by: member,
            track,
            generation: 0,
            last_rtp: Arc::new(AtomicU32::new(0)),
            conn: None,
            task: None,
        });
        Ok((id, track))
    }

    fn release_reservation(&self, channel: i64, id: u64) {
        let mut map = self.active.lock().unwrap();
        if let Some(list) = map.get_mut(&channel) {
            list.retain(|a| a.id != id);
            if list.is_empty() {
                map.remove(&channel);
            }
        }
    }

    fn finish_playback(&self, product: &Product, channel: i64, id: u64) {
        let (removed, remaining_first) = {
            let mut map = self.active.lock().unwrap();
            let mut removed = false;
            let mut remaining = None;
            if let Some(list) = map.get_mut(&channel) {
                let before = list.len();
                list.retain(|a| a.id != id);
                removed = list.len() != before;
                remaining = list.iter().find(|a| a.task.is_some()).map(|a| a.clip_id);
                if list.is_empty() {
                    map.remove(&channel);
                }
            }
            (removed, remaining)
        };
        if removed {
            product.emit(ServerEvent::Soundboard {
                channel_id: channel,
                clip_id: remaining_first,
            });
        }
    }
}

/// Drops an uncommitted slot reservation if admission fails or is cancelled.
struct ReservationGuard<'a> {
    state: &'a SoundboardState,
    channel: i64,
    id: u64,
    armed: bool,
}

impl<'a> ReservationGuard<'a> {
    fn new(state: &'a SoundboardState, channel: i64, id: u64) -> Self {
        Self {
            state,
            channel,
            id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReservationGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.state.release_reservation(self.channel, self.id);
        }
    }
}

fn same_endpoint(a: &Endpoint, b: &Endpoint) -> bool {
    a.local_addr().ok() == b.local_addr().ok()
}

async fn connect_loopback(
    product: &Product,
    endpoint: &Endpoint,
    connect_addr: SocketAddr,
) -> Result<Connection> {
    let connected = match endpoint.connect(connect_addr, identity::SERVER_NAME) {
        Ok(connecting) => tokio::time::timeout(LOOPBACK_CONNECT_TIMEOUT, connecting)
            .await
            .map_err(anyhow::Error::from)
            .and_then(|r| r.map_err(anyhow::Error::from)),
        Err(e) => Err(e.into()),
    };
    connected.map_err(|e| {
        if !product.requests.is_stopping() {
            product.soundboard.discard_loopback(endpoint);
        }
        e.context("connecting loopback soundboard publisher")
    })
}

pub(super) async fn play(
    product: &Arc<Product>,
    session: String,
    member: i64,
    channel: i64,
    clip_id: i64,
) -> Result<Value> {
    let meta = product
        .with_read_db(move |db| accounts::load_soundboard_clip(db, clip_id))
        .await?;
    ensure!(
        meta.chunk_count > 0,
        accounts::Denied::InvalidInput("clip_id")
    );

    if let Err(retry_after_ms) = product.soundboard.check_rate_limit(member, Instant::now()) {
        return Err(voice_preview::RateLimited { retry_after_ms }.into());
    }

    let (playback_id, track) = product.soundboard.reserve_slot(
        product,
        channel,
        member,
        clip_id,
        meta.name.clone(),
        meta.emoji.clone(),
    )?;
    let mut guard = ReservationGuard::new(&product.soundboard, channel, playback_id);

    let connect_addr = match product.local_addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, v4.port()))
        }
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, v6.port()))
        }
        other => other,
    };
    let (endpoint, spare) = product.soundboard.loopback(product, connect_addr)?;
    // Start the next press's connection now, so a burst of presses finds it
    // ready; this play uses the one started before it.
    product.soundboard.prefetch_spare(connect_addr);
    let role = json!({
        "kind": "audio",
        "track": track,
        "codec": "opus",
        "audio_source": { "kind": "soundboard" }
    });
    // This connection uses the pinned local operator endpoint, never the
    // public or browser endpoint. Keep the member session for attribution.
    let admit = json!({"channel": channel, "role": role, "soundboard_operator": product.admin_key});
    let mut spare = match spare {
        Some(spare) => match spare.await {
            Ok(Some((conn, started)))
                if started.elapsed() < SPARE_MAX_AGE && conn.close_reason().is_none() =>
            {
                Some(conn)
            }
            Ok(Some((conn, _))) => {
                conn.close(0u8.into(), b"soundboard spare expired");
                None
            }
            _ => None,
        },
        None => None,
    };
    // A spare the host closed meanwhile is replaced by a fresh connection.
    let conn = loop {
        let from_spare = spare.is_some();
        let conn = match spare.take() {
            Some(conn) => conn,
            None => connect_loopback(product, &endpoint, connect_addr).await?,
        };
        match member_request(&conn, &session, "media", admit.clone()).await {
            Ok(_joined) => break conn,
            Err(_) if from_spare && conn.close_reason().is_some() => continue,
            Err(e) => return Err(e.context("admitting soundboard track")),
        }
    };
    drop(endpoint);

    let generation = product
        .live
        .lock()
        .unwrap()
        .values()
        .find(|p| p.channel == channel && p.track == Some((track, "audio")))
        .map(|p| p.generation)
        .unwrap_or(0);

    if product.requests.is_stopping() {
        conn.close(5u8.into(), b"server stopping");
        return Err(anyhow!("server stopping"));
    }

    let prod_task = product.clone();
    let clip_name = meta.name.clone();
    let clip_emoji = meta.emoji.clone();
    let chunk_count = meta.chunk_count;
    let conn_for_task = conn.clone();
    let start_rtp = product
        .soundboard
        .next_start_rtp(channel, track, Instant::now());
    let last_rtp = Arc::new(AtomicU32::new(start_rtp));
    let last_rtp_task = last_rtp.clone();

    let handle = tokio::spawn(async move {
        struct ClockCommit {
            product: Arc<Product>,
            channel: i64,
            track: u8,
            last_rtp: Arc<AtomicU32>,
        }
        impl Drop for ClockCommit {
            fn drop(&mut self) {
                self.product.soundboard.record_last_rtp(
                    self.channel,
                    self.track,
                    self.last_rtp.load(Ordering::Relaxed),
                    Instant::now(),
                );
            }
        }
        let _clock_commit = ClockCommit {
            product: prod_task.clone(),
            channel,
            track,
            last_rtp: last_rtp_task.clone(),
        };
        let conn = conn_for_task;
        // Brief lead-in so listeners subscribed via push/presence catch the first packet.
        tokio::select! {
            biased;
            () = prod_task.requests.wait_stopping() => {
                conn.close(5u8.into(), b"server stopping");
                return;
            }
            () = tokio::time::sleep(Duration::from_millis(60)) => {}
        }
        let mut rtp_time = start_rtp;
        let mut carry = Vec::<u8>::new();
        let mut next_tick = Instant::now();
        let mut next_chunk = 0u32;

        'chunks: while next_chunk < chunk_count {
            if prod_task.requests.is_stopping() || conn.close_reason().is_some() {
                break;
            }
            // Read the next run of chunks in one database visit, not one
            // read slot and blocking task per chunk inside the 20 ms pacing.
            let first = next_chunk;
            let wanted = (chunk_count - first).min(CHUNK_BATCH);
            let batch = match prod_task
                .with_read_db(move |db| {
                    accounts::load_soundboard_chunks(db, clip_id, first, wanted)
                })
                .await
            {
                Ok(batch) if !batch.is_empty() => batch,
                _ => break,
            };
            // A missing index ends the clip after the chunks before it.
            let complete = batch.len() as u32 == wanted;
            next_chunk += batch.len() as u32;
            for chunk in batch {
                carry.extend_from_slice(&chunk);
                let mut cursor = 0usize;
                while cursor + 2 <= carry.len() {
                    let len = u16::from_le_bytes([carry[cursor], carry[cursor + 1]]) as usize;
                    if len == 0 || len > media::MAX_AUDIO_PAYLOAD {
                        break 'chunks;
                    }
                    if cursor + 2 + len > carry.len() {
                        break;
                    }
                    let packet = &carry[cursor + 2..cursor + 2 + len];
                    cursor += 2 + len;

                    let now = Instant::now();
                    if next_tick > now {
                        tokio::select! {
                            biased;
                            () = prod_task.requests.wait_stopping() => break 'chunks,
                            () = tokio::time::sleep_until(next_tick) => {}
                        }
                    }
                    if prod_task.requests.is_stopping() || conn.close_reason().is_some() {
                        break 'chunks;
                    }
                    if let Ok(dgram) = media::encode_audio(track, rtp_time, packet) {
                        if conn.send_datagram(dgram).is_err() {
                            break 'chunks;
                        }
                        last_rtp_task.store(rtp_time, Ordering::Relaxed);
                    }
                    rtp_time = rtp_time.wrapping_add(960); // 20 ms @ 48 kHz
                    next_tick += Duration::from_millis(20);
                }
                carry.drain(..cursor);
            }
            if !complete {
                break;
            }
        }

        // Brief tail so receivers drain jitter buffer cleanly before track closes.
        if !prod_task.requests.is_stopping() && conn.close_reason().is_none() {
            tokio::select! {
                biased;
                () = prod_task.requests.wait_stopping() => {}
                () = tokio::time::sleep(Duration::from_millis(120)) => {}
            }
        }
        prod_task.soundboard.record_last_rtp(
            channel,
            track,
            last_rtp_task.load(Ordering::Relaxed),
            Instant::now(),
        );
        conn.close(0u8.into(), b"soundboard finished");
        prod_task
            .soundboard
            .finish_playback(&prod_task, channel, playback_id);
    });

    enum CommitOutcome {
        Active,
        Stopping(JoinHandle<()>),
        Stopped(JoinHandle<()>),
    }

    let outcome = {
        let mut map = product.soundboard.active.lock().unwrap();
        if product.requests.is_stopping() {
            conn.close(5u8.into(), b"server stopping");
            handle.abort();
            CommitOutcome::Stopping(handle)
        } else if let Some(slot) = map
            .get_mut(&channel)
            .and_then(|list| list.iter_mut().find(|a| a.id == playback_id))
        {
            slot.generation = generation;
            slot.last_rtp = last_rtp;
            slot.conn = Some(conn);
            slot.task = Some(handle);
            guard.disarm();
            CommitOutcome::Active
        } else {
            guard.disarm();
            conn.close(0u8.into(), b"soundboard stopped");
            handle.abort();
            CommitOutcome::Stopped(handle)
        }
    };

    match outcome {
        CommitOutcome::Stopping(handle) => {
            let _ = handle.await;
            return Err(anyhow!("server stopping"));
        }
        CommitOutcome::Stopped(handle) => {
            let _ = handle.await;
            return Ok(json!({
                "playing": false,
                "channel_id": channel,
                "clip_id": clip_id,
            }));
        }
        CommitOutcome::Active => {}
    }

    product.emit(ServerEvent::Soundboard {
        channel_id: channel,
        clip_id: Some(clip_id),
    });

    Ok(json!({
        "playing": true,
        "channel_id": channel,
        "clip_id": clip_id,
        "name": clip_name,
        "emoji": clip_emoji,
        "duration_ms": meta.duration_ms,
        "volume": meta.volume,
        "track": track,
        "generation": generation,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_rate_limit_allows_burst_and_recovers_after_window() {
        let state = SoundboardState::default();
        let t0 = Instant::now();
        for i in 0..MEMBER_RATE_LIMIT {
            assert!(
                state
                    .check_rate_limit(7, t0 + Duration::from_millis(i as u64 * 50))
                    .is_ok(),
                "burst press {i} should be admitted"
            );
        }
        let limited = state.check_rate_limit(7, t0 + Duration::from_millis(600));
        assert!(limited.is_err(), "exceeding burst must be rate-limited");
        assert!(limited.unwrap_err() > 0);
        // Another member has an independent bucket.
        assert!(state.check_rate_limit(8, t0 + Duration::from_millis(600)).is_ok());
        // After the sliding window passes, member 7 can play again.
        assert!(
            state
                .check_rate_limit(7, t0 + MEMBER_RATE_WINDOW + Duration::from_millis(1))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn active_list_json_reports_all_concurrent_playbacks() {
        let state = SoundboardState::default();
        assert_eq!(state.active_list_json(10), json!([]));
        let t1 = tokio::spawn(std::future::pending::<()>());
        let t2 = tokio::spawn(std::future::pending::<()>());
        {
            let mut map = state.active.lock().unwrap();
            map.insert(
                10,
                vec![
                    ActiveClip {
                        id: 1,
                        clip_id: 42,
                        name: "Airhorn".into(),
                        emoji: "📯".into(),
                        triggered_by: 1,
                        track: 240,
                        generation: 100,
                        last_rtp: Arc::new(AtomicU32::new(0)),
                        conn: None,
                        task: Some(t1),
                    },
                    ActiveClip {
                        id: 2,
                        clip_id: 43,
                        name: "Rimshot".into(),
                        emoji: "🥁".into(),
                        triggered_by: 2,
                        track: 241,
                        generation: 101,
                        last_rtp: Arc::new(AtomicU32::new(0)),
                        conn: None,
                        task: Some(t2),
                    },
                ],
            );
        }
        // `soundboards` list contains every concurrent playback in start order.
        let active = state.active_list_json(10);
        let arr = active.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["track"], 240);
        assert_eq!(arr[1]["track"], 241);
        assert_eq!(arr[0]["clip_id"], 42);
        assert_eq!(arr[1]["clip_id"], 43);

        state.stop_all().await;
        assert_eq!(state.active_list_json(10), json!([]));
    }

    #[test]
    fn chunk_batches_are_consecutive_and_stop_at_a_missing_index() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        accounts::schema(&db).unwrap();
        db.execute(
            "INSERT INTO soundboard_clips(id, name, created_at, committed) VALUES (7, 'clip', 0, 1)",
            [],
        )
        .unwrap();
        for index in [0u8, 1, 2, 3, 5] {
            db.execute(
                "INSERT INTO soundboard_chunks(clip_id, chunk_index, data) VALUES (7, ?1, ?2)",
                rusqlite::params![index, vec![index; 3]],
            )
            .unwrap();
        }
        let load = |first, limit| accounts::load_soundboard_chunks(&db, 7, first, limit).unwrap();
        assert_eq!(
            load(0, CHUNK_BATCH),
            vec![vec![0; 3], vec![1; 3], vec![2; 3], vec![3; 3]]
        );
        assert_eq!(load(1, 2), vec![vec![1; 3], vec![2; 3]]);
        assert_eq!(load(4, CHUNK_BATCH), Vec::<Vec<u8>>::new());
        assert_eq!(load(5, CHUNK_BATCH), vec![vec![5; 3]]);
        assert!(
            accounts::load_soundboard_chunks(&db, 8, 0, CHUNK_BATCH)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn track_rtp_clock_is_strictly_monotonic_across_reuses() {
        let state = SoundboardState::default();
        let t0 = Instant::now();
        let r1 = state.next_start_rtp(10, 240, t0);
        // Simulate 30 packets (20 ms each = 960 ticks).
        let end1 = r1.wrapping_add(30 * 960);
        state.record_last_rtp(10, 240, end1, t0 + Duration::from_millis(600));
        // Immediate reuse 10 ms later must still advance positively past `end1`.
        let r2 = state.next_start_rtp(10, 240, t0 + Duration::from_millis(610));
        assert!(
            r2.wrapping_sub(end1) as i32 >= 1920,
            "reused track must advance past previous end: r2={r2} end1={end1}"
        );
        // Very long idle (20 hours) must still produce a positive signed 32-bit delta.
        let r3 = state.next_start_rtp(10, 240, t0 + Duration::from_secs(20 * 3600));
        assert!(
            r3.wrapping_sub(r2) as i32 > 0,
            "long-idle reuse must stay positive in signed 32-bit RTP delta"
        );
    }
}
