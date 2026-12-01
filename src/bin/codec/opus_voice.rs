//! Opt-in synthetic voice benchmark through real libopus (48 kHz mono, 10 ms frames).
//!
//! Each 10 ms input frame `k` carries one synthetic "callout": a burst of five
//! tones whose frequencies encode a 15-bit code derived from `(track, k)`, where
//! `k = rtp_time / 480` is the RTP sample ID of the native NR media v1 header.
//! The publisher waits until frame `k` would be fully captured
//! (`start + (k + 1) * 10 ms`), encodes it with libopus, and sends exactly one
//! [`media::encode_audio`] datagram with no extra metadata. The watcher parses it
//! with [`media::decode`], decodes in RTP order with libopus (packet-loss
//! concealment for gaps), and verifies the decoded PCM at the callout's expected
//! sample position. A callout counts as matched only if the decoded samples carry
//! the expected code; arrival of an RTP timestamp alone never counts.
//!
//! Timing: `input_to_pcm = observed - (start + k * 10 ms)`, i.e. from the first
//! sample of the frame entering simulated capture to the moment libopus returns
//! the PCM block that completes the callout's analysis window. This includes
//! packetization (10 ms), encode, transport, in-order reorder wait, codec delay
//! (encoder lookahead) and decode. No playout buffer or audio device is modelled.
//!
//! The legacy track-3 transport markers in `pipeline.rs` are untouched; this
//! module uses tracks 4 and 5 and its own connections.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use noise_relay::rtc::{
    Kind,
    media::{self, Codec},
};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use quinn::Connection;
use serde::Serialize;
use tokio::{
    task::AbortHandle,
    time::{Duration, Instant, sleep_until, timeout_at},
};

pub const TRACKS: [u8; 2] = [4, 5];
pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME_SAMPLES: usize = 480;
pub const FRAMES_PER_SECOND: u32 = 100;
pub const FRAME_US: u64 = 10_000;
pub const ON_TIME_BUDGET_US: u64 = 75_000;
pub const BITRATE_BPS: i32 = 64_000;
/// Continuous voice after the scored sample (covers the game-audio switch tail).
#[cfg(all(windows, feature = "native-nvidia"))]
pub const POST_SAMPLE_TAIL_SECONDS: u32 = 1;
/// CELT-only restricted low delay: 2.5 ms lookahead, tone-stable at 10 ms.
const APPLICATION: Application = Application::LowDelay;
const APPLICATION_NAME: &str = "restricted_lowdelay";

const CODE_BITS: u32 = 15;
/// Codes are a bijection of the frame index per track, so runs are capped.
pub const MAX_FRAMES: u32 = 1 << CODE_BITS;
const GROUPS: usize = 5;
const SYMBOLS: usize = 8;
const BINS: usize = GROUPS * SYMBOLS;
/// Analysis window: 256 samples (bin spacing 187.5 Hz), starting 64 samples
/// into the input frame, inside the burst's steady part [48, 432).
const WINDOW: usize = 256;
const WINDOW_OFFSET: usize = 64;
const FIRST_BIN: usize = 3;
const BURST_START: usize = 16;
const BURST_END: usize = 464;
const RAMP: usize = 32;
const TONE_AMPLITUDE: f32 = 3600.0;
const MIN_TONE_AMPLITUDE: f32 = TONE_AMPLITUDE * 0.35;
/// Best symbol must exceed the runner-up in its group by this amplitude ratio.
const SEPARATION: f32 = 3.0;
/// The five detected tones must explain this share of the window's power.
const COHERENCE: f32 = 0.6;

const MAX_OPUS_BYTES: usize = 400;
/// How long a gap is held open for a reordered packet once a later one arrived.
const REORDER_WAIT: Duration = Duration::from_millis(20);
/// Bounded reorder queue (frames ahead of the next decode position).
const MAX_AHEAD: u32 = 64;
const RING_FRAMES: usize = 4;
const DRAIN: Duration = Duration::from_secs(1);
const TASK_GRACE: Duration = Duration::from_secs(5);
const NONE_US: u32 = u32::MAX;

#[derive(Debug, Clone, Serialize)]
pub struct CodecInfo {
    pub libopus: &'static str,
    pub application: &'static str,
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_ms: u32,
    pub bitrate_bps: i32,
    pub vbr: bool,
    pub inband_fec: bool,
    pub dtx: bool,
    pub lookahead_samples: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SenderReport {
    /// `Instant::now() - start` when `measure` was entered (late frames burst).
    pub entry_lag_us: u64,
    pub frames: u32,
    pub sent: u32,
    pub send_errors: u32,
    pub opus_bytes_avg: Option<u64>,
    /// Datagram handed to quinn minus frame capture completion.
    pub capture_complete_to_send_p95_us: Option<u64>,
    pub capture_complete_to_send_max_us: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WarmupReport {
    pub scheduled: u32,
    pub matched: u32,
    pub on_time_75ms: u32,
    pub first_callout_input_to_pcm_us: Option<u64>,
    pub first_matched_index: Option<u32>,
}

/// Callouts scheduled after the scored sample on the same running encoder/decoder.
/// Never counted in the primary fields.
#[derive(Debug, Clone, Serialize)]
pub struct TailReport {
    pub seconds: u32,
    pub first_index: u32,
    pub scheduled: u32,
    pub matched: u32,
    pub on_time_75ms: u32,
    pub input_to_pcm_p95_us: Option<u64>,
    pub deadline_met: bool,
    pub wrong_identity: u32,
    pub packets_lost: u32,
    pub packets_too_late: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub track: u8,
    pub timing_scope: &'static str,
    pub input_instant: &'static str,
    pub observation_point: &'static str,
    pub marker: &'static str,
    pub codec: CodecInfo,
    pub warmup_seconds: u32,
    pub sample_seconds: u32,
    pub on_time_budget_us: u64,
    /// p95 over every scheduled measured callout (misses count as infinite) <= 75 ms.
    pub deadline_met: bool,
    pub scheduled: u32,
    pub matched: u32,
    pub on_time_75ms: u32,
    /// Percentiles over all scheduled callouts; `None` when the rank is a miss.
    pub input_to_pcm_p50_us: Option<u64>,
    pub input_to_pcm_p95_us: Option<u64>,
    pub input_to_pcm_max_matched_us: Option<u64>,
    /// Decoded PCM carried another valid code (wrong callout/track/timing).
    pub wrong_identity: u32,
    /// Real packet decoded but no valid marker in the window.
    pub no_marker: u32,
    /// Window overlapped concealed (PLC) audio and did not match.
    pub concealed: u32,
    /// Never decoded before the run deadline.
    pub not_observed: u32,
    /// Measured frames whose packet never arrived.
    pub packets_lost: u32,
    /// Measured frames whose packet arrived after the gap was concealed.
    pub packets_too_late: u32,
    pub packets_received: u32,
    /// First arrival minus frame capture completion (encode + transport).
    pub arrival_after_capture_p50_us: Option<u64>,
    pub arrival_after_capture_p95_us: Option<u64>,
    pub arrival_after_capture_max_us: Option<u64>,
    /// Whole-run receive anomalies (warmup included).
    pub duplicates: u32,
    pub malformed: u32,
    pub foreign: u32,
    pub bad_rtp_time: u32,
    pub out_of_range: u32,
    pub forced_concealments: u32,
    pub decode_errors: u32,
    pub connection_error: Option<String>,
    pub warmup: WarmupReport,
    pub sender: SenderReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_sample_tail: Option<TailReport>,
    /// Indexed from the first scored 10 ms input block. Missing identities
    /// remain null so a late-join experiment can score voice in each phase.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_pcm_latency_us: Option<Vec<Option<u64>>>,
}

/// Run both directions in parallel: `paths[i] = (publisher, watcher)` for track
/// `TRACKS[i]`. Joins/roles are the caller's; frames are scheduled from `start`.
pub async fn measure(
    paths: [(Connection, Connection); 2],
    start: Instant,
    warmup_seconds: u32,
    sample_seconds: u32,
) -> Result<[Report; 2]> {
    measure_with_tail(paths, TRACKS, start, warmup_seconds, sample_seconds, 0).await
}

/// As [`measure`], then keep both directions running for `tail_seconds` more on
/// the same encoders, decoders and connections. Primary fields cover only
/// `[warmup, warmup + sample)`; the tail is reported in `post_sample_tail`.
pub async fn measure_with_tail(
    paths: [(Connection, Connection); 2],
    tracks: [u8; 2],
    start: Instant,
    warmup_seconds: u32,
    sample_seconds: u32,
    tail_seconds: u32,
) -> Result<[Report; 2]> {
    let entry_lag_us = micros(Instant::now().saturating_duration_since(start));
    ensure!(sample_seconds > 0, "sample_seconds must be positive");
    let warmup = warmup_seconds
        .checked_mul(FRAMES_PER_SECOND)
        .context("warmup too long")?;
    let sample_end = warmup_seconds
        .checked_add(sample_seconds)
        .and_then(|s| s.checked_mul(FRAMES_PER_SECOND))
        .context("run too long")?;
    let total = warmup_seconds
        .checked_add(sample_seconds)
        .and_then(|s| s.checked_add(tail_seconds))
        .and_then(|s| s.checked_mul(FRAMES_PER_SECOND))
        .context("run too long")?;
    ensure!(
        total <= MAX_FRAMES,
        "opus voice run limited to {MAX_FRAMES} frames"
    );
    let end = capture_complete(start, total) + DRAIN;

    let mut guard = AbortOnDrop(Vec::with_capacity(4));
    let mut directions = Vec::with_capacity(2);
    for ((publisher, watcher), track) in paths.into_iter().zip(tracks) {
        let mut encoder = new_encoder()?;
        let lookahead = usize::try_from(encoder.get_lookahead()?).context("lookahead")?;
        ensure!(
            lookahead + WINDOW_OFFSET + WINDOW <= (RING_FRAMES - 1) * FRAME_SAMPLES,
            "unexpected opus lookahead {lookahead}"
        );
        let send = tokio::spawn(send(publisher.clone(), encoder, track, start, total));
        let recv = tokio::spawn(watch(
            watcher.clone(),
            track,
            start,
            total,
            warmup..sample_end,
            lookahead,
            end,
        ));
        guard.0.push(send.abort_handle());
        guard.0.push(recv.abort_handle());
        // Keep the connections alive until both tasks finish.
        directions.push((track, lookahead, send, recv, publisher, watcher));
    }

    let deadline = end + TASK_GRACE;
    let mut reports = Vec::with_capacity(2);
    for (track, lookahead, send, recv, _publisher, _watcher) in directions {
        let sent = timeout_at(deadline, send)
            .await
            .with_context(|| format!("opus sender {track} timed out"))?
            .context("opus sender panicked")??;
        let watched = timeout_at(deadline, recv)
            .await
            .with_context(|| format!("opus watcher {track} timed out"))?
            .context("opus watcher panicked")??;
        reports.push(build_report(
            track,
            lookahead,
            Seconds {
                warmup: warmup_seconds,
                sample: sample_seconds,
                tail: tail_seconds,
            },
            warmup,
            sample_end,
            total,
            entry_lag_us,
            sent,
            watched,
        ));
    }
    let [a, b]: [Report; 2] = reports
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected two reports"))?;
    Ok([a, b])
}

struct AbortOnDrop(Vec<AbortHandle>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

fn capture_start(start: Instant, idx: u32) -> Instant {
    start + Duration::from_micros(u64::from(idx) * FRAME_US)
}

fn capture_complete(start: Instant, idx: u32) -> Instant {
    capture_start(start, idx + 1)
}

fn rtp_time(idx: u32) -> u32 {
    idx * FRAME_SAMPLES as u32
}

fn new_encoder() -> Result<Encoder> {
    let mut encoder = Encoder::new(SAMPLE_RATE, Channels::Mono, APPLICATION)?;
    encoder.set_bitrate(Bitrate::Bits(BITRATE_BPS))?;
    encoder.set_vbr(false)?;
    encoder.set_inband_fec(false)?;
    encoder.set_dtx(false)?;
    Ok(encoder)
}

// ---------------------------------------------------------------------------
// Marker synthesis and detection

/// Per-track bijection of the frame index onto 15 bits; tracks use distinct salts.
pub fn callout_code(track: u8, idx: u32) -> u16 {
    let salt = u32::from(track).wrapping_mul(0x5bd1) ^ 0x02a5;
    ((idx.wrapping_mul(0x2f5b) ^ salt) & (MAX_FRAMES - 1)) as u16
}

fn symbol_bin(group: usize, symbol: usize) -> usize {
    FIRST_BIN + group * (SYMBOLS + 1) + symbol
}

fn omega(bin: usize) -> f32 {
    std::f32::consts::TAU * bin as f32 / WINDOW as f32
}

/// The 10 ms input PCM for callout `idx` of `track`.
pub fn synth_frame(track: u8, idx: u32, out: &mut [i16; FRAME_SAMPLES]) {
    let code = callout_code(track, idx);
    let mut tones = [(0f32, 0f32); GROUPS];
    for (g, tone) in tones.iter_mut().enumerate() {
        let s = usize::from((code >> (3 * g)) & 7);
        *tone = (omega(symbol_bin(g, s)), g as f32 * 1.7 + s as f32 * 0.6);
    }
    out.fill(0);
    for (n, sample) in out.iter_mut().enumerate().take(BURST_END).skip(BURST_START) {
        let env = if n < BURST_START + RAMP {
            let x = (n - BURST_START) as f32 + 0.5;
            0.5 - 0.5 * (std::f32::consts::PI * x / RAMP as f32).cos()
        } else if n >= BURST_END - RAMP {
            let x = (BURST_END - n) as f32 - 0.5;
            0.5 - 0.5 * (std::f32::consts::PI * x / RAMP as f32).cos()
        } else {
            1.0
        };
        let t = n as f32 - WINDOW_OFFSET as f32;
        let v: f32 = tones.iter().map(|&(w, p)| (w * t + p).sin()).sum();
        *sample = (env * TONE_AMPLITUDE * v).round() as i16;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detection {
    Silence,
    Garbled,
    Code(u16),
}

pub(crate) struct Detector {
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl Detector {
    pub(crate) fn new() -> Self {
        let mut cos = Vec::with_capacity(BINS * WINDOW);
        let mut sin = Vec::with_capacity(BINS * WINDOW);
        for g in 0..GROUPS {
            for s in 0..SYMBOLS {
                let w = omega(symbol_bin(g, s));
                for n in 0..WINDOW {
                    cos.push((w * n as f32).cos());
                    sin.push((w * n as f32).sin());
                }
            }
        }
        Self { cos, sin }
    }

    pub(crate) fn detect(&self, window: &[i16; WINDOW]) -> Detection {
        let x: [f32; WINDOW] = std::array::from_fn(|n| f32::from(window[n]));
        let power = x.iter().map(|v| v * v).sum::<f32>() / WINDOW as f32;
        if power < MIN_TONE_AMPLITUDE * MIN_TONE_AMPLITUDE / 2.0 {
            return Detection::Silence;
        }
        let mut code = 0u16;
        let mut tone_power = 0.0f32;
        for g in 0..GROUPS {
            let (mut best, mut best_s, mut second) = (0.0f32, 0usize, 0.0f32);
            for s in 0..SYMBOLS {
                let row = (g * SYMBOLS + s) * WINDOW;
                let (mut re, mut im) = (0.0f32, 0.0f32);
                for (n, sample) in x.iter().enumerate() {
                    re += sample * self.cos[row + n];
                    im += sample * self.sin[row + n];
                }
                let amp = 2.0 * (re * re + im * im).sqrt() / WINDOW as f32;
                if amp > best {
                    second = best;
                    best = amp;
                    best_s = s;
                } else if amp > second {
                    second = amp;
                }
            }
            if best < MIN_TONE_AMPLITUDE || best < SEPARATION * second {
                return Detection::Garbled;
            }
            code |= (best_s as u16) << (3 * g);
            tone_power += best * best / 2.0;
        }
        if tone_power < COHERENCE * power {
            return Detection::Garbled;
        }
        Detection::Code(code)
    }
}

// ---------------------------------------------------------------------------
// In-order decode and PCM verification (network-free, unit-testable)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pending,
    Matched,
    WrongIdentity,
    NoMarker,
    Concealed,
    NotObserved,
}

struct Playout {
    track: u8,
    total: u32,
    lookahead: usize,
    decoder: Decoder,
    detector: Detector,
    ring: Vec<i16>,
    pcm: [i16; FRAME_SAMPLES],
    /// Frames decoded (real or concealed) so far == next RTP frame to decode.
    decoded: u32,
    next_eval: u32,
    frame_real: Vec<bool>,
    outcome: Vec<Outcome>,
    latency_us: Vec<u64>,
    decode_errors: u32,
}

impl Playout {
    fn new(track: u8, total: u32, lookahead: usize) -> Result<Self> {
        let n = total as usize;
        Ok(Self {
            track,
            total,
            lookahead,
            decoder: Decoder::new(SAMPLE_RATE, Channels::Mono)?,
            detector: Detector::new(),
            ring: vec![0; RING_FRAMES * FRAME_SAMPLES],
            pcm: [0; FRAME_SAMPLES],
            decoded: 0,
            next_eval: 0,
            frame_real: vec![false; n],
            outcome: vec![Outcome::Pending; n],
            latency_us: vec![0; n],
            decode_errors: 0,
        })
    }

    fn window_start(&self, idx: u32) -> usize {
        idx as usize * FRAME_SAMPLES + self.lookahead + WINDOW_OFFSET
    }

    /// Decode the next frame (`None` = packet loss concealment) at `now_us`
    /// after `start`, then verify every callout whose window is now complete.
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
        self.ring[base..base + FRAME_SAMPLES].copy_from_slice(&self.pcm);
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
        let ring_len = self.ring.len();
        let window: [i16; WINDOW] = std::array::from_fn(|i| self.ring[(start + i) % ring_len]);
        let first = start / FRAME_SAMPLES;
        let last = (start + WINDOW - 1) / FRAME_SAMPLES;
        let all_real = (first..=last).all(|f| self.frame_real.get(f).copied().unwrap_or(false));
        let k = idx as usize;
        self.outcome[k] = match self.detector.detect(&window) {
            _ if !all_real => Outcome::Concealed,
            Detection::Code(c) if c == callout_code(self.track, idx) => {
                self.latency_us[k] = now_us.saturating_sub(u64::from(idx) * FRAME_US);
                Outcome::Matched
            }
            Detection::Code(_) => Outcome::WrongIdentity,
            _ => Outcome::NoMarker,
        };
    }

    fn finish(&mut self) {
        for o in &mut self.outcome[self.next_eval as usize..] {
            *o = Outcome::NotObserved;
        }
        self.next_eval = self.total;
    }
}

// ---------------------------------------------------------------------------
// Network tasks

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
    let mut pcm = [0i16; FRAME_SAMPLES];
    let mut out = [0u8; MAX_OPUS_BYTES];
    let mut stats = SendStats {
        sent: 0,
        send_errors: 0,
        opus_bytes: 0,
        lag_us: Vec::with_capacity(total as usize),
    };
    for idx in 0..total {
        let complete = capture_complete(start, idx);
        sleep_until(complete).await;
        synth_frame(track, idx, &mut pcm);
        let len = encoder.encode(&pcm, &mut out).context("opus encode")?;
        let packet = media::encode_audio(track, rtp_time(idx), &out[..len])?;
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

#[derive(Default)]
struct RecvCounters {
    duplicates: u32,
    malformed: u32,
    foreign: u32,
    bad_rtp_time: u32,
    out_of_range: u32,
    too_late_measured: u32,
    too_late_tail: u32,
    forced_concealments: u32,
}

struct WatchResult {
    playout: Playout,
    arrival_us: Vec<u32>,
    counters: RecvCounters,
    connection_error: Option<String>,
}

/// Decode frames `[playout.decoded, target)` (PLC where missing), then any
/// contiguous queued frames.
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

async fn watch(
    conn: Connection,
    track: u8,
    start: Instant,
    total: u32,
    measured: std::ops::Range<u32>,
    lookahead: usize,
    end: Instant,
) -> Result<WatchResult> {
    let mut playout = Playout::new(track, total, lookahead)?;
    let mut pending: BTreeMap<u32, Bytes> = BTreeMap::new();
    let mut gap_since: Option<Instant> = None;
    let mut arrival_us = vec![NONE_US; total as usize];
    let mut c = RecvCounters::default();
    let mut connection_error = None;
    let now_us = || micros(Instant::now().saturating_duration_since(start));

    while playout.decoded < total {
        let conceal_at = gap_since.map(|t| (t + REORDER_WAIT).min(end));
        tokio::select! {
            biased;
            _ = sleep_until(end) => break,
            _ = sleep_until(conceal_at.unwrap_or(end)), if conceal_at.is_some() => {
                let target = pending.keys().next().copied().unwrap_or(playout.decoded);
                advance(&mut playout, &mut pending, target, now_us)?;
                gap_since = (!pending.is_empty()).then(Instant::now);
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
                    c.malformed += 1;
                    continue;
                };
                if m.kind != Kind::Audio || m.codec != Codec::Opus || m.track != track {
                    c.foreign += 1;
                    continue;
                }
                if m.rtp_time % FRAME_SAMPLES as u32 != 0 {
                    c.bad_rtp_time += 1;
                    continue;
                }
                let idx = m.rtp_time / FRAME_SAMPLES as u32;
                if idx >= total {
                    c.out_of_range += 1;
                    continue;
                }
                let slot = &mut arrival_us[idx as usize];
                if *slot != NONE_US {
                    c.duplicates += 1;
                    continue;
                }
                *slot = u32::try_from(micros(now.saturating_duration_since(start)))
                    .unwrap_or(NONE_US - 1);
                if idx < playout.decoded {
                    if measured.contains(&idx) {
                        c.too_late_measured += 1;
                    } else if idx >= measured.end {
                        c.too_late_tail += 1;
                    }
                    continue;
                }
                if idx >= playout.decoded + MAX_AHEAD {
                    let target = idx + 1 - MAX_AHEAD;
                    c.forced_concealments += (playout.decoded..target)
                        .filter(|f| !pending.contains_key(f))
                        .count() as u32;
                    advance(&mut playout, &mut pending, target, now_us)?;
                }
                if idx >= playout.decoded {
                    pending.insert(idx, m.payload);
                }
                advance(&mut playout, &mut pending, 0, now_us)?;
                gap_since = if pending.is_empty() { None } else { gap_since.or(Some(now)) };
            }
        }
    }

    // Packets still queued at the deadline are decoded late, so they count as
    // late matches rather than vanishing.
    if let Some(&last) = pending.keys().next_back() {
        advance(&mut playout, &mut pending, last + 1, now_us)?;
    }
    playout.finish();
    Ok(WatchResult {
        playout,
        arrival_us,
        counters: c,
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

/// Percentile over all scheduled callouts where misses are `u64::MAX`.
fn percentile_with_misses(sorted: &[u64], pct: usize) -> Option<u64> {
    percentile(sorted, pct).filter(|&v| v != u64::MAX)
}

struct Seconds {
    warmup: u32,
    sample: u32,
    tail: u32,
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    track: u8,
    lookahead: usize,
    seconds: Seconds,
    warmup: u32,
    sample_end: u32,
    total: u32,
    entry_lag_us: u64,
    sent: SendStats,
    watched: WatchResult,
) -> Report {
    let p = &watched.playout;
    let measured = warmup as usize..sample_end as usize;
    let count = |o: Outcome| {
        p.outcome[measured.clone()]
            .iter()
            .filter(|&&x| x == o)
            .count() as u32
    };

    let mut latencies: Vec<u64> = measured
        .clone()
        .map(|k| {
            if p.outcome[k] == Outcome::Matched {
                p.latency_us[k]
            } else {
                u64::MAX
            }
        })
        .collect();
    latencies.sort_unstable();
    let matched_sorted = &latencies[..latencies.partition_point(|&v| v != u64::MAX)];
    let p95 = percentile_with_misses(&latencies, 95);

    let mut arrivals: Vec<u64> = measured
        .clone()
        .filter(|&k| watched.arrival_us[k] != NONE_US)
        .map(|k| u64::from(watched.arrival_us[k]).saturating_sub((k as u64 + 1) * FRAME_US))
        .collect();
    arrivals.sort_unstable();

    let warm = 0..warmup as usize;
    let warm_matched: Vec<usize> = warm
        .clone()
        .filter(|&k| p.outcome[k] == Outcome::Matched)
        .collect();

    let mut lag = sent.lag_us;
    lag.sort_unstable();
    let scheduled = sample_end - warmup;
    let c = &watched.counters;
    Report {
        track,
        timing_scope: "real libopus encode/decode of synthetic tone callouts over native NR media v1 QUIC datagrams; no audio device, no acoustic path",
        input_instant: "start + idx*10ms: first sample of the 10 ms frame entering simulated capture (includes 10 ms packetization)",
        observation_point: "first decoded samples: wall time libopus returns the PCM block completing the callout's 256-sample window (includes codec lookahead and in-order 20 ms reorder wait on gaps; no playout buffer)",
        marker: "one callout per 10 ms frame; 5 tones encode a 15-bit per-track bijection of rtp_time/480; verified against decoded PCM at the expected sample offset",
        codec: CodecInfo {
            libopus: opus::version(),
            application: APPLICATION_NAME,
            sample_rate: SAMPLE_RATE,
            channels: 1,
            frame_ms: (FRAME_US / 1000) as u32,
            bitrate_bps: BITRATE_BPS,
            vbr: false,
            inband_fec: false,
            dtx: false,
            lookahead_samples: lookahead as u32,
        },
        warmup_seconds: seconds.warmup,
        sample_seconds: seconds.sample,
        on_time_budget_us: ON_TIME_BUDGET_US,
        deadline_met: scheduled > 0 && p95.is_some_and(|v| v <= ON_TIME_BUDGET_US),
        scheduled,
        matched: matched_sorted.len() as u32,
        on_time_75ms: matched_sorted.partition_point(|&v| v <= ON_TIME_BUDGET_US) as u32,
        input_to_pcm_p50_us: percentile_with_misses(&latencies, 50),
        input_to_pcm_p95_us: p95,
        input_to_pcm_max_matched_us: matched_sorted.last().copied(),
        wrong_identity: count(Outcome::WrongIdentity),
        no_marker: count(Outcome::NoMarker),
        concealed: count(Outcome::Concealed),
        not_observed: count(Outcome::NotObserved),
        packets_lost: (scheduled as usize - arrivals.len()) as u32,
        packets_too_late: c.too_late_measured,
        packets_received: arrivals.len() as u32,
        arrival_after_capture_p50_us: percentile(&arrivals, 50),
        arrival_after_capture_p95_us: percentile(&arrivals, 95),
        arrival_after_capture_max_us: arrivals.last().copied(),
        duplicates: c.duplicates,
        malformed: c.malformed,
        foreign: c.foreign,
        bad_rtp_time: c.bad_rtp_time,
        out_of_range: c.out_of_range,
        forced_concealments: c.forced_concealments,
        decode_errors: p.decode_errors,
        connection_error: watched.connection_error,
        warmup: WarmupReport {
            scheduled: warmup,
            matched: warm_matched.len() as u32,
            on_time_75ms: warm_matched
                .iter()
                .filter(|&&k| p.latency_us[k] <= ON_TIME_BUDGET_US)
                .count() as u32,
            first_callout_input_to_pcm_us: (total > 0 && p.outcome[0] == Outcome::Matched)
                .then(|| p.latency_us[0]),
            first_matched_index: p
                .outcome
                .iter()
                .position(|&o| o == Outcome::Matched)
                .map(|k| k as u32),
        },
        sender: SenderReport {
            entry_lag_us,
            frames: total,
            sent: sent.sent,
            send_errors: sent.send_errors,
            opus_bytes_avg: (total > 0).then(|| sent.opus_bytes / u64::from(total)),
            capture_complete_to_send_p95_us: percentile(&lag, 95),
            capture_complete_to_send_max_us: lag.last().copied(),
        },
        measured_pcm_latency_us: std::env::var_os("NOISE_PROBE_AUDIO_PHASES").is_some().then(
            || {
                (warmup as usize..sample_end as usize)
                    .map(|i| (p.outcome[i] == Outcome::Matched).then_some(p.latency_us[i]))
                    .collect()
            },
        ),
        post_sample_tail: (seconds.tail > 0).then(|| {
            tail_report(
                p,
                &watched.arrival_us,
                sample_end..total,
                seconds.tail,
                c.too_late_tail,
            )
        }),
    }
}

fn tail_report(
    p: &Playout,
    arrival_us: &[u32],
    range: std::ops::Range<u32>,
    seconds: u32,
    too_late: u32,
) -> TailReport {
    let frames = range.start as usize..range.end as usize;
    let mut latencies: Vec<u64> = frames
        .clone()
        .map(|k| {
            if p.outcome[k] == Outcome::Matched {
                p.latency_us[k]
            } else {
                u64::MAX
            }
        })
        .collect();
    latencies.sort_unstable();
    let matched = latencies.partition_point(|&v| v != u64::MAX);
    let p95 = percentile_with_misses(&latencies, 95);
    TailReport {
        seconds,
        first_index: range.start,
        scheduled: range.len() as u32,
        matched: matched as u32,
        on_time_75ms: latencies[..matched].partition_point(|&v| v <= ON_TIME_BUDGET_US) as u32,
        input_to_pcm_p95_us: p95,
        deadline_met: !range.is_empty() && p95.is_some_and(|v| v <= ON_TIME_BUDGET_US),
        wrong_identity: p.outcome[frames.clone()]
            .iter()
            .filter(|&&o| o == Outcome::WrongIdentity)
            .count() as u32,
        packets_lost: frames.filter(|&k| arrival_us[k] == NONE_US).count() as u32,
        packets_too_late: too_late,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_frames(
        frames: impl IntoIterator<Item = [i16; FRAME_SAMPLES]>,
    ) -> (Vec<Vec<u8>>, usize) {
        let mut encoder = new_encoder().unwrap();
        let lookahead = encoder.get_lookahead().unwrap() as usize;
        let mut out = [0u8; MAX_OPUS_BYTES];
        let packets = frames
            .into_iter()
            .map(|pcm| {
                let len = encoder.encode(&pcm, &mut out).unwrap();
                out[..len].to_vec()
            })
            .collect();
        (packets, lookahead)
    }

    #[test]
    fn post_sample_tail_stays_out_of_primary_fields() {
        let (track, total, sample_end) = (TRACKS[0], 30u32, 20u32);
        let (packets, lookahead) = encode_frames((0..total).map(|k| {
            let mut pcm = [0; FRAME_SAMPLES];
            synth_frame(track, k, &mut pcm);
            pcm
        }));
        let mut playout = Playout::new(track, total, lookahead).unwrap();
        let mut arrival_us = vec![NONE_US; total as usize];
        for (k, packet) in packets.iter().enumerate() {
            // Drop frame 25 (tail only) so a tail loss cannot leak into the sample.
            let real = k != 25;
            if real {
                arrival_us[k] = (k as u32 + 1) * FRAME_US as u32;
            }
            playout
                .push(real.then_some(packet.as_slice()), || {
                    (k as u64 + 1) * FRAME_US
                })
                .unwrap();
        }
        playout.finish();
        let watched = WatchResult {
            playout,
            arrival_us,
            counters: RecvCounters {
                too_late_tail: 2,
                ..RecvCounters::default()
            },
            connection_error: None,
        };
        let sent = SendStats {
            sent: total,
            send_errors: 0,
            opus_bytes: 0,
            lag_us: vec![0; total as usize],
        };
        let seconds = Seconds {
            warmup: 0,
            sample: 1,
            tail: 1,
        };
        let r = build_report(
            track, lookahead, seconds, 0, sample_end, total, 0, sent, watched,
        );
        assert_eq!(
            (r.scheduled, r.matched, r.packets_lost, r.packets_too_late),
            (20, 20, 0, 0)
        );
        assert_eq!(r.concealed + r.no_marker + r.not_observed, 0);
        let tail = r.post_sample_tail.unwrap();
        assert_eq!(
            (
                tail.first_index,
                tail.scheduled,
                tail.packets_lost,
                tail.packets_too_late
            ),
            (20, 10, 1, 2)
        );
        assert_eq!(tail.matched, 9);
    }

    fn synth(track: u8, idx: u32) -> [i16; FRAME_SAMPLES] {
        let mut pcm = [0; FRAME_SAMPLES];
        synth_frame(track, idx, &mut pcm);
        pcm
    }

    fn run(track: u8, packets: &[Option<Vec<u8>>], lookahead: usize) -> Playout {
        let mut p = Playout::new(track, packets.len() as u32, lookahead).unwrap();
        for (i, packet) in packets.iter().enumerate() {
            p.push(packet.as_deref(), || i as u64 * FRAME_US + 12_000)
                .unwrap();
        }
        p.finish();
        p
    }

    fn matched(p: &Playout, range: std::ops::Range<usize>) -> usize {
        p.outcome[range]
            .iter()
            .filter(|&&o| o == Outcome::Matched)
            .count()
    }

    #[test]
    fn codes_are_unique_per_track_and_differ_between_tracks() {
        let mut seen = vec![false; MAX_FRAMES as usize];
        for idx in 0..MAX_FRAMES {
            let code = callout_code(4, idx);
            assert!(!seen[code as usize]);
            seen[code as usize] = true;
            assert_ne!(code, callout_code(5, idx));
        }
    }

    #[test]
    fn detector_reads_raw_synth_window() {
        let detector = Detector::new();
        for (track, idx) in [(4, 0), (4, 777), (5, 1), (5, 32_767)] {
            let pcm = synth(track, idx);
            let window: [i16; WINDOW] = pcm[WINDOW_OFFSET..WINDOW_OFFSET + WINDOW]
                .try_into()
                .unwrap();
            assert_eq!(
                detector.detect(&window),
                Detection::Code(callout_code(track, idx))
            );
        }
    }

    #[test]
    fn detector_rejects_silence_and_noise() {
        let detector = Detector::new();
        assert_eq!(detector.detect(&[0; WINDOW]), Detection::Silence);
        let mut state = 0x1234_5678u32;
        let noise: [i16; WINDOW] = std::array::from_fn(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as i16 / 2
        });
        assert_eq!(detector.detect(&noise), Detection::Garbled);
    }

    #[test]
    fn real_opus_output_matches_scheduled_callouts() {
        let n = 60u32;
        let (packets, lookahead) = encode_frames((0..n).map(|k| synth(4, k)));
        assert!(lookahead > 0, "libopus reports codec delay");
        assert!(packets.iter().all(|p| p.len() > 20), "CBR opus payloads");
        let p = run(
            4,
            &packets.into_iter().map(Some).collect::<Vec<_>>(),
            lookahead,
        );
        // Ignore two start-up callouts (encoder priming) and any unobservable tail.
        let observed = p
            .outcome
            .iter()
            .filter(|&&o| o != Outcome::NotObserved)
            .count();
        assert!(observed >= n as usize - 1);
        assert_eq!(matched(&p, 2..observed), observed - 2);
        assert!(
            p.latency_us[10] >= 10_000,
            "packetization delay is included"
        );
    }

    #[test]
    fn other_track_markers_do_not_pass() {
        let (packets, lookahead) = encode_frames((0..40).map(|k| synth(5, k)));
        let p = run(
            4,
            &packets.into_iter().map(Some).collect::<Vec<_>>(),
            lookahead,
        );
        assert_eq!(matched(&p, 0..40), 0);
        assert!(
            p.outcome
                .iter()
                .filter(|&&o| o == Outcome::WrongIdentity)
                .count()
                > 30
        );
    }

    #[test]
    fn shifted_markers_do_not_pass() {
        let (packets, lookahead) = encode_frames((0..40).map(|k| synth(4, k + 1)));
        let p = run(
            4,
            &packets.into_iter().map(Some).collect::<Vec<_>>(),
            lookahead,
        );
        assert_eq!(matched(&p, 0..40), 0);
    }

    #[test]
    fn encoded_silence_does_not_pass() {
        let (packets, lookahead) = encode_frames((0..30).map(|_| [0i16; FRAME_SAMPLES]));
        let p = run(
            4,
            &packets.into_iter().map(Some).collect::<Vec<_>>(),
            lookahead,
        );
        assert_eq!(matched(&p, 0..30), 0);
        assert!(p.outcome[..25].iter().all(|&o| o == Outcome::NoMarker));
    }

    #[test]
    fn lost_packet_is_concealed_not_matched() {
        let (packets, lookahead) = encode_frames((0..40).map(|k| synth(4, k)));
        let mut packets: Vec<_> = packets.into_iter().map(Some).collect();
        packets[10] = None;
        let p = run(4, &packets, lookahead);
        assert_ne!(p.outcome[10], Outcome::Matched);
        assert!(!p.frame_real[10]);
        assert_eq!(matched(&p, 14..35), 21);
    }

    #[test]
    fn p95_counts_misses_as_infinite() {
        let mut v: Vec<u64> = (0..94).map(|_| 20_000).collect();
        v.extend([u64::MAX; 6]);
        assert_eq!(percentile_with_misses(&v, 95), None);
        v[94] = 30_000;
        v.sort_unstable();
        assert_eq!(percentile_with_misses(&v, 95), Some(30_000));
    }
}
