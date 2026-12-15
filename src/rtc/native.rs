use super::*;

pub(super) async fn closed(control: &mpsc::Sender<ControlCmd>, id: u64) {
    let _ = control.send(ControlCmd::Close { id }).await;
}

pub(super) async fn publish_audio(
    conn: Connection,
    mut rx: mpsc::Receiver<PublishUnit>,
    id: u64,
    control: mpsc::Sender<ControlCmd>,
) {
    loop {
        tokio::select! {
            packet = rx.recv() => match packet {
                Some(packet) => { let _ = conn.send_datagram(packet.data); }
                None => break,
            },
            _ = conn.closed() => break,
        }
    }
    closed(&control, id).await;
}

pub(super) async fn publish_video(
    conn: Connection,
    mut rx: mpsc::Receiver<PublishUnit>,
    id: u64,
    mid: Mid,
    in_flight_limit: usize,
    control: mpsc::Sender<ControlCmd>,
    metrics: Option<&'static crate::health::StreamMetrics>,
) {
    let limit = in_flight_limit.max(1);
    let mut sends = JoinSet::new();
    let mut stale_kf_requested = false;
    loop {
        tokio::select! {
            // Apply backpressure to `rx` when all in-flight slots are busy,
            // and drop any unit whose enqueue-to-send deadline already elapsed
            // so stalled relay hops never deliver stale frames to viewers.
            unit = rx.recv(), if sends.len() < limit => match unit {
                Some(unit) => {
                    let deadline = unit.enqueued_at + FRAME_DEADLINE;
                    if tokio::time::Instant::now() >= deadline {
                        if let Some(m) = metrics {
                            m.inc_publish_in_flight_drops();
                        }
                        if !stale_kf_requested {
                            stale_kf_requested = true;
                            let _ = control.try_send(ControlCmd::Keyframe { id, mid });
                        }
                        continue;
                    }
                    stale_kf_requested = false;
                    let conn = conn.clone();
                    sends.spawn(async move {
                        frame::send_video(&conn, unit.data, deadline).await
                    });
                }
                None => break,
            },
            Some(res) = sends.join_next(), if !sends.is_empty() => {
                if !matches!(res, Ok(Ok(()))) {
                    if let Some(m) = metrics {
                        m.inc_publish_in_flight_drops();
                    }
                    let _ = control.try_send(ControlCmd::Keyframe { id, mid });
                }
            }
            _ = conn.closed() => break,
        }
    }
    closed(&control, id).await;
}

/// Poll the host's effective rate for a browser video track. Membership
/// changes are not pushed to publishers, so this is how joins and leaves
/// reach the browser's encoder.
pub(super) async fn native_targets(
    conn: Connection,
    request_kbps: u32,
    id: u64,
    mid: Mid,
    control: mpsc::Sender<ControlCmd>,
) {
    while let Ok(kbps) = control::video_target(&conn, request_kbps).await {
        let _ = control.try_send(ControlCmd::Target { id, mid, kbps });
        tokio::time::sleep(TARGET_POLL).await;
    }
}

/// Forward the relay's requests for a fresh picture to the browser as PLI.
pub(super) async fn native_keyframes(conn: Connection, id: u64, mid: Mid, control: mpsc::Sender<ControlCmd>) {
    while control::next_keyframe(&conn).await.is_ok() {
        let _ = control.try_send(ControlCmd::Keyframe { id, mid });
    }
}

/// Restores native frame order per track. Each frame has its own stream, so
/// a large key frame can finish after the small delta behind it.
#[derive(Default)]
pub(super) struct Reorder {
    pub(super) next: Option<u8>,
    pub(super) last_rtp: Option<u32>,
    pub(super) held: Vec<(Instant, media::Media)>,
    diag_skips: u8,
}

impl Reorder {
    pub(super) fn push(&mut self, unit: media::Media, now: Instant) -> Vec<media::Media> {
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
        // A paced, large delta can complete just behind a burst of tiny
        // frames on independent QUIC streams. Allow a full send window
        // only if all those frames together fit in one frame's byte budget.
        // Keep the 40 ms deadline and the old bound for large pictures.
        let mut ready = self.release();
        while self.held.len() > REORDER_HELD
            && (self.held.len() > VIDEO_IN_FLIGHT
                || self.held.iter().map(|(_, m)| m.payload.len()).sum::<usize>() > frame::MAX_FRAME)
        {
            self.skip(now);
            ready.extend(self.release());
        }
        ready
    }

    /// Give up on a missing frame once a later one waited long enough; the
    /// sequence gap then makes viewers wait for a key frame.
    pub(super) fn expire(&mut self, now: Instant) -> Vec<media::Media> {
        if self.next.is_none() {
            self.held.retain(|(at, _)| now - *at < REORDER_WAIT);
            return Vec::new();
        }
        if self.held.iter().any(|(at, _)| now - *at >= REORDER_WAIT) {
            self.skip(now);
        }
        self.release()
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.held.iter().map(|(at, _)| *at + REORDER_WAIT).min()
    }

    fn skip(&mut self, now: Instant) {
        let next = self.next.unwrap_or(0);
        self.next = self
            .held
            .iter()
            .map(|(_, unit)| unit.sequence)
            .min_by_key(|sequence| sequence.wrapping_sub(next));
        if self.diag_skips < 32 && rtc_diag_enabled()
            && let Some(skipped) = self.next.filter(|s| *s != next)
            && let Some((at, first)) = self.held.iter().min_by_key(|(at, _)| *at)
        {
            eprintln!(
                "RTC_REORDER track={} skipped={} held={} waited_ms={}",
                first.track,
                skipped.wrapping_sub(next),
                self.held.len(),
                now.saturating_duration_since(*at).as_millis(),
            );
            self.diag_skips += 1;
        }
    }

    pub(super) fn release(&mut self) -> Vec<media::Media> {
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

async fn push_watch_media(
    media_tx: &mpsc::Sender<MediaCmd>,
    cmd: MediaCmd,
    metrics: Option<&'static crate::health::StreamMetrics>,
) {
    match media_tx.try_send(cmd) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(cmd)) => {
            if timeout(Duration::from_millis(50), media_tx.send(cmd))
                .await
                .is_err()
                && let Some(m) = metrics
            {
                m.inc_watch_queue_drops();
            }
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

pub(super) async fn watch(
    conn: Connection,
    mut keyframes: mpsc::Receiver<u8>,
    allowed: HashMap<u8, Kind>,
    id: u64,
    media_tx: mpsc::Sender<MediaCmd>,
    control_tx: mpsc::Sender<ControlCmd>,
    metrics: Option<&'static crate::health::StreamMetrics>,
) {
    let accept = |raw: Bytes, kind: Kind| {
        media::decode(raw)
            .ok()
            .filter(|m| m.kind == kind && allowed.get(&m.track) == Some(&kind))
    };
    let mut reads = JoinSet::new();
    let mut requests = JoinSet::new();
    let mut order: HashMap<u8, Reorder> = HashMap::new();
    #[cfg(feature = "replay-timing")]
    let mut timing = allowed.keys().filter_map(|&track| {
        crate::relay::replay_timing::Timing::local(&conn, track, id).map(|t| (track, t))
    }).collect::<HashMap<_, _>>();
    loop {
        let deadline = order.values().filter_map(Reorder::deadline).min();
        tokio::select! {
            datagram = conn.read_datagram() => match datagram {
                Ok(raw) => if let Some(media) = accept(raw, Kind::Audio) {
                    #[cfg(feature = "replay-timing")]
                    if let Some(timing) = timing.get_mut(&media.track) {
                        timing.arrival();
                    }
                    let _ = media_tx.try_send(MediaCmd {
                        id,
                        media: DecodedMedia::from_media(&media),
                    });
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
                        push_watch_media(
                            &media_tx,
                            MediaCmd {
                                id,
                                media: DecodedMedia::from_media(&media),
                            },
                            metrics,
                        )
                        .await;
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now).into()), if deadline.is_some() => {
                let now = Instant::now();
                for track in order.values_mut() {
                    for media in track.expire(now) {
                        push_watch_media(
                            &media_tx,
                            MediaCmd {
                                id,
                                media: DecodedMedia::from_media(&media),
                            },
                            metrics,
                        )
                        .await;
                    }
                }
            }
            // Leave accepted repairs in the bounded channel until a slot
            // opens. Dequeuing and dropping them would consume the cooldown.
            Some(track) = keyframes.recv(), if requests.len() < KEYFRAME_REQUESTS => {
                let conn = conn.clone();
                requests.spawn(async move { let _ = control::request_keyframe(&conn, track).await; });
            }
            Some(_) = requests.join_next(), if !requests.is_empty() => {}
        }
    }
    closed(&control_tx, id).await;
}
