use super::*;

#[derive(Default)]
pub(super) struct Native {
    pub(super) publish: Vec<(usize, Connection)>,
    pub(super) watch: Option<Connection>,
    /// The host's id for the watch leg, when it reports one.
    pub(super) watch_peer: Option<u64>,
    /// Opaque reporting handle, separate from the internal QUIC peer id.
    pub(super) watch_id: Option<u64>,
    /// The host's ids for the publish legs (by track index), when it reports them.
    pub(super) publish_peers: HashMap<usize, u64>,
}

impl Native {
    pub(super) fn connections(&self) -> Vec<Connection> {
        self.publish
            .iter()
            .map(|(_, c)| c.clone())
            .chain(self.watch.clone())
            .collect()
    }
}

pub(super) async fn join(
    endpoint: Endpoint,
    addr: SocketAddr,
    server_name: String,
    session: String,
    channel: i64,
    role: Value,
    index: Option<usize>,
) -> std::result::Result<(Option<usize>, Connection, Option<u64>, Option<u64>), Error> {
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
        Ok((
            index,
            conn,
            reply["result"]["peer"].as_u64(),
            reply["result"]["watch_id"].as_u64(),
        ))
    } else {
        conn.close(0u8.into(), b"join refused");
        let code = reply["error"].as_str().unwrap_or("request_failed");
        Err(Error::Denied(code.to_owned()))
    }
}

pub(super) struct PublishUnit {
    pub(super) data: Bytes,
    pub(super) enqueued_at: tokio::time::Instant,
}

pub(super) enum Route {
    Publish {
        kind: Kind,
        codec: Codec,
        tx: mpsc::Sender<PublishUnit>,
        track: u8,
        /// Next native frame sequence for video.
        sequence: u8,
        /// Previous first packet, completed frame and RTP clock. Only
        /// populated by the opt-in local media gap trace.
        last_frame: Option<(Instant, Instant, u32)>,
        /// The host's id for this publish leg (room preview audio levels).
        peer: Option<u64>,
    },
    Watch {
        track: u8,
    },
}

pub(super) struct InflightFrame {
    pub(super) enqueued_at: Instant,
    pub(super) rtp_time: u32,
    pub(super) keyframe: bool,
    pub(super) bytes: usize,
}

/// Expected drain time budget for a keyframe at `rate_kbps` (1.25x wire time,
/// clamped so 4K keyframes drain cleanly while stalled links still shed).
pub(super) fn keyframe_drain_budget(bytes: usize, rate_kbps: u32) -> Duration {
    let ms = (bytes as u64).saturating_mul(10) / u64::from(rate_kbps.max(1_000));
    Duration::from_millis(ms).clamp(KEYFRAME_DRAIN_BUDGET_MIN, KEYFRAME_DRAIN_BUDGET_MAX)
}

/// Longest remaining primary backlog behind which a shedding leg still takes
/// an arriving keyframe. Refusing it leaves the viewer frozen until the relay
/// may notify the publisher again, up to 500 ms later. Half the queue age an
/// unshed leg tolerates keeps the added latency bounded and temporary.
pub(super) const SHED_KEYFRAME_BACKLOG: Duration = Duration::from_millis(125);

/// Opt-in per-leg anonymous wire-byte and queue diagnostics (`NOISE_RTC_DIAG=1`).
/// Disabled by default; bounded to at most [`MAX_DIAG_LINES`] lines per session.
const MAX_DIAG_LINES: u32 = 300;

pub(super) fn rtc_diag_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NOISE_RTC_DIAG")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TxPacketKind {
    PrimaryMedia,
    RtxResend,
    RtxPadding,
    ProbePadding,
    OtherRtp,
    Rtcp,
    NonRtp,
}

pub(super) fn classify_tx_packet(
    pkt: &[u8],
    primary_ssrc: Option<u32>,
    primary_pt: u8,
    rtx_ssrc: Option<u32>,
) -> TxPacketKind {
    if pkt.len() < 8 || (pkt[0] & 0xc0) != 0x80 {
        return TxPacketKind::NonRtp;
    }
    if (192..=223).contains(&pkt[1]) {
        return TxPacketKind::Rtcp;
    }
    if pkt.len() < 12 {
        return TxPacketKind::NonRtp;
    }
    let ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
    let has_padding = (pkt[0] & 0x20) != 0;
    let pt = pkt[1] & 0x7f;
    if ssrc == 0 {
        TxPacketKind::ProbePadding
    } else if primary_ssrc == Some(ssrc) && pt == primary_pt && !has_padding {
        TxPacketKind::PrimaryMedia
    } else if rtx_ssrc == Some(ssrc) {
        if has_padding {
            TxPacketKind::RtxPadding
        } else {
            TxPacketKind::RtxResend
        }
    } else {
        TxPacketKind::OtherRtp
    }
}

/// Bounded anonymous per-leg wire and frame counters (emitted only when
/// `NOISE_RTC_DIAG=1`). Never holds addresses, tokens, or payloads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TxDiagCounters {
    pub(super) pri_pkts: u64,
    pub(super) pri_bytes: u64,
    pub(super) rtx_pkts: u64,
    pub(super) rtx_bytes: u64,
    pub(super) pad_pkts: u64,
    pub(super) pad_bytes: u64,
    pub(super) probe_pkts: u64,
    pub(super) probe_bytes: u64,
    pub(super) other_rtp_bytes: u64,
    pub(super) rtcp_bytes: u64,
    pub(super) non_rtp_bytes: u64,
    pub(super) kf_written: u64,
    pub(super) delta_written: u64,
    pub(super) shed_frames: u64,
    pub(super) kf_requests: u64,
    pub(super) pli_received: u64,
}

impl TxDiagCounters {
    pub(super) fn record_tx(&mut self, kind: TxPacketKind, len: usize) {
        let n = len as u64;
        match kind {
            TxPacketKind::PrimaryMedia => {
                self.pri_pkts += 1;
                self.pri_bytes += n;
            }
            TxPacketKind::RtxResend => {
                self.rtx_pkts += 1;
                self.rtx_bytes += n;
            }
            TxPacketKind::RtxPadding => {
                self.pad_pkts += 1;
                self.pad_bytes += n;
            }
            TxPacketKind::ProbePadding => {
                self.probe_pkts += 1;
                self.probe_bytes += n;
            }
            TxPacketKind::OtherRtp => self.other_rtp_bytes += n,
            TxPacketKind::Rtcp => self.rtcp_bytes += n,
            TxPacketKind::NonRtp => self.non_rtp_bytes += n,
        }
    }

    pub(super) fn take_interval(&mut self) -> Self {
        std::mem::take(self)
    }
}

pub(super) struct Outgoing {
    pub(super) mid: Mid,
    pub(super) pt: Pt,
    pub(super) order: Order,
    pub(super) codec: media::Codec,
    pub(super) last_request: Option<Instant>,
    /// Waiting for a fresh reference. For HEVC this includes viewer feedback
    /// deferred by the cooldown or a full relay control queue.
    pub(super) watch_kf_in_flight: bool,
    /// Most recent AV1 sequence header OBU seen on this track, so a later
    /// keyframe that omits it still carries one for str0m's N=1 RTP flag.
    pub(super) av1_seq_hdr: Option<Bytes>,
    /// Primary RTP SSRC for this outgoing stream (excludes RTX and probe).
    pub(super) tx_ssrc: Option<u32>,
    /// RTX SSRC for this outgoing stream (used only for opt-in wire diagnostics).
    pub(super) tx_rtx_ssrc: Option<u32>,
    /// Primary media frames written to str0m whose final RTP packet has not
    /// yet left `Output::Transmit` (excludes padding and NACK resends).
    pub(super) inflight: VecDeque<InflightFrame>,
    /// When the most recent video keyframe was written to str0m on this leg.
    pub(super) last_keyframe_sent_at: Option<Instant>,
    /// When a keyframe responding to a recent track-level burst-loss repair
    /// was written to this leg, so normal 60-84 ms RTCP spacing right after it
    /// does not re-trigger on the rolling 1 s loss tail.
    pub(super) burst_repaired_at: Option<Instant>,
    /// Effective drain completion time of the last transmitted keyframe (clamped
    /// to its drain budget) so deltas queued behind it measure delay from when
    /// the keyframe finished draining rather than triggering false congestion.
    pub(super) last_keyframe_drained_at: Option<Instant>,
    pub(super) last_keyframe_bytes: usize,
    /// True while shedding delta frames because the media queue backed up;
    /// waits silently for `inflight` to drain, then requests one keyframe.
    pub(super) shedding: bool,
    pub(super) last_shed_keyframe: Option<Instant>,
    pub(super) sample: crate::health::WatchSample,
    pub(super) diag: TxDiagCounters,
}

impl Outgoing {
    pub(super) fn on_rtp_transmitted(
        &mut self,
        pkt_rtp: u32,
        marker: bool,
        now: Instant,
        rate_kbps: u32,
    ) {
        while let Some(front) = self.inflight.front() {
            let diff = pkt_rtp.wrapping_sub(front.rtp_time) as i32;
            if diff > 0 {
                if let Some(popped) = self.inflight.pop_front()
                    && popped.keyframe
                {
                    let budget = keyframe_drain_budget(popped.bytes, rate_kbps);
                    self.last_keyframe_drained_at = Some(now.min(popped.enqueued_at + budget));
                    self.last_keyframe_bytes = popped.bytes;
                }
            } else if diff == 0 && marker {
                if let Some(popped) = self.inflight.pop_front()
                    && popped.keyframe
                {
                    let budget = keyframe_drain_budget(popped.bytes, rate_kbps);
                    self.last_keyframe_drained_at = Some(now.min(popped.enqueued_at + budget));
                    self.last_keyframe_bytes = popped.bytes;
                }
                break;
            } else {
                break;
            }
        }
    }

    /// Wall-clock queue delay of primary media frames in `inflight`, excluding
    /// keyframe serialization time (bounded by `keyframe_drain_budget`) so a
    /// 4K keyframe never trips the 50 ms congestion ratchet or 250 ms shed loop
    /// on healthy links while stalled links still shed cleanly.
    pub(super) fn non_keyframe_queue_delay(&self, now: Instant, rate_kbps: u32) -> Duration {
        let last_kf_idx = self.inflight.iter().rposition(|f| f.keyframe);
        if let Some(kf_idx) = last_kf_idx {
            let kf = &self.inflight[kf_idx];
            let pre_kf_delay = (kf_idx > 0)
                .then(|| self.inflight.front())
                .flatten()
                .map(|f| now.saturating_duration_since(f.enqueued_at))
                .unwrap_or(Duration::ZERO);
            let post_kf_base = kf.enqueued_at + keyframe_drain_budget(kf.bytes, rate_kbps);
            let post_kf_delay = self
                .inflight
                .get(kf_idx + 1)
                .map(|f| now.saturating_duration_since(f.enqueued_at.max(post_kf_base)))
                .unwrap_or(Duration::ZERO);
            return pre_kf_delay.max(post_kf_delay);
        }
        let drain_base = self.last_keyframe_drained_at;
        self.inflight
            .front()
            .map(|f| {
                let base = drain_base.map_or(f.enqueued_at, |d| f.enqueued_at.max(d));
                now.saturating_duration_since(base)
            })
            .unwrap_or(Duration::ZERO)
    }

    // A backlog can grow and drain between two owner health samples. Keep
    // the instantaneous reading separate and reset only the interval peak.
    pub(super) fn take_queue_sample(&mut self, now: Instant, pace_kbps: u32) -> crate::health::WatchSample {
        let queue_ms = self.non_keyframe_queue_delay(now, pace_kbps).as_millis() as u64;
        crate::health::WatchSample {
            queue_ms,
            peak_queue_ms: std::mem::take(&mut self.sample.peak_queue_ms).max(queue_ms),
            queued_frames: self.inflight.len(),
            shedding: self.shedding,
            ..self.sample
        }
    }

    pub(super) fn shed_threshold(&self, now: Instant) -> Duration {
        // After this viewer has already drained a full queue and requested
        // repair, do not refill another quarter-second of dependent frames
        // before backing off. Keep the keyframe's own drain allowance.
        if self.last_shed_keyframe.is_some_and(|at| {
            now.saturating_duration_since(at) < SHED_KEYFRAME_INTERVAL * 2
        }) {
            return BWE_CONGESTION_QUEUE_DELAY;
        }
        if self.last_keyframe_bytes >= 64 * 1024
            && self
                .last_keyframe_drained_at
                .is_some_and(|at| now.saturating_duration_since(at) < POST_KEYFRAME_SHED_WINDOW)
        {
            MAX_PACER_QUEUE_AGE + POST_KEYFRAME_SHED_GRACE
        } else {
            MAX_PACER_QUEUE_AGE
        }
    }

    // Keyframes from the GOP timer or another viewer's PLI must respect
    // the same drain gate as the retry timer. Recovery ends on write.
    pub(super) fn shed(&mut self, now: Instant, delay: Duration, keyframe: bool, losing: bool) -> bool {
        // With both substantial measured loss and a growing primary
        // backlog, the queued prediction chain is already at risk.
        let threshold = if losing { BWE_CONGESTION_QUEUE_DELAY } else { self.shed_threshold(now) };
        if !self.shedding && delay >= threshold {
            self.shedding = true;
            self.order.started = false;
        }
        self.shedding && !(keyframe && self.is_media_queue_drained())
    }

    pub(super) fn recovery_due(&self, now: Instant) -> bool {
        self.shedding && self.is_media_queue_drained()
            && self.last_shed_keyframe.is_none_or(|at| now.saturating_duration_since(at) >= SHED_KEYFRAME_INTERVAL)
    }

    pub(super) fn is_media_queue_drained(&self) -> bool {
        self.inflight.is_empty()
    }

    /// Wire time the primary frames still queued need at `rate_kbps`. Counts
    /// a partly sent frame in full, so it errs towards a longer backlog.
    pub(super) fn backlog_drain(&self, rate_kbps: u32) -> Duration {
        let bytes: u64 = self.inflight.iter().map(|f| f.bytes as u64).sum();
        Duration::from_millis(bytes.saturating_mul(8) / u64::from(rate_kbps.max(1)))
    }

    /// While shedding, take a keyframe that arrives behind a short remaining
    /// backlog instead of waiting for an empty queue. No delta joins the queue
    /// while shedding, so the backlog only shrinks. Returns when the keyframe
    /// starts to serialize; the stale frames ahead of it stop counting as delay.
    pub(super) fn admit_late_keyframe(&self, now: Instant, rate_kbps: u32) -> Option<Instant> {
        // Never stack another repair behind a keyframe on a stalled link.
        // The sender commits this decision only after a successful write.
        if !self.shedding || self.is_media_queue_drained() || self.inflight.iter().any(|f| f.keyframe) {
            return None;
        }
        let backlog = self.backlog_drain(rate_kbps);
        if backlog > SHED_KEYFRAME_BACKLOG {
            return None;
        }
        Some(now + backlog)
    }
}

/// What to do with one native unit for one browser viewer.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admit {
    /// Write it at this extended, strictly increasing RTP time.
    Send(u64),
    /// Drop it; `true` when the viewer needs a fresh key frame to continue.
    Drop(bool),
}

/// Per-viewer ordering state of one watched track.
#[derive(Debug)]
pub(super) struct Order {
    pub(super) kind: Kind,
    /// Last extended RTP time, so 32-bit wraparound keeps media time monotonic.
    pub(super) last: Option<u64>,
    /// Next expected video frame sequence.
    pub(super) expected: Option<u8>,
    /// Video waits for a key frame at the start and after any gap: deltas
    /// without their references cannot be decoded.
    pub(super) started: bool,
}

impl Order {
    pub(super) fn new(kind: Kind) -> Self {
        Self {
            kind,
            last: None,
            expected: None,
            started: kind == Kind::Audio,
        }
    }

    pub(super) fn admit(&mut self, keyframe: bool, sequence: u8, rtp_time: u32) -> Admit {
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

/// Chromium may keep 100+ ms of video queued on a clean short path even
/// with a small receiver target. Only ask for immediate presentation after
/// sustained clean feedback. Playout-delay persists across frames, so
/// leave immediate mode on loss, stale feedback or a growing RTT.
#[derive(Default)]
pub(super) struct VideoPlayout {
    clean_since: Option<Instant>,
    last: Option<Instant>,
    last_short: Option<Instant>,
    last_repairable: Option<Instant>,
    last_immediate: Option<Instant>,
    last_max_ms: Option<u64>,
    elevated: bool,
    // Cumulative counters for bounded RTC_DIAG output. One-second
    // snapshots alone miss most of the individual feedback samples.
    deferred_rtt: u32,
    reset_rtt: u32,
    reset_loss: u32,
    reset_busy: u32,
    reset_stale: u32,
}

impl VideoPlayout {
    fn reset(&mut self, reason: fn(&mut Self) -> &mut u32) {
        self.elevated = false;
        self.last_short = None;
        if self.clean_since.take().is_some() {
            let count = reason(self);
            *count = count.saturating_add(1);
        }
    }

    pub(super) fn observe(
        &mut self,
        now: Instant,
        last_input: Instant,
        rtt_ms: Option<u64>,
        loss: Option<f32>,
        busy: bool,
    ) {
        // PeerStats can repeat the last reported RTT and rolling loss
        // during a blackout. A timer tick is not fresh inbound traffic.
        if self.stale(now) {
            self.reset(|p| &mut p.reset_stale);
        }
        if now.saturating_duration_since(last_input) > Duration::from_millis(500) {
            return;
        }
        // A short, lightly lossy leg can still fit a retransmission in
        // the normal buffer. Never use this evidence to request zero delay.
        if busy || loss.is_some_and(|l| !(0.0..=0.005).contains(&l))
            || rtt_ms.is_some_and(|ms| ms >= 85)
        {
            self.last_repairable = None;
        } else if loss.is_some() && rtt_ms.is_some_and(|ms| ms <= 35) {
            self.last_repairable = Some(last_input.min(now));
        }
        // A single report can lack one metric. Do not alternate between
        // immediate and buffered playback on a missing observation.
        if busy {
            self.reset(|p| &mut p.reset_busy);
            return;
        }
        if loss.is_some_and(|l| l != 0.0) {
            self.reset(|p| &mut p.reset_loss);
            return;
        }
        // A 20 ms path can report 25–55 ms across adjacent TWCC batches.
        // Bound the extra allowance by the last actual short measurement.
        // Higher readings cannot renew it or clear a pending excursion.
        let recent_short = !self.elevated && self.last_short.is_some_and(|at| {
            now.saturating_duration_since(at) <= Duration::from_millis(500)
        });
        let short = if recent_short {
            60
        } else if self.clean_since.is_some() {
            45
        } else {
            35
        };
        if let Some(rtt) = rtt_ms.filter(|&rtt| rtt > short) {
            // str0m measures the most recent packet through receipt of
            // its TWCC batch. Confirm one moderate excursion on a proven
            // path. Never extend the freshness deadline on that sample.
            if self.last_max_ms == Some(0) && self.clean_since.is_some()
                && !self.elevated && rtt < 85 && loss == Some(0.0)
            {
                self.elevated = true;
                self.deferred_rtt = self.deferred_rtt.saturating_add(1);
                return;
            }
            self.reset(|p| &mut p.reset_rtt);
            return;
        }
        if rtt_ms.is_none() || loss.is_none() {
            return;
        }
        self.elevated = false;
        self.last = Some(last_input.min(now));
        if rtt_ms.is_some_and(|ms| ms <= 35) {
            self.last_short = self.last;
        }
        self.clean_since.get_or_insert(now);
    }

    fn stale(&self, now: Instant) -> bool {
        self.last
            .is_none_or(|t| now.saturating_duration_since(t) > Duration::from_millis(500))
    }

    pub(super) fn max_ms(&mut self, now: Instant) -> Option<u64> {
        let immediate = !self.stale(now)
            && self
                .clean_since
                .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(2));
        // After a short impairment, allow the normal 50 ms watch buffer
        // while feedback recovers. Removing the cap in one jump can add
        // a 300 ms stall as the browser refills its estimated buffer.
        if immediate {
            self.last_immediate = Some(now);
            self.last_max_ms = Some(0);
        } else if let Some(last) = self.last_immediate {
            // For isolated loss on a proven nearby path, keep a small
            // repair window instead of letting the jitter buffer grow
            // indefinitely. Once released, require clean feedback again.
            let nearby = self.last_max_ms != Some(40_950)
                && self.last_repairable.is_some_and(|t| {
                    now.saturating_duration_since(t) <= Duration::from_millis(500)
                });
            self.last_max_ms = Some(if now.saturating_duration_since(last) < Duration::from_secs(4) {
                50
            } else if nearby {
                30
            } else {
                40_950
            });
        }
        self.last_max_ms
    }
}

/// A lost reference must invalidate dependent frames. An independent frame
/// after a gap is already a restart point. Leaving a hole immediately
/// before it makes the QUIC receiver wait for a frame we never published.
pub(super) fn publication_sequence(next: &mut u8, contiguous: bool, keyframe: bool) -> u8 {
    let frame = next.wrapping_add(u8::from(!contiguous && !keyframe));
    *next = frame.wrapping_add(1);
    frame
}

pub(super) struct Session {
    pub(super) id: u64,
    pub(super) channel: i64,
    pub(super) rtc: Rtc,
    pub(super) routes: HashMap<Mid, Route>,
    pub(super) outgoing: HashMap<u8, Outgoing>,
    /// Primary TX SSRC -> watched track id, for tracking transmitted primary media frames.
    pub(super) tx_ssrc_to_track: HashMap<u32, u8>,
    /// RTX TX SSRC -> watched track id, for opt-in wire diagnostics.
    pub(super) tx_rtx_ssrc_to_track: HashMap<u32, u8>,
    /// Watched video tracks on this session (for BWE feedback and stalled checks).
    pub(super) watched_video_tracks: Vec<u8>,
    /// Published video tracks `(track, mid)` on this session (for `TrackBwe` registration).
    pub(super) published_video_tracks: Vec<(u8, Mid)>,
    pub(super) local_ufrag: Option<String>,
    /// Local address in this session's own ICE answer, even after DNS changes.
    pub(super) local_candidate: Option<SocketAddr>,
    pub(super) send_buffer_video: usize,
    host_budget_kbps: Option<u32>,
    pub(super) bwe_enabled: bool,
    #[cfg(windows)]
    video_timer: Option<crate::windows_timer::TimerPeriodGuard>,
    pub(super) bwe_initial_kbps: u32,
    pub(super) bwe_desired_kbps: u32,
    pub(super) viewer_bwe_kbps: Option<u32>,
    pub(super) last_bwe_raw_kbps: Option<u64>,
    pub(super) bwe_dirty: bool,
    viewer_estimate_is_twcc: bool,
    last_bwe_refresh: Instant,
    last_burst_loss: Option<Instant>,
    native_pressure_until: Option<Instant>,
    feedback_resumed: Option<Instant>,
    short_feedback_gap: Option<(Instant, Instant)>,
    pub(super) track_bwe: Option<Arc<Mutex<TrackBwe>>>,
    last_probe_refresh: Instant,
    probe_recovery: ProbeRecovery,
    grant_known: bool,
    last_sample: Instant,
    diag_enabled: bool,
    diag_lines: u32,
    last_diag: Instant,
    diag_session: TxDiagCounters,
    last_peer_loss: Option<f32>,
    last_peer_rtt_ms: Option<u64>,
    video_playout: VideoPlayout,
    // Minimum RTT while the watch is healthy and the time of its most
    // recent healthy sample. A long interruption invalidates the baseline.
    clear_rtt: Option<(Duration, Instant)>,
    pub(super) incoming_rate_window_start: Instant,
    pub(super) incoming_rate_bytes: usize,
    /// Watched video payload rate over the last completed 500 ms window.
    pub(super) incoming_rate_kbps: Option<u32>,
    pub(super) watch_control: Option<mpsc::Sender<u8>>,
    pub(super) connections: Vec<Connection>,
    pub(super) tasks: Vec<AbortHandle>,
    pub(super) created: Instant,
    pub(super) last_input: Instant,
    pub(super) next: Instant,
    pub(super) seen_udp: bool,
    pub(super) connected: bool,
    pub(super) dead: bool,
    /// Present when the session publishes video that negotiated goog-remb.
    pub(super) cap: Option<RateCap>,
    /// Coalesce upstream PLI requests sent to a browser publisher per mid.
    pub(super) last_publish_pli: HashMap<Mid, Instant>,
    /// Mids with an unanswered PLI in flight; cleared when a clean keyframe
    /// arrives so the first PLI after each loss episode bypasses the 400 ms coalesce.
    pub(super) publish_pli_in_flight: HashSet<Mid>,
    pub(super) pending_repair: Vec<Mid>,
    pub(super) send_blocked: u64,
    pub(super) send_errors: u64,
    pub(super) last_send_warning: Option<Instant>,
    pub(super) metrics: Option<&'static crate::health::StreamMetrics>,
    pub(super) shed_events: u64,
    pub(super) shed_frames: u64,
    #[cfg(test)]
    pub(super) rtx_cache_resets: u64,
    pub(super) order_gaps: u64,
    pub(super) publish_queue_drops: u64,
    pub(super) plis_sent: u64,
    pub(super) plis_coalesced: u64,
    pub(super) watch_kf_requests: u64,
    pub(super) max_queue_delay_ms: u64,
    /// Room previews: told when the watch leg connects and of microphone levels.
    pub(super) observer: Option<Arc<dyn MediaObserver>>,
    pub(super) watch_peer: Option<u64>,
    /// Held until ICE+DTLS completes (`Event::Connected`) or the session ends.
    pub(super) pending_permit: Option<PendingGuard>,
    pub(super) _permit: OwnedSemaphorePermit,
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
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        id: u64,
        channel: i64,
        permit: OwnedSemaphorePermit,
        pending_permit: Option<PendingGuard>,
        tracks: &[TrackMap],
        offer_sdp: &str,
        host_budget_kbps: Option<u32>,
        watch_video_kbps: Option<u32>,
    ) -> Self {
        let now = Instant::now();
        let video = |codec| {
            tracks
                .iter()
                .any(|t| t.kind == Kind::Video && t.selected_codec() == codec)
        };
        let has_watch_video = tracks
            .iter()
            .any(|t| t.direction == Direction::Watch && t.kind == Kind::Video);
        let has_watch_audio = tracks
            .iter()
            .any(|t| t.direction == Direction::Watch && t.kind == Kind::Audio);
        // Enable BWE only when watching video with no watched audio so str0m's
        // probe_media can never land on an Opus m-line and disrupt browser audio.
        let bwe_enabled = has_watch_video && !has_watch_audio;
        let effective_watch_rate = match (watch_video_kbps, host_budget_kbps) {
            (Some(w), Some(b)) => Some(w.min(b)),
            (w, b) => w.or(b),
        };
        let bwe_initial_kbps = effective_watch_rate.map_or(DEFAULT_BWE_INITIAL_KBPS, |r| {
            (r.saturating_mul(5) / 4).clamp(2_000, MAX_BWE_DESIRED_KBPS)
        });
        let bwe_desired_kbps = effective_watch_rate.map_or(DEFAULT_BWE_DESIRED_KBPS, |r| {
            (r.saturating_mul(3) / 2).clamp(3_000, MAX_BWE_DESIRED_KBPS)
        });
        let reordering_video = if video(Codec::H265) {
            2 * REORDER_VIDEO_SEGMENTS
        } else {
            REORDER_VIDEO_SEGMENTS
        };
        let send_buffer_video = video_send_buffer_size(effective_watch_rate);
        let mut config = str0m::RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_ice_lite(true)
            .set_reordering_size_video(reordering_video)
            .set_reordering_size_audio(32)
            .set_send_buffer_video(send_buffer_video)
            .set_send_buffer_audio(128)
            .clear_codecs()
            .enable_opus(true, false)
            .enable_vp8(video(Codec::Vp8))
            .enable_vp9(video(Codec::Vp9))
            .enable_h265(video(Codec::H265));
        if bwe_enabled {
            config = config
                .set_extension(5, str0m::rtp::Extension::PlayoutDelay)
                .enable_bwe(Some(Bitrate::kbps(u64::from(bwe_initial_kbps))))
                // Inspect loss before the next GOP. Only video-only watch
                // transports have BWE enabled. Keep cap refresh near 1 Hz.
                .set_stats_interval(Some(Duration::from_millis(50)))
                .set_bwe_smoothing(false);
        }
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
        if video(Codec::Av1) {
            configure_av1_for_offer(&mut config, offer_sdp);
        }
        let rtc = config.build(now);
        Self {
            id,
            channel,
            rtc,
            routes: HashMap::new(),
            outgoing: HashMap::new(),
            tx_ssrc_to_track: HashMap::new(),
            tx_rtx_ssrc_to_track: HashMap::new(),
            watched_video_tracks: Vec::new(),
            published_video_tracks: Vec::new(),
            local_ufrag: None,
            local_candidate: None,
            send_buffer_video,
            host_budget_kbps,
            bwe_enabled,
            #[cfg(windows)]
            video_timer: None,
            bwe_initial_kbps,
            bwe_desired_kbps,
            viewer_bwe_kbps: None,
            last_bwe_raw_kbps: None,
            bwe_dirty: false,
            viewer_estimate_is_twcc: false,
            last_bwe_refresh: now,
            last_burst_loss: None,
            native_pressure_until: None,
            feedback_resumed: None,
            short_feedback_gap: None,
            track_bwe: None,
            last_probe_refresh: now,
            probe_recovery: ProbeRecovery::default(),
            grant_known: false,
            last_sample: now,
            diag_enabled: rtc_diag_enabled(),
            diag_lines: 0,
            last_diag: now,
            diag_session: TxDiagCounters::default(),
            last_peer_loss: None,
            last_peer_rtt_ms: None,
            video_playout: VideoPlayout::default(),
            clear_rtt: None,
            incoming_rate_window_start: now,
            incoming_rate_bytes: 0,
            incoming_rate_kbps: None,
            watch_control: None,
            observer: None,
            watch_peer: None,
            connections: Vec::new(),
            tasks: Vec::new(),
            created: now,
            last_input: now,
            next: now,
            seen_udp: false,
            connected: false,
            dead: false,
            cap: None,
            last_publish_pli: HashMap::new(),
            publish_pli_in_flight: HashSet::new(),
            pending_repair: Vec::new(),
            send_blocked: 0,
            send_errors: 0,
            last_send_warning: None,
            metrics: None,
            shed_events: 0,
            shed_frames: 0,
            #[cfg(test)]
            rtx_cache_resets: 0,
            order_gaps: 0,
            publish_queue_drops: 0,
            plis_sent: 0,
            plis_coalesced: 0,
            watch_kf_requests: 0,
            max_queue_delay_ms: 0,
            pending_permit,
            _permit: permit,
        }
    }

    pub(super) fn negotiate(
        &mut self,
        public: SocketAddr,
        offer: SdpOffer,
        tracks: &[TrackMap],
        video_target_kbps: Option<u32>,
    ) -> std::result::Result<String, Error> {
        let candidate = Candidate::host(public, "udp").map_err(|_| Error::UpstreamUnavailable)?;
        self.local_candidate = Some(public);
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
                    if codec == SdpCodec::Av1 {
                        w.payload_params()
                            .find(|p| {
                                p.spec().codec == codec
                                    && p.spec().format.profile.unwrap_or(0) == 0
                            })
                            .or_else(|| w.payload_params().find(|p| p.spec().codec == codec))
                            .map(|p| p.pt())
                    } else {
                        w.payload_params()
                            .find(|p| p.spec().codec == codec)
                            .map(|p| p.pt())
                    }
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
                self.published_video_tracks.push((entry.track, mid));
            }
            if entry.direction == Direction::Watch {
                let mut tx_ssrc = None;
                let mut tx_rtx_ssrc = None;
                if entry.kind == Kind::Video {
                    self.watched_video_tracks.push(entry.track);
                    if let Some(stream) = self.rtc.direct_api().stream_tx_by_mid(mid, None) {
                        stream.set_rtx_cache(
                            self.send_buffer_video,
                            Duration::from_secs(3),
                            Some(VIDEO_RTX_RATIO_CAP),
                        );
                        let ssrc = *stream.ssrc();
                        tx_ssrc = Some(ssrc);
                        self.tx_ssrc_to_track.insert(ssrc, entry.track);
                        if self.diag_enabled && let Some(rtx) = stream.rtx() {
                            let rtx = *rtx;
                            tx_rtx_ssrc = Some(rtx);
                            self.tx_rtx_ssrc_to_track.insert(rtx, entry.track);
                        }
                    }
                }
                let order = Order::new(entry.kind);
                self.outgoing.insert(
                    entry.track,
                    Outgoing {
                        mid,
                        pt,
                        order,
                        codec: wire,
                        last_request: None,
                        watch_kf_in_flight: false,
                        av1_seq_hdr: None,
                        tx_ssrc,
                        tx_rtx_ssrc,
                        inflight: VecDeque::new(),
                        last_keyframe_sent_at: None,
                        burst_repaired_at: None,
                        last_keyframe_drained_at: None,
                        last_keyframe_bytes: 0,
                        shedding: false,
                        last_shed_keyframe: None,
                        sample: Default::default(),
                        diag: TxDiagCounters::default(),
                    },
                );
                self.routes.insert(mid, Route::Watch { track: entry.track });
            }
        }
        if self.bwe_enabled {
            self.rtc
                .bwe()
                .set_bitrate(Bitrate::ZERO, Bitrate::kbps(u64::from(self.bwe_desired_kbps)));
        }
        // A sender without dynamic REMB gets the original hard ceiling.
        // Otherwise allow live upgrades up to the configured host limit.
        let ceiling = if self.cap.as_ref().is_some_and(|c| c.feedback_mid.is_some()) {
            self.host_budget_kbps
        } else {
            video_target_kbps
        };
        match ceiling {
            Some(limit) => Ok(tune_sdp_with_ceiling(&answer.to_sdp_string(), tracks, video_target_kbps, Some(limit))),
            None => Ok(tune_sdp(&answer.to_sdp_string(), tracks, video_target_kbps)),
        }
    }

    pub(super) fn start(
        &mut self,
        native: Native,
        tracks: &[TrackMap],
        shard: &ShardHandle,
        request_kbps: Option<u32>,
        startup_kbps: u32,
        host_budget_kbps: Option<u32>,
    ) {
        let id = self.id;
        if let Some(cap) = &mut self.cap {
            cap.has_host_target = request_kbps.is_some();
            cap.request = request_kbps.unwrap_or(0);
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
        self.watch_peer = native.watch_peer;
        let publish_peers = native.publish_peers;
        for (index, conn) in native.publish {
            let entry = &tracks[index];
            let mid = Mid::from(entry.mid.as_str());
            let queue_cap = match entry.kind {
                Kind::Audio => PUBLISH_QUEUE,
                Kind::Video => PUBLISH_VIDEO_QUEUE,
            };
            let (tx, rx) = mpsc::channel(queue_cap);
            let route = Route::Publish {
                kind: entry.kind,
                codec: entry.selected_codec(),
                tx,
                track: entry.track,
                sequence: 0,
                last_frame: None,
                peer: publish_peers.get(&index).copied(),
            };
            self.routes.insert(mid, route);
            let control = shard.control.clone();
            let task = match entry.kind {
                Kind::Audio => tokio::spawn(publish_audio(conn, rx, id, control)),
                Kind::Video => {
                    let keyframes =
                        tokio::spawn(native_keyframes(conn.clone(), id, mid, control.clone()));
                    self.tasks.push(keyframes.abort_handle());
                    if let Some(cap) = self
                        .cap
                        .as_ref()
                        .filter(|cap| cap.has_host_target && cap.mids.contains(&mid))
                    {
                        let targets = tokio::spawn(native_targets(
                            conn.clone(),
                            cap.request,
                            id,
                            mid,
                            control.clone(),
                        ));
                        self.tasks.push(targets.abort_handle());
                    }
                    let in_flight_limit = video_in_flight_slots(request_kbps);
                    tokio::spawn(publish_video(
                        conn,
                        rx,
                        id,
                        mid,
                        in_flight_limit,
                        control,
                        self.metrics,
                    ))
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
            let task = tokio::spawn(watch(
                conn,
                rx,
                allowed,
                id,
                shard.media.clone(),
                shard.control.clone(),
                self.metrics,
            ));
            self.tasks.push(task.abort_handle());
        }
    }

    /// Drive timers and drain output. Returns false when the session must end.
    pub(super) fn pump(
        &mut self,
        socket: &UdpSocket,
        config: &RtcConfig,
        track_bwe: &Mutex<TrackBwe>,
        now: &mut Instant,
        full_sweep: bool,
    ) -> bool {
        let connect_limit = if self.seen_udp {
            config.connect_timeout
        } else {
            config.initial_stun_timeout.min(config.connect_timeout)
        };
        if self.dead
            || (!self.connected && *now - self.created > connect_limit)
            || *now - self.last_input > config.idle_timeout
            || (full_sweep && self.connections.iter().any(|c| c.close_reason().is_some()))
        {
            return false;
        }
        if self.next <= *now {
            if self.rtc.handle_input(Input::Timeout(*now)).is_err() {
                return false;
            }
            self.drain(socket, now);
            if self.dead || !self.rtc.is_alive() {
                return false;
            }
        }
        if self.connected {
            if self.cap.is_some() {
                self.apply_cap(track_bwe, *now);
            }
            if !self.watched_video_tracks.is_empty() {
                // Use a live host grant as probe headroom, never as evidence
                // of delivery. Only real transport feedback changes the cap.
                if self.bwe_enabled && now.saturating_duration_since(self.last_probe_refresh) >= Duration::from_secs(1) {
                    self.last_probe_refresh = *now;
                    let (desired, native) = {
                        let map = track_bwe.lock().unwrap();
                        let target = map.probe_target(self.channel, &self.watched_video_tracks);
                        let native = self.watched_video_tracks.iter()
                            .all(|&track| !map.publishers.contains_key(&(self.channel, track)));
                        (target, native)
                    };
                    self.grant_known = desired.is_some();
                    let fresh = self.viewer_estimate_is_twcc
                        && now.saturating_duration_since(self.last_bwe_refresh) < Duration::from_secs(2);
                    let old_minimum = self.probe_recovery.minimum_kbps;
                    let rate = if let Some(rate) = desired {
                        let idle_browser = !native && !ProbeRecovery::active_browser_video(
                            now.saturating_duration_since(self.incoming_rate_window_start),
                            self.incoming_rate_kbps,
                            self.viewer_bwe_kbps,
                        );
                        let busy = idle_browser || self.last_peer_loss.is_none_or(|loss| loss >= 0.02)
                            || self.outgoing.values().any(|o| o.shedding
                                || o.non_keyframe_queue_delay(*now, self.effective_pace_kbps()) >= BWE_CONGESTION_QUEUE_DELAY);
                        self.probe_recovery.target(*now, rate, self.viewer_bwe_kbps.filter(|_| fresh), busy)
                    } else {
                        self.probe_recovery = ProbeRecovery::default();
                        self.bwe_desired_kbps
                    };
                    let minimum = self.probe_recovery.minimum_kbps;
                    if rate != self.bwe_desired_kbps || minimum != old_minimum {
                        self.bwe_desired_kbps = rate;
                        self.rtc.bwe().set_bitrate(Bitrate::kbps(u64::from(minimum)), Bitrate::kbps(u64::from(rate)));
                    }
                }
                if self.diag_enabled
                    && self.diag_lines < MAX_DIAG_LINES
                    && now.saturating_duration_since(self.last_diag) >= Duration::from_secs(1)
                {
                    let dt_ms = now
                        .saturating_duration_since(self.last_diag)
                        .as_millis()
                        .max(1) as u64;
                    self.last_diag = *now;
                    let sess = self.diag_session.take_interval();
                    let age_ms = now.saturating_duration_since(self.created).as_millis() as u64;
                    let pace_kbps = self.effective_pace_kbps();
                    let raw_kbps = self.last_bwe_raw_kbps.map_or(-1i64, |v| v as i64);
                    let bwe_kbps = self.viewer_bwe_kbps.map_or(-1i64, i64::from);
                    let loss_bp = self
                        .last_peer_loss
                        .map_or(-1i64, |l| (l * 10_000.0).round() as i64);
                    let rtt_ms = self.last_peer_rtt_ms.map_or(-1i64, |v| v as i64);
                    let tracks = self.watched_video_tracks.clone();
                    for track in tracks {
                        if self.diag_lines >= MAX_DIAG_LINES {
                            break;
                        }
                        let Some(mid) = self.outgoing.get(&track).map(|o| o.mid) else {
                            continue;
                        };
                        let (q_pkts, q_bytes) = self
                            .rtc
                            .direct_api()
                            .stream_tx_by_mid(mid, None)
                            .and_then(|s| s.queue_info())
                            .map_or((0, 0), |q| (q.packet_count(), q.byte_size()));
                        let Some(out) = self.outgoing.get_mut(&track) else {
                            continue;
                        };
                        let d = out.diag.take_interval();
                        let q_ms = out.non_keyframe_queue_delay(*now, pace_kbps).as_millis() as u64;
                        let pri_kbps = d.pri_bytes.saturating_mul(8) / dt_ms;
                        let rtx_kbps = d.rtx_bytes.saturating_mul(8) / dt_ms;
                        let pad_kbps = d.pad_bytes.saturating_mul(8) / dt_ms;
                        let probe_kbps = sess.probe_bytes.saturating_mul(8) / dt_ms;
                        let other_bytes = sess.other_rtp_bytes.saturating_add(sess.non_rtp_bytes);
                        eprintln!(
                            "RTC_DIAG leg={} track={} age_ms={} dt_ms={} pri_kbps={} rtx_kbps={} pad_kbps={} probe_kbps={} pri_p={} rtx_p={} pad_p={} probe_p={} rtcp_B={} other_B={} kf_w={} dl_w={} shed_f={} shedding={} inflight={} q_pkts={} q_B={} q_ms={} raw_kbps={} bwe_kbps={} des_kbps={} loss_bp={} rtt_ms={} playout_max_ms={} pl_deferred={} pl_rtt={} pl_loss={} pl_busy={} pl_stale={} kf_req={} pli_in={}",
                            self.id,
                            track,
                            age_ms,
                            dt_ms,
                            pri_kbps,
                            rtx_kbps,
                            pad_kbps,
                            probe_kbps,
                            d.pri_pkts,
                            d.rtx_pkts,
                            d.pad_pkts,
                            sess.probe_pkts,
                            sess.rtcp_bytes,
                            other_bytes,
                            d.kf_written,
                            d.delta_written,
                            d.shed_frames,
                            u8::from(out.shedding),
                            out.inflight.len(),
                            q_pkts,
                            q_bytes,
                            q_ms,
                            raw_kbps,
                            bwe_kbps,
                            self.bwe_desired_kbps,
                            loss_bp,
                            rtt_ms,
                            self.video_playout.last_max_ms.map_or(-1, |ms| ms as i64),
                            self.video_playout.deferred_rtt,
                            self.video_playout.reset_rtt,
                            self.video_playout.reset_loss,
                            self.video_playout.reset_busy,
                            self.video_playout.reset_stale,
                            d.kf_requests,
                            d.pli_received,
                        );
                        self.diag_lines += 1;
                    }
                }
                let sample = self.metrics.filter(|_| {
                    now.saturating_duration_since(self.last_sample) >= Duration::from_secs(1)
                }).map(|metrics| {
                    self.last_sample = *now;
                    let at_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    (metrics, at_ms, self.effective_pace_kbps())
                });
                // Repeat unanswered requests: one lost request must not freeze a track.
                // While shedding deltas under congestion, stay silent until the
                // media queue drains, then request at most ~1 keyframe per second.
                let mut stalled = Vec::new();
                for &track in &self.watched_video_tracks {
                    let Some(mid) = self.outgoing.get(&track).map(|o| o.mid) else {
                        continue;
                    };
                    let queue_empty = self.bwe_enabled
                        && self
                            .rtc
                            .direct_api()
                            .stream_tx_by_mid(mid, None)
                            .and_then(|s| s.queue_info())
                            .is_some_and(|q| q.packet_count() == 0);
                    let Some(out) = self.outgoing.get_mut(&track) else {
                        continue;
                    };
                    if queue_empty {
                        out.inflight.clear();
                    }
                    // Read after checking the actual pacer. A stalled queue
                    // can keep aging even when the publisher sends no frames.
                    if let Some((metrics, at_ms, pace_kbps)) = sample {
                        let reading = out.take_queue_sample(*now, pace_kbps);
                        self.max_queue_delay_ms = self.max_queue_delay_ms.max(reading.queue_ms);
                        metrics.record_queue_delay_ms(reading.queue_ms);
                        if !metrics.sample(crate::health::WatchSample {
                            at_ms, leg: self.id, track,
                            viewer_kbps: self.viewer_bwe_kbps.map(|k| k / self.watched_video_tracks.len() as u32),
                            ..reading
                        }) {
                            // A dashboard read held the ring. Carry the peak
                            // until the next successful nonblocking write.
                            out.sample.peak_queue_ms = reading.peak_queue_ms;
                        }
                    }
                    if out.shedding {
                        if out.recovery_due(*now) {
                            stalled.push((track, WatchRepair::Shed));
                        }
                    } else if (!out.order.started
                        || (out.codec == Codec::H265 && out.watch_kf_in_flight))
                        && out.last_request.is_none_or(|at| now.saturating_duration_since(at) >= KEYFRAME_RETRY)
                    {
                        stalled.push((track, WatchRepair::Retry));
                    }
                }
                for (track, cause) in stalled {
                    self.want_keyframe(track, *now, cause);
                }
            }
        }
        self.drain(socket, now);
        !self.dead && self.rtc.is_alive()
    }

    pub(super) fn effective_pace_kbps(&self) -> u32 {
        self.viewer_bwe_kbps
            .unwrap_or(self.bwe_initial_kbps)
            .max(1_000)
    }

    /// True unless the pacer is known to outrun the arriving media. str0m
    /// paces at 1.1x its estimate and sends resends first, so the resends
    /// after a short outage delay primary media for a moment on a link that
    /// still has room. That backlog clears by itself. Unknown rates keep the
    /// cautious answer.
    pub(super) fn backlog_is_structural(&self) -> bool {
        match (self.last_bwe_raw_kbps, self.incoming_rate_kbps) {
            (Some(raw), Some(media)) => raw.saturating_mul(11) / 10 < u64::from(media),
            _ => true,
        }
    }

    /// Tell the browser promptly: RTCP BYE and DTLS close_notify.
    pub(super) fn finish(&mut self, socket: &UdpSocket) {
        if !self.published_video_tracks.is_empty() || !self.watched_video_tracks.is_empty() {
            let remb = self.cap.as_ref().and_then(|c| c.sent.map(|(k, _)| k));
            let host_target = self
                .cap
                .as_ref()
                .and_then(|c| c.targets.values().copied().next());
            if self.shed_events > 0
                || self.order_gaps > 0
                || self.publish_queue_drops > 0
                || self.plis_sent > 0
                || self.watch_kf_requests > 0
                || remb.is_some()
                || self.viewer_bwe_kbps.is_some()
            {
                eprintln!(
                    "RTC session {} video summary: remb_kbps={:?} host_target_kbps={:?} viewer_bwe_kbps={:?} max_q_ms={} shed_events={} shed_frames={} order_gaps={} pub_q_drops={} plis_sent={} plis_coalesced={} watch_kf_req={}",
                    self.id,
                    remb,
                    host_target,
                    self.viewer_bwe_kbps,
                    self.max_queue_delay_ms,
                    self.shed_events,
                    self.shed_frames,
                    self.order_gaps,
                    self.publish_queue_drops,
                    self.plis_sent,
                    self.plis_coalesced,
                    self.watch_kf_requests,
                );
            }
        }
        if self.rtc.is_alive() && self.rtc.close().is_ok() {
            let mut now = Instant::now();
            self.drain(socket, &mut now);
        }
    }

    pub(super) fn drain(&mut self, socket: &UdpSocket, now: &mut Instant) {
        let mut immediate_steps = 0usize;
        loop {
            match self.rtc.poll_output() {
                Err(_) => {
                    self.dead = true;
                    break;
                }
                Ok(Output::Timeout(at)) => {
                    self.next = at;
                    if let Some(mid) = self.pending_repair.pop() {
                        self.request_keyframe(mid, *now);
                        continue;
                    }
                    // str0m's LeakyBucketPacer requests an immediate 1us timeout
                    // between packets in a burst. Advance already-due timeouts
                    // inline so a burst flushes in one drain without bouncing
                    // through tokio::select!. Keep `now` monotonically non-decreasing
                    // across the enclosing batch.
                    if immediate_steps < MAX_IMMEDIATE_STEPS {
                        let cur = Instant::now();
                        if cur > *now {
                            *now = cur;
                        }
                        if at <= *now {
                            immediate_steps += 1;
                            if self.rtc.handle_input(Input::Timeout(*now)).is_err() {
                                self.dead = true;
                                break;
                            }
                            continue;
                        }
                    }
                    break;
                }
                Ok(Output::Transmit(t)) => {
                    let is_rtp = t.contents.len() >= 12
                        && (t.contents[0] & 0xc0) == 0x80
                        && !(192..=223).contains(&t.contents[1]);
                    if is_rtp && !self.tx_ssrc_to_track.is_empty() {
                        let ssrc = u32::from_be_bytes([
                            t.contents[8],
                            t.contents[9],
                            t.contents[10],
                            t.contents[11],
                        ]);
                        if let Some(&track) = self.tx_ssrc_to_track.get(&ssrc) {
                            let rate_kbps = self.effective_pace_kbps();
                            if let Some(out) = self.outgoing.get_mut(&track)
                                && (t.contents[1] & 0x7f) == *out.pt
                            {
                                let pkt_rtp = u32::from_be_bytes([
                                    t.contents[4],
                                    t.contents[5],
                                    t.contents[6],
                                    t.contents[7],
                                ]);
                                let marker = (t.contents[1] & 0x80) != 0;
                                out.on_rtp_transmitted(pkt_rtp, marker, *now, rate_kbps);
                            }
                        }
                    }
                    if self.diag_enabled {
                        let len = t.contents.len();
                        if is_rtp {
                            let ssrc = u32::from_be_bytes([
                                t.contents[8],
                                t.contents[9],
                                t.contents[10],
                                t.contents[11],
                            ]);
                            if ssrc == 0 {
                                self.diag_session.record_tx(TxPacketKind::ProbePadding, len);
                            } else if let Some(&track) = self
                                .tx_ssrc_to_track
                                .get(&ssrc)
                                .or_else(|| self.tx_rtx_ssrc_to_track.get(&ssrc))
                                && let Some(out) = self.outgoing.get_mut(&track)
                            {
                                let kind = classify_tx_packet(
                                    &t.contents,
                                    out.tx_ssrc,
                                    *out.pt,
                                    out.tx_rtx_ssrc,
                                );
                                out.diag.record_tx(kind, len);
                            } else {
                                self.diag_session.record_tx(TxPacketKind::OtherRtp, len);
                            }
                        } else if t.contents.len() >= 8
                            && (t.contents[0] & 0xc0) == 0x80
                            && (192..=223).contains(&t.contents[1])
                        {
                            self.diag_session.record_tx(TxPacketKind::Rtcp, len);
                        } else {
                            self.diag_session.record_tx(TxPacketKind::NonRtp, len);
                        }
                    }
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

    pub(super) fn received_input(&mut self, now: Instant) {
        // A blackout interrupts feedback on a receive-only watch. With
        // continuous feedback, loss may instead indicate a sustained cap.
        // Do not add a large repair frame on that evidence alone.
        if self.bwe_enabled {
            let gap = now.saturating_duration_since(self.last_input);
            if gap >= Duration::from_millis(85) {
                self.feedback_resumed = Some(now);
            } else if gap >= Duration::from_millis(60) {
                self.short_feedback_gap = Some((self.last_input, now));
            }
        }
        self.last_input = now;
    }

    pub(super) fn event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.connected = true;
                // Release the per-member pending-offer slot as soon as ICE+DTLS completes.
                self.pending_permit = None;
                if self.bwe_enabled {
                    // A coarse Windows wakeup can stretch a short probe train
                    // enough to measure the relay timer instead of the link.
                    // Acquire only after connection and release with the watch.
                    #[cfg(windows)]
                    self.video_timer.get_or_insert_with(crate::windows_timer::TimerPeriodGuard::acquire);
                    self.rtc
                        .bwe()
                        .set_bitrate(Bitrate::ZERO, Bitrate::kbps(u64::from(self.bwe_desired_kbps)));
                }
                if let (Some(observer), Some(peer)) = (&self.observer, self.watch_peer) {
                    observer.receiving(peer);
                }
                // Pictures sent before DTLS completed were dropped.
                let now = Instant::now();
                let video = self.watched_video_tracks.clone();
                for track in video {
                    self.want_keyframe(track, now, WatchRepair::Connected);
                }
            }
            // The browser closed the peer connection (DTLS close_notify).
            Event::Closed | Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                self.dead = true;
            }
            Event::PeerStats(stats) => {
                self.last_peer_loss = stats.egress_loss_fraction;
                self.last_peer_rtt_ms = stats.rtt.map(|rtt| rtt.as_millis() as u64);
                let at = stats.timestamp;
                if self.bwe_enabled {
                    self.video_playout.observe(
                        at,
                        self.last_input,
                        self.last_peer_rtt_ms,
                        self.last_peer_loss,
                        self.outgoing.values().any(|o| o.shedding),
                    );
                }
                let baseline = self.clear_rtt
                    .filter(|&(_, seen)| at.saturating_duration_since(seen) < Duration::from_secs(10))
                    .map(|(rtt, _)| rtt);
                // Sub-second feedback around synthetic cap transitions. Share
                // the existing per-session diagnostic line budget.
                #[cfg(feature = "replay-timing")]
                if self.diag_enabled && self.diag_lines < MAX_DIAG_LINES
                    && self.bwe_enabled && self.watched_video_tracks.as_slice() == [21]
                    && stats.egress_loss_fraction.is_some_and(|v| v > 0.0)
                    && self.connections.first().is_some_and(|c| c.remote_address().ip().is_loopback())
                {
                    eprintln!(
                        "RTC_STEP leg={} at_ms={} age_ms={} loss_bp={} rtt_ms={} base_ms={} input_ms={} raw={} bwe={} media={} long_gap_ms={} short_gap_ms={}",
                        self.id,
                        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(),
                        at.saturating_duration_since(self.created).as_millis(),
                        (self.last_peer_loss.unwrap_or_default()*10000.0).round() as u32,
                        self.last_peer_rtt_ms.unwrap_or_default(),
                        baseline.unwrap_or_default().as_millis(),
                        at.saturating_duration_since(self.last_input).as_millis(),
                        self.last_bwe_raw_kbps.unwrap_or_default(), self.viewer_bwe_kbps.unwrap_or_default(),
                        self.incoming_rate_kbps.unwrap_or_default(),
                        self.feedback_resumed.map_or(-1, |x| at.saturating_duration_since(x).as_millis() as i64),
                        self.short_feedback_gap.map_or(-1, |(_,x)| at.saturating_duration_since(x).as_millis() as i64)
                    );
                    self.diag_lines += 1;
                }
                if let Some(rtt) = stats.rtt
                    && stats.egress_loss_fraction.is_some_and(|loss| loss < 0.02)
                    && !self.outgoing.values().any(|o| o.shedding)
                {
                    self.clear_rtt = Some((baseline.map_or(rtt, |old| old.min(rtt)), at));
                }
                // str0m suppresses nearly unchanged bitrate estimates. Renew
                // only the existing scaled decision on live TWCC feedback.
                if self.viewer_estimate_is_twcc
                    && stats.egress_loss_fraction.is_some()
                    && stats.bwe_tx.is_some()
                    // A bitrate event can land just after a stats tick.
                    // Allow one sample of jitter at the 1 s boundary.
                    && at.saturating_duration_since(self.last_bwe_refresh) >= Duration::from_millis(900)
                {
                    self.last_bwe_refresh = at;
                    self.bwe_dirty = true;
                }

                // After a blackout Edge can NACK missing packets without
                // requesting a new reference. HEVC may have no periodic
                // IDR. Peer loss is a rolling one-second TWCC fraction, so
                // it identifies a particular video only on a single watch.
                // A confirmed HEVC blackout can end after the initial loss
                // sample or during startup. Still respect queue and rate limits.
                const QUIET: Duration = Duration::from_secs(2);
                let recent = |then| at.saturating_duration_since(then) <= Duration::from_millis(250);
                let long_gap = self.feedback_resumed.filter(|&then| recent(then));
                if let &[track] = self.watched_video_tracks.as_slice()
                    && stats.egress_loss_fraction.is_some_and(|loss| loss >= 0.05)
                    && let Some(out) = self.outgoing.get(&track)
                    && (at.saturating_duration_since(self.created) >= QUIET
                        || (out.codec == Codec::H265 && long_gap.is_some() && out.last_keyframe_sent_at.is_some()))
                {
                    let onset = self.last_burst_loss.replace(at).is_none_or(|last| {
                        at.saturating_duration_since(last) >= QUIET
                    });
                    // A returning control packet can split a 100 ms outage
                    // into shorter gaps. Only use that weaker signal if the
                    // round trip stays near the pre-loss minimum. Fixed
                    // propagation delay alone is not a queue. With no recent
                    // baseline keep the original absolute 20 ms limit.
                    // A saturated downstream queue can show heavy loss and
                    // a sustained RTT jump while the TWCC estimate still
                    // exceeds the offered media. Exclude outages, stale
                    // feedback, startup, idle sources and padding probes.
                    if onset && long_gap.is_none() && self.viewer_estimate_is_twcc
                        && self.probe_recovery.minimum_kbps == 0
                        && stats.bwe_tx.is_some()
                        && at.saturating_duration_since(self.last_input) < Duration::from_millis(60)
                        && stats.rtt.zip(baseline).is_some_and(|(rtt, base)| {
                            rtt.saturating_sub(base) >= Duration::from_millis(35)
                        })
                        && let (Some(media), Some(tb)) = (self.incoming_rate_kbps, &self.track_bwe)
                        && at.saturating_duration_since(self.incoming_rate_window_start) < Duration::from_millis(600)
                        && tb.lock().unwrap().note_native_pressure((self.channel, track), self.id, media, at)
                    {
                        self.native_pressure_until = Some(at + Duration::from_millis(100));
                    }
                    let short_gap = self.short_feedback_gap.filter(|&(_, end)| {
                        recent(end)
                            && stats.rtt.is_some_and(|rtt| {
                                rtt.saturating_sub(baseline.unwrap_or_default())
                                    < Duration::from_millis(20)
                            })
                    });
                    let shared_repair = self.track_bwe.as_ref().and_then(|tb| {
                        tb.lock()
                            .unwrap()
                            .recent_burst_repair((self.channel, track))
                            .filter(|&rep| recent(rep))
                    });
                    // Prefer an unambiguous >=85 ms blackout over a weaker 60-84 ms
                    // return spacing so normal RTCP cadence after a repair keyframe
                    // cannot mask that the outage was already repaired. Also avoid
                    // duplicating an in-flight burst repair just requested by a peer
                    // for the same outage, while keeping later losses actionable.
                    let needs_repair = if let Some(gap_end) = long_gap {
                        let local_repaired = out
                            .last_keyframe_sent_at
                            .is_some_and(|kf_at| kf_at >= gap_end);
                        let peer_repaired = shared_repair.is_some_and(|rep| rep >= gap_end);
                        !local_repaired && !peer_repaired
                    } else if let Some((gap_start, gap_end)) = short_gap {
                        let local_repaired = out
                            .last_keyframe_sent_at
                            .is_some_and(|kf_at| kf_at >= gap_end);
                        let peer_repaired = shared_repair.is_some_and(|rep| {
                            rep >= gap_end
                                || (rep >= gap_start
                                    && gap_end.saturating_duration_since(rep)
                                        < Duration::from_millis(60))
                        });
                        let recent_burst_kf = out.burst_repaired_at.is_some_and(|kf_at| {
                            gap_end.saturating_duration_since(kf_at) < Duration::from_millis(100)
                        });
                        !local_repaired && !peer_repaired && !recent_burst_kf
                    } else {
                        false
                    };
                    let pending_gap = out.codec == Codec::H265 && long_gap.is_some() && !out.watch_kf_in_flight;
                    if (onset || pending_gap)
                        && needs_repair
                        && !out.shedding
                        && out.non_keyframe_queue_delay(at, self.effective_pace_kbps())
                            < Duration::from_millis(20)
                    {
                        let before = self.watch_kf_requests;
                        self.want_keyframe(track, at, WatchRepair::Burst);
                        if self.watch_kf_requests > before
                            && let Some(tb) = &self.track_bwe
                        {
                            tb.lock().unwrap().note_burst_repair((self.channel, track), at);
                        }
                    }
                }
            }
            Event::EgressBitrateEstimate(kind) => {
                if self.watched_video_tracks.is_empty() {
                    return;
                }
                self.viewer_estimate_is_twcc = matches!(kind, BweKind::Twcc { can_probe: true, .. });
                let estimate = match kind {
                    BweKind::Twcc {
                        estimate,
                        can_probe: true,
                    }
                    | BweKind::Remb { estimate, .. } => Some(estimate),
                    // A loss-of-probing event repeats the last estimate.
                    // It must not extend the lifetime of stale feedback.
                    _ => None,
                };
                if let Some(estimate) = estimate {
                    let raw_kbps = estimate.as_u64() / 1000;
                    if self.viewer_estimate_is_twcc {
                        self.probe_recovery.observe(raw_kbps.min(u64::from(u32::MAX)) as u32);
                    }
                    // Only apply the congestion headroom discount when raw BWE
                    // drops materially (>5%, e.g. real AIMD overuse) or non-keyframe
                    // queue delay / shedding shows actual buildup. Tiny TWCC
                    // noise on an empty queue must not ratchet the publisher down.
                    let significant_drop = self.last_bwe_raw_kbps.is_some_and(|prev| {
                        raw_kbps.saturating_mul(100)
                            < prev.saturating_mul(100 - BWE_DECREASE_TRIGGER_PCT)
                    });
                    self.last_bwe_raw_kbps = Some(raw_kbps);
                    let now = Instant::now();
                    let rate_kbps = self.effective_pace_kbps();
                    let max_delay = self
                        .outgoing
                        .values()
                        .map(|o| o.non_keyframe_queue_delay(now, rate_kbps))
                        .max()
                        .unwrap_or(Duration::ZERO);
                    let congested = significant_drop
                        || self.outgoing.values().any(|o| o.shedding)
                        || max_delay >= BWE_CONGESTION_QUEUE_DELAY;
                    let scaled = if congested {
                        raw_kbps.saturating_mul(BWE_HEADROOM_NUM) / BWE_HEADROOM_DEN
                    } else {
                        raw_kbps.saturating_mul(BWE_PROBE_NUM) / BWE_PROBE_DEN
                    };
                    let kbps = scaled
                        .clamp(u64::from(MIN_BWE_FEEDBACK_KBPS), u64::from(u32::MAX))
                        as u32;
                    if let Some(m) = self.metrics {
                        m.set_viewer_bwe_kbps(kbps, raw_kbps);
                    }
                    if self.viewer_bwe_kbps != Some(kbps)
                        || now.saturating_duration_since(self.last_bwe_refresh) >= Duration::from_secs(1)
                    {
                        self.last_bwe_refresh = now;
                        self.viewer_bwe_kbps = Some(kbps);
                        self.bwe_dirty = true;
                    }
                }
            }
            Event::MediaData(data) => {
                let Some(Route::Publish {
                    kind,
                    codec,
                    tx,
                    track,
                    sequence,
                    last_frame,
                    peer,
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
                if *kind == Kind::Audio
                    && let (Some(observer), Some(peer), Some(level)) =
                        (&self.observer, *peer, data.ext_vals.audio_level)
                {
                    observer.audio_level(peer, level);
                }
                let mut repair = false;
                let mut clean_keyframe = false;
                let encoded = match kind {
                    Kind::Audio => {
                        if self.diag_enabled && self.diag_lines < MAX_DIAG_LINES {
                            let at = Instant::now();
                            if let Some((first, done, stamp)) =
                                last_frame.replace((data.network_time, at, rtp_time))
                            {
                                // Distinguish a gap at ingress from a jump in the
                                // sender's 48 kHz media clock or a delayed release.
                                let gap = at.saturating_duration_since(done).as_millis();
                                let arrival = data
                                    .network_time
                                    .saturating_duration_since(first)
                                    .as_millis();
                                let media = rtp_time.wrapping_sub(stamp) / 48;
                                if gap >= 45 || arrival >= 45 || media >= 45 || !data.contiguous {
                                    eprintln!(
                                        "RTC_AUDIO track={} age_ms={} gap_ms={} arrival_ms={} media_ms={} contiguous={}",
                                        *track,
                                        at.saturating_duration_since(self.created).as_millis(),
                                        gap,
                                        arrival,
                                        media,
                                        u8::from(data.contiguous),
                                    );
                                    self.diag_lines += 1;
                                }
                            }
                        }
                        media::encode_audio(*track, rtp_time, &data.data)
                    }
                    Kind::Video => {
                        if self.diag_enabled && self.diag_lines < MAX_DIAG_LINES {
                            let at = Instant::now();
                            if let Some((first, done, stamp)) =
                                last_frame.replace((data.network_time, at, rtp_time))
                            {
                                let gap = at.saturating_duration_since(done).as_millis();
                                if gap >= 100 || !data.contiguous {
                                    // Never print packets, absolute timestamps or client identifiers.
                                    eprintln!(
                                        "RTC_PUB track={} age_ms={} gap_ms={} arrival_ms={} media_ms={} assembly_ms={} frame_bytes={} contiguous={} keyframe={} remb_kbps={}",
                                        *track,
                                        at.saturating_duration_since(self.created).as_millis(),
                                        gap,
                                        data.network_time.saturating_duration_since(first).as_millis(),
                                        rtp_time.wrapping_sub(stamp) / 90,
                                        at.saturating_duration_since(data.network_time).as_millis(),
                                        data.data.len(),
                                        u8::from(data.contiguous),
                                        u8::from(data.is_keyframe()),
                                        self.cap.as_ref().and_then(|c| c.sent).map_or(0, |(kbps, _)| kbps),
                                    );
                                    self.diag_lines += 1;
                                }
                            }
                        }
                        let keyframe = data.is_keyframe();
                        // Keep the existing PLI policy even for a reported
                        // keyframe when ingress continuity is uncertain.
                        repair = !data.contiguous;
                        clean_keyframe = keyframe && data.contiguous;
                        let frame = publication_sequence(sequence, data.contiguous, keyframe);
                        media::encode_video_codec(*codec, *track, frame, rtp_time, keyframe, &data.data)
                    }
                };
                let is_video = *kind == Kind::Video;
                // Late media is worthless: drop rather than queue without bound.
                // Stamp enqueue time so stale video frames are dropped before
                // crossing to the relay. A dropped frame leaves a sequence gap
                // that viewers detect.
                let enqueued_at = tokio::time::Instant::now();
                if !encoded
                    .is_ok_and(|data| tx.try_send(PublishUnit { data, enqueued_at }).is_ok())
                    && is_video
                {
                    repair = true;
                    self.publish_queue_drops += 1;
                    if let Some(m) = self.metrics {
                        m.inc_publish_queue_drops();
                    }
                } else if clean_keyframe {
                    // A clean keyframe satisfied any earlier PLI on this mid;
                    // the next loss episode can bypass the 400 ms coalesce.
                    self.publish_pli_in_flight.remove(&data.mid);
                }
                if repair && !self.pending_repair.contains(&data.mid) {
                    self.pending_repair.push(data.mid);
                }
            }
            Event::KeyframeRequest(request) => {
                if let Some(Route::Watch { track }) = self.routes.get(&request.mid) {
                    let track = *track;
                    if let Some(out) = self.outgoing.get_mut(&track) {
                        out.diag.pli_received += 1;
                        // While shedding deltas under congestion, let the drain +
                        // 1/s shed recovery request the keyframe instead of piling
                        // another large keyframe onto a still-full queue.
                        if out.shedding {
                            return;
                        }
                    }
                    // The browser lost a picture: it needs a key frame even if
                    // this gateway forwarded everything in order.
                    self.want_keyframe(track, Instant::now(), WatchRepair::Browser);
                }
            }
            _ => {}
        }
    }

    /// Ask the native publisher of `track` for a key frame.
    /// Only a new order gap can bypass the cooldown.
    pub(super) fn want_keyframe(&mut self, track: u8, now: Instant, cause: WatchRepair) {
        // During a severe native downlink step, leave room for the first
        // lower-rate picture. A keyframe from the source can still arrive
        // earlier and end the wait without another shared request.
        if matches!(cause, WatchRepair::Shed) && self.native_pressure_until.is_some_and(|until| now < until) {
            return;
        }
        let (Some(out), Some(control)) = (self.outgoing.get_mut(&track), &self.watch_control)
        else {
            return;
        };
        // A browser can lose a reference even though the publisher-to-relay
        // order is intact. Remember a single PLI until a keyframe is written.
        if out.codec == Codec::H265 && matches!(cause, WatchRepair::Browser | WatchRepair::Burst) {
            out.watch_kf_in_flight = true;
        }
        let can_bypass = matches!(cause, WatchRepair::OrderGap)
            && !out.watch_kf_in_flight
            && out
                .last_request
                .is_none_or(|at| now.saturating_duration_since(at) >= KEYFRAME_BYPASS_COOLDOWN);
        if can_bypass
            || out
                .last_request
                .is_none_or(|at| now.saturating_duration_since(at) >= KEYFRAME_COALESCE)
        {
            // A failed enqueue cannot cover this viewer or another viewer's
            // loss. Only arm the cooldown and shared repair on dispatch.
            if control.try_send(track).is_err() {
                return;
            }
            out.last_request = Some(now);
            // A coalesced or refused request cannot repair the shed GOP.
            // Start the longer cooldown only after enqueue succeeds.
            if matches!(cause, WatchRepair::Shed) {
                out.last_shed_keyframe = Some(now);
            }
            out.watch_kf_in_flight = true;
            self.watch_kf_requests += 1;
            out.sample.keyframe_requests += 1;
            out.diag.kf_requests += 1;
            if self.diag_enabled && self.diag_lines < MAX_DIAG_LINES {
                eprintln!(
                    "RTC_REPAIR track={track} age_ms={} cause={cause:?}",
                    now.saturating_duration_since(self.created).as_millis(),
                );
                self.diag_lines += 1;
            }
            if let Some(m) = self.metrics {
                m.inc_watch_keyframe_requests();
            }
        }
    }

    /// Record the host's rate for one published video track.
    pub(super) fn set_target(&mut self, mid: Mid, kbps: u32, track_bwe: &Mutex<TrackBwe>, now: Instant) {
        if let Some(m) = self.metrics {
            m.set_host_target_kbps(kbps);
        }
        if let Some(cap) = &mut self.cap {
            cap.targets.insert(mid, kbps);
            if let Some(&(track, _)) = self.published_video_tracks.iter().find(|(_, m)| *m == mid) {
                track_bwe.lock().unwrap().update_grant((self.channel, track), self.id, kbps);
            }
            self.apply_cap(track_bwe, now);
        }
    }

    /// Pull the current downstream viewer BWE from `TrackBwe` and send the
    /// browser the connection-wide REMB the host allocation and viewer BWE imply.
    pub(super) fn apply_cap(&mut self, track_bwe: &Mutex<TrackBwe>, now: Instant) {
        let Some(cap) = &mut self.cap else { return };
        if !self.published_video_tracks.is_empty() {
            let bwe = track_bwe.lock().unwrap();
            for &(track, mid) in &self.published_video_tracks {
                match bwe.effective_for((self.channel, track)) {
                    Some(k) => {
                        cap.viewer_bwe.insert(mid, k);
                        if k < DEFAULT_VIDEO_START_KBPS {
                            cap.viewer_bwe_engaged = true;
                        }
                    }
                    None => {
                        cap.viewer_bwe.remove(&mid);
                    }
                }
            }
        }
        let Some(kbps) = cap.decide(now) else { return };
        // A browser applies REMB to its whole send rate, whichever SSRC it
        // names, so one report on the first video stream carries the total.
        let Some(mid) = cap.feedback_mid else { return };
        let mut api = self.rtc.direct_api();
        // The receive stream exists once the browser's SSRC is known.
        if let Some(stream) = api.stream_rx_by_mid(mid, None) {
            stream.request_remb(Bitrate::kbps(u64::from(kbps)));
            if let Some(m) = self.metrics {
                m.set_remb_kbps(kbps);
            }
            if let Some(cap) = &mut self.cap {
                cap.sent = Some((kbps, now));
                if !cap.has_host_target && kbps == RELEASE_REMB_KBPS {
                    cap.viewer_bwe_engaged = false;
                }
            }
        }
    }

    /// Ask the browser publishing `mid` for a key frame. The first PLI after a
    /// loss episode bypasses the 400 ms repeat coalesce only when no PLI is in
    /// flight and the previous PLI on `mid` was at least [`KEYFRAME_BYPASS_COOLDOWN`]
    /// ago; repeat requests otherwise coalesce to [`PUBLISH_PLI_COALESCE`].
    pub(super) fn request_keyframe(&mut self, mid: Mid, now: Instant) {
        let can_bypass = !self.publish_pli_in_flight.contains(&mid)
            && self
                .last_publish_pli
                .get(&mid)
                .is_none_or(|at| now.saturating_duration_since(*at) >= KEYFRAME_BYPASS_COOLDOWN);
        if !can_bypass
            && self
                .last_publish_pli
                .get(&mid)
                .is_some_and(|at| now.saturating_duration_since(*at) < PUBLISH_PLI_COALESCE)
        {
            self.plis_coalesced += 1;
            if let Some(m) = self.metrics {
                m.inc_publish_plis_coalesced();
            }
            return;
        }
        if let Some(mut writer) = self.rtc.writer(mid) {
            self.last_publish_pli.insert(mid, now);
            self.publish_pli_in_flight.insert(mid);
            self.plis_sent += 1;
            if let Some(m) = self.metrics {
                m.inc_publish_plis_sent();
            }
            let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
        }
    }

    /// Drop cached packets for an abandoned prediction chain so queued or
    /// subsequent NACK resends (which str0m prioritizes over primary media)
    /// cannot flood a congested link or crowd out a recovery keyframe.
    pub(super) fn reset_rtx_cache(&mut self, mid: Mid) {
        if let Some(stream) = self.rtc.direct_api().stream_tx_by_mid(mid, None) {
            stream.set_rtx_cache(
                self.send_buffer_video,
                Duration::from_secs(3),
                Some(VIDEO_RTX_RATIO_CAP),
            );
            #[cfg(test)]
            {
                self.rtx_cache_resets += 1;
            }
        }
    }

    /// Forward one native unit. Units the gateway dropped earlier show up as
    /// a sequence gap, which `Order` turns into a key frame wait.
    pub(super) fn send(
        &mut self,
        unit: DecodedMedia,
        egress: Option<&crate::health::EgressMeter>,
        now: Instant,
    ) {
        if !self.connected {
            return;
        }
        let (mid, pt) = match self.outgoing.get(&unit.track) {
            Some(out) if out.order.kind == unit.kind && out.codec == unit.codec => {
                (out.mid, out.pt)
            }
            _ => return,
        };
        // Under downstream congestion, shed delta frames based on primary media
        // queue delay (ignoring the most recent keyframe, padding, and NACK
        // resends). Drop deltas silently until the queue drains, then request
        // ONE recovery keyframe (rate-limited to ~1/s per viewer from shedding).
        let mut clear_rtx_before_write = false;
        let mut late_keyframe_base = None;
        if unit.kind == Kind::Video && self.bwe_enabled {
            self.incoming_rate_bytes = self
                .incoming_rate_bytes
                .saturating_add(unit.payload.len());
            let elapsed_ms = now
                .saturating_duration_since(self.incoming_rate_window_start)
                .as_millis() as u64;
            if elapsed_ms >= 500 {
                let observed_kbps = ((self.incoming_rate_bytes as u64).saturating_mul(8)
                    / elapsed_ms)
                    .min(u64::from(MAX_BWE_DESIRED_KBPS)) as u32;
                let target_desired = observed_kbps
                    .saturating_mul(3)
                    .saturating_div(2)
                    .clamp(3_000, MAX_BWE_DESIRED_KBPS);
                // A delivered burst must not compete with a known allocation.
                if !self.grant_known && target_desired > self.bwe_desired_kbps {
                    self.bwe_desired_kbps = target_desired;
                    self.rtc
                        .bwe()
                        .set_bitrate(Bitrate::ZERO, Bitrate::kbps(u64::from(self.bwe_desired_kbps)));
                }
                self.incoming_rate_kbps = Some(observed_kbps);
                self.incoming_rate_window_start = now;
                self.incoming_rate_bytes = 0;
            }
            let queue_empty = self
                .rtc
                .direct_api()
                .stream_tx_by_mid(mid, None)
                .and_then(|s| s.queue_info())
                .is_some_and(|q| q.packet_count() == 0);
            let rate_kbps = self.effective_pace_kbps();
            // Rolling loss can be the tail of an outage that resends have
            // already repaired. Shorten the wait only while the backlog
            // cannot clear by itself.
            let structural = self.backlog_is_structural();
            let losing = self.last_peer_loss.is_some_and(|loss| loss >= 0.05) && structural;
            // TWCC still counts drops from the preceding second after the
            // link clears. Use the same low-loss bound as the RTT baseline.
            let clearing = !structural && self.last_peer_loss.is_some_and(|loss| loss < 0.02);
            let out = self.outgoing.get_mut(&unit.track).unwrap();
            if queue_empty {
                out.inflight.clear();
            }
            let delay = out.non_keyframe_queue_delay(now, rate_kbps);
            let delay_ms = delay.as_millis() as u64;
            out.sample.peak_queue_ms = out.sample.peak_queue_ms.max(delay_ms);
            if delay_ms > self.max_queue_delay_ms {
                self.max_queue_delay_ms = delay_ms;
            }
            if let Some(m) = self.metrics {
                m.record_queue_delay_ms(delay_ms);
            }
            let was_shedding = out.shedding;
            // After repair, a large H.264 IDR can leave 50–125 ms of
            // dependent video behind it even after loss stops. Re-entering
            // shedding there starves the decoder until the next GOP and
            // renews the short threshold indefinitely. Give this queue
            // the same bounded drain time as an arriving repair. Never
            // admit deltas after the prediction chain has already broken.
            let drain = clearing && !was_shedding && delay < SHED_KEYFRAME_BACKLOG;
            // The loss and delay are downstream of this pacer. Its own
            // queue can be empty even while the viewer link is overflowing.
            // Stop feeding the damaged prediction chain so the queue can
            // drain, using the usual cache clear and keyframe recovery.
            let discard = if !unit.keyframe && self.native_pressure_until.is_some_and(|until| now < until) {
                out.shedding = true;
                out.order.started = false;
                true
            } else {
                !drain && out.shed(now, delay, unit.keyframe, losing)
            };
            // The repair itself may be the first frame over the age limit.
            // Apply the same drain budget on that frame as on later repairs.
            if discard && unit.keyframe {
                late_keyframe_base = out.admit_late_keyframe(now, rate_kbps);
            }
            if discard && late_keyframe_base.is_none() {
                if !was_shedding {
                    self.shed_events += 1;
                    if let Some(m) = self.metrics {
                        m.inc_watch_shed_events();
                    }
                }
                self.shed_frames += 1;
                out.sample.discarded += 1;
                out.diag.shed_frames += 1;
                if let Some(m) = self.metrics {
                    m.inc_watch_shed_frames();
                }
                out.order.expected = Some(unit.sequence.wrapping_add(1));
                if out.recovery_due(now) {
                    self.want_keyframe(unit.track, now, WatchRepair::Shed);
                }
                if !was_shedding {
                    self.reset_rtx_cache(mid);
                }
                return;
            }
            clear_rtx_before_write = out.shedding && unit.keyframe;
        }
        if clear_rtx_before_write {
            self.reset_rtx_cache(mid);
        }
        let frequency = match unit.kind {
            Kind::Audio => Frequency::FORTY_EIGHT_KHZ,
            Kind::Video => Frequency::NINETY_KHZ,
        };
        let out = self.outgoing.get_mut(&unit.track).unwrap();
        let was_started = out.order.started;
        let payload: Arc<[u8]> = if unit.codec == Codec::Av1 && unit.keyframe {
            match normalize_av1_keyframe(&unit.payload, &mut out.av1_seq_hdr) {
                std::borrow::Cow::Borrowed(_) => unit.payload,
                std::borrow::Cow::Owned(vec) => Arc::from(vec),
            }
        } else {
            unit.payload
        };
        let payload_len = payload.len();
        let rtc = &mut self.rtc;
        let mut wrote = false;
        let mut attempted = false;
        let admitted = deliver_raw(
            &mut out.order,
            unit.kind,
            unit.keyframe,
            unit.sequence,
            unit.rtp_time,
            payload_len,
            egress,
            |time| {
                attempted = true;
                wrote = rtc.writer(mid).is_some_and(|writer| {
                    let time = MediaTime::new(time, frequency);
                    let writer = if unit.kind == Kind::Video
                        && let Some(max) = self.video_playout.max_ms(now)
                    {
                        writer.playout_delay(MediaTime::from_millis(0), MediaTime::from_millis(max))
                    } else {
                        writer
                    };
                    writer.write(pt, now, time, payload).is_ok()
                });
                wrote
            },
        );
        if let Admit::Send(time) = admitted
            && wrote
            && unit.kind == Kind::Video
        {
            if unit.keyframe {
                if late_keyframe_base.is_some() {
                    out.inflight.clear();
                }
                self.native_pressure_until = None;
                out.sample.last_keyframe_bytes = payload_len;
                out.last_keyframe_sent_at = Some(now);
                let channel = self.channel;
                if self.track_bwe.as_ref().is_some_and(|tb| {
                    tb.lock()
                        .unwrap()
                        .recent_burst_repair((channel, unit.track))
                        .is_some_and(|at| {
                            now.saturating_duration_since(at) <= Duration::from_millis(250)
                        })
                }) {
                    out.burst_repaired_at = Some(now);
                }
                out.shedding = false;
                out.watch_kf_in_flight = false;
                out.diag.kf_written += 1;
            } else {
                out.diag.delta_written += 1;
            }
            if self.bwe_enabled {
                if (out.tx_ssrc.is_none() || (self.diag_enabled && out.tx_rtx_ssrc.is_none()))
                    && let Some(stream) = self.rtc.direct_api().stream_tx_by_mid(mid, None)
                {
                    if out.tx_ssrc.is_none() {
                        let ssrc = *stream.ssrc();
                        out.tx_ssrc = Some(ssrc);
                        self.tx_ssrc_to_track.insert(ssrc, unit.track);
                    }
                    if self.diag_enabled && out.tx_rtx_ssrc.is_none()
                        && let Some(rtx) = stream.rtx()
                    {
                        let rtx = *rtx;
                        out.tx_rtx_ssrc = Some(rtx);
                        self.tx_rtx_ssrc_to_track.insert(rtx, unit.track);
                    }
                }
                if out.inflight.len() >= 256 {
                    out.inflight.pop_front();
                }
                out.inflight.push_back(InflightFrame {
                    // A keyframe taken behind a short backlog starts to
                    // serialize once that backlog has left.
                    enqueued_at: late_keyframe_base.unwrap_or(now),
                    rtp_time: time as u32,
                    keyframe: unit.keyframe,
                    bytes: payload_len,
                });
            }
        }
        let refused = attempted && !wrote && unit.kind == Kind::Video;
        if refused {
            out.sample.write_failures += 1;
        }
        if admitted == Admit::Drop(true) && !out.shedding {
            if was_started && !refused && unit.kind == Kind::Video {
                self.order_gaps += 1;
                if let Some(m) = self.metrics {
                    m.inc_watch_order_gaps();
                }
            }
            let cause = if refused {
                WatchRepair::Refused
            } else if was_started {
                WatchRepair::OrderGap
            } else {
                WatchRepair::Retry
            };
            self.want_keyframe(unit.track, now, cause);
        }
    }
}

#[derive(Debug)]
pub(super) enum WatchRepair {
    Connected,
    Browser,
    OrderGap,
    Retry,
    Shed,
    Burst,
    Refused,
}

pub(super) fn is_dynamic_pt(pt: u8) -> bool {
    (35..=63).contains(&pt) || (96..=127).contains(&pt)
}

/// Ensure an AV1 keyframe's first packetized OBU is `OBU_SEQUENCE_HEADER`
/// (type 1), because `str0m`'s AV1 RTP packetizer sets the aggregation
/// header's `N` (new coded video sequence) bit only when `obus[0]` is a
/// sequence header. On the normal fast path (optional temporal delimiter
/// followed directly by sequence header) this returns `Cow::Borrowed` with no
/// allocation.
pub(super) fn normalize_av1_keyframe<'a>(
    payload: &'a [u8],
    cached_seq_hdr: &mut Option<Bytes>,
) -> std::borrow::Cow<'a, [u8]> {
    use std::borrow::Cow;
    const OBU_SEQUENCE_HEADER: u8 = 1;
    const OBU_TEMPORAL_DELIMITER: u8 = 2;
    const OBU_TILE_LIST: u8 = 8;
    const OBU_PADDING: u8 = 15;

    let mut pos = 0usize;
    let mut first_packetized: Option<u8> = None;
    let mut seq_range: Option<std::ops::Range<usize>> = None;

    while pos < payload.len() {
        let start = pos;
        let header = payload[pos];
        if header & 0x80 != 0 {
            break;
        }
        let obu_type = (header >> 3) & 0x0f;
        let has_ext = header & 0x04 != 0;
        let has_size = header & 0x02 != 0;
        pos += 1;
        if has_ext {
            if pos >= payload.len() {
                break;
            }
            pos += 1;
        }
        let end = if has_size {
            let mut size = 0usize;
            let mut shift = 0u32;
            let mut ok = false;
            while pos < payload.len() && shift < 56 {
                let b = payload[pos];
                pos += 1;
                size |= usize::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    ok = true;
                    break;
                }
                shift += 7;
            }
            if !ok {
                break;
            }
            let Some(end) = pos.checked_add(size) else {
                break;
            };
            if end > payload.len() {
                break;
            }
            end
        } else {
            payload.len()
        };
        if !matches!(
            obu_type,
            OBU_TEMPORAL_DELIMITER | OBU_TILE_LIST | OBU_PADDING
        ) && first_packetized.is_none()
        {
            first_packetized = Some(obu_type);
        }
        if obu_type == OBU_SEQUENCE_HEADER && seq_range.is_none() {
            seq_range = Some(start..end);
        }
        pos = end;
    }

    if let Some(range) = seq_range {
        *cached_seq_hdr = Some(Bytes::copy_from_slice(&payload[range.clone()]));
        if first_packetized == Some(OBU_SEQUENCE_HEADER) {
            return Cow::Borrowed(payload);
        }
        let mut out = Vec::with_capacity(payload.len());
        out.extend_from_slice(&payload[range.clone()]);
        out.extend_from_slice(&payload[..range.start]);
        out.extend_from_slice(&payload[range.end..]);
        return Cow::Owned(out);
    }
    if let Some(seq) = cached_seq_hdr.as_ref() {
        let mut out = Vec::with_capacity(seq.len() + payload.len());
        out.extend_from_slice(seq);
        out.extend_from_slice(payload);
        return Cow::Owned(out);
    }
    Cow::Borrowed(payload)
}

/// Admit one unit for one browser viewer and hand it to `write` (the RTP
/// writer). Video payload counts as egress only when admitted and written:
/// a frame the order drops or the writer refuses never leaves the host.
#[allow(clippy::too_many_arguments)]
pub(super) fn deliver_raw(
    order: &mut Order,
    kind: Kind,
    keyframe: bool,
    sequence: u8,
    rtp_time: u32,
    payload_len: usize,
    egress: Option<&crate::health::EgressMeter>,
    write: impl FnOnce(u64) -> bool,
) -> Admit {
    let previous_time = order.last;
    let admitted = order.admit(keyframe, sequence, rtp_time);
    if let Admit::Send(time) = admitted {
        let written = write(time);
        if kind == Kind::Video {
            if !written {
                // A refused reference cannot seed a prediction chain.
                order.last = previous_time;
                order.started = false;
                return Admit::Drop(true);
            }
            if let Some(meter) = egress {
                meter.add(payload_len);
            }
        }
    }
    admitted
}

#[cfg(test)]
pub(super) fn deliver(
    order: &mut Order,
    unit: &media::Media,
    egress: Option<&crate::health::EgressMeter>,
    write: impl FnOnce(u64) -> bool,
) -> Admit {
    deliver_raw(
        order,
        unit.kind,
        unit.keyframe,
        unit.sequence,
        unit.rtp_time,
        unit.payload.len(),
        egress,
        write,
    )
}
