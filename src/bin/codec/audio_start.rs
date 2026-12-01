//! Synthetic stereo game-audio source shared by the in-viewer and external modes,
//! plus the same-host numeric handoff for the external mode.
//!
//! External mode: each share-window publisher process runs one `GameAudioSource`
//! under its own login (so its audio and video tracks have the same member). It
//! anchors frame 0 on the host QPC clock, writes only that number to
//! `$NOISE_PROBE_LOCAL_CLOCK_DIR/game-source-{track}.json`, and sends frame `k` once
//! it is fully "captured" at `anchor + (k + 1) * 10 ms`, independent of any viewer.
//! At exit it writes a per-frame ledger (`game-sender-{track}.json`). The viewer
//! writes `game-view-{track}.json`; [`score`] joins the three after all processes
//! exit. These game-audio files contain numerical observations.

#[cfg(feature = "windows-capture")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use crate::local_clock::{Reference, capture};
use anyhow::{Context, Result, ensure};
#[cfg(feature = "windows-capture")]
use noise_relay::rtc::media;
use noise_relay::{
    client::{self, Login},
    invite,
};
use opus::{Application, Bitrate, Channels, Encoder};
use quinn::{Connection, Endpoint};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(feature = "windows-capture")]
use tokio::{task::JoinHandle, time::sleep_until};
use tokio::{
    task::JoinSet,
    time::{Duration, Instant, timeout},
};

use crate::opus_voice::{self, FRAME_SAMPLES, FRAME_US, SAMPLE_RATE};
use noise_relay::client::publish::member_request;

/// Game-audio tracks for sources A and B.
pub const TRACKS: [u8; 2] = [6, 7];
pub const CHANNELS: usize = 2;
/// Stereo CBR. Offline libopus check: 0 unreadable windows in 6000 stereo callouts
/// at 160 kbps vs 16 at 128 kbps and 146 at 96 kbps (never a wrong identity).
pub const BITRATE_BPS: i32 = 160_000;
pub const APPLICATION_NAME: &str = "restricted_lowdelay";
const APPLICATION: Application = Application::LowDelay;
pub const MAX_OPUS_BYTES: usize = 600;
pub const NONE_US: u32 = u32::MAX;
const CLOCK_DIR: &str = "NOISE_PROBE_LOCAL_CLOCK_DIR";

/// Marker identity for (`track`, channel 0 = left / 1 = right). Disjoint from the
/// voice tracks; `callout_code` is a bijection of this salt mod 2^15.
pub fn channel_id(track: u8, channel: usize) -> u8 {
    0x80 | (track << 1) | channel as u8
}

pub fn new_encoder() -> Result<Encoder> {
    let mut encoder = Encoder::new(SAMPLE_RATE, Channels::Stereo, APPLICATION)?;
    encoder.set_bitrate(Bitrate::Bits(BITRATE_BPS))?;
    encoder.set_vbr(false)?;
    encoder.set_inband_fec(false)?;
    encoder.set_dtx(false)?;
    Ok(encoder)
}

/// Interleaved stereo input for frame `idx` of `track`: left and right carry
/// distinct callouts.
pub fn synth_stereo(track: u8, idx: u32, out: &mut [i16; CHANNELS * FRAME_SAMPLES]) {
    let mut mono = [[0i16; FRAME_SAMPLES]; CHANNELS];
    for (ch, buf) in mono.iter_mut().enumerate() {
        opus_voice::synth_frame(channel_id(track, ch), idx, buf);
    }
    for n in 0..FRAME_SAMPLES {
        out[2 * n] = mono[0][n];
        out[2 * n + 1] = mono[1][n];
    }
}

pub fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

// ---------------------------------------------------------------------------
// Authenticated joins

/// One authenticated connection; closes on drop so failed or cancelled joins
/// never leave an admitted session behind.
pub struct Peer {
    pub endpoint: Endpoint,
    pub connection: Connection,
    pub member_id: i64,
    pub supports_audio_sources: bool,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.endpoint
            .close(0u8.into(), b"game audio observation ended");
    }
}

pub async fn connect(login: &Login) -> Result<Peer> {
    let (endpoint, connection) = client::connect_with(
        &login.address,
        invite::parse_pin(&login.pin)?,
        login.transport.with_env_override()?,
    )
    .await?;
    // Wrap first so any later error closes the endpoint.
    let mut peer = Peer {
        endpoint,
        connection,
        member_id: 0,
        supports_audio_sources: false,
    };
    let who = member_request(
        &peer.connection,
        &login.session,
        "account",
        json!({"op":"whoami"}),
    )
    .await?;
    peer.supports_audio_sources = who["media_audio_sources"] == true;
    peer.member_id = who["member_id"]
        .as_i64()
        .context("missing game-audio member ID")?;
    Ok(peer)
}

pub async fn publisher(login: &Login, channel: i64, track: u8, video_track: u8) -> Result<Peer> {
    let peer = connect(login).await?;
    let mut role = json!({"kind":"audio","track":track,"codec":"opus"});
    if peer.supports_audio_sources {
        role["audio_source"] = json!(noise_relay::rtc::AudioSource::Game { video_track });
    }
    member_request(
        &peer.connection,
        &login.session,
        "media",
        json!({"channel":channel,"role":role}),
    )
    .await
    .with_context(|| format!("publish game audio track {track}"))?;
    Ok(peer)
}

/// Close and wait (bounded) for the encrypted close to flush.
pub async fn drain(peers: &[Peer]) {
    let mut pending = JoinSet::new();
    for peer in peers {
        peer.endpoint
            .close(0u8.into(), b"game audio observation ended");
        let endpoint = peer.endpoint.clone();
        pending.spawn(async move { endpoint.wait_idle().await });
    }
    let _ = timeout(Duration::from_secs(2), async {
        while pending.join_next().await.is_some() {}
    })
    .await;
}

// ---------------------------------------------------------------------------
// Same-host clock handoff (numbers only)

/// Maps between this process's `Instant`s and host QPC microseconds.
#[derive(Clone, Copy)]
pub struct HostClock {
    instant: Instant,
    pub reference: Reference,
}

impl HostClock {
    pub fn now() -> Result<Self> {
        let (instant, reference) = capture()?;
        Ok(Self { instant, reference })
    }

    pub fn epoch_us(&self, t: Instant) -> i64 {
        if t >= self.instant {
            self.reference.epoch_us + micros(t - self.instant) as i64
        } else {
            self.reference.epoch_us - micros(self.instant - t) as i64
        }
    }

    pub fn instant(&self, epoch_us: i64) -> Instant {
        let d = epoch_us - self.reference.epoch_us;
        if d >= 0 {
            self.instant + Duration::from_micros(d as u64)
        } else {
            self.instant - Duration::from_micros(d.unsigned_abs())
        }
    }
}

pub fn clock_dir() -> Option<PathBuf> {
    std::env::var_os(CLOCK_DIR).map(PathBuf::from)
}

fn clock_file(kind: &str, track: u8) -> Result<PathBuf> {
    ensure!(TRACKS.contains(&track), "game audio track must be 6 or 7");
    Ok(clock_dir()
        .with_context(|| format!("{CLOCK_DIR} is required for external game audio"))?
        .join(format!("game-{kind}-{track}.json")))
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let file = File::create_new(path).with_context(|| format!("creating {}", path.display()))?;
    let mut out = BufWriter::new(file);
    serde_json::to_writer(&mut out, value)?;
    out.flush()?;
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(serde_json::from_reader(std::io::BufReader::new(file))?)
}

/// The external source's frame-0 anchor, as written by the publisher process.
pub fn read_source_anchor(track: u8) -> Result<Reference> {
    read_json(&clock_file("source", track)?)
}

/// Per-frame sender ledger. Offsets are microseconds after the frame's capture
/// completion (`anchor + (k + 1) * 10 ms`); `NONE_US` = not reached.
#[derive(Debug, Serialize, Deserialize)]
pub struct SenderLedger {
    pub track: u8,
    pub member_id: i64,
    pub frames: u32,
    pub sent: u32,
    pub send_errors: u32,
    pub opus_bytes: u64,
    pub encoded_after_complete_us: Vec<u32>,
    pub sent_after_complete_us: Vec<u32>,
}

/// Viewer-side observation of one scheduled source frame (host QPC microseconds).
#[derive(Debug, Serialize, Deserialize)]
pub struct ViewFrame {
    pub frame: u32,
    /// 0 = scored sample (A), 1 = post-switch tail (B).
    pub phase: u8,
    pub arrival_us: Option<i64>,
    pub pcm_us: Option<i64>,
    pub matched: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ViewLedger {
    pub track: u8,
    pub watch_us: i64,
    pub end_us: i64,
    pub uncertainty_us: i64,
    pub lookahead_samples: u32,
    pub frames: Vec<ViewFrame>,
}

pub fn write_view(view: &ViewLedger) -> Result<()> {
    write_json(&clock_file("view", view.track)?, view)
}

// ---------------------------------------------------------------------------
// External publisher-side source

/// A synthetic game-audio publisher owned by a share-window process.
#[cfg(feature = "windows-capture")]
pub struct GameAudioSource {
    peer: Peer,
    track: u8,
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<Result<SenderLedger>>>,
}

#[cfg(feature = "windows-capture")]
impl Drop for GameAudioSource {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[cfg(feature = "windows-capture")]
impl GameAudioSource {
    /// Join `audio_track` (6 or 7) as Opus publisher with the same login as the
    /// video, anchor frame 0 now, and send `seconds * 100` frames on schedule.
    /// Requires `NOISE_PROBE_LOCAL_CLOCK_DIR`; writes only the numeric anchor.
    pub async fn start(
        login_file: &Path,
        channel: i64,
        audio_track: u8,
        video_track: u8,
        seconds: u32,
    ) -> Result<Self> {
        let path = clock_file("source", audio_track)?;
        let frames = seconds
            .checked_mul(opus_voice::FRAMES_PER_SECOND)
            .context("game audio source too long")?;
        ensure!(
            (1..=32_768).contains(&frames),
            "game audio duration exceeds the unique marker range or is zero"
        );
        let login = Login::load(login_file)?;
        let peer = publisher(&login, channel, audio_track, video_track).await?;
        let encoder = new_encoder()?;
        let (anchor, reference) = capture()?;
        write_json(&path, &reference)?;
        let stop = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(send_ledger(
            peer.connection.clone(),
            encoder,
            audio_track,
            peer.member_id,
            anchor,
            frames,
            stop.clone(),
        ));
        Ok(Self {
            peer,
            track: audio_track,
            stop,
            task: Some(task),
        })
    }

    /// Stop sending (if still running), write the sender ledger, close the
    /// connection, and return a summary.
    pub async fn finish(mut self) -> Result<Value> {
        self.stop.store(true, Ordering::Release);
        let mut task = self
            .task
            .take()
            .context("game audio source already finished")?;
        let ledger = match timeout(Duration::from_secs(5), &mut task).await {
            Ok(joined) => joined.context("game audio sender panicked")??,
            Err(_) => {
                task.abort();
                anyhow::bail!("game audio sender did not stop");
            }
        };
        write_json(&clock_file("sender", self.track)?, &ledger)?;
        drain(std::slice::from_ref(&self.peer)).await;
        let mut lag: Vec<u32> = ledger
            .sent_after_complete_us
            .iter()
            .copied()
            .filter(|&v| v != NONE_US)
            .collect();
        lag.sort_unstable();
        let pct = |p: usize| (lag.len() * p).div_ceil(100).checked_sub(1).map(|i| lag[i]);
        Ok(json!({
            "track": ledger.track, "member_id": ledger.member_id, "frames": ledger.frames,
            "sent": ledger.sent, "send_errors": ledger.send_errors,
            "opus_bytes_avg": (ledger.frames > 0).then(|| ledger.opus_bytes / u64::from(ledger.frames)),
            "capture_complete_to_send_p95_us": pct(95), "capture_complete_to_send_max_us": lag.last(),
        }))
    }
}

#[cfg(feature = "windows-capture")]
async fn send_ledger(
    conn: Connection,
    mut encoder: Encoder,
    track: u8,
    member_id: i64,
    anchor: Instant,
    frames: u32,
    stop: Arc<AtomicBool>,
) -> Result<SenderLedger> {
    let mut pcm = [0i16; CHANNELS * FRAME_SAMPLES];
    let mut out = [0u8; MAX_OPUS_BYTES];
    let mut ledger = SenderLedger {
        track,
        member_id,
        frames: 0,
        sent: 0,
        send_errors: 0,
        opus_bytes: 0,
        encoded_after_complete_us: Vec::with_capacity(frames as usize),
        sent_after_complete_us: Vec::with_capacity(frames as usize),
    };
    for idx in 0..frames {
        let complete = anchor + Duration::from_micros((u64::from(idx) + 1) * FRAME_US);
        sleep_until(complete).await;
        if stop.load(Ordering::Acquire) {
            break;
        }
        synth_stereo(track, idx, &mut pcm);
        let len = encoder.encode(&pcm, &mut out).context("opus encode")?;
        let encoded = micros(Instant::now().saturating_duration_since(complete));
        let packet = media::encode_audio(track, idx * FRAME_SAMPLES as u32, &out[..len])?;
        let ok = conn.send_datagram(packet).is_ok();
        let sent = micros(Instant::now().saturating_duration_since(complete));
        ledger.frames += 1;
        ledger.opus_bytes += len as u64;
        ledger
            .encoded_after_complete_us
            .push(u32::try_from(encoded).unwrap_or(NONE_US - 1));
        if ok {
            ledger.sent += 1;
            ledger
                .sent_after_complete_us
                .push(u32::try_from(sent).unwrap_or(NONE_US - 1));
        } else {
            ledger.send_errors += 1;
            ledger.sent_after_complete_us.push(NONE_US);
        }
    }
    Ok(ledger)
}

// ---------------------------------------------------------------------------
// Post-run stage association (after every process has exited)

fn distribution(mut v: Vec<i64>) -> Value {
    v.sort_unstable();
    let at = |p: usize| (v.len() * p).div_ceil(100).checked_sub(1).map(|i| v[i]);
    json!({"count": v.len(), "p50_us": at(50), "p95_us": at(95), "max_us": v.last()})
}

/// Join the source anchor, sender ledger and viewer ledger for `track` into
/// per-stage distributions over every scheduled frame of each phase.
pub fn score(track: u8) -> Result<Value> {
    let source = read_source_anchor(track)?;
    let sender: SenderLedger = read_json(&clock_file("sender", track)?)?;
    let view: ViewLedger = read_json(&clock_file("view", track)?)?;
    score_frames(track, source, &sender, &view)
}

fn score_frames(
    track: u8,
    source: Reference,
    sender: &SenderLedger,
    view: &ViewLedger,
) -> Result<Value> {
    ensure!(
        sender.track == track && view.track == track,
        "game audio ledgers name another track"
    );
    ensure!(
        sender.frames as usize == sender.sent_after_complete_us.len()
            && sender.frames as usize == sender.encoded_after_complete_us.len(),
        "incomplete game audio sender ledger"
    );
    let bound = source.uncertainty_us + view.uncertainty_us + 2;
    let input = |f: u32| source.epoch_us + i64::from(f) * FRAME_US as i64;
    let complete = |f: u32| input(f) + FRAME_US as i64;
    let mut phases = Vec::new();
    for phase in 0..2u8 {
        let frames: Vec<&ViewFrame> = view.frames.iter().filter(|f| f.phase == phase).collect();
        if frames.is_empty() {
            continue;
        }
        let (mut not_sent, mut lost, mut unmatched, mut on_time) = (0u32, 0u32, 0u32, 0u32);
        let (mut encode, mut send, mut transport, mut decode, mut total) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for f in &frames {
            let i = f.frame as usize;
            let sent = (f.frame < sender.frames)
                .then(|| sender.sent_after_complete_us[i])
                .filter(|&v| v != NONE_US);
            if let Some(e) = (f.frame < sender.frames).then(|| sender.encoded_after_complete_us[i])
            {
                encode.push(i64::from(e));
            }
            let Some(sent) = sent else {
                not_sent += 1;
                continue;
            };
            send.push(i64::from(sent));
            let sent_at = complete(f.frame) + i64::from(sent);
            let Some(arrival) = f.arrival_us else {
                lost += 1;
                continue;
            };
            transport.push(arrival - sent_at);
            match f.pcm_us.filter(|_| f.matched) {
                Some(pcm) => {
                    decode.push(pcm - arrival);
                    let latency = pcm - input(f.frame);
                    on_time += u32::from(latency + bound <= opus_voice::ON_TIME_BUDGET_US as i64);
                    total.push(latency);
                }
                None => unmatched += 1,
            }
        }
        let scheduled = frames.len() as u32;
        let name = if phase == 0 {
            "sample"
        } else {
            "post_switch_tail"
        };
        let matched = total.len();
        // Misses rank as infinite: `None` when the 95th rank is a miss.
        let p95_scheduled = {
            let mut all = total.clone();
            all.sort_unstable();
            let rank = (scheduled as usize * 95).div_ceil(100);
            all.get(rank.saturating_sub(1))
                .map(|&latency| latency + bound)
        };
        phases.push(json!({
            "phase": name,
            "first_frame": frames[0].frame,
            "scheduled": scheduled,
            "not_sent": not_sent,
            "sent_not_received": lost,
            "received_not_matched": unmatched,
            "matched": matched,
            "on_time_75ms": on_time,
            "input_to_pcm_p95_over_scheduled_us": p95_scheduled,
            "stages": {
                "capture_complete_to_encoded": distribution(encode),
                "capture_complete_to_sent": distribution(send),
                "sent_to_viewer_arrival_cross_process": distribution(transport),
                "arrival_to_matched_pcm": distribution(decode),
                "input_to_matched_pcm": distribution(total),
            },
        }));
    }
    Ok(json!({
        "track": track,
        "member_id": sender.member_id,
        "sender": {"frames": sender.frames, "sent": sender.sent, "send_errors": sender.send_errors},
        "clock_uncertainty_us": bound,
        "lookahead_samples": view.lookahead_samples,
        "phases": phases,
        "interpretation": "every scheduled frame of each phase is counted; input = source anchor + frame*10 ms (QPC, same host); stage times from the publisher's sender ledger and the viewer's ledger",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_counts_every_scheduled_frame_by_stage() {
        let (epoch, track) = (1_000_000i64, TRACKS[0]);
        let source = Reference {
            epoch_us: epoch,
            uncertainty_us: 3,
        };
        let mut sent = vec![500u32; 200];
        sent[105] = NONE_US; // send error
        let sender = SenderLedger {
            track,
            member_id: 9,
            frames: 200,
            sent: 199,
            send_errors: 1,
            opus_bytes: 0,
            encoded_after_complete_us: vec![300; 200],
            sent_after_complete_us: sent,
        };
        let complete = |f: u32| epoch + (i64::from(f) + 1) * FRAME_US as i64;
        let frames = (100..110)
            .map(|f| {
                let arrival = (f != 107).then(|| complete(f) + 500 + 2_000);
                ViewFrame {
                    frame: f,
                    phase: 0,
                    arrival_us: arrival,
                    pcm_us: arrival.map(|a| a + 300),
                    matched: true,
                }
            })
            .collect();
        let view = ViewLedger {
            track,
            watch_us: epoch,
            end_us: epoch + 9_000_000,
            uncertainty_us: 2,
            lookahead_samples: 120,
            frames,
        };
        let r = score_frames(track, source, &sender, &view).unwrap();
        let p = &r["phases"][0];
        assert_eq!(p["scheduled"], 10);
        assert_eq!(
            (
                p["not_sent"].as_u64(),
                p["sent_not_received"].as_u64(),
                p["matched"].as_u64()
            ),
            (Some(1), Some(1), Some(8))
        );
        assert_eq!(
            p["stages"]["sent_to_viewer_arrival_cross_process"]["p95_us"],
            2_000
        );
        assert_eq!(
            p["stages"]["input_to_matched_pcm"]["max_us"],
            10_000 + 500 + 2_000 + 300
        );
        // 2 of 10 scheduled frames missed: the 95th rank is a miss.
        assert!(p["input_to_pcm_p95_over_scheduled_us"].is_null());
        assert_eq!(r["clock_uncertainty_us"], 7);
    }

    #[test]
    fn host_clock_round_trips() {
        let clock = HostClock::now().unwrap();
        let t = Instant::now() + Duration::from_millis(1234);
        let back = clock.instant(clock.epoch_us(t));
        let err = if back > t { back - t } else { t - back };
        assert!(err <= Duration::from_micros(1), "{err:?}");
        let early = clock.instant(clock.reference.epoch_us - 5_000);
        assert_eq!(
            micros(clock.instant(clock.reference.epoch_us) - early),
            5_000
        );
    }
}
