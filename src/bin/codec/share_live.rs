//! An authenticated native publisher using synthetic input and the host's
//! real keyframe requests and bitrate allocation.
#[path = "share_live/hdr_scene.rs"]
pub(crate) mod hdr_scene;
#[cfg(feature = "windows-capture")]
#[path = "share_live/window.rs"]
mod window;

#[cfg(test)]
#[path = "share_live/replay.rs"]
mod replay;

use noise_relay::client::uplink;

use crate::native_scene::NativeScene;
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use noise_relay::native_video::encoder::EncodedRate;
use noise_relay::{
    client::{
        Login,
        publish::{Av1Publisher, VideoColor, VideoFormat},
    },
    control, frame,
    native_video::encoder::{Encoder, EncoderConfig},
    rtc::media,
};
use serde_json::json;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Sdr,
    HdrPq,
    #[cfg(feature = "windows-capture")]
    Window,
}

impl Mode {
    fn format(self, config: EncoderConfig) -> Result<VideoFormat> {
        let color = match self {
            Self::Sdr => VideoColor::Sdr,
            #[cfg(feature = "windows-capture")]
            Self::Window => VideoColor::Sdr,
            Self::HdrPq => VideoColor::Hdr,
        };
        Ok(VideoFormat {
            width: config.width.try_into()?,
            height: config.height.try_into()?,
            fps: config.fps.try_into()?,
            color,
        })
    }
}

enum Scene {
    Sdr(Box<NativeScene>),
    Hdr(Box<hdr_scene::HdrScene>),
}

impl Scene {
    fn render(&mut self, seq: u32) -> &[u8] {
        match self {
            Self::Sdr(scene) => scene.render(seq),
            Self::Hdr(scene) => scene.render(seq),
        }
    }
    fn exchange_surface(&mut self, spare: Vec<u8>) -> Vec<u8> {
        match self {
            Self::Sdr(scene) => scene.exchange_surface(spare),
            Self::Hdr(scene) => scene.exchange_surface(spare),
        }
    }
}

fn scene_id_for_track(track: u8) -> u8 {
    if track % 2 == 1 { 1 } else { 2 }
}

struct Picture {
    packet: Bytes,
    deadline: Instant,
}

struct VideoControl {
    upload: Option<uplink::Uplink>,
    viewer_ceiling: Option<u32>,
    rate: u32,
    keyframe: bool,
}

impl VideoControl {
    fn offered(&self) -> u32 {
        self.rate.min(self.viewer_ceiling.unwrap_or(u32::MAX))
    }

    fn effective(&self) -> u32 {
        self.upload
            .as_ref()
            .map_or(self.rate, |path| path.effective(self.rate))
            .min(self.viewer_ceiling.unwrap_or(u32::MAX))
    }
}

pub async fn run(
    file: &Path,
    channel: i64,
    track: u8,
    config: EncoderConfig,
    seconds: u32,
    auto_upload: bool,
) -> Result<()> {
    run_with(
        file,
        channel,
        track,
        config,
        seconds,
        auto_upload,
        Mode::Sdr,
    )
    .await
}

pub async fn run_hdr(
    file: &Path,
    channel: i64,
    track: u8,
    mut config: EncoderConfig,
    seconds: u32,
    auto_upload: bool,
) -> Result<()> {
    // On-demand IDRs still service loss and new viewers. Repeated short-GOP
    // intra refresh consumes the precision budget for stationary HDR details.
    config = config.with_live_hdr_gop()?;
    run_with(
        file,
        channel,
        track,
        config,
        seconds,
        auto_upload,
        Mode::HdrPq,
    )
    .await
}

#[cfg(feature = "windows-capture")]
pub async fn run_window(
    file: &Path,
    channel: i64,
    track: u8,
    config: EncoderConfig,
    seconds: u32,
    auto_upload: bool,
) -> Result<()> {
    run_with(
        file,
        channel,
        track,
        config,
        seconds,
        auto_upload,
        Mode::Window,
    )
    .await
}

async fn run_with(
    file: &Path,
    channel: i64,
    track: u8,
    config: EncoderConfig,
    seconds: u32,
    auto_upload: bool,
    mode: Mode,
) -> Result<()> {
    let _timer = crate::pipeline::TimerResolution::acquire()?;
    ensure!(
        (1..=120).contains(&config.fps) && (1..=3600).contains(&seconds),
        "invalid live share duration or frame rate"
    );
    ensure!(
        (1..=1_000_000).contains(&config.kbps),
        "invalid requested video rate"
    );
    if mode == Mode::HdrPq {
        hdr_scene::validate_dimensions(config.width as usize, config.height as usize)?;
    }
    let setup = Instant::now();
    let target = Arc::new(Mutex::new(VideoControl {
        upload: auto_upload.then(uplink::Uplink::default),
        viewer_ceiling: None,
        rate: 0,
        keyframe: true,
    }));
    let (tx, mut rx) = mpsc::channel(1);
    let (ready, initialized) = oneshot::channel();
    let source_target = target.clone();
    let worker = tokio::task::spawn_blocking(move || {
        produce(track, config, seconds, mode, source_target, tx, ready)
    });
    if initialized.await.is_err() {
        worker.await??;
        anyhow::bail!("source exited before initialization");
    }
    let encoder_and_scene_setup_us = setup.elapsed().as_micros() as u64;
    // Presence means a viewer can request the first frame immediately.
    let login = Login::load(file)?;
    #[cfg(all(test, feature = "windows-capture", feature = "opus-audio"))]
    let game_track = replay::game_track(&login, track)?;
    #[cfg(not(all(test, feature = "windows-capture", feature = "opus-audio")))]
    let game_track = None;
    #[cfg(test)]
    let codec = replay::codec()?.media();
    #[cfg(not(test))]
    let codec = media::Codec::Av1;
    let publisher = Av1Publisher::join_video(
        &login,
        channel,
        track,
        mode.format(config)?,
        auto_upload,
        game_track,
        codec,
    )
    .await?;
    let mut controls: JoinSet<Result<()>> = JoinSet::new();
    #[cfg(all(test, feature = "windows-capture", feature = "opus-audio"))]
    if let Some(lane) = game_track {
        let sound = noise_relay::client::audio::Publisher::open_game(
            &login,
            channel,
            lane,
            publisher
                .publication()
                .context("missing parent publication")?,
        )
        .await?;
        controls.spawn_blocking(move || replay::tones(sound, track, seconds));
    }
    let Av1Publisher {
        endpoint,
        connection: conn,
        #[cfg(feature = "windows-capture")]
        viewer_feedback,
        #[cfg(feature = "windows-capture")]
        adaptive_viewer_feedback,
        ..
    } = publisher;
    let before_target = Instant::now();
    let granted = control::video_target(&conn, config.kbps).await?;
    let initial_target_round_trip_us = before_target.elapsed().as_micros() as u64;
    target.lock().unwrap().rate = granted;
    // Match the native Auto publisher's advisory viewer cap on generated
    // windows. Never feed an adapted ceiling back into the host allocator.
    #[cfg(feature = "windows-capture")]
    if auto_upload && viewer_feedback {
        let hints = target.clone();
        let link = conn.clone();
        controls.spawn(async move {
            let mut filter = noise_relay::window_capture::share::Downstream::default();
            let mut ticks = tokio::time::interval(noise_relay::window_capture::share::Downstream::POLL);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                let started = tokio::time::Instant::now();
                let result = if adaptive_viewer_feedback {
                    control::adaptive_viewer_hint(&link).await
                } else {
                    control::viewer_hint(&link).await
                };
                let Ok(hint) = result else { continue };
                let mut state = hints.lock().unwrap();
                ticks.reset_after(filter.poll_delay(hint, state.rate, started.elapsed()));
                state.viewer_ceiling = filter.sample_for_grant(hint, state.rate);
                eprintln!("viewer_feedback={}", json!({
                    "track": track, "elapsed_ms": setup.elapsed().as_millis(),
                    "at_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis(),
                    "grant": state.rate, "hint": hint, "ceiling": state.viewer_ceiling,
                    "effective": state.effective(), "offered": state.offered(),
                    "uplink": state.upload.as_ref().map(|u| u.effective(state.rate)),
                    "adjustment": state.upload.as_ref().and_then(|u| u.latest_adjustment())
                }));
            }
        });
    }
    let key_conn = conn.clone();
    let key_rate = target.clone();
    controls.spawn(async move {
        loop {
            let applied = key_rate.lock().unwrap().rate;
            let (keyframe, rate) =
                control::next_video_update(&key_conn, config.kbps, applied).await?;
            let mut current = key_rate.lock().unwrap();
            current.rate = rate;
            current.keyframe |= keyframe;
        }
    });
    let (rate, rate_conn) = (target.clone(), conn.clone());
    // Time a periodic control request on the media connection without
    // injecting calibration traffic.
    let target_timings = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let timings = target_timings.clone();
    let trace_manual = !auto_upload && std::env::var_os("NOISE_TEST_TRACE_GRANTS").is_some();
    controls.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let previous = rate.lock().unwrap().rate;
            let begin = Instant::now();
            let granted = control::video_target(&rate_conn, config.kbps).await?;
            let rtt = begin.elapsed().as_micros() as u64;
            if trace_manual {
                eprintln!(
                    "viewer_feedback={}",
                    json!({
                        "track": track, "elapsed_ms": setup.elapsed().as_millis(),
                        "grant": granted, "effective": rate.lock().unwrap().effective()
                    })
                );
            }
            if previous == granted {
                let mut samples = timings.lock().unwrap();
                if granted == 0 {
                    samples.0.push(rtt);
                } else {
                    samples.1.push(rtt);
                }
            }
        }
    });
    let mut sends = JoinSet::new();
    let mut dropped = 0;
    let mut first_submission = None;
    let mut last_submission = None;
    let mut unit_count = 0u64;
    let mut unit_bytes = 0u64;
    let mut keyframes = 0u32;
    let mut largest_keyframe = 0usize;
    let mut first_keyframe_bytes = None;
    let mut queue_full = 0u32;
    let sending: Result<()> = async {
        loop {
            tokio::select! {
                reason = conn.closed() => anyhow::bail!("media session ended: {reason}"),
                Some(control) = controls.join_next() => { control??; anyhow::bail!("media control closed"); }
                Some(sent) = sends.join_next() => { if !matches!(sent, Ok(Ok(()))) { dropped += 1; } }
                picture = rx.recv() => {
                    let Some(Picture {packet, deadline}) = picture else { break; };
                    let now = Instant::now();
                    first_submission.get_or_insert(now);
                    last_submission = Some(now);
                    unit_count += 1;
                    unit_bytes += packet.len() as u64;
                    if packet[2] & media::FLAG_KEYFRAME != 0 {
                        keyframes += 1;
                        largest_keyframe = largest_keyframe.max(packet.len());
                        first_keyframe_bytes.get_or_insert(packet.len());
                    }
                    while let Some(sent) = sends.try_join_next() {
                        if !matches!(sent, Ok(Ok(()))) { dropped += 1; }
                    }
                    if sends.len() >= 16 {
                        dropped += 1;
                        queue_full += 1;
                        if auto_upload {
                            let mut control = target.lock().unwrap();
                            let rate = control.offered();
                            if let Some(upload) = &mut control.upload {
                                upload.confirmed(rate, now, now, 0, None);
                            }
                        }
                        continue;
                    }
                    let publisher = conn.clone();
                    let feedback = auto_upload.then(|| {
                        let mut control = target.lock().unwrap();
                        let rate = control.offered();
                        if let Some(upload) = &mut control.upload && now < deadline {
                            upload.submitting_frame(rate, now, sends.len(), packet.len());
                        }
                        (Arc::clone(&target), rate, control.rate)
                    });
                    sends.spawn(async move {
                        let size = packet.len();
                        let started = Instant::now();
                        let confirmed = frame::send_video_confirmed(&publisher, packet, deadline).await;
                        let completed = Instant::now();
                        if let Some((state, rate, host_grant)) = feedback {
                            let mut control = state.lock().unwrap();
                            // Like the desktop publisher, never charge an ACK from
                            // the preceding rate to a new grant or viewer cap.
                            if rate == control.offered() && host_grant == control.rate
                                && let Some(upload) = &mut control.upload
                            {
                                upload.confirmed_with_deadline(
                                    rate, started, completed, deadline, size, confirmed.as_ref().ok().copied(),
                                );
                            }
                        }
                        confirmed.map(|_| ())
                    });
                }
            }
        }
        while let Some(sent) = sends.join_next().await {
            if !matches!(sent, Ok(Ok(()))) { dropped += 1; }
        }
        Ok(())
    }.await;
    drop(rx);
    sends.abort_all();
    controls.abort_all();
    conn.close(0u8.into(), b"end of live share");
    let produced = worker.await?;
    endpoint.wait_idle().await;
    let stats = conn.stats();
    let (idle_rtt, active_rtt) = std::mem::take(&mut *target_timings.lock().unwrap());
    let publishing_us = first_submission
        .zip(last_submission)
        .map_or(0, |(first, last)| (last - first).as_micros() as u64);
    let auto_uplink = target
        .lock()
        .unwrap()
        .upload
        .as_ref()
        .map_or_else(|| json!({"enabled":false}), uplink::Uplink::report);
    println!(
        "live_sender_stats={}",
        json!({"track":track,"encoded_units":unit_count,"auto_uplink":auto_uplink,
        "encoder_and_scene_setup_us":encoder_and_scene_setup_us, "source": produced.as_ref().ok(),
        "encoded_bytes_with_headers":unit_bytes,"submission_span_us":publishing_us,
        "keyframes":keyframes,"first_keyframe_bytes":first_keyframe_bytes,
        "largest_keyframe_bytes":largest_keyframe,"failed_frame_sends":dropped,"queue_full_drops":queue_full,
        "target_rpc_before_media_us":initial_target_round_trip_us,
        "idle_target_rpc_rtt":crate::route_timing::distribution(idle_rtt),
        "active_target_rpc_rtt":crate::route_timing::distribution(active_rtt),
        "quic_lost_packets":stats.path.lost_packets,"quic_congestion_events":stats.path.congestion_events})
    );
    sending?;
    produced?;
    let name = match codec {
        media::Codec::H264 => "h264",
        media::Codec::H265 => "h265",
        _ => "av1",
    };
    println!("track={track} {name}_frames={unit_count} upload_deadlines_missed={dropped}");
    Ok(())
}

fn produce(
    track: u8,
    config: EncoderConfig,
    seconds: u32,
    mode: Mode,
    target: Arc<Mutex<VideoControl>>,
    tx: mpsc::Sender<Picture>,
    ready: oneshot::Sender<()>,
) -> Result<SourceStats> {
    #[cfg(test)]
    if let Some(dir) = std::env::var_os("NOISE_TEST_AV1_REPLAY") {
        return replay::produce(Path::new(&dir), track, config, seconds, target, tx, ready);
    }
    let scene_id = scene_id_for_track(track);
    let (mut encoder, scene) = match mode {
        #[cfg(feature = "windows-capture")]
        Mode::Window => return window::produce(track, config, seconds, target, tx, ready),
        Mode::Sdr => (
            Encoder::new(config)?,
            Scene::Sdr(Box::new(NativeScene::new(
                scene_id,
                config.width as usize,
                config.height as usize,
            )?)),
        ),
        Mode::HdrPq => (
            Encoder::new_hdr_pq(config)?,
            Scene::Hdr(Box::new(hdr_scene::HdrScene::new(
                scene_id,
                config.width as usize,
                config.height as usize,
            )?)),
        ),
    };
    let source_mode = std::env::var("NOISE_HDR_SOURCE").unwrap_or_else(|_| "auto".to_owned());
    ensure!(
        matches!(source_mode.as_str(), "auto" | "cpu" | "cuda"),
        "NOISE_HDR_SOURCE must be auto, cpu or cuda"
    );
    let mut composition_fallback = None;
    let mut gpu_scene = match &scene {
        Scene::Hdr(scene) if source_mode != "cpu" => {
            let create = || -> Result<_> {
                ensure!(
                    encoder.supports_cuda_surface(),
                    "CUDA composition requires a registered input surface"
                );
                encoder.with_context(|| hdr_scene::gpu::GpuScene::new(scene))
            };
            match create() {
                Ok(gpu) => Some(gpu),
                Err(error) if source_mode == "auto" => {
                    composition_fallback = Some(format!("{error:#}"));
                    None
                }
                Err(error) => return Err(error),
            }
        }
        _ => None,
    };
    let using_gpu = gpu_scene.is_some();
    let mut cpu_scene = (!using_gpu).then_some(scene);
    let mut spare = cpu_scene.as_ref().map(|_| vec![0; encoder.input_len()]);
    let start = crate::local_clock::source_start(track)?;
    let reference_ramp =
        mode == Mode::HdrPq && std::env::var("NOISE_HDR_REFERENCE_RAMP").as_deref() != Ok("0");
    let mut stats = SourceStats {
        reference_ramp,
        composition: if using_gpu { "cuda" } else { "cpu" },
        composition_fallback,
        nvenc_input: encoder.input_path().as_str(),
        nvenc_preset: encoder.preset().as_str(),
        hdr_flat_blocks: encoder.uses_hdr_flat_blocks(),
        hdr_block_profile: encoder.hdr_block_profile(),
        hdr_precision_fallback: encoder.hdr_precision_fallback_reason().map(str::to_owned),
        quarter_resolution_rate_analysis: encoder.quarter_resolution_rate_analysis(),
        surface_pitch_bytes: encoder.cuda_surface_pitch(),
        ..SourceStats::default()
    };
    let mut renders = Vec::new();
    let mut encodes = Vec::new();
    let mut fills = Vec::new();
    let mut submissions = Vec::new();
    let mut bitstreams = Vec::new();
    let mut render_to_output = Vec::new();
    let mut source_lag = Vec::new();
    let mut submitted = 0u32;
    let mut active_rate = None;
    let mut resumed_at = 0;
    let mut encoded_rate = EncodedRate::default();
    let frame_period = Duration::from_nanos(1_000_000_000 / u64::from(config.fps));
    // Encoding owns the CUDA context on this thread. The capture thread can
    // compose the following picture while the hardware consumes the current one.
    std::thread::scope(|scope| -> Result<()> {
        let (frames, images) = std::sync::mpsc::sync_channel(1);
        let (recycle, returned) = std::sync::mpsc::sync_channel(1);
        let capture_target = &target;
        let network = &tx;
        let capture = std::thread::Builder::new()
            .name(format!("live-source-{track}"))
            .spawn_scoped(scope, move || {
                let _ = ready.send(());
                let mut tick = 0u64;
                let mut paused = true;
                let mut skipped = 0u64;
                let total = u64::from(seconds) * u64::from(config.fps);
                while tick < total && !network.is_closed() {
                    let due =
                        start + Duration::from_nanos(tick * 1_000_000_000 / u64::from(config.fps));
                    let wait = due.saturating_duration_since(Instant::now());
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                    if capture_target.lock().unwrap().rate == 0 {
                        paused = true;
                        tick += 1;
                        continue;
                    }
                    let before = Instant::now();
                    if before.saturating_duration_since(due) > frame_period {
                        let latest = (start.elapsed().as_nanos() * u128::from(config.fps)
                            / 1_000_000_000) as u64;
                        skipped += latest.saturating_sub(tick);
                        tick = latest;
                        continue;
                    }
                    let (pixels, render_time) = if let Some(scene) = cpu_scene.as_mut() {
                        scene.render(tick as u32);
                        let render_time = before.elapsed();
                        let Some(buffer) = spare.take().or_else(|| returned.recv().ok()) else {
                            break;
                        };
                        (Some(scene.exchange_surface(buffer)), render_time)
                    } else {
                        (None, Duration::ZERO)
                    };
                    if frames
                        .send((tick, due, paused, before, render_time, pixels))
                        .is_err()
                    {
                        break;
                    }
                    paused = false;
                    tick += 1;
                }
                skipped
            })?;
        let encoded = (|| -> Result<()> {
            for (tick, due, resumed, before, render_time, pixels) in images.iter() {
                let (kbps, request_key) = {
                    let mut state = target.lock().unwrap();
                    (
                        state.effective().min(config.kbps),
                        state.rate > 0 && std::mem::take(&mut state.keyframe),
                    )
                };
                if kbps == 0 {
                    active_rate = None;
                    if let Some(pixels) = pixels {
                        let _ = recycle.send(pixels);
                    }
                    continue;
                }
                let resuming = resumed || active_rate.is_none();
                let rate = if mode == Mode::HdrPq {
                    encoded_rate.target(kbps, resuming)
                } else {
                    kbps
                };
                let encode_kbps = if resuming {
                    resumed_at = tick;
                    encoder.cold_start_kbps(rate)
                } else if reference_ramp {
                    noise_relay::native_video::encoder::cold_reference_kbps(
                        rate,
                        config.fps,
                        tick.saturating_sub(resumed_at),
                    )
                } else {
                    rate
                };
                if active_rate != Some(encode_kbps) {
                    encoder
                        .set_bitrate(encode_kbps)
                        .context("applying host video allocation")?;
                    active_rate = Some(encode_kbps);
                    println!(
                        "live_encoder_kbps={encode_kbps} requested_kbps={}",
                        config.kbps
                    );
                }
                let force = request_key || resuming;
                let encoding = Instant::now();
                let bytes = if let Some(pixels) = pixels {
                    let encoded = encoder.encode(&pixels, force)?;
                    let _ = recycle.send(pixels);
                    renders.push(render_time.as_micros() as u64);
                    encoded
                } else {
                    let scene = gpu_scene.as_mut().context("missing GPU source")?;
                    encoder.encode_surface(force, |surface, pitch| {
                        let composing = Instant::now();
                        // The encoder supplies its registered P010 surface,
                        // keeps the context current, and waits for this fill.
                        unsafe {
                            scene.render(tick as u32, surface, pitch)?;
                        }
                        renders.push(composing.elapsed().as_micros() as u64);
                        Ok(())
                    })?
                };
                let output = Instant::now();
                if mode == Mode::HdrPq && encode_kbps == rate {
                    encoded_rate.observe(bytes.len() + 8, config.fps);
                }
                let timing = encoder.last_timing();
                fills.push(timing.upload_us);
                submissions.push(timing.submit_us);
                bitstreams.push(timing.bitstream_wait_us);
                encodes.push((output - encoding).as_micros() as u64);
                source_lag.push(before.saturating_duration_since(due).as_micros() as u64);
                render_to_output.push(output.saturating_duration_since(due).as_micros() as u64);
                let is_key = encoder.last_keyframe();
                ensure!(!force || is_key, "hardware did not emit requested keyframe");
                let rtp_time = (tick * 90_000 / u64::from(config.fps)) as u32;
                let packet = media::encode_av1(track, submitted as u8, rtp_time, is_key, &bytes)?;
                let mut deadline = due + Duration::from_millis(75);
                if resuming {
                    deadline += frame::FIRST_KEYFRAME_GRACE;
                }
                if tx.blocking_send(Picture { packet, deadline }).is_err() {
                    break;
                }
                submitted += 1;
            }
            Ok(())
        })();
        drop(images);
        drop(recycle);
        stats.skipped_source_ticks = capture
            .join()
            .map_err(|_| anyhow::anyhow!("live capture thread failed"))?;
        encoded
    })?;
    stats.render_p95_us = p95(&mut renders);
    stats.encode_p95_us = p95(&mut encodes);
    stats.rate_adjustments = encoded_rate.adjustments();
    stats.surface_fill_p95_us = p95(&mut fills);
    stats.nvenc_submit_p95_us = p95(&mut submissions);
    stats.bitstream_wait_p95_us = p95(&mut bitstreams);
    stats.source_wake_lag_p95_us = p95(&mut source_lag);
    stats.scheduled_to_encoder_output_p95_us = p95(&mut render_to_output);
    Ok(stats)
}

#[derive(Default, serde::Serialize)]
struct SourceStats {
    reference_ramp: bool,
    #[cfg(feature = "windows-capture")]
    #[serde(skip_serializing_if = "Option::is_none")]
    capture: Option<noise_relay::window_capture::Report>,
    composition: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    composition_fallback: Option<String>,
    nvenc_input: &'static str,
    nvenc_preset: &'static str,
    hdr_flat_blocks: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    hdr_block_profile: Option<noise_relay::native_video::encoder::HdrBlockProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hdr_precision_fallback: Option<String>,
    quarter_resolution_rate_analysis: bool,
    rate_adjustments: u32,
    surface_pitch_bytes: Option<usize>,
    surface_fill_p95_us: Option<u64>,
    nvenc_submit_p95_us: Option<u64>,
    bitstream_wait_p95_us: Option<u64>,
    skipped_source_ticks: u64,
    render_p95_us: Option<u64>,
    encode_p95_us: Option<u64>,
    source_wake_lag_p95_us: Option<u64>,
    scheduled_to_encoder_output_p95_us: Option<u64>,
}

fn p95(samples: &mut [u64]) -> Option<u64> {
    let rank = (samples.len() * 95).div_ceil(100).checked_sub(1)?;
    Some(*samples.select_nth_unstable(rank).1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_rate_tracks_emitted_bytes_and_resets_on_new_allocation() {
        let mut rate = EncodedRate::default();
        for tick in 0..30 {
            assert_eq!(rate.target(96_000, tick == 0), 96_000);
            rate.observe(125_000, 120);
        }
        assert_eq!(rate.target(96_000, false), 76_800);
        for _ in 30..60 {
            rate.observe(100_000, 120);
        }
        assert_eq!(rate.target(96_000, false), 76_800);
        for _ in 60..90 {
            rate.observe(75_000, 120);
        }
        assert_eq!(rate.target(96_000, false), 84_480);
        assert_eq!(rate.target(32_000, false), 28_160);
        assert_eq!(rate.target(32_000, true), 32_000);
        assert_eq!(rate.adjustments(), 2);
    }

    #[test]
    fn format_metadata_and_scene_parity_match_sdr_and_hdr_contracts() {
        let config = EncoderConfig {
            width: 3840,
            height: 2160,
            fps: 60,
            kbps: 30_000,
            gop: 60,
        };
        assert_eq!(
            json!(Mode::Sdr.format(config).unwrap()),
            json!({"width": 3840, "height": 2160, "fps": 60, "color": "sdr"})
        );
        assert_eq!(
            json!(Mode::HdrPq.format(config).unwrap()),
            json!({"width": 3840, "height": 2160, "fps": 60, "color": "hdr"})
        );
        assert_eq!(scene_id_for_track(1), 1);
        assert_eq!(scene_id_for_track(3), 1);
        assert_eq!(scene_id_for_track(2), 2);
        assert_eq!(scene_id_for_track(22), 2);
    }
}
