//! The same Opus datagrams are used by native senders and the WebRTC gateway.
use crate::{
    client::playback::{AudioSelection, AudioWatch, PlaybackCatalog, Publication},
    client::{self, Login},
    invite,
    rtc::media,
    share_bridge::PauseGate,
};
use anyhow::{Result, ensure};
use bytes::Bytes;
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

pub const FRAMES: usize = 480;
pub const RATE: u32 = 48_000;
const OPUS_QUANTUM: usize = 120; // 2.5 ms at 48 kHz
const MAX_OPUS_FRAMES: usize = 5760;
const RECOVERY_WINDOW: usize = 9600; // 200 ms at 48 kHz
#[derive(Clone, Copy)]
pub enum Source {
    Microphone,
    Game { video_track: u8 },
}
pub struct Publisher {
    connection: quinn::Connection,
    _endpoint: quinn::Endpoint,
    encoder: Encoder,
    track: u8,
    channels: usize,
}
impl Drop for Publisher {
    fn drop(&mut self) {
        self.connection.close(0u8.into(), b"audio ended");
    }
}
/// Encode outside the gate. The last check and the synchronous handoff to
/// Quinn share a read guard, so neither a pause nor a fast pause/resume can
/// let the old packet through. Microphone publishers have no share gate.
fn submit_audio_packet(
    gate: Option<(&PauseGate, u64)>,
    encode: impl FnOnce() -> Result<Bytes>,
    send: impl FnOnce(Bytes) -> Result<()>,
) -> Result<()> {
    let packet = encode()?;
    match gate {
        Some((gate, epoch)) => gate.submit(epoch, || send(packet)).unwrap_or(Ok(())),
        None => send(packet),
    }
}

async fn join(
    login: &Login,
    channel: i64,
    role: serde_json::Value,
) -> Result<(quinn::Endpoint, quinn::Connection, serde_json::Value)> {
    let pair = client::connect_with(
        &login.address,
        invite::parse_pin(&login.pin)?,
        login.transport.with_env_override()?,
    )
    .await?;
    let joined = client::publish::member_request(
        &pair.1,
        &login.session,
        "media",
        json!({"channel":channel,"role":role}),
    )
    .await?;
    Ok((pair.0, pair.1, joined))
}
// Stereo game packets are full-band and 10 ms long. The loss comparison
// below measures a clean-signal penalty with the proposed 3% FEC setting.
fn game_encoder() -> Result<Encoder> {
    let mut encoder = Encoder::new(RATE, Channels::Stereo, Application::Audio)?;
    encoder.set_bitrate(Bitrate::Bits(160_000))?;
    encoder.set_bandwidth(opus::Bandwidth::Fullband)?;
    encoder.set_vbr(true)?;
    Ok(encoder)
}

impl Publisher {
    pub async fn open(login: &Login, channel: i64, track: u8, source: Source) -> Result<Self> {
        let video = match source {
            Source::Microphone => None,
            Source::Game { video_track } => Some(
                PlaybackCatalog::fetch(login, channel)
                    .await?
                    .video_publication(video_track)?,
            ),
        };
        Self::publish(login, channel, track, video).await
    }

    /// Bind capture to a previously selected video generation. A replacement
    /// on the same numeric track requires a new explicit association.
    pub async fn open_game(
        login: &Login,
        channel: i64,
        track: u8,
        video: Publication,
    ) -> Result<Self> {
        Self::publish(login, channel, track, Some(video)).await
    }

    async fn publish(
        login: &Login,
        channel: i64,
        track: u8,
        video: Option<Publication>,
    ) -> Result<Self> {
        let (channels, encoder, tag) = match video {
            Some(parent) => {
                ensure!(track != parent.track, "game audio needs a separate track");
                (
                    2,
                    game_encoder()?,
                    json!({"kind":"game","video_track":parent.track}),
                )
            }
            None => {
                let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
                encoder.set_bitrate(Bitrate::Bits(64_000))?;
                encoder.set_signal(opus::Signal::Voice)?;
                encoder.set_inband_fec(true)?;
                encoder.set_packet_loss_perc(5)?;
                (1, encoder, json!({"kind":"microphone"}))
            }
        };
        let role = audio_role(track, tag, video);
        let (_endpoint, connection, joined) = join(login, channel, role).await?;
        if let Some(parent) = video
            && joined["bound_game_video"] != json!(parent)
        {
            connection.close(0u8.into(), b"game publication binding missing");
            anyhow::bail!("host did not confirm the selected game video generation");
        }
        Ok(Self {
            _endpoint,
            connection,
            encoder,
            track,
            channels,
        })
    }
    pub fn send(&mut self, first_sample: u64, pcm: &[i16]) -> Result<()> {
        self.send_gated(first_sample, pcm, None)
    }

    pub(crate) fn send_gated(
        &mut self,
        first_sample: u64,
        pcm: &[i16],
        gate: Option<(&PauseGate, u64)>,
    ) -> Result<()> {
        let packet = self.encode_packet(first_sample, pcm)?;
        submit_audio_packet(
            gate,
            || Ok(packet),
            |packet| {
                self.connection.send_datagram(packet)?;
                Ok(())
            },
        )
    }

    /// Recheck a revocable source after encoding, just before handing off to QUIC.
    pub fn send_if(
        &mut self,
        first_sample: u64,
        pcm: &[i16],
        current: impl FnOnce() -> bool,
    ) -> Result<bool> {
        let packet = self.encode_packet(first_sample, pcm)?;
        if !current() {
            return Ok(false);
        }
        self.connection.send_datagram(packet)?;
        Ok(true)
    }

    fn encode_packet(&mut self, first_sample: u64, pcm: &[i16]) -> Result<Bytes> {
        ensure!(
            pcm.len() == self.channels * FRAMES
                || (cfg!(feature = "replay-timing")
                    && self.channels == 2
                    && pcm.len() == 4 * FRAMES
                    && (121..=123).contains(&self.track)
                    && self.connection.remote_address().ip().is_loopback()),
            "expected 10 ms of PCM per channel"
        );
        let mut packet = [0u8; media::MAX_AUDIO_PAYLOAD];
        let n = self.encoder.encode(pcm, &mut packet)?;
        media::encode_audio(self.track, first_sample as u32, &packet[..n])
    }
    pub fn disconnected(&self) -> bool {
        self.connection.close_reason().is_some()
    }
    /// A normal game-share departure returns false. Other transport errors
    /// remain distinguishable to a capture application during shutdown.
    pub fn game_active(&self) -> Result<bool> {
        match self.connection.close_reason() {
            None => Ok(true),
            Some(quinn::ConnectionError::ApplicationClosed(e))
                if e.error_code == 0u8.into() && e.reason == b"source ended"[..] =>
            {
                Ok(false)
            }
            Some(error) => Err(error.into()),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Transmit {
    Open,
    Muted,
    PushToTalk { pressed: bool },
}
impl Transmit {
    pub fn active(self) -> bool {
        matches!(self, Self::Open | Self::PushToTalk { pressed: true })
    }
}
/// Low-latency 10 ms voice DSP: soft-knee peak limiter, adaptive noise gate /
/// background noise suppression, and speech activity detection.
#[derive(Clone, Copy, Debug)]
pub struct VoiceDspConfig {
    pub noise_suppression: bool,
    /// Threshold in dBFS (-100 = off, typical -48..-32 dBFS).
    pub noise_gate_db: i8,
}
impl Default for VoiceDspConfig {
    fn default() -> Self {
        Self {
            noise_suppression: false,
            noise_gate_db: -100,
        }
    }
}

#[derive(Default)]
struct VoiceDspState {
    noise_floor: f32,
    gate_gain: f32,
    gate_hold: u8,
    speaking_hold: u8,
    speaking: bool,
    hp_prev_in: f32,
    hp_prev_out: f32,
}

impl VoiceDspState {
    fn process_frame(&mut self, samples: &mut [i16], gain: f32, cfg: VoiceDspConfig) -> bool {
        // 1. Apply gain + gentle 75 Hz high-pass when noise suppression is active to remove desk rumble/hum.
        let mut energy = 0.0f64;
        let mut work = [0.0f32; FRAMES];
        let hp_alpha = 0.9902f32; // ~75 Hz @ 48 kHz
        for (i, &s) in samples.iter().enumerate() {
            let mut v = (f32::from(s) / 32768.0) * gain;
            if cfg.noise_suppression {
                let y = hp_alpha * (self.hp_prev_out + v - self.hp_prev_in);
                self.hp_prev_in = v;
                self.hp_prev_out = y;
                v = y;
            }
            work[i] = v;
            energy += f64::from(v) * f64::from(v);
        }
        let rms = (energy / samples.len().max(1) as f64).sqrt() as f32;

        // 2. Adaptive noise floor & gate/suppression envelope.
        if self.noise_floor == 0.0 {
            self.noise_floor = rms.min(0.015);
        } else if rms < self.noise_floor * 1.8 {
            self.noise_floor = self.noise_floor * 0.96 + rms * 0.04;
        } else {
            self.noise_floor = (self.noise_floor * 0.999 + rms * 0.001).min(0.03);
        }

        let gate_active = cfg.noise_gate_db > -95;
        let gate_thresh = if gate_active {
            10.0f32.powf(f32::from(cfg.noise_gate_db) / 20.0)
        } else {
            0.0
        };
        let suppress_thresh = if cfg.noise_suppression {
            (self.noise_floor * 2.4).max(0.0028)
        } else {
            0.0
        };
        let open_thresh = gate_thresh.max(suppress_thresh);

        let target_env = if open_thresh > 0.0 {
            if rms >= open_thresh {
                self.gate_hold = 14; // 140 ms hold so word endings stay natural
                1.0
            } else if self.gate_hold > 0 {
                self.gate_hold -= 1;
                1.0
            } else if gate_active && rms < gate_thresh {
                0.0
            } else {
                // Smooth expander attenuation for background noise suppression (-18 dB floor).
                let ratio = (rms / open_thresh.max(1e-6)).clamp(0.0, 1.0);
                (0.12 + 0.88 * ratio * ratio).min(1.0)
            }
        } else {
            1.0
        };

        let start_env = if self.gate_gain == 0.0 && open_thresh == 0.0 {
            1.0
        } else {
            self.gate_gain
        };
        let env_step = (target_env - start_env) / samples.len().max(1) as f32;
        let mut env = start_env;
        let mut post_energy = 0.0f64;

        // 3. Soft-knee peak limiter above 0.85 full scale so boosted speech never harshly clips.
        for (out, &v) in samples.iter_mut().zip(work.iter()) {
            env += env_step;
            let mut x = v * env;
            let ax = x.abs();
            if ax > 0.85 {
                let excess = (ax - 0.85) / 0.15;
                let shaped = 0.85 + 0.145 * excess.tanh();
                x = shaped.copysign(x);
            }
            post_energy += f64::from(x) * f64::from(x);
            *out = (x * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        }
        self.gate_gain = target_env;

        // 4. Speaking detector (> -44 dBFS with 220 ms hangover).
        let post_rms = (post_energy / samples.len().max(1) as f64).sqrt() as f32;
        if post_rms > 0.0063 {
            self.speaking_hold = 22;
            self.speaking = true;
        } else if self.speaking_hold > 0 {
            self.speaking_hold -= 1;
            self.speaking = true;
        } else {
            self.speaking = false;
        }
        self.speaking
    }
}

/// Reframe arbitrary WASAPI packet sizes. Muting drops the incomplete packet and preserves the source clock.
#[derive(Default)]
pub struct VoiceInput {
    pcm: Vec<i16>,
    next: u64,
    next_qpc: Option<u64>,
    started: bool,
    dsp_cfg: VoiceDspConfig,
    dsp: VoiceDspState,
}
impl VoiceInput {
    pub fn set_dsp(&mut self, cfg: VoiceDspConfig) {
        self.dsp_cfg = cfg;
    }

    pub fn is_speaking(&self) -> bool {
        self.dsp.speaking
    }

    /// Reframe live WASAPI microphone packets using a strictly monotonic 48 kHz RTP clock.
    /// Under `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` or virtual/APO drivers, `first_frame` can
    /// stay zero, use the device's native sample rate, or jitter by a few samples. Rely on QPC
    /// wall-clock deltas for genuine capture gaps so partial packets are never dropped.
    pub fn process_capture(
        &mut self,
        qpc_100ns: Option<u64>,
        input: &[i16],
        transmit: Transmit,
        gain: f32,
        discontinuity: bool,
        send: impl FnMut(u64, &[i16]) -> Result<()>,
    ) -> Result<()> {
        let mut real_gap = false;
        if self.started {
            if let (Some(expected), Some(actual)) = (self.next_qpc, qpc_100ns) {
                let forward = actual.saturating_sub(expected);
                let threshold = if discontinuity { 200_000 } else { 400_000 }; // 20 ms / 40 ms
                if forward > threshold {
                    let skipped =
                        (u128::from(forward) * u128::from(RATE)).div_ceil(10_000_000) as u64;
                    self.next = self.next.saturating_add(skipped);
                    real_gap = true;
                }
            } else if discontinuity {
                real_gap = true;
            }
        }
        self.started = true;
        self.next_qpc =
            qpc_100ns.map(|t| t.saturating_add(input.len() as u64 * 10_000_000 / u64::from(RATE)));
        self.process(input, transmit, gain, real_gap, send)
    }

    pub fn process(
        &mut self,
        input: &[i16],
        transmit: Transmit,
        gain: f32,
        discontinuity: bool,
        mut send: impl FnMut(u64, &[i16]) -> Result<()>,
    ) -> Result<()> {
        ensure!(gain.is_finite() && gain >= 0.0, "invalid microphone gain");
        if !transmit.active() || discontinuity {
            self.pcm.clear();
        }
        if !transmit.active() {
            self.dsp.speaking = false;
            self.dsp.speaking_hold = 0;
            self.next += input.len() as u64;
            return Ok(());
        }
        let use_dsp = self.dsp_cfg.noise_suppression || self.dsp_cfg.noise_gate_db > -95;
        for &sample in input {
            if use_dsp {
                self.pcm.push(sample);
            } else {
                // Soft-limit only above 0.90 when gain > 1.0; keep unity pass-through bit-exact for tests.
                let scaled = f32::from(sample) * gain;
                let clamped = if gain > 1.0 && scaled.abs() > 29_490.0 {
                    let excess = (scaled.abs() - 29_490.0) / 3277.0;
                    (29_490.0 + 3200.0 * excess.tanh()).copysign(scaled)
                } else {
                    scaled.clamp(-32768.0, 32767.0)
                };
                self.pcm.push(clamped.round() as i16);
            }
            self.next += 1;
            if self.pcm.len() == FRAMES {
                if use_dsp {
                    self.dsp.process_frame(&mut self.pcm, gain, self.dsp_cfg);
                } else {
                    let energy: f64 = self
                        .pcm
                        .iter()
                        .map(|&s| {
                            let f = f64::from(s) / 32768.0;
                            f * f
                        })
                        .sum();
                    let rms = (energy / FRAMES as f64).sqrt();
                    if rms > 0.0063 {
                        self.dsp.speaking_hold = 22;
                        self.dsp.speaking = true;
                    } else if self.dsp.speaking_hold > 0 {
                        self.dsp.speaking_hold -= 1;
                        self.dsp.speaking = true;
                    } else {
                        self.dsp.speaking = false;
                    }
                }
                let result = send(self.next - FRAMES as u64, &self.pcm);
                self.pcm.clear();
                result?;
            }
        }
        Ok(())
    }
}

struct Lane {
    decoder: Decoder,
    next: Option<u32>,
    packets: HashMap<u32, Bytes>,
    pcm: VecDeque<i16>,
    last: Option<Instant>,
    play_at: Option<Instant>,
    speaking_until: Option<Instant>,
}
impl Lane {
    fn new() -> Result<Self> {
        Ok(Self {
            decoder: Decoder::new(RATE, Channels::Stereo)?,
            next: None,
            packets: HashMap::new(),
            pcm: VecDeque::new(),
            last: None,
            play_at: None,
            speaking_until: None,
        })
    }
    fn packet(&mut self, rtp: u32, bytes: Bytes, now: Instant) -> Result<()> {
        let samples = self.decoder.get_nb_samples(&bytes)?;
        ensure!(
            samples > 0 && samples <= MAX_OPUS_FRAMES,
            "invalid Opus packet duration"
        );
        let distance = self.next.map(|n| rtp.wrapping_sub(n) as i32).unwrap_or(0);
        let restart = self
            .last
            .is_none_or(|t| now.duration_since(t) > Duration::from_millis(250))
            || distance > RECOVERY_WINDOW as i32;
        if restart {
            self.decoder.reset_state()?;
            self.next = Some(rtp);
            self.play_at = Some(now + Duration::from_millis(15));
            self.pcm.clear();
            self.packets.clear();
        } else if distance < 0 {
            return Ok(());
        }
        self.last = Some(now);
        if self.packets.len() < 64 {
            self.packets.entry(rtp).or_insert(bytes);
        }
        Ok(())
    }
    fn render(&mut self, sum: &mut [i32; FRAMES * 2], now: Instant, percent: u16) -> Result<()> {
        if self
            .last
            .is_none_or(|t| now.saturating_duration_since(t) > Duration::from_millis(250))
        {
            return Ok(());
        }
        if self.play_at.is_some_and(|start| now < start) {
            return Ok(());
        }
        let Some(mut next) = self.next else {
            return Ok(());
        };
        let mut work = [0i16; MAX_OPUS_FRAMES * 2];
        while self.pcm.len() < sum.len() {
            let count = if let Some(packet) = self.packets.remove(&next) {
                self.decoder.decode(&packet, &mut work, false)?
            } else {
                let upcoming = self
                    .packets
                    .iter()
                    .map(|(&rtp, packet)| (rtp.wrapping_sub(next) as usize, packet))
                    .filter(|(distance, _)| *distance <= RECOVERY_WINDOW)
                    .min_by_key(|(distance, _)| *distance);
                let needed = (sum.len() - self.pcm.len()) / 2;
                let step = needed.next_multiple_of(OPUS_QUANTUM);
                let gap = upcoming.map_or(step, |(distance, _)| distance);
                let recovered = upcoming.and_then(|(_, packet)| {
                    // The immediately following packet may carry a copy of the lost
                    // frame. Keep that packet queued for normal decoding at its RTP time.
                    if gap.is_multiple_of(OPUS_QUANTUM)
                        && (gap <= step || self.decoder.get_nb_samples(packet).ok() == Some(gap))
                    {
                        self.decoder.decode(packet, &mut work[..gap * 2], true).ok()
                    } else {
                        None
                    }
                });
                if let Some(count) = recovered {
                    count
                } else {
                    // QPC gaps and discarded partial frames can shift the RTP grid.
                    // Request legal PLC and retain only the samples before the packet.
                    let conceal = step.min(gap);
                    let plc = conceal.next_multiple_of(OPUS_QUANTUM);
                    self.decoder
                        .decode(&[], &mut work[..plc * 2], false)?
                        .min(conceal)
                }
            };
            ensure!(count > 0, "empty decoded audio");
            self.pcm.extend(&work[..count * 2]);
            next = next.wrapping_add(count as u32);
        }
        self.next = Some(next);
        self.packets.retain(|t, _| t.wrapping_sub(next) as i32 >= 0);
        let mut energy = 0.0f64;
        for out in sum.iter_mut() {
            let s = self.pcm.pop_front().unwrap_or(0);
            let f = f64::from(s) / 32768.0;
            energy += f * f;
            *out += i32::from(s) * i32::from(percent) / 100;
        }
        let rms = (energy / sum.len().max(1) as f64).sqrt();
        if rms > 0.0055 {
            self.speaking_until = Some(now + Duration::from_millis(240));
        }
        Ok(())
    }
    fn is_speaking(&self, now: Instant) -> bool {
        self.speaking_until.is_some_and(|until| now < until)
    }
}
pub struct Mixer {
    malformed: u64,
    lanes: HashMap<u8, Lane>,
}
impl Mixer {
    pub fn new(tracks: &[u8]) -> Result<Self> {
        let mut mixer = Self {
            lanes: HashMap::new(),
            malformed: 0,
        };
        mixer.select(tracks)?;
        Ok(mixer)
    }
    pub fn malformed_packets(&self) -> u64 {
        self.malformed
    }
    pub fn select(&mut self, tracks: &[u8]) -> Result<()> {
        self.lanes.retain(|id, _| tracks.contains(id));
        for &id in tracks {
            if let std::collections::hash_map::Entry::Vacant(e) = self.lanes.entry(id) {
                e.insert(Lane::new()?);
            }
        }
        Ok(())
    }
    pub fn packet(&mut self, bytes: Bytes, now: Instant) -> Result<()> {
        let packet = media::decode(bytes)?;
        if packet.codec == media::Codec::Opus
            && let Some(lane) = self.lanes.get_mut(&packet.track)
        {
            lane.packet(packet.rtp_time, packet.payload, now)?;
        }
        Ok(())
    }
    pub fn active_speakers(&self, now: Instant, exclude_track: Option<u8>) -> Vec<u8> {
        let mut tracks: Vec<u8> = self
            .lanes
            .iter()
            .filter(|&(&id, lane)| Some(id) != exclude_track && lane.is_speaking(now))
            .map(|(&id, _)| id)
            .collect();
        tracks.sort_unstable();
        tracks
    }
    pub fn render(&mut self, now: Instant) -> Result<[i16; FRAMES * 2]> {
        self.render_with_volumes(now, None, 100, 100)
    }
    pub fn render_with_volumes(
        &mut self,
        now: Instant,
        game_track: Option<u8>,
        voice: u8,
        game: u8,
    ) -> Result<[i16; FRAMES * 2]> {
        let empty = HashMap::new();
        self.render_with_track_volumes(now, game_track, voice, game, &empty)
    }
    pub fn render_with_track_volumes(
        &mut self,
        now: Instant,
        game_track: Option<u8>,
        voice: u8,
        game: u8,
        track_volumes: &HashMap<u8, u16>,
    ) -> Result<[i16; FRAMES * 2]> {
        let mut sum = [0; FRAMES * 2];
        for (&track, lane) in &mut self.lanes {
            let percent = if Some(track) == game_track {
                u16::from(game.min(100))
            } else {
                let user = track_volumes.get(&track).copied().unwrap_or(100).min(200);
                ((u32::from(voice.min(100)) * u32::from(user)) / 100) as u16
            };
            if lane.render(&mut sum, now, percent).is_err() {
                self.malformed += 1;
                *lane = Lane::new()?;
            }
        }
        Ok(sum.map(limit_mix_sample))
    }
}

fn limit_mix_sample(sample: i32) -> i16 {
    const FULL_SCALE: f32 = 32768.0;
    const KNEE: f32 = 0.85;
    const HEADROOM: f32 = 0.99 - KNEE;
    let normalized = sample as f32 / FULL_SCALE;
    let magnitude = normalized.abs();
    if magnitude <= KNEE {
        return sample as i16;
    }
    let limited = KNEE + HEADROOM * ((magnitude - KNEE) / HEADROOM).tanh();
    (limited.copysign(normalized) * FULL_SCALE).round() as i16
}

/// A receive-only signed-in audio connection. Switching drops decoder state for removed tracks.
pub struct Listener {
    _endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    pub mixer: Mixer,
    focus: Option<Focused>,
}

struct BoundRoute {
    watch: AudioWatch,
    subscription_revision: u64,
    _endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for BoundRoute {
    fn drop(&mut self) {
        self.reader.abort();
        self.connection.close(0u8.into(), b"audio deselected");
    }
}

struct Event {
    track: u8,
    subscription_revision: u64,
    packet: std::result::Result<Bytes, quinn::ConnectionError>,
}

struct Focused {
    login: std::sync::Arc<Login>,
    channel: i64,
    selection: AudioSelection,
    routes: HashMap<u8, BoundRoute>,
    events: tokio::sync::mpsc::Receiver<Event>,
    send: tokio::sync::mpsc::Sender<Event>,
    revision: u64,
}

/// New subscriptions are prepared before the old selection is changed. A client
/// can keep receiving and rendering audio while it awaits preparation.
pub struct FocusChange {
    listener: std::sync::Arc<Login>,
    revision: u64,
    desired: AudioSelection,
    added: Vec<(AudioWatch, quinn::Endpoint, quinn::Connection, Lane)>,
}
impl FocusChange {
    /// Validate the specific publications chosen in a client's room snapshot before playout.
    pub fn matches(&self, wanted: &[AudioWatch]) -> bool {
        self.desired.watches.len() == wanted.len()
            && self.desired.watches.iter().all(|w| wanted.contains(w))
    }
}
impl Listener {
    pub async fn open(login: &Login, channel: i64, tracks: &[u8]) -> Result<Self> {
        let mixer = Mixer::new(tracks)?;
        let (_endpoint, connection, _) =
            join(login, channel, json!({"kind":"watch","tracks":tracks})).await?;
        Ok(Self {
            _endpoint,
            connection,
            mixer,
            focus: None,
        })
    }
    pub async fn open_focused(
        login: &Login,
        channel: i64,
        microphones: &[u8],
        video: Option<u8>,
    ) -> Result<Self> {
        // This empty authorized Watch also carries revocation when the selected
        // share is silent or all of the selected audio sources have ended.
        let mut listener = Self::open(login, channel, &[]).await?;
        let (send, events) = tokio::sync::mpsc::channel(64);
        listener.focus = Some(Focused {
            login: std::sync::Arc::new(login.clone()),
            channel,
            selection: AudioSelection::default(),
            routes: HashMap::new(),
            events,
            send,
            revision: 0,
        });
        listener.select_focus(microphones, video).await?;
        Ok(listener)
    }

    pub fn prepare_focus(
        &self,
        microphones: &[u8],
        video: Option<u8>,
    ) -> impl Future<Output = Result<FocusChange>> + Send + use<> {
        let state = self
            .focus
            .as_ref()
            .map(|f| (f.login.clone(), f.channel, f.revision, f.selection.clone()));
        let microphones = microphones.to_vec();
        async move {
            let (login, channel, revision, previous) =
                state.ok_or_else(|| anyhow::anyhow!("listener uses raw track selection"))?;
            let catalog = PlaybackCatalog::fetch(&login, channel).await?;
            let desired = catalog.resolve_audio(&microphones, video, &previous)?;
            let mut added = Vec::new();
            for &watch in &desired.watches {
                if previous.watches.contains(&watch) {
                    continue;
                }
                let (ep, conn, _) =
                    join(&login, channel, json!({"kind":"listen","source":watch})).await?;
                added.push((watch, ep, conn, Lane::new()?));
            }
            Ok(FocusChange {
                listener: login,
                revision,
                desired,
                added,
            })
        }
    }

    pub fn apply_focus(&mut self, change: FocusChange) -> Result<()> {
        let state = self
            .focus
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("listener uses raw track selection"))?;
        ensure!(
            std::sync::Arc::ptr_eq(&change.listener, &state.login)
                && change.revision == state.revision,
            "focus change is stale"
        );
        ensure!(
            self.connection.close_reason().is_none()
                && change
                    .added
                    .iter()
                    .all(|(_, _, c, _)| c.close_reason().is_none()),
            "audio subscription ended before focus changed"
        );
        state
            .routes
            .retain(|_, r| change.desired.watches.contains(&r.watch));
        self.mixer
            .lanes
            .retain(|id, _| state.routes.contains_key(id));
        for (watch, ep, connection, lane) in change.added {
            let id = watch.audio().track;
            let subscription_revision = state.revision;
            let sender = state.send.clone();
            let conn = connection.clone();
            let reader = tokio::spawn(async move {
                loop {
                    let packet = conn.read_datagram().await;
                    let closed = packet.is_err();
                    if sender
                        .send(Event {
                            track: id,
                            subscription_revision,
                            packet,
                        })
                        .await
                        .is_err()
                        || closed
                    {
                        break;
                    }
                }
            });
            self.mixer.lanes.insert(id, lane);
            state.routes.insert(
                id,
                BoundRoute {
                    watch,
                    subscription_revision,
                    _endpoint: ep,
                    connection,
                    reader,
                },
            );
        }
        state.revision += 1;
        state.selection = change.desired;
        Ok(())
    }

    pub async fn select_focus(&mut self, microphones: &[u8], video: Option<u8>) -> Result<()> {
        let change = self.prepare_focus(microphones, video).await?;
        self.apply_focus(change)
    }

    pub async fn select(&mut self, tracks: &[u8]) -> Result<()> {
        ensure!(
            self.focus.is_none(),
            "use select_focus on a publication-aware listener"
        );
        crate::control::subscribe(&self.connection, tracks).await?;
        self.mixer.select(tracks)
    }
    pub async fn receive(&mut self) -> Result<()> {
        let result = self.receive_one().await;
        if let Err(error) = &result
            && (self.connection.close_reason().is_some()
                || matches!(error.downcast_ref::<quinn::ConnectionError>(),
                    Some(quinn::ConnectionError::ApplicationClosed(close)) if close.error_code == 4u8.into()))
        {
            // A bound audio lane can receive the host's channel-access close
            // before the control connection. Pending playout must stop in either order.
            self.mixer.lanes.clear();
            if let Some(state) = &mut self.focus {
                state.routes.clear();
                state.revision += 1;
            }
        }
        result
    }

    async fn receive_one(&mut self) -> Result<()> {
        if let Some(reason) = self.connection.close_reason() {
            return Err(reason.into());
        }
        let bytes = if let Some(f) = &mut self.focus {
            let event = tokio::select! {
                biased;
                reason = self.connection.closed() => return Err(reason.into()),
                event = f.events.recv() => event.expect("listener owns the event sender"),
            };
            let id = event.track;
            // Selection can leave and return to the same live publication
            // before the reader's previous packets or closure have been drained.
            if f.routes
                .get(&id)
                .is_none_or(|r| r.subscription_revision != event.subscription_revision)
            {
                return Ok(());
            }
            match event.packet {
                Ok(bytes) => bytes,
                Err(quinn::ConnectionError::ApplicationClosed(reason))
                    if reason.error_code == 0u8.into() && &reason.reason[..] == b"source ended" =>
                {
                    f.routes.remove(&id);
                    self.mixer.lanes.remove(&id);
                    return Ok(());
                }
                Err(err) => {
                    f.routes.remove(&id);
                    self.mixer.lanes.remove(&id);
                    return Err(err.into());
                }
            }
        } else {
            self.connection.read_datagram().await?
        };
        if self.mixer.packet(bytes, Instant::now()).is_err() {
            self.mixer.malformed += 1;
        }
        Ok(())
    }
}

/// The audio media role. Game audio names its root's track inside
/// `audio_source` and the root's generation beside it, on the role
/// (`video_generation`): the host's `audio_source` takes no other field.
fn audio_role(track: u8, audio_source: serde_json::Value, video: Option<Publication>) -> serde_json::Value {
    let mut role = json!({"kind":"audio","codec":"opus","track":track,"audio_source":audio_source});
    if let Some(parent) = video {
        role["video_generation"] = parent.generation.into();
    }
    role
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic stereo engine sweep, broadband hiss and short impacts. Use the
    // same input and identical isolated drops in each run, with no audio device.
    #[test]
    fn game_audio_loss_comparison() -> Result<()> {
        const COUNT: usize = 1000;
        const STRIDE: usize = FRAMES * 2;
        let mut seed = 43_u32;
        let mut input = Vec::with_capacity(COUNT * STRIDE);
        for i in 0..COUNT * FRAMES {
            let t = i as f64 / f64::from(RATE);
            let motor = (std::f64::consts::TAU * (140.0 + 29.0 * t) * t).sin();
            for pan in [1.0, 0.6] {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = f64::from(seed as i32) / f64::from(i32::MAX);
                let impact = 13500.0 * (-0.002 * (i % 13637) as f64).exp();
                input.push((10000.0 * motor * pan + noise * (1200.0 + impact)) as i16);
            }
        }
        let mut clean = [0.0; 2];
        for fec in [false, true] {
            let mut encoder = game_encoder()?;
            assert!(!encoder.get_inband_fec()?);
            assert_eq!(encoder.get_packet_loss_perc()?, 0);
            if fec {
                encoder.set_inband_fec(true)?;
                encoder.set_packet_loss_perc(3)?;
            }
            let delay = encoder.get_lookahead()? as usize;
            let packets = input.chunks_exact(STRIDE)
                .map(|pcm| encoder.encode_vec(pcm, 1275))
                .collect::<opus::Result<Vec<_>>>()?;
            let kbps = packets.iter().map(Vec::len).sum::<usize>() as f64 * 8.0 / 10000.0;
            for loss in [0, 2, 5] {
                let mut decoder = Decoder::new(RATE, Channels::Stereo)?;
                let mut out = vec![0; input.len()];
                let mut drops = 0;
                for (i, dst) in out.chunks_exact_mut(STRIDE).enumerate() {
                    let miss = (i * 37 + 50) % 100 < loss;
                    drops += usize::from(miss);
                    // As in Lane::render, keep the already buffered next packet
                    // for normal playback after trying its recovery data.
                    assert_eq!(decoder.decode(&packets[i + usize::from(miss)], dst, miss)?, FRAMES);
                }
                assert_eq!(drops, COUNT * loss / 100);
                let (mut signal, mut error) = (0.0, 0.0);
                for (&a, &b) in input.iter().zip(&out[2 * delay..]) {
                    signal += f64::from(a).powi(2);
                    error += (f64::from(a) - f64::from(b)).powi(2);
                }
                let snr = 10.0 * f64::log10(signal / error);
                eprintln!("fec={fec} loss={loss}% kbps={kbps:.2} lookahead={delay} samples snr={snr:.3} dB");
                if loss == 0 {
                    clean[usize::from(fec)] = snr;
                }
            }
        }
        // Allow small differences across Opus implementations. The selected
        // default must not give up clean quality to the recovery candidate.
        assert!(clean[0] + 0.5 >= clean[1], "remeasure game FEC before changing the default");
        Ok(())
    }

    #[test]
    fn pause_during_encoding_cancels_the_datagram_even_after_fast_resume() -> Result<()> {
        for resume in [false, true] {
            let gate = PauseGate::default();
            let epoch = gate.epoch();
            let mut submitted = 0;
            submit_audio_packet(Some((&gate, epoch)), || {
                gate.close();
                if resume {
                    assert!(gate.request(2, false));
                    assert!(gate.resume(2));
                }
                Ok(Bytes::from_static(b"encoded"))
            }, |_| { submitted += 1; Ok(()) })?;
            assert_eq!(submitted, 0);
            submit_audio_packet(Some((&gate, gate.epoch())), || Ok(Bytes::new()), |_| {
                submitted += 1;
                Ok(())
            })?;
            assert_eq!(submitted, i32::from(resume));
        }
        Ok(())
    }

    /// WP14 round 2 (blocker 9). The generation that pins game audio to a
    /// root is a field of the role, beside `audio_source`, which carries
    /// only the kind and the root's track.
    #[test]
    fn game_audio_names_the_generation_on_the_role() {
        let root = Publication { track: 21, generation: 7 };
        let role = audio_role(22, json!({"kind":"game","video_track":root.track}), Some(root));
        assert_eq!(role["video_generation"], 7);
        assert_eq!(role["audio_source"], json!({"kind":"game","video_track":21}));
        assert!(role["audio_source"].get("video_generation").is_none());
        let mic = audio_role(255, json!({"kind":"microphone"}), None);
        assert!(mic.get("video_generation").is_none());
    }
    #[test]
    fn mute_discards_partial_pcm_and_preserves_rtp_time() {
        let mut input = VoiceInput::default();
        let mut frames = vec![];
        for (value, n, mode) in [
            (10, 240, Transmit::Open),
            (20, 480, Transmit::Muted),
            (123, 480, Transmit::PushToTalk { pressed: true }),
        ] {
            input
                .process(&vec![value; n], mode, 1., false, |rtp, samples| {
                    frames.push((rtp, samples.to_vec()));
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(frames, vec![(720, vec![123; 480])]);
    }
    #[test]
    fn voice_and_game_levels_scale_only_their_own_decoded_samples() {
        let now = Instant::now();
        let play = |voice, game| {
            let mut mixer = Mixer::new(&[1, 2]).unwrap();
            for (&track, lane) in &mut mixer.lanes {
                lane.last = Some(now);
                lane.next = Some(0);
                lane.pcm.extend(std::iter::repeat_n(
                    if track == 1 { 6000 } else { 2000 },
                    FRAMES * 2,
                ));
            }
            mixer
                .render_with_volumes(now, Some(2), voice, game)
                .unwrap()
        };
        assert_eq!(play(0, 100), [2000; FRAMES * 2]);
        assert_eq!(play(50, 0), [3000; FRAMES * 2]);
        assert_eq!(play(25, 75), [3000; FRAMES * 2]);
    }
    #[test]
    fn per_track_voice_volumes_scale_mute_and_boost_independently() {
        let now = Instant::now();
        let mut mixer = Mixer::new(&[1, 2]).unwrap();
        for (&track, lane) in &mut mixer.lanes {
            lane.last = Some(now);
            lane.next = Some(0);
            lane.pcm.extend(std::iter::repeat_n(
                if track == 1 { 4000 } else { 1500 },
                FRAMES * 2,
            ));
        }
        let mut levels = HashMap::new();
        levels.insert(1, 0);
        levels.insert(2, 200);
        let out = mixer
            .render_with_track_volumes(now, None, 100, 100, &levels)
            .unwrap();
        assert_eq!(out, [3000; FRAMES * 2]);
    }
    #[test]
    fn capture_reframing_survives_partial_packets_and_initial_discontinuity() {
        let mut input = VoiceInput::default();
        let mut emitted = Vec::new();
        // Simulate a 44.1 kHz resampled mic delivering 448-sample buffers with an initial discontinuity flag.
        for i in 0..4 {
            let qpc = 1_000_000 + i * 93_333;
            input
                .process_capture(
                    Some(qpc),
                    &vec![(i as i16 + 1) * 100; 448],
                    Transmit::Open,
                    1.0,
                    i == 0,
                    |rtp, samples| {
                        emitted.push((rtp, samples.len()));
                        Ok(())
                    },
                )
                .unwrap();
        }
        assert_eq!(emitted, vec![(0, 480), (480, 480), (960, 480)]);
    }
    #[test]
    fn playback_reanchors_after_an_off_grid_capture_gap() -> Result<()> {
        let mut input = VoiceInput::default();
        let mut enc = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
        let mut lane = Lane::new()?;
        let now = Instant::now();
        let mut buffer = [0; 1000];
        let mut queue = |rtp: u64, pcm: &[i16]| {
            let size = enc.encode(pcm, &mut buffer)?;
            lane.packet(rtp as u32, Bytes::copy_from_slice(&buffer[..size]), now)
        };
        let tone =
            std::array::from_fn::<_, FRAMES, _>(|i| ((i as f32 * 0.12).sin() * 6000.) as i16);
        input.process_capture(
            Some(1_000_000),
            &tone,
            Transmit::Open,
            1.,
            false,
            &mut queue,
        )?;
        input.process_capture(
            Some(1_100_000),
            &tone[..35],
            Transmit::Open,
            1.,
            false,
            &mut queue,
        )?;
        input.process_capture(Some(1_327_292), &tone, Transmit::Open, 1., true, &mut queue)?;

        let resumed = 1572;
        assert!(lane.packets.contains_key(&resumed));
        let mut frame = [0; FRAMES * 2];
        let start = now + Duration::from_millis(20);
        for offset in 0..4 {
            frame.fill(0);
            lane.render(&mut frame, start + Duration::from_millis(offset * 10), 100)?;
        }
        assert!(lane.packets.is_empty(), "resumed packet must be decoded");
        assert_eq!(lane.next, Some(resumed + FRAMES as u32));
        assert_eq!(lane.pcm.len(), (resumed as usize - 3 * FRAMES) * 2);
        assert!(
            frame[(resumed as usize - 3 * FRAMES) * 2..]
                .iter()
                .any(|s| s.abs() > 256)
        );
        Ok(())
    }

    #[test]
    fn playback_uses_fec_from_the_next_buffered_packet() -> Result<()> {
        const PACKET_FRAMES: usize = FRAMES * 2;
        let mut enc = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
        enc.set_bitrate(Bitrate::Bits(32_000))?;
        enc.set_signal(opus::Signal::Voice)?;
        enc.set_max_bandwidth(opus::Bandwidth::Wideband)?;
        enc.set_inband_fec(true)?;
        enc.set_packet_loss_perc(20)?;
        let mut packets = Vec::new();
        for frame in 0..5 {
            let pcm: [i16; PACKET_FRAMES] = std::array::from_fn(|i| {
                let phase = (frame * PACKET_FRAMES + i) as f32 * 0.0236;
                ((phase.sin() + (phase * 2.0).sin() * 0.5) * 9000.0) as i16
            });
            let mut buffer = [0; 1000];
            let size = enc.encode(&pcm, &mut buffer)?;
            packets.push(Bytes::copy_from_slice(&buffer[..size]));
        }
        let recover = |fec| -> Result<_> {
            let mut decoder = Decoder::new(RATE, Channels::Stereo)?;
            let mut pcm = [0; PACKET_FRAMES * 2];
            for packet in &packets[..3] {
                decoder.decode(packet, &mut pcm, false)?;
            }
            let donor = if fec { &packets[4][..] } else { &[] };
            decoder.decode(donor, &mut pcm, fec)?;
            Ok(pcm.map(i32::from))
        };
        let expected = recover(true)?;
        assert!(
            expected != recover(false)?,
            "fixture must carry in-band FEC"
        );

        let now = Instant::now();
        let playout = now + Duration::from_millis(20);
        let mut lane = Lane::new()?;
        for index in [0, 1, 2, 4] {
            lane.packet((index * PACKET_FRAMES) as u32, packets[index].clone(), now)?;
        }
        for tick in 0..6 {
            lane.render(
                &mut [0; FRAMES * 2],
                playout + Duration::from_millis(tick * 10),
                100,
            )?;
        }
        let mut recovered = [0; FRAMES * 2];
        lane.render(&mut recovered, playout + Duration::from_millis(60), 100)?;
        assert!(recovered == expected[..FRAMES * 2], "expected decoded FEC");
        assert!(lane.packets.contains_key(&(4 * PACKET_FRAMES as u32)));
        Ok(())
    }

    #[test]
    fn final_mix_limits_boosted_voice_and_game_audio_smoothly() -> Result<()> {
        let now = Instant::now();
        let mix = |voice, game| -> Result<i16> {
            let mut mixer = Mixer::new(&[1, 2])?;
            for (track, sample) in [(1, voice), (2, game)] {
                let lane = mixer.lanes.get_mut(&track).unwrap();
                lane.last = Some(now);
                lane.next = Some(0);
                lane.pcm.extend(std::iter::repeat_n(sample, FRAMES * 2));
            }
            let out = mixer.render_with_track_volumes(
                now,
                Some(2),
                100,
                100,
                &HashMap::from([(1, 200)]),
            )?;
            Ok(out[0])
        };
        assert_eq!(mix(10_000, 7_000)?, 27_000);
        assert_eq!(mix(11_000, 5_850)?, 27_850);
        assert_eq!(mix(11_000, 5_860)?, 27_860);
        let moderate = mix(15_000, 5_000)?;
        let loud = mix(16_000, 6_000)?;
        assert!(30_000 < moderate && moderate < loud);
        assert!(f32::from(loud) <= 0.99 * 32768.);
        assert!(f32::from(mix(i16::MAX, i16::MAX)?) <= 0.99 * 32768.);
        assert_eq!(mix(-16_000, -6_000)?, -loud);
        Ok(())
    }

    #[test]
    fn unselected_audio_is_silent_and_reordering_handles_wrapped_rtp() {
        let mut enc = Encoder::new(RATE, Channels::Mono, Application::Voip).unwrap();
        let mut mix = Mixer::new(&[3]).unwrap();
        let now = Instant::now();
        let mut packets = vec![];
        for k in 0..4 {
            let samples = (0..FRAMES)
                .map(|s| (((s + k * FRAMES) as f32 * 0.12).sin() * 6000.) as i16)
                .collect::<Vec<_>>();
            let mut buf = [0; 1000];
            let n = enc.encode(&samples, &mut buf).unwrap();
            packets.push(
                media::encode_audio(
                    3,
                    (u32::MAX - 479).wrapping_add((k * 480) as u32),
                    &buf[..n],
                )
                .unwrap(),
            );
        }
        for i in [0, 2, 1, 3] {
            mix.packet(packets[i].clone(), now).unwrap();
        }
        for _ in 0..4 {
            let out = mix.render(now + Duration::from_millis(20)).unwrap();
            assert!(out.iter().any(|v| v.unsigned_abs() > 256));
        }
        mix.select(&[4]).unwrap();
        mix.packet(packets[0].clone(), now).unwrap();
        assert_eq!(mix.render(now).unwrap(), [0; 960]);
    }
    #[test]
    fn voice_dsp_gates_silence_passes_speech_and_tracks_speaking() {
        let mut input = VoiceInput::default();
        input.set_dsp(VoiceDspConfig {
            noise_suppression: true,
            noise_gate_db: -35,
        });
        let quiet = vec![40i16; FRAMES];
        let mut out_quiet = Vec::new();
        for _ in 0..20 {
            input
                .process(&quiet, Transmit::Open, 1.0, false, |_, s| {
                    out_quiet = s.to_vec();
                    Ok(())
                })
                .unwrap();
        }
        assert!(
            out_quiet.iter().all(|&s| s.unsigned_abs() < 10),
            "sub-threshold noise should be gated"
        );
        assert!(!input.is_speaking());

        let speech: Vec<i16> = (0..FRAMES)
            .map(|i| ((i as f32 * 0.08).sin() * 9000.0) as i16)
            .collect();
        let mut out_speech = Vec::new();
        for _ in 0..3 {
            input
                .process(&speech, Transmit::Open, 1.0, false, |_, s| {
                    out_speech = s.to_vec();
                    Ok(())
                })
                .unwrap();
        }
        assert!(out_speech.iter().any(|&s| s.unsigned_abs() > 4000));
        assert!(input.is_speaking());
    }
}
