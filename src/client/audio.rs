//! The same Opus datagrams are used by native senders and the WebRTC gateway.
use crate::{
    client::playback::{AudioSelection, AudioWatch, PlaybackCatalog, Publication},
    client::{self, Login},
    invite,
    rtc::media,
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
#[derive(Clone, Copy)]
pub enum Source {
    Microphone,
    Game { video_track: u8 },
}
pub struct Publisher {
    _endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    encoder: Encoder,
    track: u8,
    channels: usize,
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
        let (channels, format, app, bitrate, tag) = match video {
            Some(parent) => {
                ensure!(track != parent.track, "game audio needs a separate track");
                (
                    2,
                    Channels::Stereo,
                    Application::Audio,
                    160_000,
                    json!({"kind":"game","video_track":parent.track}),
                )
            }
            None => (
                1,
                Channels::Mono,
                Application::Voip,
                64_000,
                json!({"kind":"microphone"}),
            ),
        };
        let mut encoder = Encoder::new(RATE, format, app)?;
        encoder.set_bitrate(Bitrate::Bits(bitrate))?;
        let mut role = json!({"kind":"audio","codec":"opus","track":track,"audio_source":tag});
        if let Some(parent) = video {
            role["video_generation"] = parent.generation.into();
        }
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
        ensure!(
            pcm.len() == self.channels * FRAMES,
            "expected 10 ms of PCM per channel"
        );
        let mut packet = [0u8; media::MAX_AUDIO_PAYLOAD];
        let n = self.encoder.encode(pcm, &mut packet)?;
        self.connection.send_datagram(media::encode_audio(
            self.track,
            first_sample as u32,
            &packet[..n],
        )?)?;
        Ok(())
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
/// Reframe arbitrary WASAPI packet sizes. Muting drops the incomplete packet and preserves the source clock.
#[derive(Default)]
pub struct VoiceInput {
    pcm: Vec<i16>,
    next: u64,
}
impl VoiceInput {
    pub fn process_at(
        &mut self,
        first_frame: u64,
        input: &[i16],
        transmit: Transmit,
        gain: f32,
        discontinuity: bool,
        send: impl FnMut(u64, &[i16]) -> Result<()>,
    ) -> Result<()> {
        let gap = discontinuity || first_frame != self.next;
        self.next = first_frame;
        self.process(input, transmit, gain, gap, send)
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
            self.next += input.len() as u64;
            return Ok(());
        }
        for &sample in input {
            self.pcm.push((f32::from(sample) * gain).round() as i16);
            self.next += 1;
            if self.pcm.len() == FRAMES {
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
        })
    }
    fn packet(&mut self, rtp: u32, bytes: Bytes, now: Instant) -> Result<()> {
        let samples = self.decoder.get_nb_samples(&bytes)?;
        ensure!(
            samples > 0 && samples <= 5760,
            "invalid Opus packet duration"
        );
        let distance = self.next.map(|n| rtp.wrapping_sub(n) as i32).unwrap_or(0);
        let restart = self
            .last
            .is_none_or(|t| now.duration_since(t) > Duration::from_millis(250))
            || distance > 9600;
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
    fn render(&mut self, sum: &mut [i32; FRAMES * 2], now: Instant, percent: u8) -> Result<()> {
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
        let mut work = [0i16; 5760 * 2];
        while self.pcm.len() < sum.len() {
            let count = if let Some(packet) = self.packets.remove(&next) {
                self.decoder.decode(&packet, &mut work, false)?
            } else {
                // Opus packet lengths and PLC requests are multiples of 2.5 ms.
                self.decoder.decode(&[], &mut work[..240], false)?
            };
            ensure!(count > 0, "empty decoded audio");
            self.pcm.extend(&work[..count * 2]);
            next = next.wrapping_add(count as u32);
        }
        self.next = Some(next);
        self.packets.retain(|t, _| t.wrapping_sub(next) as i32 >= 0);
        for out in sum {
            *out += i32::from(self.pcm.pop_front().unwrap_or(0)) * i32::from(percent) / 100;
        }
        Ok(())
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
        let mut sum = [0; FRAMES * 2];
        for (&track, lane) in &mut self.lanes {
            let percent = if Some(track) == game_track {
                game
            } else {
                voice
            };
            if lane.render(&mut sum, now, percent.min(100)).is_err() {
                self.malformed += 1;
                *lane = Lane::new()?;
            }
        }
        Ok(sum.map(|s| s.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16))
    }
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
