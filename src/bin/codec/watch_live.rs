//! Check one or two synthetic share-live publishers through a normal member
//! connection. The source and viewer may live on separate machines.
#[cfg(feature = "opus-audio")]
#[path = "watch_live/call.rs"]
mod call;
#[cfg(feature = "opus-audio")]
#[path = "watch_live/conversion.rs"]
mod conversion;
#[cfg(feature = "opus-audio")]
#[path = "watch_live/game_audio.rs"]
mod game_audio;
#[path = "watch_live/hdr.rs"]
mod hdr;
#[cfg(feature = "opus-audio")]
#[path = "watch_live/mixed.rs"]
pub(crate) mod mixed;
#[path = "watch_live/offline.rs"]
mod offline;

use crate::{clocked::decode_marker, ivf::percentile_u64};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use noise_relay::client::publish::member_request;
use noise_relay::{
    av1::order::{Gate, Unit},
    client::{self, Login},
    control, frame, invite,
    native_video::decoder::{Device, HdrOutput, LumaReadback},
    rtc::media,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{path::Path, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::{Instant, interval, sleep_until, timeout},
};

#[derive(Deserialize)]
struct Format {
    width: u32,
    height: u32,
    fps: u32,
    color: String,
}

#[derive(Serialize)]
struct Observation {
    decoder_ready_after_watch_us: u64,
    track: u8,
    width: u32,
    height: u32,
    nominal_fps: u32,
    observed_ids: u32,
    repeated_content_outputs: u32,
    injected_decoder_stall_us: u64,
    invalid_ids: u32,
    first_source_id: Option<u32>,
    last_source_id: Option<u32>,
    watch_to_first_pixel_us: Option<u64>,
    watch_to_first_decoder_input_us: Option<u64>,
    max_pixel_gap_us: u64,
    max_pixel_gap_start_after_watch_us: u64,
    decoder_queue_to_pixel_p95_us: Option<u64>,
    receiver_overflow: u32,
    keyframe_requests: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_patches: Option<hdr::PatchReport>,
    #[cfg(feature = "opus-audio")]
    #[serde(skip)]
    color_frames: Vec<conversion::ColorFrame>,
    #[serde(flatten)]
    same_host: crate::local_clock::Stages,
}

impl Observation {
    fn observe_gap(&mut self, watch: Instant, from: Instant, until: Instant) {
        let gap = until.saturating_duration_since(from).as_micros() as u64;
        if gap > self.max_pixel_gap_us {
            self.max_pixel_gap_us = gap;
            self.max_pixel_gap_start_after_watch_us =
                from.saturating_duration_since(watch).as_micros() as u64;
        }
    }
}

type DecoderInput = (Unit, Instant);

pub(super) enum VideoOutput {
    Sdr,
    #[cfg(feature = "opus-audio")]
    Hdr(HdrOutput),
    #[cfg(all(feature = "opus-audio", feature = "windows-capture"))]
    HdrPresented(HdrOutput, noise_relay::native_video::decoder::SurfaceTap),
    #[cfg(feature = "windows-capture")]
    Presented(oneshot::Receiver<noise_relay::native_video::decoder::SurfaceTap>),
}

impl VideoOutput {
    fn hdr(&self) -> Option<HdrOutput> {
        match self {
            #[cfg(feature = "opus-audio")]
            Self::Hdr(mode) => Some(*mode),
            #[cfg(all(feature = "opus-audio", feature = "windows-capture"))]
            Self::HdrPresented(mode, _) => Some(*mode),
            _ => None,
        }
    }
}

#[derive(Serialize)]
struct Playback {
    #[serde(flatten)]
    pixels: Observation,
    connected_after_watch_us: u64,
    /// Negative when the pinned transport completed before track selection.
    connection_ready_relative_to_watch_us: i64,
    format_known_after_watch_us: u64,
    subscribed_after_watch_us: u64,
    received_media: ReceivedMedia,
    handshake_smoothed_rtt_us: u64,
    watch_smoothed_rtt: crate::route_timing::Distribution,
    quic_lost_packets: u64,
}

#[derive(Default, Serialize)]
struct ReceivedMedia {
    completed_units: u32,
    stream_resets: u32,
    first_completed_after_watch_us: Option<u64>,
    first_keyframe_bytes: Option<usize>,
    largest_unit_bytes: usize,
    compressed_bytes_per_second: Vec<u64>,
}

fn observe(
    track: u8,
    format: oneshot::Receiver<Format>,
    requested: Instant,
    end: Instant,
    output: VideoOutput,
    mut input: mpsc::Receiver<DecoderInput>,
) -> Result<Observation> {
    let mut clock = crate::local_clock::Observer::new(track)?;
    let device = Device::prepare()?;
    let format = format
        .blocking_recv()
        .context("watch cancelled before format arrived")?;
    let coded = (format.width, format.height);
    let hdr_mode = output.hdr();
    let mut decoder = match output {
        #[cfg(feature = "opus-audio")]
        VideoOutput::Hdr(mode) => device.open_hdr(coded, mode)?,
        #[cfg(all(feature = "opus-audio", feature = "windows-capture"))]
        VideoOutput::HdrPresented(mode, tile) => device.open_hdr_presented(coded, mode, tile)?,
        #[cfg(feature = "windows-capture")]
        VideoOutput::Presented(tile) => device.open_pending_presentation(coded, true, || {
            tile.blocking_recv()
                .context("presentation setup ended before tile handoff")
        })?,
        VideoOutput::Sdr => device.open(
            coded,
            LumaReadback {
                output: (640, 360),
                region: (512, 16),
            },
        )?,
    };
    let mut report = Observation {
        decoder_ready_after_watch_us: requested.elapsed().as_micros() as u64,
        track,
        width: format.width,
        height: format.height,
        nominal_fps: format.fps,
        observed_ids: 0,
        repeated_content_outputs: 0,
        injected_decoder_stall_us: 0,
        invalid_ids: 0,
        first_source_id: None,
        last_source_id: None,
        watch_to_first_pixel_us: None,
        watch_to_first_decoder_input_us: None,
        max_pixel_gap_us: 0,
        max_pixel_gap_start_after_watch_us: 0,
        decoder_queue_to_pixel_p95_us: None,
        receiver_overflow: 0,
        keyframe_requests: 0,
        color_patches: hdr_mode.map(|o| hdr::PatchReport::new(o, track)),
        #[cfg(feature = "opus-audio")]
        color_frames: Vec::new(),
        same_host: crate::local_clock::Stages::default(),
    };
    #[cfg(feature = "windows-capture")]
    let mut quality = crate::quality_samples::Ledger::open(track, "output")?;
    #[cfg(feature = "windows-capture")]
    if quality.is_some() {
        decoder.enable_quality_samples(format.fps)?;
    }
    let mut previous = requested;
    let variable = std::env::var_os("NOISE_PROBE_VARIABLE_CONTENT").is_some();
    let stall_ms = if variable && track == 21 {
        std::env::var("NOISE_PROBE_DECODER_STALL_MS")
            .ok()
            .map(|s| s.parse::<u32>())
            .transpose()?
            .unwrap_or(0)
    } else {
        0
    };
    ensure!(
        stall_ms <= 1000,
        "diagnostic decoder stall exceeds one second"
    );
    let mut decode_times = Vec::new();
    let scene = if track % 2 == 1 { 1 } else { 2 };
    while let Some((unit, queued)) = input.blocking_recv() {
        report
            .watch_to_first_decoder_input_us
            .get_or_insert(queued.duration_since(requested).as_micros() as u64);
        // Each synthetic source starts its 90 kHz RTP clock at tick zero.
        let source_id =
            ((u64::from(unit.rtp_time) * u64::from(format.fps) + 45_000) / 90_000) as u32;
        if let Some(clock) = clock.as_mut() {
            clock.input(source_id, queued)?;
        }
        if stall_ms > 0
            && report.injected_decoder_stall_us == 0
            && requested.elapsed() >= Duration::from_secs(2)
        {
            let before = Instant::now();
            std::thread::sleep(Duration::from_millis(u64::from(stall_ms)));
            report.injected_decoder_stall_us = before.elapsed().as_micros() as u64;
        }
        let pictures = decoder.decode(&unit.payload, unit.rtp_time.into())?;
        for picture in pictures {
            let now = Instant::now();
            if now > end {
                continue;
            }
            let marker = if let Some(patches) = report.color_patches.as_mut() {
                patches.observe(
                    picture
                        .hdr
                        .as_ref()
                        .context("missing decoded HDR patch samples")?,
                    unit.rtp_time,
                    unit.keyframe,
                )
            } else {
                decode_marker(&picture.luma)
            };
            let Some((observed_scene, content)) = marker else {
                report.invalid_ids += 1;
                continue;
            };
            let origin = if variable { content } else { source_id };
            if picture.timestamp != i64::from(unit.rtp_time)
                || observed_scene != scene
                || (!variable && content != source_id & 0xffff)
                || report
                    .last_source_id
                    .is_some_and(|last| origin < last || (!variable && origin == last))
            {
                report.invalid_ids += 1;
                continue;
            }
            #[cfg(feature = "windows-capture")]
            if let (Some(ledger), Some(samples)) = (&mut quality, picture.quality.as_deref()) {
                ledger.record(origin, samples)?;
            }
            report.first_source_id.get_or_insert(origin);
            #[cfg(feature = "opus-audio")]
            if let Some(samples) = &picture.hdr {
                report
                    .color_frames
                    .push(conversion::ColorFrame::new(source_id, samples));
            }
            if let Some(clock) = clock.as_mut() {
                clock.pixel(source_id, variable.then_some(origin), now)?;
            }
            if report.last_source_id == Some(origin) {
                report.repeated_content_outputs += 1;
            } else {
                report.observed_ids += 1;
            }
            report.last_source_id = Some(origin);
            report
                .watch_to_first_pixel_us
                .get_or_insert(now.duration_since(requested).as_micros() as u64);
            report.observe_gap(requested, previous, now);
            previous = now;
            decode_times.push(now.duration_since(queued).as_micros() as u64);
        }
    }
    ensure!(
        decoder.finish()?.is_empty(),
        "unexpected delayed output from low-delay share"
    );
    #[cfg(feature = "windows-capture")]
    if let Some(ledger) = quality {
        ledger.finish()?;
    }
    report.observe_gap(requested, previous, end);
    decode_times.sort_unstable();
    report.decoder_queue_to_pixel_p95_us = percentile_u64(&decode_times, 95);
    report.same_host = clock
        .map(|c| c.finish(requested, end, format.fps))
        .transpose()?
        .unwrap_or_default();
    Ok(report)
}

struct ViewerRoute<'a> {
    login: &'a Login,
    connected: Option<(quinn::Endpoint, quinn::Connection, Instant)>,
}

impl<'a> From<&'a Login> for ViewerRoute<'a> {
    fn from(login: &'a Login) -> Self {
        Self {
            login,
            connected: None,
        }
    }
}

impl ViewerRoute<'_> {
    async fn connect(&mut self) -> Result<()> {
        let (endpoint, conn) = client::connect_with(
            &self.login.address,
            invite::parse_pin(&self.login.pin)?,
            self.login.transport.with_env_override()?,
        )
        .await?;
        self.connected = Some((endpoint, conn, Instant::now()));
        Ok(())
    }
}

async fn watch(
    mut route: ViewerRoute<'_>,
    channel: i64,
    track: u8,
    seconds: u32,
    requested: Instant,
    output: VideoOutput,
    mut archive: Option<&mut offline::Archive>,
) -> Result<Playback> {
    let elapsed_us = || requested.elapsed().as_micros() as u64;
    let end = requested + Duration::from_secs(seconds.into());
    // Start driver loading while the native connection authenticates. Only
    // allocate surfaces and decode after the host confirms the source format.
    let (format_tx, format_rx) = oneshot::channel();
    let (tx, rx) = mpsc::channel(16);
    let is_hdr = output.hdr().is_some();
    let decoder =
        tokio::task::spawn_blocking(move || observe(track, format_rx, requested, end, output, rx));
    let login = route.login;
    if route
        .connected
        .as_ref()
        .is_none_or(|(_, conn, _)| conn.close_reason().is_some())
    {
        route.connect().await?;
    }
    let (endpoint, conn, ready) = route.connected.context("missing video connection")?;
    let connected_after_watch_us = ready.saturating_duration_since(requested).as_micros() as u64;
    let connection_ready_relative_to_watch_us = connected_after_watch_us as i64
        - requested.saturating_duration_since(ready).as_micros() as i64;
    let handshake_smoothed_rtt_us = conn.rtt().as_micros() as u64;
    let mut joined = member_request(
        &conn,
        &login.session,
        "media",
        json!({"channel":channel,"role":{"kind":"watch","tracks":[track]}}),
    )
    .await?;
    let subscribed_after_watch_us = elapsed_us();
    if joined.get("tracks").is_none() {
        // Older hosts only acknowledge the channel. Their media connection
        // is already subscribed, so query presence over a separate RPC session.
        let (rpc, presence) = client::connect_with(
            &login.address,
            invite::parse_pin(&login.pin)?,
            login.transport.with_env_override()?,
        )
        .await?;
        joined = member_request(
            &presence,
            &login.session,
            "presence",
            json!({"channel":channel}),
        )
        .await?;
        rpc.close(0u8.into(), b"format received");
    }
    let format_known_after_watch_us = elapsed_us();
    let offered = joined["tracks"]
        .as_array()
        .and_then(|list| list.iter().find(|p| p["track"] == track))
        .context("the requested video track is not live")?;
    ensure!(
        offered["codec"] == "av1" && offered["kind"] == "video",
        "watch-live requires a synthetic AV1 share"
    );
    let format: Format = serde_json::from_value(offered["format"].clone())?;
    ensure!(
        format.color == if is_hdr { "hdr" } else { "sdr" } && (1..=120).contains(&format.fps),
        "source color format or frame rate does not match the requested playback"
    );
    if let Some(archive) = archive.as_deref_mut() {
        archive.open(format.width, format.height);
    }
    if format_tx.send(format).is_err() {
        decoder.await.context("native decoder setup failed")??;
        anyhow::bail!("native decoder exited during setup");
    }
    let mut reads = JoinSet::new();
    let mut requests = JoinSet::new();
    let mut gate = Gate::default();
    let mut tick = interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_request = Instant::now() + Duration::from_millis(100);
    let mut next_rtt = requested + Duration::from_millis(250);
    let mut rtt_samples = Vec::new();
    let (mut losses, mut request_count) = (0, 0);
    let mut received_media = ReceivedMedia {
        compressed_bytes_per_second: vec![0; seconds as usize],
        ..Default::default()
    };
    loop {
        let now = Instant::now();
        if now >= next_rtt && now < end {
            rtt_samples.push(conn.rtt().as_micros() as u64);
            next_rtt = now + Duration::from_millis(250);
        }
        tokio::select! {
            () = sleep_until(end) => break,
            reason = conn.closed() => anyhow::bail!("watch ended: {reason}"),
            stream = conn.accept_uni(), if reads.len() < 16 => {
                let mut stream = stream?;
                reads.spawn(async move { stream.read_to_end(frame::MAX_FRAME).await.map(Bytes::from) });
            }
            Some(received) = reads.join_next() => {
                let data = match received? {
                    Ok(data) => data,
                    Err(quinn::ReadToEndError::Read(quinn::ReadError::Reset(_))) => {
                        received_media.stream_resets += 1;
                        continue;
                    }
                    Err(err) => return Err(err.into()),
                };
                let received = media::decode(data)?;
                ensure!(received.track == track && received.codec == media::Codec::Av1, "unexpected native video unit");
                let elapsed = requested.elapsed();
                received_media.first_completed_after_watch_us.get_or_insert(elapsed.as_micros() as u64);
                received_media.completed_units += 1;
                let size = received.payload.len();
                received_media.largest_unit_bytes = received_media.largest_unit_bytes.max(size);
                if received.keyframe { received_media.first_keyframe_bytes.get_or_insert(size); }
                if let Some(bytes) = received_media.compressed_bytes_per_second.get_mut(elapsed.as_secs() as usize) {
                    *bytes += size as u64;
                }
                let unit = noise_relay::client::playback::checked_av1_unit(received)?;
                for ready in gate.push(unit, Instant::now()) {
                    // Archive exactly what the live decoder accepted.
                    let copy = archive.is_some().then(|| (ready.rtp_time, ready.payload.clone()));
                    match tx.try_send((ready, Instant::now())) {
                        Ok(()) => {
                            if let (Some(archive), Some((rtp_time, payload))) = (archive.as_deref_mut(), copy) {
                                archive.submit(rtp_time, payload);
                            }
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => { losses += 1; gate.reset(); break; }
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
            }
            _ = tx.closed() => break,
            Some(request) = requests.join_next() => { request??; }
            _ = tick.tick() => {
                let now = Instant::now();
                gate.expire(now);
                if !gate.synced() && now >= next_request && requests.is_empty() {
                    let connection = conn.clone();
                    requests.spawn(async move { control::request_keyframe(&connection, track).await });
                    request_count += 1;
                    next_request = now + Duration::from_millis(100);
                }
            }
        }
    }
    drop(tx);
    reads.abort_all();
    requests.abort_all();
    endpoint.close(0u8.into(), b"observation complete");
    let mut report = timeout(Duration::from_secs(3), decoder)
        .await
        .context("native viewer did not drain")???;
    endpoint.wait_idle().await;
    report.receiver_overflow = losses;
    report.keyframe_requests = request_count;
    Ok(Playback {
        pixels: report,
        connected_after_watch_us,
        connection_ready_relative_to_watch_us,
        format_known_after_watch_us,
        subscribed_after_watch_us,
        received_media,
        handshake_smoothed_rtt_us,
        watch_smoothed_rtt: crate::route_timing::distribution(rtt_samples),
        quic_lost_packets: conn.stats().path.lost_packets,
    })
}

pub struct Options<'a> {
    pub verify_offline: bool,
    pub voice_peer: Option<&'a Path>,
    pub voice_tracks: Option<[u8; 2]>,
    pub game_sources: Option<[&'a Path; 2]>,
    pub external_game_audio: bool,
    pub present_tiles: bool,
    pub observe_tiles: bool,
    pub pair_window_ms: u32,
    pub pace_buffer_ms: u32,
}

pub async fn run(
    file: &Path,
    channel: i64,
    tracks: &[u8],
    seconds: u32,
    options: Options<'_>,
) -> Result<()> {
    let command_started = Instant::now();
    let _timer = crate::pipeline::TimerResolution::acquire()?;
    ensure!(
        (1..=120).contains(&seconds),
        "sample seconds must be in 1..=120"
    );
    ensure!(
        matches!(tracks, [_] | [_, _]) && tracks.first() != tracks.get(1),
        "select one or two distinct live video tracks"
    );
    let login = Login::load(file)?;
    ensure!(
        (options.pair_window_ms == 0 && options.pace_buffer_ms == 0) || options.present_tiles,
        "tile pacing and pairing require --present-tiles"
    );
    ensure!(
        !(options.external_game_audio && options.game_sources.is_some()),
        "select one game-audio source mode"
    );
    ensure!(
        !options.observe_tiles || options.present_tiles,
        "viewer window observation requires --present-tiles"
    );
    #[cfg(feature = "windows-capture")]
    let presentation_device = options
        .present_tiles
        .then(noise_relay::native_video::decoder::PresentationDevice::prepare)
        .transpose()?;
    // Prepare the private archive before opening media connections.
    let mut offline = if options.verify_offline {
        Some(offline::Session::prepare(tracks)?)
    } else {
        None
    };
    #[cfg(feature = "windows-capture")]
    let (window, output_a, output_b, window_ready) = {
        use noise_relay::native_video::decoder::{PresentationConfig, PresentationSink, Slot};
        let config = if options.present_tiles {
            let a = tracks[0];
            let b = tracks.get(1).copied().unwrap_or(a ^ 1);
            Some(PresentationConfig {
                tile_size: (1920, 1080),
                color: Default::default(),
                tracks: [a, b],
                expected_scenes: [2 - a % 2, 2 - b % 2],
                vsync: false,
                pair_window_ms: options.pair_window_ms,
                pace_buffer_ms: options.pace_buffer_ms,
            })
        } else {
            None
        };
        let observe = options.observe_tiles;
        let (left_tx, left_rx) = oneshot::channel();
        let (right_tx, right_rx) = oneshot::channel();
        let (ready_tx, ready_rx) = oneshot::channel();
        let two_tracks = tracks.len() == 2;
        let window = tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let mut sink = config
                .zip(presentation_device)
                .map(|(config, device)| PresentationSink::open_prepared(config, device))
                .transpose()?;
            let sink_ready = Instant::now();
            let _ = ready_tx.send(());
            let observer = if observe {
                Some(noise_relay::window_capture::SinkObserver::start(
                    sink.as_ref().context("viewer window required")?,
                )?)
            } else {
                None
            };
            let observer_ready = Instant::now();
            if let Some(sink) = &mut sink {
                let _ = left_tx.send(sink.take_tap(Slot::Left)?);
                if two_tracks {
                    let _ = right_tx.send(sink.take_tap(Slot::Right)?);
                }
            }
            Ok::<_, anyhow::Error>((sink, observer, start, sink_ready, observer_ready))
        });
        let output_a = if options.present_tiles {
            VideoOutput::Presented(left_rx)
        } else {
            VideoOutput::Sdr
        };
        let output_b = if options.present_tiles && two_tracks {
            VideoOutput::Presented(right_rx)
        } else {
            VideoOutput::Sdr
        };
        (window, output_a, output_b, ready_rx)
    };
    #[cfg(feature = "opus-audio")]
    let prepare_call = async {
        let begin = Instant::now();
        let call = if let Some(peer) = options.voice_peer {
            let pair = options.voice_tracks.unwrap_or(crate::opus_voice::TRACKS);
            ensure!(
                pair[0] != pair[1],
                "voice directions require distinct tracks"
            );
            ensure!(
                tracks.iter().all(|t| !pair.contains(t)),
                "video and diagnostic voice tracks must differ"
            );
            ensure!(
                !(options.game_sources.is_some() || options.external_game_audio)
                    || pair.iter().all(|t| !game_audio::TRACKS.contains(t)),
                "game audio and voice tracks must differ"
            );
            Some(call::Call::open(&login, &Login::load(peer)?, channel, pair).await?)
        } else {
            None
        };
        Ok::<_, anyhow::Error>((call, begin.elapsed().as_micros() as u64))
    };
    #[cfg(feature = "windows-capture")]
    let serial_setup = std::env::var_os("NOISE_PROBE_SERIAL_SETUP").is_some();
    let (mut route_a, mut route_b) = (ViewerRoute::from(&login), ViewerRoute::from(&login));
    let connections = async {
        if options.present_tiles {
            if tracks.len() == 2 {
                tokio::try_join!(route_a.connect(), route_b.connect())?;
            } else {
                route_a.connect().await?;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    #[cfg(feature = "opus-audio")]
    let media_setup = async {
        let ((), voice) = tokio::try_join!(connections, prepare_call)?;
        Ok::<_, anyhow::Error>(voice)
    };
    #[cfg(not(feature = "opus-audio"))]
    let media_setup = connections;
    #[cfg(feature = "windows-capture")]
    let (ready, media) = if serial_setup {
        (window_ready.await, media_setup.await)
    } else {
        tokio::join!(window_ready, media_setup)
    };
    #[cfg(feature = "windows-capture")]
    if ready.is_err() {
        #[cfg(feature = "opus-audio")]
        if let Ok((Some(call), _)) = &media {
            call.close_gracefully().await;
        }
        window.await??;
        anyhow::bail!("presentation worker exited before the window was ready");
    }
    #[cfg(not(feature = "windows-capture"))]
    let media = media_setup.await;
    #[cfg(feature = "opus-audio")]
    let (call, voice_setup_us) = media?;
    #[cfg(not(feature = "opus-audio"))]
    media?;
    #[cfg(not(feature = "windows-capture"))]
    let (output_a, output_b) = {
        ensure!(
            !options.present_tiles,
            "--present-tiles requires windows-capture"
        );
        (VideoOutput::Sdr, VideoOutput::Sdr)
    };
    #[cfg(not(feature = "opus-audio"))]
    ensure!(
        options.voice_peer.is_none()
            && options.voice_tracks.is_none()
            && options.game_sources.is_none()
            && !options.external_game_audio,
        "--voice-peer and --game-sources require the opus-audio probe feature"
    );
    #[cfg(feature = "opus-audio")]
    let game = if options.game_sources.is_some() || options.external_game_audio {
        let open = async {
            ensure!(
                tracks.iter().all(|t| !game_audio::TRACKS.contains(t)),
                "game audio tracks must differ from video"
            );
            let tracks: [u8; 2] = tracks
                .try_into()
                .context("game audio requires two video sources")?;
            let game = if let Some([a, b]) = options.game_sources {
                game_audio::Session::open(
                    &Login::load(a)?,
                    &Login::load(b)?,
                    &login,
                    channel,
                    tracks,
                )
                .await?
            } else {
                game_audio::Session::open_external(&login, channel, tracks).await?
            };
            if let Err(err) = game.verify_video_sources(tracks) {
                game.close_gracefully().await;
                return Err(err);
            }
            Ok(game)
        }
        .await;
        if open.is_err()
            && let Some(call) = &call
        {
            call.close_gracefully().await;
        }
        Some(open?)
    } else {
        None
    };
    let (slot_a, slot_b) = {
        let mut slots = offline.iter_mut().flat_map(|o| o.archives.iter_mut());
        (slots.next(), slots.next())
    };
    let requested = Instant::now();
    #[cfg(feature = "windows-capture")]
    let resources = if let Ok(senders) = std::env::var("NOISE_PROBE_RESOURCE_SOURCE_PIDS") {
        let mut ids = vec![std::process::id()];
        for sender in senders.split(',') {
            ids.push(
                sender
                    .parse()
                    .context("invalid source PID for resource trace")?,
            );
        }
        Some(tokio::task::spawn_blocking(move || {
            crate::windows_load::sample(
                requested.into_std(),
                requested.into_std() + Duration::from_secs(u64::from(seconds)),
                &ids,
            )
        }))
    } else {
        None
    };
    let watch_video = async {
        match tracks {
            [a] => watch(route_a, channel, *a, seconds, requested, output_a, slot_a)
                .await
                .map(|one| vec![one]),
            [a, b] => tokio::try_join!(
                watch(route_a, channel, *a, seconds, requested, output_a, slot_a),
                watch(route_b, channel, *b, seconds, requested, output_b, slot_b)
            )
            .map(|(one, two)| vec![one, two]),
            _ => unreachable!("track selection was validated"),
        }
    };
    let watch_voice = async {
        #[cfg(feature = "opus-audio")]
        if let Some(call) = &call {
            let measured = if game.is_some() {
                call.measure_with_switch_tail(requested, seconds).await?
            } else {
                call.measure(requested, seconds).await?
            };
            return Ok(Some(json!(measured)));
        }
        Ok::<Option<serde_json::Value>, anyhow::Error>(None)
    };
    let watch_game = async {
        #[cfg(feature = "opus-audio")]
        if let Some(game) = &game {
            return Ok(Some(
                game.measure_with_switch_tail(requested, seconds).await?,
            ));
        }
        #[cfg(feature = "opus-audio")]
        {
            Ok::<Option<game_audio::Report>, anyhow::Error>(None)
        }
        #[cfg(not(feature = "opus-audio"))]
        Ok::<Option<serde_json::Value>, anyhow::Error>(None)
    };
    let watched = tokio::try_join!(watch_video, watch_voice, watch_game);
    #[cfg(feature = "opus-audio")]
    if let Some(game) = &game {
        game.close_gracefully().await;
    }
    #[cfg(feature = "opus-audio")]
    if let Some(call) = &call {
        call.close_gracefully().await;
    }
    #[cfg(feature = "opus-audio")]
    let voice_members = call.map(|call| call.members);
    #[cfg(feature = "windows-capture")]
    let (sink, observer, graphics_start, sink_ready, observer_ready) = window.await??;
    #[cfg(feature = "windows-capture")]
    let observation = observer.map(|observer| {
        observer.finish_for_window(
            requested.into_std(),
            (requested + Duration::from_secs(u64::from(seconds))).into_std(),
        )
    });
    #[cfg(feature = "windows-capture")]
    let startup_phases = sink.as_ref().map(|s| s.startup);
    #[cfg(feature = "windows-capture")]
    let presentation = sink.map(|sink| sink.finish());
    let verification = match offline.take() {
        Some(session) => session.finish(watched.is_ok()).await,
        None => None,
    };
    let (reports, voice, game_report) = watched?;
    let mut output = json!({"scope":"authenticated native AV1 playback; pixel readback on viewer clock","sample_seconds":seconds,"tracks":reports});
    let setup_us = requested.duration_since(command_started).as_micros() as u64;
    output["command_startup"] = json!({
        "command_to_watch_us": setup_us,
        "command_to_first_decoded_us": reports.iter().map(|p| p.pixels.watch_to_first_pixel_us.map(|t| setup_us+t)).collect::<Vec<_>>(),
    });
    #[cfg(feature = "opus-audio")]
    {
        output["command_startup"]["voice_setup_us"] = voice_setup_us.into();
    }
    #[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
    {
        output["command_startup"]["serial_setup"] = serial_setup.into();
    }
    if let Some(game) = game_report {
        #[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
        if std::env::var_os("NOISE_PROBE_WINDOW_TIMING").is_some() {
            let anchors = game
                .a
                .anchors_100ms
                .iter()
                .map(|a| crate::local_clock::AudioAnchor {
                    input_after_watch_us: a.input_after_start_us as i64,
                    pcm_after_watch_us: a.pcm_after_start_us.map(|v| v as i64),
                })
                .collect::<Vec<_>>();
            crate::local_clock::write_game_clock(
                tracks[0],
                reports[0].pixels.nominal_fps,
                &anchors,
            )?;
        }
        output["game_audio"] = json!(game);
    }
    #[cfg(feature = "windows-capture")]
    if let Some(presentation) = presentation {
        let report = presentation?;
        for (slot, video) in report.slots.iter().zip(&reports) {
            crate::local_clock::write_presentation(
                slot.track,
                &slot.events,
                video.pixels.nominal_fps,
                std::env::var_os("NOISE_PROBE_VARIABLE_CONTENT").is_some(),
            )?;
        }
        output["dxgi_presentation"] = json!(report);
        output["presentation_setup_before_watch_us"] = json!(
            sink_ready
                .min(requested)
                .saturating_duration_since(graphics_start)
                .as_micros() as u64
        );
        output["command_startup"]["presentation_ready_us"] =
            json!(sink_ready.duration_since(command_started).as_micros() as u64);
        output["command_startup"]["presentation_phases"] = json!(startup_phases);
    }
    #[cfg(feature = "windows-capture")]
    if let Some(observation) = observation {
        let readback = observation?;
        for (slot, events) in readback
            .report
            .slots
            .iter()
            .zip(&readback.slots)
            .take(tracks.len())
        {
            crate::local_clock::write_composed(slot.track, events)?;
        }
        output["command_startup"]["command_to_first_viewer_readback_us"] = json!(
            readback
                .report
                .slots
                .iter()
                .take(tracks.len())
                .map(|s| s.first_capture_after_watch_us.map(|t| setup_us + t))
                .collect::<Vec<_>>()
        );
        output["viewer_window_capture"] = json!(readback.report);
        output["viewer_observer_setup_before_watch_us"] = json!(
            observer_ready
                .min(requested)
                .saturating_duration_since(sink_ready)
                .as_micros() as u64
        );
        output["command_startup"]["observer_ready_us"] =
            json!(observer_ready.duration_since(command_started).as_micros() as u64);
    }
    #[cfg(feature = "windows-capture")]
    if let Some(resources) = resources {
        output["resources"] = resources.await??;
    }
    if let Some(voice) = voice {
        output["opus_voice"] = voice;
        #[cfg(feature = "opus-audio")]
        if let Some(members) = voice_members {
            output["voice_member_ids"] = json!(members);
        }
    }
    if let Some(verification) = &verification {
        output["offline_verification"] = serde_json::to_value(verification)?;
    }
    println!("{}", serde_json::to_string_pretty(&output)?);
    ensure!(
        reports
            .iter()
            .all(|r| r.pixels.observed_ids >= 2 && r.pixels.invalid_ids == 0),
        "native playback did not verify advancing frame IDs"
    );
    if let Some(verification) = &verification {
        ensure!(
            verification.ok,
            "offline AV1 integrity check failed: {}",
            verification.failure_codes()
        );
    }
    Ok(())
}
