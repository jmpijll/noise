//! Synthetic stereo game audio: two Opus publishers (tracks 6 and 7, one per
//! authenticated video source) and one viewer that selects only source A, with an
//! optional A→B selection-switch diagnostic. Independent of the duplex voice call
//! (tracks 4/5) and its connections.
//!
//! Each 10 ms stereo input frame `k` carries one callout per channel, built with
//! [`opus_voice::synth_frame`] from a distinct identity per (track, channel), so the
//! four channel identities in play never share a code at the same `k`. The viewer
//! decodes real stereo PCM with libopus in RTP order (PLC for gaps) and classifies
//! each channel's analysis window as matched, swapped (the other channel's code),
//! foreign (the other source's code), another code, no marker, concealed or not
//! observed. A callout counts as matched only when both channels match.
//!
//! Timing: `input_to_pcm = observed - (start + k * 10 ms)`, with the same
//! composition as the voice benchmark and disclosed in [`LatencyComposition`]:
//! 10 ms packetization, encoder lookahead, encode, transport, in-order reorder hold
//! (at most 20 ms once a gap is visible), decode, and the analysis window. No
//! playout buffer, mixer or audio device is modelled and nothing is played.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};

use super::*;
pub use crate::audio_start::TRACKS;
use crate::audio_start::{
    self, APPLICATION_NAME, BITRATE_BPS, CHANNELS, HostClock, NONE_US, Peer, ViewFrame, ViewLedger,
    channel_id, drain, micros, new_encoder, synth_stereo,
};
use crate::opus_voice::{
    self, CodecInfo, Detection, Detector, FRAME_SAMPLES, FRAME_US, FRAMES_PER_SECOND, MAX_FRAMES,
    ON_TIME_BUDGET_US, SAMPLE_RATE, SenderReport,
};
use noise_relay::rtc::{Kind, media::Codec};
use opus::{Channels, Decoder, Encoder};
use quinn::Connection;
use serde_json::Value;
use tokio::task::AbortHandle;
use tokio::time::timeout_at;

// Marker window geometry; must equal opus_voice's (pinned by `detector_reads_voice_synth`).
const WINDOW: usize = 256;
const WINDOW_OFFSET: usize = 64;

const REORDER_WAIT: Duration = Duration::from_millis(20);
const MAX_AHEAD: u32 = 64;
const RING_FRAMES: usize = 4;
const DRAIN: Duration = Duration::from_secs(1);
const TASK_GRACE: Duration = Duration::from_secs(5);
/// Post-sample selection-switch tail (outside the scored A sample).
pub const TAIL_SECONDS: u32 = opus_voice::POST_SAMPLE_TAIL_SECONDS;
/// One anchor per this many frames (100 ms).
const ANCHOR_FRAMES: u32 = 10;
/// The switch request goes out half a frame after the last A frame is sent.
const SWITCH_OFFSET: Duration = Duration::from_micros(FRAME_US / 2);

fn ids(track: u8) -> [u8; CHANNELS] {
    [channel_id(track, 0), channel_id(track, 1)]
}

fn other(track: u8) -> u8 {
    if track == TRACKS[0] {
        TRACKS[1]
    } else {
        TRACKS[0]
    }
}

// ---------------------------------------------------------------------------
// Public reports

#[derive(Debug, Clone, Serialize)]
pub struct LatencyComposition {
    pub packetization_us: u64,
    pub codec_lookahead_samples: u32,
    pub codec_lookahead_us: u64,
    /// Input samples from frame start to the end of the analysis window.
    pub window_end_after_input_samples: u32,
    /// Longest hold on a visible gap before concealment (only when packets reorder/lose).
    pub reorder_wait_max_us: u64,
    pub reorder_queue_frames: u32,
    pub playout_buffer: &'static str,
    pub audio_device: &'static str,
}

/// Same-host A/V alignment point. Both times are relative to the `start` passed
/// to `measure*` (the same `tokio::time::Instant` clock the video path uses).
#[derive(Debug, Clone, Serialize)]
pub struct Anchor {
    pub frame: u32,
    /// Source tick: first input sample of window `frame` after `start`.
    pub input_after_start_us: u64,
    /// Matched decoded stereo PCM (both channels), `None` if not matched.
    pub pcm_after_start_us: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ChannelReport {
    pub matched: u32,
    /// Carried this source's other channel (L/R swap or crosstalk winning).
    pub swapped: u32,
    /// Carried the other source's code for the same frame.
    pub foreign_source: u32,
    /// Carried some other valid code (wrong frame / identity).
    pub wrong_identity: u32,
    pub no_marker: u32,
    pub concealed: u32,
    pub not_observed: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct LaneReport {
    pub track: u8,
    pub member_id: i64,
    /// Scored frames are `[scheduled_first, scheduled_first + scheduled)` of the window.
    pub scheduled_first: u32,
    /// Source (RTP) frame number of `scheduled_first`; equal to it for local sources.
    pub source_first_frame: u32,
    /// Input instant of window frame 0 after `start` (0 for local sources).
    pub origin_after_start_us: u64,
    pub scheduled: u32,
    /// Both channels carried their own identity.
    pub matched: u32,
    pub on_time_75ms: u32,
    /// Percentiles over all scheduled callouts; `None` when the rank is a miss.
    pub input_to_pcm_p50_us: Option<u64>,
    pub input_to_pcm_p95_us: Option<u64>,
    pub input_to_pcm_max_matched_us: Option<u64>,
    pub deadline_met: bool,
    pub left: ChannelReport,
    pub right: ChannelReport,
    pub packets_received: u32,
    pub packets_lost: u32,
    pub packets_too_late: u32,
    pub arrival_after_capture_p50_us: Option<u64>,
    pub arrival_after_capture_p95_us: Option<u64>,
    pub arrival_after_capture_max_us: Option<u64>,
    /// Whole-run receive anomalies for this track.
    pub duplicates: u32,
    pub out_of_range: u32,
    /// Source frames from before the window (queued while subscribed before `start`).
    pub before_window: u32,
    pub bad_rtp_time: u32,
    pub forced_concealments: u32,
    pub decode_errors: u32,
    /// In-process sender; `None` for external sources (see the publisher's ledger
    /// and `audio_start::score`).
    pub sender: Option<SenderReport>,
    /// Every 10th scheduled frame (`frame % 10 == 0`), i.e. one per 100 ms.
    pub anchors_100ms: Vec<Anchor>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnselectedReport {
    /// Packets of the unselected track that reached the viewer anyway (must be 0).
    pub packets: u32,
    /// Of those, callouts that decoded with both channels intact.
    pub decoded_callouts: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwitchReport {
    pub switch_frame: u32,
    pub request_after_start_us: u64,
    pub ack_after_request_us: Option<u64>,
    pub error: Option<String>,
    /// A packets that arrived after the subscription reply (in flight at the switch).
    pub a_packets_after_ack: u32,
    pub last_a_packet_after_ack_us: Option<u64>,
    pub first_b_packet_after_request_us: Option<u64>,
    pub first_b_matched_after_request_us: Option<u64>,
    pub first_b_matched_frame: Option<u32>,
    /// First matched B PCM minus last matched A PCM.
    pub audio_gap_us: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ViewerCounters {
    pub malformed: u32,
    /// Datagrams for tracks other than 6/7.
    pub other_tracks: u32,
    /// Track 6/7 datagrams that were not Opus audio.
    pub not_opus_audio: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub mode: &'static str,
    /// `viewer_process_synthetic` or `external_publisher_processes`.
    pub source: &'static str,
    pub timing_scope: &'static str,
    pub input_instant: &'static str,
    pub observation_point: &'static str,
    pub marker: &'static str,
    pub codec: CodecInfo,
    pub latency_composition: LatencyComposition,
    pub sample_seconds: u32,
    /// Seconds after the scored sample during which the A→B switch is exercised.
    pub tail_seconds: u32,
    pub on_time_budget_us: u64,
    pub entry_lag_us: u64,
    pub viewer_member_id: i64,
    /// A's scored p95 within budget and `identity_clean`; the switch tail never gates it.
    pub deadline_met: bool,
    pub identity_clean: bool,
    pub a: LaneReport,
    /// B's lane in the tail, from the first frame sent after the switch reply.
    pub b: Option<LaneReport>,
    /// B while only A was selected (whole run in `a_only`, pre-request in switch mode).
    pub unselected_b: UnselectedReport,
    pub switch: Option<SwitchReport>,
    pub viewer: ViewerCounters,
    pub connection_error: Option<String>,
}

// ---------------------------------------------------------------------------
// Session

/// Check that `tracks` (presence or join reply) names `track` as Opus audio of `member`.
fn owns(tracks: &Value, track: u8, member: i64) -> Result<()> {
    let entries = live(tracks, track)?;
    ensure!(
        entries.len() == 1,
        "expected one live track {track}, found {}",
        entries.len()
    );
    let t = entries[0];
    ensure!(
        t["kind"] == "audio" && t["codec"] == "opus" && t["member_id"].as_i64() == Some(member),
        "track {track} is not member {member}'s Opus audio: {t}"
    );
    Ok(())
}

fn live(tracks: &Value, track: u8) -> Result<Vec<&Value>> {
    Ok(tracks
        .as_array()
        .context("track list missing")?
        .iter()
        .filter(|t| t["track"].as_u64() == Some(u64::from(track)))
        .collect())
}

/// Member owning live `kind` track `track` in a presence snapshot.
fn owner(tracks: &Value, track: u8, kind: &str) -> Result<i64> {
    let entries = live(tracks, track)?;
    ensure!(
        entries.len() == 1 && entries[0]["kind"] == kind,
        "expected one live {kind} track {track}: {tracks}"
    );
    entries[0]["member_id"]
        .as_i64()
        .with_context(|| format!("track {track} has no member"))
}

/// Viewer join. `expect` returns the audio owners `[A, B]` from presence (and may
/// check more); then the viewer subscribes to track 6 only.
async fn viewer(
    login: &Login,
    channel: i64,
    expect: impl FnOnce(&Value) -> Result<[i64; 2]>,
) -> Result<(Peer, Value, [i64; 2])> {
    let peer = audio_start::connect(login).await?;
    // Presence before the media join: the connection is still in RPC mode.
    let presence = member_request(
        &peer.connection,
        &login.session,
        "presence",
        json!({"channel":channel}),
    )
    .await?;
    let members = expect(&presence["tracks"])?;
    owns(&presence["tracks"], TRACKS[0], members[0])?;
    owns(&presence["tracks"], TRACKS[1], members[1])?;
    ensure!(
        members[0] != members[1],
        "game audio needs two distinct authenticated sources"
    );
    let role = json!({"kind":"watch","tracks":[TRACKS[0]]});
    let joined = member_request(
        &peer.connection,
        &login.session,
        "media",
        json!({"channel":channel,"role":role}),
    )
    .await?;
    owns(&joined["tracks"], TRACKS[0], members[0])?;
    ensure!(
        joined["tracks"].as_array().is_some_and(|t| t.len() == 1),
        "viewer join described more than the selected track: {}",
        joined["tracks"]
    );
    Ok((peer, presence["tracks"].clone(), members))
}

/// Where the synthetic sources run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// Publishers A/B are joined and driven by this (viewer) process.
    Local,
    /// Each share-window process runs its own `audio_start::GameAudioSource`.
    External,
}

pub(super) struct Session {
    /// Local: `[publisher A, publisher B, viewer]`; external: `[viewer]`.
    peers: Vec<Peer>,
    source: Source,
    /// Members owning tracks 6 and 7.
    pub members: [i64; 2],
    pub viewer_member: i64,
    /// Track the viewer currently subscribes to.
    selected: AtomicU8,
    /// Channel presence `tracks` seen by the viewer at open.
    presence: Value,
}

impl Session {
    /// Join A as publisher of track 6 and B of track 7 (each with its own
    /// authenticated session, i.e. the video sources' logins), then `viewer` watching
    /// only track 6. Verifies track ownership via presence and the join reply.
    pub async fn open(
        a: &Login,
        b: &Login,
        viewer_login: &Login,
        channel: i64,
        video: [u8; 2],
    ) -> Result<Self> {
        ensure!(
            a.pin == b.pin && a.pin == viewer_login.pin,
            "game audio publishers and viewer must use the same server"
        );
        let (pa, pb) = tokio::join!(
            audio_start::publisher(a, channel, TRACKS[0], video[0]),
            audio_start::publisher(b, channel, TRACKS[1], video[1])
        );
        let (pa, pb) = match (pa, pb) {
            (Ok(pa), Ok(pb)) => (pa, pb),
            (pa, pb) => {
                let mut peers = Vec::new();
                let mut error = None;
                for joined in [pa, pb] {
                    match joined {
                        Ok(peer) => peers.push(peer),
                        Err(e) => error = error.or(Some(e)),
                    }
                }
                drain(&peers).await;
                return Err(error.expect("one join failed"));
            }
        };
        let members = [pa.member_id, pb.member_id];
        let joined = viewer(viewer_login, channel, |_| Ok(members)).await;
        let (pv, presence, _) = match joined {
            Ok(joined) => joined,
            Err(e) => {
                drain(&[pa, pb]).await;
                return Err(e.context("game audio viewer join"));
            }
        };
        Ok(Self {
            members,
            viewer_member: pv.member_id,
            peers: vec![pa, pb, pv],
            source: Source::Local,
            selected: AtomicU8::new(TRACKS[0]),
            presence,
        })
    }

    /// External sources: the share-window processes publishing `video[0]` and
    /// `video[1]` each run their own synthetic game-audio sender (tracks 6 and 7).
    /// This process only subscribes and decodes. Requires the same-host clock
    /// directory; verifies each audio track's member owns the matching live video.
    pub async fn open_external(viewer_login: &Login, channel: i64, video: [u8; 2]) -> Result<Self> {
        ensure!(
            video.iter().all(|t| !TRACKS.contains(t)) && video[0] != video[1],
            "video tracks must be distinct from game audio tracks"
        );
        for track in TRACKS {
            audio_start::read_source_anchor(track)
                .with_context(|| format!("external game audio source {track} has not started"))?;
        }
        let (pv, presence, members) = viewer(viewer_login, channel, |tracks| {
            Ok([
                owner(tracks, video[0], "video")?,
                owner(tracks, video[1], "video")?,
            ])
        })
        .await
        .context("game audio viewer join")?;
        Ok(Self {
            members,
            viewer_member: pv.member_id,
            peers: vec![pv],
            source: Source::External,
            selected: AtomicU8::new(TRACKS[0]),
            presence,
        })
    }

    /// Check, against the presence snapshot taken at `open`, that `video[0]` and
    /// `video[1]` are live video tracks of game-audio sources A and B respectively.
    pub fn verify_video_sources(&self, video: [u8; 2]) -> Result<()> {
        for ((track, member), audio) in video.into_iter().zip(self.members).zip(TRACKS) {
            ensure!(
                owner(&self.presence, track, "video")? == member,
                "video track {track} is not game source member {member}'s video"
            );
            let source = self
                .presence
                .as_array()
                .and_then(|tracks| tracks.iter().find(|t| t["track"] == track))
                .context("missing source video")?;
            // Old hosts do not expose the association. On a new host a null
            // value means that no game audio belongs to this video.
            if let Some(associated) = source.get("game_audio_track") {
                ensure!(
                    *associated == audio,
                    "video track {track} did not advertise game audio {audio}"
                );
            }
        }
        Ok(())
    }

    /// A is scored for `seconds`, then both sources keep publishing for
    /// [`TAIL_SECONDS`] while the viewer switches to B via `control::subscribe([7])`
    /// at the sample end. Leaves the viewer on B; the next run reselects A first.
    pub async fn measure_with_switch_tail(&self, start: Instant, seconds: u32) -> Result<Report> {
        self.run(start, seconds, TAIL_SECONDS).await
    }

    pub async fn close_gracefully(&self) {
        drain(&self.peers).await;
    }

    fn viewer_connection(&self) -> Connection {
        self.peers
            .last()
            .expect("session has a viewer")
            .connection
            .clone()
    }

    /// Per lane `(source frame at window frame 0, its input instant - start in µs)`.
    /// Local sources start at `start`; external ones are mapped through their
    /// published QPC anchors to the first frame whose input is at or after `start`.
    fn origins(&self, start: Instant, clock: &HostClock) -> Result<[(u32, u64); 2]> {
        if self.source == Source::Local {
            return Ok([(0, 0); 2]);
        }
        let mut origins = [(0, 0); 2];
        for (origin, track) in origins.iter_mut().zip(TRACKS) {
            let anchor = clock.instant(audio_start::read_source_anchor(track)?.epoch_us);
            ensure!(
                anchor <= start,
                "game audio source {track} started after the watch request; its schedule must already run"
            );
            let elapsed = micros(start - anchor);
            let base = u32::try_from(elapsed.div_ceil(FRAME_US))
                .context("game audio source running too long")?;
            *origin = (base, u64::from(base) * FRAME_US - elapsed);
        }
        Ok(origins)
    }

    async fn run(&self, start: Instant, seconds: u32, tail_seconds: u32) -> Result<Report> {
        let switch = tail_seconds > 0;
        let viewer = self.viewer_connection();
        if self.selected.load(Ordering::Acquire) != TRACKS[0] {
            control::subscribe(&viewer, &[TRACKS[0]])
                .await
                .context("reselect A")?;
            self.selected.store(TRACKS[0], Ordering::Release);
        }
        let entry_lag_us = micros(Instant::now().saturating_duration_since(start));
        ensure!(seconds > 0, "game audio seconds must be positive");
        let sample = seconds
            .checked_mul(FRAMES_PER_SECOND)
            .context("run too long")?;
        let total = (seconds.checked_add(tail_seconds))
            .and_then(|s| s.checked_mul(FRAMES_PER_SECOND))
            .context("run too long")?;
        ensure!(
            total <= MAX_FRAMES,
            "game audio run limited to {MAX_FRAMES} frames"
        );
        let clock = HostClock::now()?;
        let origins = self.origins(start, &clock)?;
        let latest = origins.iter().map(|o| o.1).max().unwrap_or(0);
        let end = capture_complete(start + Duration::from_micros(latest), total) + DRAIN;
        let lookahead = usize::try_from(new_encoder()?.get_lookahead()?).context("lookahead")?;
        ensure!(
            lookahead + WINDOW_OFFSET + WINDOW <= (RING_FRAMES - 1) * FRAME_SAMPLES,
            "unexpected opus lookahead {lookahead}"
        );

        let mut guard = AbortOnDrop(Vec::with_capacity(4));
        let mut senders = Vec::with_capacity(2);
        if self.source == Source::Local {
            for (peer, track) in self.peers[..2].iter().zip(TRACKS) {
                let task = tokio::spawn(send(
                    peer.connection.clone(),
                    new_encoder()?,
                    track,
                    start,
                    total,
                ));
                guard.0.push(task.abort_handle());
                senders.push(task);
            }
        }
        let watch = tokio::spawn(view(
            viewer.clone(),
            start,
            total,
            lookahead,
            end,
            origins,
            [Some(sample), switch.then_some(total)],
        ));
        guard.0.push(watch.abort_handle());
        let switch_frame = sample;
        if switch {
            // Server selection is unknown until the reply; any early exit reselects A.
            self.selected.store(0, Ordering::Release);
        }
        let switcher = switch.then(|| {
            let viewer = viewer.clone();
            let a_origin = start + Duration::from_micros(origins[0].1);
            let request = capture_start(a_origin, switch_frame) + SWITCH_OFFSET;
            let task = tokio::spawn(async move {
                sleep_until(request).await;
                let sent = Instant::now();
                let result = control::subscribe(&viewer, &[TRACKS[1]]).await;
                (sent, result.map(|()| Instant::now()))
            });
            guard.0.push(task.abort_handle());
            task
        });

        let deadline = end + TASK_GRACE;
        let switched = match switcher {
            Some(task) => Some(
                timeout_at(deadline, task)
                    .await
                    .context("game audio switch timed out")?
                    .context("game audio switch panicked")?,
            ),
            None => None,
        };
        if let Some((_, Ok(_))) = &switched {
            self.selected.store(TRACKS[1], Ordering::Release);
        }
        let mut sent = Vec::with_capacity(2);
        for (task, track) in senders.into_iter().zip(TRACKS) {
            sent.push(
                timeout_at(deadline, task)
                    .await
                    .with_context(|| format!("game audio sender {track} timed out"))?
                    .context("game audio sender panicked")??,
            );
        }
        let watched = timeout_at(deadline, watch)
            .await
            .context("game audio viewer timed out")?
            .context("game audio viewer panicked")??;
        let sent: Option<[SendStats; 2]> = match sent.len() {
            0 => None,
            _ => Some(
                sent.try_into()
                    .map_err(|_| anyhow::anyhow!("two senders"))?,
            ),
        };
        let input = ReportInput {
            members: self.members,
            viewer_member: self.viewer_member,
            external: self.source == Source::External,
            seconds,
            tail_seconds,
            sample,
            total,
            lookahead,
            entry_lag_us,
            start,
            origins,
            switch: switched.map(|(req, ack)| (switch_frame, req, ack.map_err(|e| e.to_string()))),
        };
        let report = build_report(&input, sent, &watched);
        if self.source == Source::External {
            write_view_ledgers(&input, &report, &watched, &clock, end)?;
        }
        Ok(report)
    }
}

/// External mode: write each scored lane's per-frame observations in host QPC
/// microseconds for `audio_start::score` (numbers only).
fn write_view_ledgers(
    input: &ReportInput,
    report: &Report,
    watched: &ViewResult,
    clock: &HostClock,
    end: Instant,
) -> Result<()> {
    let watch_us = clock.epoch_us(input.start);
    let lanes = [(&report.a, 0u8)]
        .into_iter()
        .chain(report.b.as_ref().map(|b| (b, 1u8)));
    for ((scored, phase), lane) in lanes.zip(&watched.lanes) {
        let p = lane.playout.as_ref();
        let range = scored.scheduled_first..scored.scheduled_first + scored.scheduled;
        let frames = range
            .map(|i| {
                let k = i as usize;
                ViewFrame {
                    frame: lane.base + i,
                    phase,
                    arrival_us: (lane.arrival_us[k] != NONE_US)
                        .then(|| watch_us + i64::from(lane.arrival_us[k])),
                    pcm_us: p
                        .filter(|p| p.observed_us[k] != u64::MAX)
                        .map(|p| watch_us + p.observed_us[k] as i64),
                    matched: p.is_some_and(|p| p.matched(i)),
                }
            })
            .collect();
        audio_start::write_view(&ViewLedger {
            track: lane.track,
            watch_us,
            end_us: clock.epoch_us(end),
            uncertainty_us: clock.reference.uncertainty_us,
            lookahead_samples: input.lookahead as u32,
            frames,
        })?;
    }
    Ok(())
}

struct AbortOnDrop(Vec<AbortHandle>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

// ---------------------------------------------------------------------------
// In-process sending (local mode only)

fn capture_start(start: Instant, idx: u32) -> Instant {
    start + Duration::from_micros(u64::from(idx) * FRAME_US)
}

fn capture_complete(start: Instant, idx: u32) -> Instant {
    capture_start(start, idx + 1)
}

struct SendStats {
    sent: u32,
    send_errors: u32,
    opus_bytes: u64,
    lag_us: Vec<u64>,
}

async fn send(
    conn: Connection,
    mut encoder: Encoder,
    track: u8,
    start: Instant,
    total: u32,
) -> Result<SendStats> {
    let mut pcm = [0i16; CHANNELS * FRAME_SAMPLES];
    let mut out = [0u8; audio_start::MAX_OPUS_BYTES];
    let mut stats = SendStats {
        sent: 0,
        send_errors: 0,
        opus_bytes: 0,
        lag_us: Vec::with_capacity(total as usize),
    };
    for idx in 0..total {
        let complete = capture_complete(start, idx);
        sleep_until(complete).await;
        synth_stereo(track, idx, &mut pcm);
        let len = encoder.encode(&pcm, &mut out).context("opus encode")?;
        let packet = media::encode_audio(track, idx * FRAME_SAMPLES as u32, &out[..len])?;
        stats.opus_bytes += len as u64;
        match conn.send_datagram(packet) {
            Ok(()) => stats.sent += 1,
            Err(_) => stats.send_errors += 1,
        }
        stats
            .lag_us
            .push(micros(Instant::now().saturating_duration_since(complete)));
    }
    Ok(stats)
}

// ---------------------------------------------------------------------------
// Stereo in-order decode and verification (network-free)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pending,
    Matched,
    Swapped,
    Foreign,
    WrongIdentity,
    NoMarker,
    Concealed,
    NotObserved,
}

struct Playout {
    track: u8,
    /// Source frame of window frame 0 (identity codes use the source frame).
    base: u32,
    total: u32,
    lookahead: usize,
    decoder: Decoder,
    detector: Detector,
    ring: [Vec<i16>; CHANNELS],
    pcm: [i16; CHANNELS * FRAME_SAMPLES],
    /// Next RTP frame to decode; starts at the first frame this viewer decodes.
    decoded: u32,
    next_eval: u32,
    frame_real: Vec<bool>,
    outcome: Vec<[Outcome; CHANNELS]>,
    observed_us: Vec<u64>,
    decode_errors: u32,
}

impl Playout {
    fn new(track: u8, base: u32, total: u32, lookahead: usize, first: u32) -> Result<Self> {
        let n = total as usize;
        Ok(Self {
            track,
            base,
            total,
            lookahead,
            decoder: Decoder::new(SAMPLE_RATE, Channels::Stereo)?,
            detector: Detector::new(),
            ring: std::array::from_fn(|_| vec![0; RING_FRAMES * FRAME_SAMPLES]),
            pcm: [0; CHANNELS * FRAME_SAMPLES],
            decoded: first,
            next_eval: first,
            frame_real: vec![false; n],
            outcome: vec![[Outcome::Pending; CHANNELS]; n],
            observed_us: vec![u64::MAX; n],
            decode_errors: 0,
        })
    }

    fn window_start(&self, idx: u32) -> usize {
        idx as usize * FRAME_SAMPLES + self.lookahead + WINDOW_OFFSET
    }

    fn push(&mut self, packet: Option<&[u8]>, clock: impl FnOnce() -> u64) -> Result<()> {
        let idx = self.decoded;
        ensure!(idx < self.total, "decoded past end of run");
        let mut real = false;
        if let Some(packet) = packet {
            match self.decoder.decode(packet, &mut self.pcm, false) {
                Ok(FRAME_SAMPLES) => real = true,
                _ => self.decode_errors += 1,
            }
        }
        if !real {
            let n = self.decoder.decode(&[], &mut self.pcm, false)?;
            ensure!(n == FRAME_SAMPLES, "opus PLC returned {n} samples");
        }
        // The marker is verified later against these returned PCM samples.
        let now_us = clock();
        let base = (idx as usize % RING_FRAMES) * FRAME_SAMPLES;
        for n in 0..FRAME_SAMPLES {
            self.ring[0][base + n] = self.pcm[2 * n];
            self.ring[1][base + n] = self.pcm[2 * n + 1];
        }
        self.frame_real[idx as usize] = real;
        self.decoded += 1;
        let decoded_end = self.decoded as usize * FRAME_SAMPLES;
        while self.next_eval < self.total
            && self.window_start(self.next_eval) + WINDOW <= decoded_end
        {
            self.evaluate(self.next_eval, now_us);
            self.next_eval += 1;
        }
        Ok(())
    }

    fn evaluate(&mut self, idx: u32, now_us: u64) {
        let start = self.window_start(idx);
        let first = start / FRAME_SAMPLES;
        let last = (start + WINDOW - 1) / FRAME_SAMPLES;
        let all_real = (first..=last).all(|f| self.frame_real.get(f).copied().unwrap_or(false));
        let own = ids(self.track);
        let foreign = ids(other(self.track));
        let code = |id| opus_voice::callout_code(id, self.base.wrapping_add(idx));
        let ring_len = self.ring[0].len();
        for ch in 0..CHANNELS {
            let window: [i16; WINDOW] =
                std::array::from_fn(|i| self.ring[ch][(start + i) % ring_len]);
            self.outcome[idx as usize][ch] = match self.detector.detect(&window) {
                _ if !all_real => Outcome::Concealed,
                Detection::Code(c) if c == code(own[ch]) => Outcome::Matched,
                Detection::Code(c) if c == code(own[1 - ch]) => Outcome::Swapped,
                Detection::Code(c) if foreign.iter().any(|&f| c == code(f)) => Outcome::Foreign,
                Detection::Code(_) => Outcome::WrongIdentity,
                _ => Outcome::NoMarker,
            };
        }
        self.observed_us[idx as usize] = now_us;
    }

    fn finish(&mut self) {
        for o in &mut self.outcome[self.next_eval as usize..] {
            *o = [Outcome::NotObserved; CHANNELS];
        }
        self.next_eval = self.total;
    }

    fn matched(&self, idx: u32) -> bool {
        self.outcome[idx as usize] == [Outcome::Matched; CHANNELS]
    }
}

/// Per-track receive state: reorder queue in front of a lazily started playout.
struct Lane {
    track: u8,
    /// Source frame of window frame 0.
    base: u32,
    /// Input instant of window frame 0 minus `start` (µs).
    origin_us: u64,
    total: u32,
    lookahead: usize,
    playout: Option<Playout>,
    pending: BTreeMap<u32, Bytes>,
    gap_since: Option<Instant>,
    arrival_us: Vec<u32>,
    late: Vec<bool>,
    duplicates: u32,
    out_of_range: u32,
    /// Source frames before the window (sent before `start`, e.g. queued at subscribe).
    before_window: u32,
    bad_rtp_time: u32,
    forced_concealments: u32,
}

fn advance(
    playout: &mut Playout,
    pending: &mut BTreeMap<u32, Bytes>,
    target: u32,
    clock: impl Fn() -> u64 + Copy,
) -> Result<()> {
    while playout.decoded < target.min(playout.total) {
        let packet = pending.remove(&playout.decoded);
        playout.push(packet.as_deref(), clock)?;
    }
    while let Some(packet) = pending.remove(&playout.decoded) {
        playout.push(Some(&packet), clock)?;
    }
    Ok(())
}

impl Lane {
    /// `eager`: decode from frame 0 (missing early packets are concealed);
    /// otherwise start at the first packet that arrives.
    fn new(
        track: u8,
        (base, origin_us): (u32, u64),
        total: u32,
        lookahead: usize,
        eager: bool,
    ) -> Result<Self> {
        let n = total as usize;
        Ok(Self {
            track,
            base,
            origin_us,
            total,
            lookahead,
            playout: eager
                .then(|| Playout::new(track, base, total, lookahead, 0))
                .transpose()?,
            pending: BTreeMap::new(),
            gap_since: None,
            arrival_us: vec![NONE_US; n],
            late: vec![false; n],
            duplicates: 0,
            out_of_range: 0,
            before_window: 0,
            bad_rtp_time: 0,
            forced_concealments: 0,
        })
    }

    fn done(&self, until: u32) -> bool {
        self.playout
            .as_ref()
            .is_some_and(|p| p.decoded >= until.min(self.total))
    }

    fn conceal_at(&self, end: Instant) -> Option<Instant> {
        self.gap_since.map(|t| (t + REORDER_WAIT).min(end))
    }

    fn on_timer(&mut self, now: Instant, now_us: u64) -> Result<()> {
        if let Some(p) = &mut self.playout {
            let target = self.pending.keys().next().copied().unwrap_or(p.decoded);
            advance(p, &mut self.pending, target, || {
                now_us + micros(now.elapsed())
            })?;
        }
        self.gap_since = (!self.pending.is_empty()).then_some(now);
        Ok(())
    }

    fn accept(&mut self, rtp_time: u32, payload: Bytes, now: Instant, now_us: u64) -> Result<()> {
        if !rtp_time.is_multiple_of(FRAME_SAMPLES as u32) {
            self.bad_rtp_time += 1;
            return Ok(());
        }
        let source = rtp_time / FRAME_SAMPLES as u32;
        if source < self.base {
            self.before_window += 1;
            return Ok(());
        }
        let idx = source - self.base;
        if idx >= self.total {
            self.out_of_range += 1;
            return Ok(());
        }
        let slot = &mut self.arrival_us[idx as usize];
        if *slot != NONE_US {
            self.duplicates += 1;
            return Ok(());
        }
        *slot = u32::try_from(now_us).unwrap_or(NONE_US - 1);
        if self.playout.is_none() {
            self.playout = Some(Playout::new(
                self.track,
                self.base,
                self.total,
                self.lookahead,
                idx,
            )?);
        }
        let Self {
            playout: Some(p),
            pending,
            late,
            forced_concealments,
            gap_since,
            ..
        } = self
        else {
            unreachable!("playout started above");
        };
        if idx < p.decoded {
            late[idx as usize] = true;
            return Ok(());
        }
        if idx >= p.decoded + MAX_AHEAD {
            let target = idx + 1 - MAX_AHEAD;
            *forced_concealments += (p.decoded..target)
                .filter(|f| !pending.contains_key(f))
                .count() as u32;
            advance(p, pending, target, || now_us + micros(now.elapsed()))?;
        }
        pending.insert(idx, payload);
        advance(p, pending, 0, || now_us + micros(now.elapsed()))?;
        *gap_since = if pending.is_empty() {
            None
        } else {
            gap_since.or(Some(now))
        };
        Ok(())
    }

    /// Decode what is still queued (late rather than vanished), then close out.
    fn finish(&mut self, clock: impl Fn() -> u64 + Copy) -> Result<()> {
        if let Some(p) = &mut self.playout {
            if let Some(&last) = self.pending.keys().next_back() {
                advance(p, &mut self.pending, last + 1, clock)?;
            }
            p.finish();
        }
        Ok(())
    }
}

struct ViewResult {
    lanes: [Lane; 2],
    counters: ViewerCounters,
    connection_error: Option<String>,
}

async fn view(
    conn: Connection,
    start: Instant,
    total: u32,
    lookahead: usize,
    end: Instant,
    origins: [(u32, u64); 2],
    // Frame each lane must decode up to before the viewer may stop early.
    until: [Option<u32>; 2],
) -> Result<ViewResult> {
    let mut lanes = [
        Lane::new(TRACKS[0], origins[0], total, lookahead, true)?,
        Lane::new(TRACKS[1], origins[1], total, lookahead, false)?,
    ];
    let mut counters = ViewerCounters::default();
    let mut connection_error = None;
    let rel = |t: Instant| micros(t.saturating_duration_since(start));
    loop {
        // In tail mode A stops being forwarded after the switch; B runs to the end.
        if lanes
            .iter()
            .zip(until)
            .all(|(lane, until)| until.is_none_or(|u| lane.done(u)))
        {
            break;
        }
        let conceal_at = lanes.iter().filter_map(|l| l.conceal_at(end)).min();
        tokio::select! {
            biased;
            _ = sleep_until(end) => break,
            _ = sleep_until(conceal_at.unwrap_or(end)), if conceal_at.is_some() => {
                let now = Instant::now();
                for lane in &mut lanes {
                    if lane.conceal_at(end).is_some_and(|t| t <= now) {
                        lane.on_timer(now, rel(now))?;
                    }
                }
            }
            recv = conn.read_datagram() => {
                let data = match recv {
                    Ok(data) => data,
                    Err(e) => {
                        connection_error = Some(e.to_string());
                        break;
                    }
                };
                let now = Instant::now();
                let Ok(m) = media::decode(data) else {
                    counters.malformed += 1;
                    continue;
                };
                let Some(i) = TRACKS.iter().position(|&t| t == m.track) else {
                    counters.other_tracks += 1;
                    continue;
                };
                if m.kind != Kind::Audio || m.codec != Codec::Opus {
                    counters.not_opus_audio += 1;
                    continue;
                }
                lanes[i].accept(m.rtp_time, m.payload, now, rel(now))?;
            }
        }
    }
    for lane in &mut lanes {
        lane.finish(|| rel(Instant::now()))?;
    }
    Ok(ViewResult {
        lanes,
        counters,
        connection_error,
    })
}

// ---------------------------------------------------------------------------
// Reporting

fn percentile(sorted: &[u64], pct: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (sorted.len() * pct).div_ceil(100);
    Some(sorted[rank.saturating_sub(1).min(sorted.len() - 1)])
}

fn percentile_with_misses(sorted: &[u64], pct: usize) -> Option<u64> {
    percentile(sorted, pct).filter(|&v| v != u64::MAX)
}

fn sender_report(s: &SendStats, total: u32, entry_lag_us: u64) -> SenderReport {
    let mut lag = s.lag_us.clone();
    lag.sort_unstable();
    SenderReport {
        entry_lag_us,
        frames: total,
        sent: s.sent,
        send_errors: s.send_errors,
        opus_bytes_avg: (!s.lag_us.is_empty()).then(|| s.opus_bytes / s.lag_us.len() as u64),
        capture_complete_to_send_p95_us: percentile(&lag, 95),
        capture_complete_to_send_max_us: lag.last().copied(),
    }
}

fn channel_report(outcomes: impl Iterator<Item = Outcome>) -> ChannelReport {
    let mut r = ChannelReport::default();
    for o in outcomes {
        match o {
            Outcome::Matched => r.matched += 1,
            Outcome::Swapped => r.swapped += 1,
            Outcome::Foreign => r.foreign_source += 1,
            Outcome::WrongIdentity => r.wrong_identity += 1,
            Outcome::NoMarker => r.no_marker += 1,
            Outcome::Concealed => r.concealed += 1,
            Outcome::Pending | Outcome::NotObserved => r.not_observed += 1,
        }
    }
    r
}

fn outcome(lane: &Lane, idx: u32, ch: usize) -> Outcome {
    lane.playout
        .as_ref()
        .map_or(Outcome::NotObserved, |p| p.outcome[idx as usize][ch])
}

fn lane_report(
    lane: &Lane,
    range: std::ops::Range<u32>,
    member_id: i64,
    sender: Option<SenderReport>,
) -> LaneReport {
    let origin = lane.origin_us;
    let p = lane.playout.as_ref();
    let mut latency = Vec::with_capacity(range.len());
    let mut arrival = Vec::new();
    let (mut lost, mut too_late) = (0, 0);
    for idx in range.clone() {
        let i = idx as usize;
        latency.push(match p {
            Some(p) if p.matched(idx) => {
                p.observed_us[i].saturating_sub(origin + u64::from(idx) * FRAME_US)
            }
            _ => u64::MAX,
        });
        match lane.arrival_us[i] {
            NONE_US => lost += 1,
            a => arrival.push(u64::from(a).saturating_sub(origin + u64::from(idx + 1) * FRAME_US)),
        }
        too_late += u32::from(lane.late[i]);
    }
    latency.sort_unstable();
    arrival.sort_unstable();
    let matched = latency.iter().filter(|&&v| v != u64::MAX).count() as u32;
    let anchors_100ms = range
        .clone()
        .filter(|i| i % ANCHOR_FRAMES == 0)
        .map(|frame| Anchor {
            frame,
            input_after_start_us: origin + u64::from(frame) * FRAME_US,
            pcm_after_start_us: p
                .filter(|p| p.matched(frame))
                .map(|p| p.observed_us[frame as usize]),
        })
        .collect();
    let p95 = percentile_with_misses(&latency, 95);
    LaneReport {
        track: lane.track,
        member_id,
        scheduled_first: range.start,
        source_first_frame: lane.base + range.start,
        origin_after_start_us: origin,
        scheduled: range.len() as u32,
        matched,
        on_time_75ms: latency.iter().filter(|&&v| v <= ON_TIME_BUDGET_US).count() as u32,
        input_to_pcm_p50_us: percentile_with_misses(&latency, 50),
        input_to_pcm_p95_us: p95,
        input_to_pcm_max_matched_us: latency.iter().rev().find(|&&v| v != u64::MAX).copied(),
        deadline_met: !range.is_empty() && p95.is_some_and(|v| v <= ON_TIME_BUDGET_US),
        left: channel_report(range.clone().map(|i| outcome(lane, i, 0))),
        right: channel_report(range.clone().map(|i| outcome(lane, i, 1))),
        packets_received: arrival.len() as u32,
        packets_lost: lost,
        packets_too_late: too_late,
        arrival_after_capture_p50_us: percentile(&arrival, 50),
        arrival_after_capture_p95_us: percentile(&arrival, 95),
        arrival_after_capture_max_us: arrival.last().copied(),
        duplicates: lane.duplicates,
        out_of_range: lane.out_of_range,
        before_window: lane.before_window,
        bad_rtp_time: lane.bad_rtp_time,
        forced_concealments: lane.forced_concealments,
        decode_errors: p.map_or(0, |p| p.decode_errors),
        sender,
        anchors_100ms,
    }
}

struct ReportInput {
    members: [i64; 2],
    viewer_member: i64,
    external: bool,
    seconds: u32,
    tail_seconds: u32,
    /// Scored A frames `[0, sample)`.
    sample: u32,
    total: u32,
    lookahead: usize,
    entry_lag_us: u64,
    start: Instant,
    /// Per lane `(source frame base, origin after start µs)`.
    origins: [(u32, u64); 2],
    /// `(switch_frame, request sent, ack instant or error)`.
    switch: Option<(u32, Instant, std::result::Result<Instant, String>)>,
}

fn identity_clean(r: &LaneReport) -> bool {
    [&r.left, &r.right]
        .iter()
        .all(|c| c.swapped == 0 && c.foreign_source == 0 && c.wrong_identity == 0)
}

fn build_report(input: &ReportInput, sent: Option<[SendStats; 2]>, watched: &ViewResult) -> Report {
    let ViewResult {
        lanes,
        counters,
        connection_error,
    } = watched;
    let [la, lb] = lanes;
    let total = input.total;
    let rel = |t: Instant| micros(t.saturating_duration_since(input.start));
    let [sa, sb] = match sent {
        Some(sent) => sent.map(|s| Some(sender_report(&s, total, input.entry_lag_us))),
        None => [None, None],
    };

    // B packets that arrived while only A was selected.
    let request_us = input.switch.as_ref().map(|(_, req, _)| rel(*req));
    let unselected_until = request_us.unwrap_or(u64::MAX);
    let unselected: Vec<u32> = (0..total)
        .filter(|&i| {
            lb.arrival_us[i as usize] != NONE_US
                && u64::from(lb.arrival_us[i as usize]) < unselected_until
        })
        .collect();
    let unselected_b = UnselectedReport {
        packets: unselected.len() as u32,
        decoded_callouts: unselected
            .iter()
            .filter(|&&i| lb.playout.as_ref().is_some_and(|p| p.matched(i)))
            .count() as u32,
    };

    let (a, b, switch, mode) = match &input.switch {
        None => (
            lane_report(la, 0..input.sample, input.members[0], sa),
            None,
            None,
            "a_only",
        ),
        Some((frame, req, ack)) => {
            let request_us = rel(*req);
            let ack_us = ack.as_ref().ok().map(|t| rel(*t));
            let a = lane_report(la, 0..*frame, input.members[0], sa);
            // B frames sent after the subscription reply are B's scheduled inputs.
            let b_origin = input.origins[1].1;
            let b_first = ack_us.map_or(total, |t| {
                (t.saturating_sub(b_origin).div_ceil(FRAME_US) as u32)
                    .saturating_sub(1)
                    .min(total)
            });
            let b = lane_report(lb, b_first..total, input.members[1], sb);
            let stale: Vec<u64> = ack_us
                .map(|ack| {
                    la.arrival_us
                        .iter()
                        .filter(|&&t| t != NONE_US && u64::from(t) > ack)
                        .map(|&t| u64::from(t) - ack)
                        .collect()
                })
                .unwrap_or_default();
            let first_b_packet = lb
                .arrival_us
                .iter()
                .filter(|&&t| t != NONE_US && u64::from(t) >= request_us)
                .map(|&t| u64::from(t))
                .min();
            let matched_times = |lane: &Lane, from: u32| -> Vec<(u32, u64)> {
                lane.playout
                    .as_ref()
                    .map(|p| {
                        (from..total)
                            .filter(|&i| p.matched(i))
                            .map(|i| (i, p.observed_us[i as usize]))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let first_b = matched_times(lb, 0)
                .into_iter()
                .filter(|&(_, t)| t >= request_us)
                .min_by_key(|&(_, t)| t);
            let last_a = matched_times(la, 0).into_iter().map(|(_, t)| t).max();
            let switch = SwitchReport {
                switch_frame: *frame,
                request_after_start_us: request_us,
                ack_after_request_us: ack_us.map(|t| t.saturating_sub(request_us)),
                error: ack.as_ref().err().cloned(),
                a_packets_after_ack: stale.len() as u32,
                last_a_packet_after_ack_us: stale.iter().max().copied(),
                first_b_packet_after_request_us: first_b_packet.map(|t| t - request_us),
                first_b_matched_after_request_us: first_b.map(|(_, t)| t - request_us),
                first_b_matched_frame: first_b.map(|(i, _)| i),
                audio_gap_us: first_b.zip(last_a).map(|((_, b), a)| b.saturating_sub(a)),
            };
            (a, Some(b), Some(switch), "a_then_switch_tail")
        }
    };

    let identity =
        identity_clean(&a) && b.as_ref().is_none_or(identity_clean) && unselected_b.packets == 0;
    let deadline_met = identity && a.deadline_met;
    Report {
        mode,
        source: if input.external {
            "external_publisher_processes"
        } else {
            "viewer_process_synthetic"
        },
        timing_scope: "real libopus 48 kHz stereo encode/decode of synthetic per-channel tone callouts over native NR media v1 QUIC datagrams; no audio device, no acoustic path, nothing played",
        input_instant: "lane origin + k * 10 ms: first sample of stereo frame k entering simulated capture (origin = start for in-process sources; external sources: the source's own QPC-anchored schedule, first frame at or after start)",
        observation_point: "wall time libopus returns the stereo PCM block completing frame k's 256-sample analysis window on both channels",
        marker: "per-channel 5-tone 15-bit callout code; identities (track, channel) are distinct at every frame; matched requires both L and R to carry their own code",
        codec: CodecInfo {
            libopus: opus::version(),
            application: APPLICATION_NAME,
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS as u8,
            frame_ms: (FRAME_US / 1000) as u32,
            bitrate_bps: BITRATE_BPS,
            vbr: false,
            inband_fec: false,
            dtx: false,
            lookahead_samples: input.lookahead as u32,
        },
        latency_composition: LatencyComposition {
            packetization_us: FRAME_US,
            codec_lookahead_samples: input.lookahead as u32,
            codec_lookahead_us: input.lookahead as u64 * 1_000_000 / u64::from(SAMPLE_RATE),
            window_end_after_input_samples: (input.lookahead + WINDOW_OFFSET + WINDOW) as u32,
            reorder_wait_max_us: micros(REORDER_WAIT),
            reorder_queue_frames: MAX_AHEAD,
            playout_buffer: "none",
            audio_device: "none",
        },
        sample_seconds: input.seconds,
        tail_seconds: input.tail_seconds,
        on_time_budget_us: ON_TIME_BUDGET_US,
        entry_lag_us: input.entry_lag_us,
        viewer_member_id: input.viewer_member,
        deadline_met,
        identity_clean: identity,
        a,
        b,
        unselected_b,
        switch,
        viewer: counters.clone(),
        connection_error: connection_error.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_run(track: u8, frames: u32) -> Vec<Vec<u8>> {
        let mut enc = new_encoder().unwrap();
        let mut pcm = [0i16; CHANNELS * FRAME_SAMPLES];
        let mut out = [0u8; audio_start::MAX_OPUS_BYTES];
        (0..frames)
            .map(|i| {
                synth_stereo(track, i, &mut pcm);
                let n = enc.encode(&pcm, &mut out).unwrap();
                out[..n].to_vec()
            })
            .collect()
    }

    fn lookahead() -> usize {
        new_encoder().unwrap().get_lookahead().unwrap() as usize
    }

    #[test]
    fn identities_distinct_per_frame() {
        let all: Vec<u8> = TRACKS.iter().flat_map(|&t| ids(t)).collect();
        assert!(
            all.iter()
                .all(|&id| id != opus_voice::TRACKS[0] && id != opus_voice::TRACKS[1])
        );
        for idx in 0..MAX_FRAMES {
            let mut codes: Vec<u16> = all
                .iter()
                .map(|&id| opus_voice::callout_code(id, idx))
                .collect();
            codes.sort_unstable();
            codes.dedup();
            assert_eq!(codes.len(), 4, "frame {idx}");
        }
    }

    #[test]
    fn detector_reads_voice_synth() {
        let d = Detector::new();
        let mut frame = [0i16; FRAME_SAMPLES];
        for idx in [0, 1, 77, 4095] {
            let id = channel_id(TRACKS[1], 1);
            opus_voice::synth_frame(id, idx, &mut frame);
            let w: [i16; WINDOW] = std::array::from_fn(|i| frame[WINDOW_OFFSET + i]);
            assert_eq!(
                d.detect(&w),
                Detection::Code(opus_voice::callout_code(id, idx))
            );
        }
    }

    #[test]
    fn stereo_roundtrip_keeps_left_right_identity() {
        let frames = 300;
        let la = lookahead();
        for track in TRACKS {
            let mut p = Playout::new(track, 0, frames, la, 0).unwrap();
            for (i, pkt) in encode_run(track, frames).iter().enumerate() {
                p.push(Some(pkt), || i as u64 * FRAME_US + 5_000).unwrap();
            }
            p.finish();
            let bad: Vec<_> = (0..frames)
                .filter(|&i| !p.matched(i))
                .map(|i| (i, p.outcome[i as usize]))
                .collect();
            assert!(bad.is_empty(), "track {track}: {bad:?}");
            assert_eq!(p.decode_errors, 0);
        }
    }

    #[test]
    fn swapped_channels_are_detected() {
        let frames = 60;
        let mut enc = new_encoder().unwrap();
        let mut pcm = [0i16; CHANNELS * FRAME_SAMPLES];
        let mut out = [0u8; audio_start::MAX_OPUS_BYTES];
        let mut p = Playout::new(TRACKS[0], 0, frames, lookahead(), 0).unwrap();
        for i in 0..frames {
            synth_stereo(TRACKS[0], i, &mut pcm);
            for n in 0..FRAME_SAMPLES {
                pcm.swap(2 * n, 2 * n + 1);
            }
            let len = enc.encode(&pcm, &mut out).unwrap();
            p.push(Some(&out[..len]), || 0).unwrap();
        }
        let swapped = (0..frames - 1)
            .filter(|&i| p.outcome[i as usize] == [Outcome::Swapped; 2])
            .count();
        assert!(swapped >= frames as usize - 2, "{swapped}");
    }

    #[test]
    fn foreign_source_is_detected() {
        let frames = 60;
        let mut p = Playout::new(TRACKS[0], 0, frames, lookahead(), 0).unwrap();
        for pkt in encode_run(TRACKS[1], frames) {
            p.push(Some(&pkt), || 0).unwrap();
        }
        let foreign = (0..frames - 1)
            .filter(|&i| p.outcome[i as usize] == [Outcome::Foreign; 2])
            .count();
        assert!(foreign >= frames as usize - 2, "{foreign}");
    }

    #[test]
    fn lane_reorders_conceals_and_starts_late() {
        let frames = 40;
        let pkts = encode_run(TRACKS[0], frames);
        let now = Instant::now();
        let mut lane = Lane::new(TRACKS[0], (0, 0), frames, lookahead(), true).unwrap();
        // Swap 5/6, drop 20, duplicate 30.
        let mut order: Vec<u32> = (0..frames).filter(|&i| i != 20).collect();
        order.swap(5, 6);
        order.push(30);
        for i in order {
            if i == 21 {
                // Gap at 20 is still open; the timer conceals it.
                lane.accept(21 * 480, Bytes::from(pkts[21].clone()), now, 0)
                    .unwrap();
                lane.on_timer(now, 0).unwrap();
                continue;
            }
            lane.accept(
                i * 480,
                Bytes::from(pkts[i as usize].clone()),
                now,
                u64::from(i) * FRAME_US + 3_000,
            )
            .unwrap();
        }
        lane.finish(|| 0).unwrap();
        let p = lane.playout.as_ref().unwrap();
        assert_eq!(lane.duplicates, 1);
        assert!(p.matched(5) && p.matched(6) && p.matched(30));
        assert!(!p.matched(20) && p.matched(23));
        let r = lane_report(
            &lane,
            0..frames,
            1,
            Some(sender_report(
                &SendStats {
                    sent: 0,
                    send_errors: 0,
                    opus_bytes: 0,
                    lag_us: vec![],
                },
                frames,
                0,
            )),
        );
        assert_eq!(r.packets_lost, 1);
        assert!(identity_clean(&r), "{r:?}");

        let mut late = Lane::new(TRACKS[1], (0, 0), frames, lookahead(), false).unwrap();
        let bp = encode_run(TRACKS[1], frames);
        for i in 10..frames {
            late.accept(i * 480, Bytes::from(bp[i as usize].clone()), now, 0)
                .unwrap();
        }
        late.finish(|| 0).unwrap();
        let r = lane_report(&late, 12..frames, 2, None);
        assert!(r.matched >= frames - 12 - 1, "{r:?}");
        assert_eq!(r.packets_lost, 0);
    }

    #[test]
    fn external_window_maps_source_frames() {
        // An external source has been running: window frame 0 is source frame `base`,
        // whose input is `origin_us` after the watch start.
        let (base, frames, origin_us) = (100_000u32, 30u32, 4_321u64);
        let mut enc = new_encoder().unwrap();
        let mut pcm = [0i16; CHANNELS * FRAME_SAMPLES];
        let mut out = [0u8; audio_start::MAX_OPUS_BYTES];
        let now = Instant::now();
        let mut lane = Lane::new(TRACKS[1], (base, origin_us), frames, lookahead(), true).unwrap();
        for f in base - 3..base + frames {
            synth_stereo(TRACKS[1], f, &mut pcm);
            let n = enc.encode(&pcm, &mut out).unwrap();
            let rel = u64::from(f.saturating_sub(base));
            let observed = origin_us + rel * FRAME_US + 2_000;
            lane.accept(f * 480, Bytes::copy_from_slice(&out[..n]), now, observed)
                .unwrap();
        }
        lane.finish(|| 0).unwrap();
        assert_eq!(lane.before_window, 3);
        let r = lane_report(&lane, 0..frames, 7, None);
        assert_eq!(
            (
                r.packets_lost,
                r.source_first_frame,
                r.origin_after_start_us
            ),
            (0, base, origin_us)
        );
        assert!(identity_clean(&r), "{r:?}");
        // A decoder joining mid-stream may lose at most its first window.
        assert!(r.matched >= frames - 1, "{r:?}");
        assert!(
            (2_000..=2_000 + micros(now.elapsed()))
                .contains(&r.input_to_pcm_max_matched_us.unwrap())
        );
        assert_eq!(
            r.anchors_100ms[1].input_after_start_us,
            origin_us + 10 * FRAME_US
        );
        assert!(r.sender.is_none());
    }
}
