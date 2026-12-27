use super::*;

#[derive(Clone)]
pub(super) struct ShardHandle {
    pub(super) control: mpsc::Sender<ControlCmd>,
    pub(super) datagram: mpsc::Sender<DatagramCmd>,
    pub(super) media: mpsc::Sender<MediaCmd>,
}

/// Source address to shard routes, written by the shards and read by `demux`
/// for every packet. `generation` changes with every write, so `demux` keeps a
/// lock-free copy of the routes it uses ([`PeerRouteCache`]) and drops that
/// copy whenever any route changed.
#[derive(Default)]
pub(super) struct PeerShards {
    pub(super) routes: RwLock<HashMap<SocketAddr, usize>>,
    pub(super) generation: AtomicU64,
}

impl PeerShards {
    pub(super) fn get(&self, source: &SocketAddr) -> Option<usize> {
        self.routes.read().unwrap().get(source).copied()
    }

    pub(super) fn insert(&self, source: SocketAddr, shard: usize) {
        let mut routes = self.routes.write().unwrap();
        if routes.insert(source, shard) != Some(shard) {
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Remove the routes in `sources` that still point at `shard`.
    pub(super) fn remove_owned(&self, sources: &[SocketAddr], shard: usize) {
        let mut routes = self.routes.write().unwrap();
        let mut changed = false;
        for source in sources {
            if routes.get(source).copied() == Some(shard) {
                routes.remove(source);
                changed = true;
            }
        }
        if changed {
            self.generation.fetch_add(1, Ordering::Release);
        }
    }
}

/// `demux`'s copy of the [`PeerShards`] routes it has used, valid while the
/// shared generation is unchanged. A hit costs one atomic load instead of a
/// shared `RwLock` acquisition per packet.
#[derive(Default)]
pub(super) struct PeerRouteCache {
    pub(super) generation: u64,
    pub(super) routes: HashMap<SocketAddr, usize>,
}

impl PeerRouteCache {
    pub(super) fn route(&mut self, shared: &PeerShards, source: SocketAddr) -> Option<usize> {
        let generation = shared.generation.load(Ordering::Acquire);
        if generation != self.generation {
            self.routes.clear();
            self.generation = generation;
        }
        if let Some(&shard) = self.routes.get(&source) {
            return Some(shard);
        }
        // Unknown sources are not remembered: they stay one locked lookup each.
        let shard = shared.get(&source)?;
        if self.routes.len() >= PEER_ROUTE_CACHE {
            self.routes.clear();
        }
        self.routes.insert(source, shard);
        Some(shard)
    }
}

/// Hand an incoming datagram to its shard. Datagrams never use the shard's
/// control queue; when the datagram queue is full the datagram is dropped.
pub(super) fn route_datagram(shard: &ShardHandle, source: SocketAddr, data: Bytes) -> bool {
    shard
        .datagram
        .try_send(DatagramCmd { source, data })
        .is_ok()
}

/// True when `buf` starts with an RFC 5389 STUN header (top two bits zero and
/// magic cookie `0x2112A442`).
pub(super) fn is_stun(buf: &[u8]) -> bool {
    buf.len() >= 20 && (buf[0] & 0xc0) == 0 && buf[4..8] == [0x21, 0x12, 0xa4, 0x42]
}

/// Extract the local ICE ufrag (prefix before `':'`) from an RFC 5389 STUN
/// message's `USERNAME` (0x0006) attribute, if present.
pub(super) fn extract_stun_local_ufrag(buf: &[u8]) -> Option<&str> {
    if !is_stun(buf) {
        return None;
    }
    let msg_len = usize::from(u16::from_be_bytes([buf[2], buf[3]]));
    if msg_len % 4 != 0 || 20 + msg_len > buf.len() {
        return None;
    }
    let end = 20 + msg_len;
    let mut pos = 20;
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let attr_len = usize::from(u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]));
        pos += 4;
        if pos + attr_len > end {
            return None;
        }
        if attr_type == 0x0006 {
            let username = std::str::from_utf8(&buf[pos..pos + attr_len]).ok()?;
            return username.split(':').next().filter(|u| !u.is_empty());
        }
        let padded = (attr_len + 3) & !3;
        pos = pos.checked_add(padded)?;
    }
    None
}

pub(super) async fn demux(
    socket: Arc<UdpSocket>,
    config: RtcConfig,
    peer_shards: Arc<PeerShards>,
    ufrag_shards: Arc<RwLock<HashMap<String, usize>>>,
    shards: Arc<[ShardHandle]>,
) {
    let mut scratch = [0u8; UDP_BUFFER];
    let mut slab = BytesMut::with_capacity(UDP_SLAB_SIZE);
    let mut peers = PeerRouteCache::default();
    let mut dispatch = |buf: &[u8], source: SocketAddr, slab: &mut BytesMut| {
        // A reachability probe (52 bytes starting with `N`, never a STUN,
        // DTLS or RTP packet): one length compare for every other datagram.
        // Only a datagram proving a live token is answered, with a reply of
        // the same size, to its sender.
        if buf.len() == crate::health::PROBE_LEN
            && let Some(probes) = config.probes.as_ref()
            && buf.starts_with(crate::health::PROBE_MAGIC)
        {
            if let Some(reply) = probes.echo(buf, source) {
                let _ = socket.try_send_to(&reply, source);
            }
            return;
        }
        // Route STUN by local username FIRST so a new session reusing a NAT
        // port after an unclean close reaches its own shard instead of the old
        // session's shard. Drop STUN with unknown usernames and non-STUN from
        // unknown source addresses instead of broadcasting to every shard.
        let target_shard = if is_stun(buf) {
            if let Some(ufrag) = extract_stun_local_ufrag(buf) {
                ufrag_shards.read().unwrap().get(ufrag).copied()
            } else {
                // STUN without USERNAME (e.g. Binding Indication keepalive).
                peers.route(&peer_shards, source)
            }
        } else {
            peers.route(&peer_shards, source)
        };
        let Some(idx) = target_shard else {
            return;
        };
        if slab.capacity() < buf.len() {
            *slab = BytesMut::with_capacity(UDP_SLAB_SIZE.max(buf.len()));
        }
        slab.extend_from_slice(buf);
        let data = slab.split().freeze();
        route_datagram(&shards[idx], source, data);
    };

    loop {
        match socket.recv_from(&mut scratch).await {
            Ok((n, source)) => {
                dispatch(&scratch[..n], source, &mut slab);
                for _ in 1..BATCH_LIMIT {
                    match socket.try_recv_from(&mut scratch) {
                        Ok((n, src)) => dispatch(&scratch[..n], src, &mut slab),
                        Err(_) => break,
                    }
                }
            }
            // Windows reports ICMP port unreachable as a receive error.
            Err(_) => continue,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn drive_shard(
    shard_idx: usize,
    socket: Arc<UdpSocket>,
    config: RtcConfig,
    mut control_rx: mpsc::Receiver<ControlCmd>,
    mut datagram_rx: mpsc::Receiver<DatagramCmd>,
    mut media_rx: mpsc::Receiver<MediaCmd>,
    peer_shards: Arc<PeerShards>,
    ufrag_shards: Arc<RwLock<HashMap<String, usize>>>,
    track_bwe: Arc<Mutex<TrackBwe>>,
    shards: Arc<[ShardHandle]>,
) {
    let mut sessions: HashMap<u64, Session> = HashMap::new();
    let mut peer_index: HashMap<SocketAddr, u64> = HashMap::new();
    let mut ufrag_index: HashMap<String, u64> = HashMap::new();
    let mut next_housekeeping = Instant::now() + HOUSEKEEPING;
    let mut earliest_next = next_housekeeping;
    let num_shards = shards.len();

    let wake_publishers = |pub_ids: Vec<u64>,
                           sessions: &mut HashMap<u64, Session>,
                           now: Instant| {
        for pub_id in pub_ids {
            let target_shard = (pub_id as usize) % num_shards;
            if target_shard == shard_idx {
                if let Some(pub_session) = sessions.get_mut(&pub_id)
                    && pub_session.connected
                {
                    pub_session.apply_cap(&track_bwe, now);
                }
            } else {
                let _ = shards[target_shard]
                    .control
                    .try_send(ControlCmd::ViewerBwe { id: pub_id });
            }
        }
    };

    let remove = |id: u64,
                  sessions: &mut HashMap<u64, Session>,
                  peers: &mut HashMap<SocketAddr, u64>,
                  ufrags_local: &mut HashMap<String, u64>,
                  now: Instant| {
        if let Some(mut session) = sessions.remove(&id) {
            session.finish(&socket);
            let mut removed_addrs = Vec::new();
            peers.retain(|addr, owner| {
                if *owner == id {
                    removed_addrs.push(*addr);
                    false
                } else {
                    true
                }
            });
            if !removed_addrs.is_empty() {
                peer_shards.remove_owned(&removed_addrs, shard_idx);
            }
            if let Some(ufrag) = &session.local_ufrag {
                if ufrags_local.get(ufrag).copied() == Some(id) {
                    ufrags_local.remove(ufrag);
                }
                let mut ufrags = ufrag_shards.write().unwrap();
                if ufrags.get(ufrag).copied() == Some(shard_idx) {
                    ufrags.remove(ufrag);
                }
            }
            let wake = {
                let mut bwe = track_bwe.lock().unwrap();
                for &(track, _) in &session.published_video_tracks {
                    bwe.unregister_publisher(session.channel, track, id);
                }
                if !session.watched_video_tracks.is_empty() {
                    bwe.remove_viewer(session.channel, &session.watched_video_tracks, id)
                } else {
                    Vec::new()
                }
            };
            if !wake.is_empty() {
                wake_publishers(wake, sessions, now);
            }
        }
    };

    let drain_and_sync = |id: u64,
                          sessions: &mut HashMap<u64, Session>,
                          peers: &mut HashMap<SocketAddr, u64>,
                          ufrags_local: &mut HashMap<String, u64>,
                          earliest_next: &mut Instant,
                          now: &mut Instant| {
        let mut bwe_update = None;
        let mut dead = false;
        if let Some(session) = sessions.get_mut(&id) {
            session.drain(&socket, now);
            if session.dead || !session.rtc.is_alive() {
                dead = true;
            } else {
                *earliest_next = (*earliest_next).min(session.next);
                if session.bwe_dirty
                    && let Some(kbps) = session.viewer_bwe_kbps
                {
                    session.bwe_dirty = false;
                    bwe_update = Some((session.channel, session.watched_video_tracks.clone(), kbps));
                }
            }
        }
        if dead {
            remove(id, sessions, peers, ufrags_local, *now);
        } else if let Some((channel, tracks, kbps)) = bwe_update {
            let wake = track_bwe
                .lock()
                .unwrap()
                .update_viewer(channel, &tracks, id, kbps);
            if !wake.is_empty() {
                wake_publishers(wake, sessions, *now);
            }
        }
    };

    let handle_datagram = |cmd: DatagramCmd,
                           sessions: &mut HashMap<u64, Session>,
                           peers: &mut HashMap<SocketAddr, u64>,
                           ufrags_local: &mut HashMap<String, u64>,
                           earliest_next: &mut Instant,
                           now: &mut Instant| {
        let DatagramCmd { source, data } = cmd;
        let buf = &data[..];
        let Ok(contents) = buf.try_into() else { return };
        let mut input = Input::Receive(
            *now,
            Receive {
                proto: Protocol::Udp,
                source,
                destination: config.public,
                contents,
            },
        );
        // Match STUN by local ufrag FIRST before source address, because
        // str0m's `Rtc::accepts` short-circuits on `source == send_addr` and
        // would steal a new session's STUN when a NAT port is reused on the
        // same shard after an unclean close.
        let owner = if let Some(ufrag) = extract_stun_local_ufrag(buf) {
            ufrags_local
                .get(ufrag)
                .copied()
                .filter(|id| sessions.contains_key(id))
        } else {
            peers
                .get(&source)
                .copied()
                .filter(|id| sessions.get(id).is_some_and(|s| s.rtc.accepts(&input)))
                .or_else(|| {
                    sessions
                        .iter()
                        .find(|(_, s)| s.rtc.accepts(&input))
                        .map(|(&id, _)| id)
                })
        };
        if let Some(id) = owner {
            let session = sessions.get_mut(&id).unwrap();
            // Routing above uses only the source and ICE username. str0m
            // must receive the destination it negotiated for this session.
            if let Input::Receive(_, received) = &mut input
                && let Some(local) = session.local_candidate
            {
                received.destination = local;
            }
            if peers.insert(source, id) != Some(id) {
                peer_shards.insert(source, shard_idx);
            }
            session.seen_udp = true;
            session.received_input(*now);
            if session.rtc.handle_input(input).is_err() {
                remove(id, sessions, peers, ufrags_local, *now);
            } else {
                drain_and_sync(id, sessions, peers, ufrags_local, earliest_next, now);
            }
        }
    };

    let handle_control = |cmd: ControlCmd,
                          sessions: &mut HashMap<u64, Session>,
                          peers: &mut HashMap<SocketAddr, u64>,
                          ufrags_local: &mut HashMap<String, u64>,
                          earliest_next: &mut Instant,
                          now: &mut Instant| {
        let id = match cmd {
            ControlCmd::Add(mut session) => {
                let id = session.id;
                session.track_bwe = Some(track_bwe.clone());
                if let Some(ufrag) = &session.local_ufrag {
                    ufrags_local.insert(ufrag.clone(), id);
                }
                if !session.published_video_tracks.is_empty() {
                    let req = session
                        .cap
                        .as_ref()
                        .and_then(|c| (c.request > 0).then_some(c.request));
                    let mut bwe = track_bwe.lock().unwrap();
                    for &(track, _) in &session.published_video_tracks {
                        bwe.register_publisher(session.channel, track, id, req);
                    }
                }
                sessions.insert(id, *session);
                id
            }
            ControlCmd::Target { id, mid, kbps } => {
                if let Some(s) = sessions.get_mut(&id) {
                    s.set_target(mid, kbps, &track_bwe, *now);
                }
                id
            }
            ControlCmd::ViewerBwe { id } => {
                if let Some(s) = sessions.get_mut(&id)
                    && s.connected
                {
                    s.apply_cap(&track_bwe, *now);
                }
                id
            }
            ControlCmd::Keyframe { id, mid } => {
                if let Some(s) = sessions.get_mut(&id) {
                    s.request_keyframe(mid, *now);
                }
                id
            }
            ControlCmd::Close { id } => return remove(id, sessions, peers, ufrags_local, *now),
        };
        drain_and_sync(id, sessions, peers, ufrags_local, earliest_next, now);
    };

    let handle_media = |cmd: MediaCmd,
                        sessions: &mut HashMap<u64, Session>,
                        peers: &mut HashMap<SocketAddr, u64>,
                        ufrags_local: &mut HashMap<String, u64>,
                        earliest_next: &mut Instant,
                        now: &mut Instant| {
        let id = cmd.id;
        if let Some(s) = sessions.get_mut(&id) {
            s.send(cmd.media, config.egress, *now);
            drain_and_sync(id, sessions, peers, ufrags_local, earliest_next, now);
        }
    };

    let mut scheduled_wake = next_housekeeping;
    let mut timer_fired = false;
    let sleep = tokio::time::sleep_until(scheduled_wake.into());
    tokio::pin!(sleep);

    loop {
        let mut now = Instant::now();
        let full_sweep = now >= next_housekeeping;
        if full_sweep || now >= earliest_next || timer_fired {
            if full_sweep {
                next_housekeeping = now + HOUSEKEEPING;
            }
            let mut expired = Vec::new();
            let mut bwe_dirty_list = Vec::new();
            let mut min_next = next_housekeeping;
            for (&id, session) in &mut sessions {
                if full_sweep || session.next <= now {
                    if !session.pump(&socket, &config, &track_bwe, &mut now, full_sweep) {
                        expired.push(id);
                        continue;
                    }
                    if session.bwe_dirty
                        && let Some(kbps) = session.viewer_bwe_kbps
                    {
                        session.bwe_dirty = false;
                        bwe_dirty_list.push((
                            id,
                            session.channel,
                            session.watched_video_tracks.clone(),
                            kbps,
                        ));
                    }
                }
                // Never spin at 0 delay if str0m's cached timeout stayed at `now`.
                min_next = min_next.min(session.next.max(now + Duration::from_micros(250)));
            }
            for id in expired {
                remove(id, &mut sessions, &mut peer_index, &mut ufrag_index, now);
            }
            for (viewer_id, channel, tracks, kbps) in bwe_dirty_list {
                let wake = track_bwe
                    .lock()
                    .unwrap()
                    .update_viewer(channel, &tracks, viewer_id, kbps);
                if !wake.is_empty() {
                    wake_publishers(wake, &mut sessions, now);
                }
            }
            earliest_next = min_next;
        }

        let wake = earliest_next
            .min(next_housekeeping)
            .max(now + Duration::from_micros(250));
        if timer_fired || wake != scheduled_wake {
            scheduled_wake = wake;
            timer_fired = false;
            sleep.as_mut().reset(wake.into());
        }

        enum Step {
            Control(ControlCmd),
            Datagram(DatagramCmd),
            Media(MediaCmd),
            Timer,
            Stop,
        }
        // Control first: session changes and rate signals are never queued
        // behind a media burst. Each step then drains a bounded batch of
        // every queue so none of them starves.
        let step = tokio::select! {
            biased;
            cmd = control_rx.recv() => cmd.map_or(Step::Stop, Step::Control),
            datagram = datagram_rx.recv() => datagram.map_or(Step::Stop, Step::Datagram),
            media = media_rx.recv() => media.map_or(Step::Stop, Step::Media),
            () = &mut sleep => Step::Timer,
        };
        let mut batch_now = Instant::now();
        macro_rules! handle {
            ($handler:ident, $item:expr) => {
                $handler(
                    $item,
                    &mut sessions,
                    &mut peer_index,
                    &mut ufrag_index,
                    &mut earliest_next,
                    &mut batch_now,
                )
            };
        }
        macro_rules! drain {
            ($rx:ident, $handler:ident, $limit:expr) => {
                for _ in 0..$limit {
                    match $rx.try_recv() {
                        Ok(item) => handle!($handler, item),
                        Err(_) => break,
                    }
                }
            };
        }
        match step {
            Step::Stop => break,
            Step::Timer => {
                timer_fired = true;
            }
            Step::Control(cmd) => {
                handle!(handle_control, cmd);
                drain!(control_rx, handle_control, BATCH_LIMIT - 1);
                drain!(datagram_rx, handle_datagram, BATCH_LIMIT);
                drain!(media_rx, handle_media, BATCH_LIMIT);
            }
            Step::Datagram(cmd) => {
                handle!(handle_datagram, cmd);
                drain!(datagram_rx, handle_datagram, BATCH_LIMIT - 1);
                drain!(control_rx, handle_control, BATCH_LIMIT);
                drain!(media_rx, handle_media, BATCH_LIMIT);
            }
            Step::Media(m) => {
                handle!(handle_media, m);
                drain!(media_rx, handle_media, BATCH_LIMIT - 1);
                drain!(control_rx, handle_control, BATCH_LIMIT);
                drain!(datagram_rx, handle_datagram, BATCH_LIMIT);
            }
        }
    }
}
