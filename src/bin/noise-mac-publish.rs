//! Native macOS media publisher helper (`noise-mac-publish`).
//!
//! Reads one bounded JSON configuration line on stdin followed by binary framed
//! packets (VideoToolbox Annex B H.264 access units, optional 48 kHz stereo
//! interleaved Float32 LE PCM chunks, and live control packets), publishes over
//! Noise's pinned native QUIC video and game-audio paths, and emits flushed
//! JSONL events on stdout. See `desktop/macos/PUBLISH-API.md`.

use std::{
    env,
    ffi::OsString,
    future::Future,
    io::{BufReader, Read},
    pin::Pin,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use noise_relay::{
    client::{
        publish::{VideoFormat, VideoPublisher},
        uplink::Uplink,
    },
    control, frame,
    rtc::media::VIDEO_HEADER,
};
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::{Instant, MissedTickBehavior},
};

#[path = "mac_publish/audio.rs"]
mod audio;
#[path = "mac_publish/protocol.rs"]
mod protocol;
#[path = "mac_publish/rate.rs"]
mod rate;

use audio::{AudioCounters, AudioEvent, AudioState, AudioTask};
use protocol::{
    Packet, StartupConfig, ValidatedConfig, VideoFramePacket, emit_stdout, ended_event,
    error_event, keyframe_event, read_config_line, read_packet, redact_secrets,
};
use rate::{DownstreamFilter, DropKeyframePacer, RateStatus, ViewerRecovery};

const CONFIG_TIMEOUT: Duration = Duration::from_secs(10);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const FORMAT_DRAIN_TIMEOUT: Duration = Duration::from_millis(300);
const FORMAT_UPDATE_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_DRAIN_TIMEOUT: Duration = Duration::from_millis(300);
const SHUTDOWN_IDLE_TIMEOUT: Duration = Duration::from_secs(1);
const FRAME_BUDGET: Duration = Duration::from_millis(75);
const MAX_IN_FLIGHT: usize = 16;
const INPUT_QUEUE_CAPACITY: usize = 32;
const MAX_STAGED_FRAMES: usize = 8;
const MAX_STAGED_BYTES: usize = 4 * 1024 * 1024;

/// Bounded GOP buffer held while a live `VIDEO_FORMAT` update is pending.
///
/// Either the complete contiguous sequence `[keyframe, delta1, ...]` stays
/// fresh and within bounds and is sent together once the host accepts the new
/// format, or the entire staged GOP is discarded so later deltas can never
/// reference a dropped intermediate frame.
#[derive(Default)]
struct StagedGop {
    frames: Vec<(VideoFramePacket, Instant)>,
    total_bytes: usize,
    invalidated: bool,
}

impl StagedGop {
    fn clear(&mut self) -> u64 {
        let dropped = self.frames.len() as u64;
        self.frames.clear();
        self.total_bytes = 0;
        self.invalidated = false;
        dropped
    }

    /// Stage a frame arriving while a format update is pending. Returns how
    /// many frames were dropped immediately.
    fn push(&mut self, frame: VideoFramePacket, received_at: Instant) -> u64 {
        if frame.keyframe {
            let dropped = self.frames.len() as u64;
            self.frames.clear();
            self.total_bytes = 0;
            self.invalidated = false;
            if frame.payload.len() <= MAX_STAGED_BYTES {
                self.total_bytes = frame.payload.len();
                self.frames.push((frame, received_at));
                dropped
            } else {
                self.invalidated = true;
                dropped + 1
            }
        } else if self.frames.is_empty() || self.invalidated {
            1
        } else if self.frames.len() >= MAX_STAGED_FRAMES
            || self.total_bytes.saturating_add(frame.payload.len()) > MAX_STAGED_BYTES
        {
            let dropped = self.frames.len() as u64 + 1;
            self.frames.clear();
            self.total_bytes = 0;
            self.invalidated = true;
            dropped
        } else {
            self.total_bytes += frame.payload.len();
            self.frames.push((frame, received_at));
            0
        }
    }

    /// Take the staged GOP once the host accepted the format update.
    ///
    /// Returns `Ok(frames_with_deadlines)` only when a non-empty, non-invalidated
    /// GOP has every frame still unexpired and within `MAX_IN_FLIGHT`. Otherwise
    /// discards everything and returns `Err(dropped_count)`.
    fn take_ready(&mut self, now: Instant) -> std::result::Result<Vec<(VideoFramePacket, Instant)>, u64> {
        if self.frames.is_empty() || self.invalidated || self.frames.len() > MAX_IN_FLIGHT {
            return Err(self.clear());
        }
        let all_fresh = self.frames.iter().enumerate().all(|(idx, (_, received_at))| {
            let budget = if idx == 0 {
                FRAME_BUDGET + frame::FIRST_KEYFRAME_GRACE
            } else {
                FRAME_BUDGET
            };
            now < *received_at + budget
        });
        if !all_fresh {
            return Err(self.clear());
        }
        self.total_bytes = 0;
        self.invalidated = false;
        let ready = std::mem::take(&mut self.frames)
            .into_iter()
            .enumerate()
            .map(|(idx, (frame, received_at))| {
                let budget = if idx == 0 {
                    FRAME_BUDGET + frame::FIRST_KEYFRAME_GRACE
                } else {
                    FRAME_BUDGET
                };
                (frame, received_at + budget)
            })
            .collect();
        Ok(ready)
    }
}

#[derive(Clone)]
struct EventSink(Arc<dyn Fn(&Value) + Send + Sync>);

impl EventSink {
    fn stdout() -> Self {
        Self(Arc::new(emit_stdout))
    }

    fn emit(&self, value: &Value) {
        (self.0)(value);
    }

    fn keyframe(&self, reason: &str) {
        self.emit(&keyframe_event(reason));
    }

    fn error(&self, scope: &str, message: &str, fatal: bool, secrets: &[&str]) {
        self.emit(&error_event(scope, message, fatal, secrets));
    }

    fn ended(
        &self,
        reason: &str,
        frames_sent: u64,
        keyframes_sent: u64,
        frames_dropped: u64,
        audio_packets_sent: u64,
        audio_dropped: u64,
    ) {
        self.emit(&ended_event(
            reason,
            frames_sent,
            keyframes_sent,
            frames_dropped,
            audio_packets_sent,
            audio_dropped,
        ));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WantedRate {
    requested_kbps: u32,
    manual: bool,
}

enum InputEvent {
    Packet(Packet),
    Eof,
    ProtocolError(String),
}

struct SendOutcome {
    keyframe: bool,
    started: Instant,
    completed: Instant,
    deadline: Instant,
    wire_bytes: usize,
    offered_kbps: u32,
    ack: Option<bool>,
}

struct CloseGuard(quinn::Connection);
impl Drop for CloseGuard {
    fn drop(&mut self) {
        self.0.close(0u8.into(), b"publisher ended");
    }
}

struct StdinPipe {
    config_rx: oneshot::Receiver<Result<Vec<u8>>>,
    start_tx: std::sync::mpsc::SyncSender<bool>,
    input_rx: mpsc::Receiver<InputEvent>,
    early_cancel_rx: watch::Receiver<bool>,
}

fn spawn_input_reader<R: Read + Send + 'static>(input: R) -> StdinPipe {
    let (config_tx, config_rx) = oneshot::channel();
    let (start_tx, start_rx) = std::sync::mpsc::sync_channel::<bool>(1);
    let (input_tx, input_rx) = mpsc::channel::<InputEvent>(INPUT_QUEUE_CAPACITY);
    let (early_cancel_tx, early_cancel_rx) = watch::channel(false);

    // Plain OS thread so a blocked stdin read never holds Tokio shutdown open.
    std::thread::Builder::new()
        .name("noise-mac-publish-stdin".into())
        .spawn(move || {
            let mut reader = BufReader::new(input);
            let line = read_config_line(&mut reader);
            let ok = line.is_ok();
            if config_tx.send(line).is_err() || !ok {
                return;
            }
            let Ok(initial_paused) = start_rx.recv() else {
                return;
            };
            let paused = AtomicBool::new(initial_paused);
            let mut saw_media = false;
            loop {
                match read_packet(&mut reader) {
                    Ok(None) => {
                        if !saw_media {
                            early_cancel_tx.send_replace(true);
                        }
                        let _ = input_tx.blocking_send(InputEvent::Eof);
                        break;
                    }
                    Ok(Some(packet)) => match packet {
                        Packet::Pause => {
                            paused.store(true, Ordering::Release);
                            if input_tx.blocking_send(InputEvent::Packet(Packet::Pause)).is_err() {
                                break;
                            }
                        }
                        Packet::Resume => {
                            paused.store(false, Ordering::Release);
                            if input_tx
                                .blocking_send(InputEvent::Packet(Packet::Resume))
                                .is_err()
                            {
                                break;
                            }
                        }
                        Packet::Stop => {
                            if !saw_media {
                                early_cancel_tx.send_replace(true);
                            }
                            let _ = input_tx.blocking_send(InputEvent::Packet(Packet::Stop));
                            break;
                        }
                        Packet::VideoFrame(_) | Packet::AudioPcm(_) => {
                            if paused.load(Ordering::Acquire) {
                                continue;
                            }
                            saw_media = true;
                            if input_tx.blocking_send(InputEvent::Packet(packet)).is_err() {
                                break;
                            }
                        }
                        other => {
                            saw_media = true;
                            if input_tx.blocking_send(InputEvent::Packet(other)).is_err() {
                                break;
                            }
                        }
                    },
                    Err(err) => {
                        if !saw_media {
                            early_cancel_tx.send_replace(true);
                        }
                        let _ = input_tx.blocking_send(InputEvent::ProtocolError(err.to_string()));
                        break;
                    }
                }
            }
        })
        .expect("spawn stdin reader thread");

    StdinPipe {
        config_rx,
        start_tx,
        input_rx,
        early_cancel_rx,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    run_cli(args, std::io::stdin(), EventSink::stdout()).await
}

async fn run_cli<R: Read + Send + 'static>(
    args: Vec<OsString>,
    input: R,
    sink: EventSink,
) -> ExitCode {
    let valid_args = args.is_empty() || (args.len() == 1 && args[0] == "-");
    if !valid_args {
        sink.error(
            "config",
            "unexpected CLI arguments; pass configuration via stdin only",
            true,
            &[],
        );
        sink.ended("error", 0, 0, 0, 0, 0);
        return ExitCode::from(2);
    }

    let pipe = spawn_input_reader(input);
    let config_bytes = match tokio::time::timeout(CONFIG_TIMEOUT, pipe.config_rx).await {
        Ok(Ok(Ok(bytes))) => bytes,
        Ok(Ok(Err(err))) => {
            sink.error("config", &err.to_string(), true, &[]);
            sink.ended("error", 0, 0, 0, 0, 0);
            return ExitCode::from(1);
        }
        Ok(Err(_)) => {
            sink.error("config", "stdin reader closed before config", true, &[]);
            sink.ended("eof", 0, 0, 0, 0, 0);
            return ExitCode::from(1);
        }
        Err(_) => {
            sink.error("config", "timed out waiting for startup config", true, &[]);
            sink.ended("error", 0, 0, 0, 0, 0);
            return ExitCode::from(1);
        }
    };

    let cfg = match StartupConfig::parse_and_validate(&config_bytes) {
        Ok(cfg) => cfg,
        Err(err) => {
            sink.error("config", &err.to_string(), true, &[]);
            sink.ended("error", 0, 0, 0, 0, 0);
            return ExitCode::from(1);
        }
    };

    let _ = pipe.start_tx.send(cfg.paused);
    run_publisher(cfg, pipe.input_rx, pipe.early_cancel_rx, sink).await
}

async fn run_publisher(
    cfg: ValidatedConfig,
    mut input_rx: mpsc::Receiver<InputEvent>,
    mut early_cancel_rx: watch::Receiver<bool>,
    sink: EventSink,
) -> ExitCode {
    let secrets = cfg.secrets();

    let startup = async {
        let publisher = VideoPublisher::join_video(
            &cfg.login,
            cfg.channel,
            cfg.track,
            cfg.format,
            true,
            cfg.audio_lane,
            cfg.codec,
        )
        .await
        .context("joining video publication")?;
        let initial_grant = control::video_target(&publisher.connection, cfg.requested_kbps)
            .await
            .context("querying initial video target")?;
        Ok::<_, anyhow::Error>((Arc::new(publisher), initial_grant))
    };

    let (publisher, initial_grant) = tokio::select! {
        _ = early_cancel_rx.wait_for(|v| *v) => {
            let reason = match input_rx.try_recv() {
                Ok(InputEvent::Packet(Packet::Stop)) => "stop",
                Ok(InputEvent::ProtocolError(msg)) => {
                    sink.error("protocol", &msg, true, &secrets);
                    sink.ended("protocol", 0, 0, 0, 0, 0);
                    return ExitCode::from(1);
                }
                _ => "eof",
            };
            sink.ended(reason, 0, 0, 0, 0, 0);
            return ExitCode::SUCCESS;
        }
        joined = tokio::time::timeout(STARTUP_TIMEOUT, startup) => match joined {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                sink.error("connect", &err.to_string(), true, &secrets);
                sink.ended("error", 0, 0, 0, 0, 0);
                return ExitCode::from(1);
            }
            Err(_) => {
                sink.error("connect", "timed out connecting to Noise relay", true, &secrets);
                sink.ended("error", 0, 0, 0, 0, 0);
                return ExitCode::from(1);
            }
        }
    };

    let close_guard = CloseGuard(publisher.connection.clone());
    let publication = publisher.publication();
    let audio_counters = Arc::new(AudioCounters::default());

    let (mut audio_task, mut audio_state) = if cfg.audio_enabled {
        let audio_track = cfg.audio_track.expect("validated audioTrack");
        (
            Some(AudioTask::start(
                cfg.login.clone(),
                cfg.channel,
                audio_track,
                cfg.track,
                publication,
                cfg.paused,
                audio_counters.clone(),
            )),
            AudioState::Binding,
        )
    } else {
        (None, AudioState::Off)
    };

    let (wanted_tx, wanted_rx) = watch::channel(WantedRate {
        requested_kbps: cfg.requested_kbps,
        manual: cfg.manual,
    });
    let (grant_tx, mut grant_rx) = watch::channel(initial_grant.min(cfg.requested_kbps));
    let (hint_tx, mut hint_rx) = watch::channel(None::<u32>);
    let (relay_kf_tx, mut relay_kf_rx) = mpsc::channel::<()>(8);

    let mut controls = JoinSet::new();
    controls.spawn(feedback_loop(
        publisher.clone(),
        wanted_rx.clone(),
        grant_tx,
        relay_kf_tx,
    ));
    if publisher.viewer_feedback {
        controls.spawn(downstream_loop(
            publisher.clone(),
            hint_tx,
            wanted_rx,
        ));
    }

    let mut uplink = Uplink::default();
    let mut recovery = ViewerRecovery::default();
    let mut drop_pacer = DropKeyframePacer::default();
    let mut paused = cfg.paused;
    let mut awaiting_keyframe = true;
    let mut startup_grace = true;
    let mut sequence: u8 = 0;
    let mut current_format = cfg.format;
    let mut published_format = cfg.format;
    let mut requested_kbps = cfg.requested_kbps;
    let mut manual = cfg.manual;
    let mut frames_sent: u64 = 0;
    let mut keyframes_sent: u64 = 0;
    let mut frames_dropped: u64 = 0;

    let mut last_rate = RateStatus::compute(
        requested_kbps,
        *grant_rx.borrow(),
        &uplink,
        *hint_rx.borrow(),
        manual,
    );

    sink.emit(&json!({
        "event": "ready",
        "track": cfg.track,
        "generation": publication.map(|p| p.generation),
        "codec": cfg.codec.name(),
        "width": current_format.width,
        "height": current_format.height,
        "fps": current_format.fps,
        "requestedKbps": last_rate.requested_kbps,
        "hostGrantKbps": last_rate.host_grant_kbps,
        "effectiveKbps": last_rate.effective_kbps,
        "fpsUpdates": publisher.fps_updates,
        "viewerFeedback": publisher.viewer_feedback,
        "audioState": audio_state.as_str(),
        "paused": paused,
    }));

    let mut sends: JoinSet<SendOutcome> = JoinSet::new();
    let mut pending_format: Option<(VideoFormat, VideoFormat, Instant)> = None;
    type FormatFuture = Pin<Box<dyn Future<Output = (VideoFormat, VideoFormat, Result<()>)> + Send>>;
    let mut format_update: Option<FormatFuture> = None;
    let mut staged_gop = StagedGop::default();

    let mut status_tick = tokio::time::interval(Duration::from_secs(1));
    status_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    status_tick.tick().await; // consume immediate first tick

    let emit_status = |reason: &str,
                       paused: bool,
                       audio_state: &AudioState,
                       format: VideoFormat,
                       rate: RateStatus,
                       frames_sent: u64,
                       keyframes_sent: u64,
                       frames_dropped: u64,
                       audio_counters: &AudioCounters,
                       rtt_ms: u64,
                       awaiting_keyframe: bool| {
        let mut msg = json!({
            "event": "status",
            "reason": reason,
            "paused": paused,
            "audioState": audio_state.as_str(),
            "width": format.width,
            "height": format.height,
            "fps": format.fps,
            "requestedKbps": rate.requested_kbps,
            "hostGrantKbps": rate.host_grant_kbps,
            "uplinkCeilingKbps": rate.uplink_ceiling_kbps,
            "viewerCeilingKbps": rate.viewer_ceiling_kbps,
            "effectiveKbps": rate.effective_kbps,
            "manual": rate.manual,
            "framesSent": frames_sent,
            "keyframesSent": keyframes_sent,
            "framesDropped": frames_dropped,
            "audioPacketsSent": audio_counters.sent(),
            "audioDropped": audio_counters.dropped(),
            "rttMs": rtt_ms,
            "awaitingKeyframe": awaiting_keyframe,
        });
        if let Some(err) = audio_state.error() {
            msg["audioError"] = json!(err);
        }
        sink.emit(&msg);
    };

    let (end_reason, exit_code) = loop {
        // Start queued format update once in-flight frames finish or drain deadline passes.
        if format_update.is_none()
            && let Some((next_fmt, announced, drain_until)) = pending_format
            && (sends.is_empty() || Instant::now() >= drain_until)
        {
            pending_format = None;
            if !sends.is_empty() {
                sends.abort_all();
            }
            let pub_clone = publisher.clone();
            format_update = Some(Box::pin(async move {
                let res = match tokio::time::timeout(
                    FORMAT_UPDATE_TIMEOUT,
                    pub_clone.update_format(announced),
                )
                .await
                {
                    Ok(inner) => inner,
                    Err(_) => Err(anyhow::anyhow!("video format update timed out")),
                };
                (next_fmt, announced, res)
            }));
        }

        let now = Instant::now();
        let host_grant = *grant_rx.borrow_and_update();
        let viewer_ceiling = *hint_rx.borrow_and_update();
        let rate = RateStatus::compute(requested_kbps, host_grant, &uplink, viewer_ceiling, manual);
        let rate_changed = rate != last_rate;
        last_rate = rate;
        if !paused && recovery.check(now, rate) {
            sink.keyframe("viewer_recovery");
        }
        if rate_changed {
            let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
            emit_status(
                "rate",
                paused,
                &audio_state,
                current_format,
                last_rate,
                frames_sent,
                keyframes_sent,
                frames_dropped,
                &audio_counters,
                rtt_ms,
                awaiting_keyframe,
            );
        }

        let drain_deadline = pending_format.map(|(_, _, until)| until);
        let recovery_deadline = (!paused).then(|| recovery.deadline()).flatten();

        tokio::select! {
            reason = publisher.connection.closed() => {
                sink.error("transport", &format!("media session ended: {reason}"), true, &secrets);
                break ("disconnected", ExitCode::from(1));
            }
            Some(ctrl) = controls.join_next() => {
                let msg = match ctrl {
                    Ok(Ok(())) => "media control stream ended".to_owned(),
                    Ok(Err(err)) => err.to_string(),
                    Err(err) => err.to_string(),
                };
                sink.error("transport", &msg, true, &secrets);
                break ("disconnected", ExitCode::from(1));
            }
            changed = grant_rx.changed() => {
                if changed.is_err() {
                    break ("disconnected", ExitCode::from(1));
                }
            }
            changed = hint_rx.changed(), if publisher.viewer_feedback => {
                let _ = changed;
            }
            Some(()) = relay_kf_rx.recv() => {
                if !paused {
                    sink.keyframe("viewer");
                }
            }
            event = async {
                match audio_task.as_mut() {
                    Some(task) => task.next_event().await,
                    None => std::future::pending().await,
                }
            }, if audio_task.is_some() => {
                match event {
                    AudioEvent::Bound => {
                        audio_state = AudioState::Bound;
                        let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                        emit_status(
                            "audio",
                            paused,
                            &audio_state,
                            current_format,
                            last_rate,
                            frames_sent,
                            keyframes_sent,
                            frames_dropped,
                            &audio_counters,
                            rtt_ms,
                            awaiting_keyframe,
                        );
                    }
                    AudioEvent::BindFailed { ended, message } => {
                        if ended {
                            audio_task = None;
                        } else if let Some(task) = audio_task.take() {
                            task.stop().await;
                        }
                        let safe = redact_secrets(&message, &secrets);
                        audio_state = AudioState::Failed(safe.clone());
                        sink.error("audio", &safe, false, &secrets);
                        let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                        emit_status(
                            "audio",
                            paused,
                            &audio_state,
                            current_format,
                            last_rate,
                            frames_sent,
                            keyframes_sent,
                            frames_dropped,
                            &audio_counters,
                            rtt_ms,
                            awaiting_keyframe,
                        );
                    }
                    AudioEvent::Ended { message } => {
                        audio_task = None;
                        let raw = message.unwrap_or_else(|| "audio track ended".to_owned());
                        let safe = redact_secrets(&raw, &secrets);
                        audio_state = AudioState::Failed(safe.clone());
                        sink.error("audio", &safe, false, &secrets);
                        let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                        emit_status(
                            "audio",
                            paused,
                            &audio_state,
                            current_format,
                            last_rate,
                            frames_sent,
                            keyframes_sent,
                            frames_dropped,
                            &audio_counters,
                            rtt_ms,
                            awaiting_keyframe,
                        );
                    }
                }
            }
            (next_fmt, announced, res) = async {
                match format_update.as_mut() {
                    Some(fut) => fut.await,
                    None => std::future::pending().await,
                }
            }, if format_update.is_some() => {
                format_update = None;
                if let Err(err) = res {
                    frames_dropped += staged_gop.clear();
                    sink.error("format", &err.to_string(), true, &secrets);
                    break ("error", ExitCode::from(1));
                }
                published_format = announced;
                current_format = next_fmt;
                awaiting_keyframe = true;
                startup_grace = true;
                if !paused {
                    let now = Instant::now();
                    match staged_gop.take_ready(now) {
                        Ok(ready_frames) => {
                            awaiting_keyframe = false;
                            startup_grace = false;
                            recovery.on_keyframe();
                            drop_pacer.on_keyframe();
                            for (frame, deadline) in ready_frames {
                                let seq = sequence;
                                sequence = sequence.wrapping_add(1);
                                let wire_bytes = frame.payload.len() + VIDEO_HEADER;
                                let offered = last_rate.offered_kbps();
                                uplink.submitting_frame(offered, now, sends.len(), wire_bytes);
                                let pub_clone = publisher.clone();
                                sends.spawn(async move {
                                    let started = Instant::now();
                                    let ack = pub_clone
                                        .send_confirmed(
                                            seq,
                                            frame.rtp_time,
                                            frame.keyframe,
                                            &frame.payload,
                                            deadline,
                                        )
                                        .await
                                        .ok();
                                    SendOutcome {
                                        keyframe: frame.keyframe,
                                        started,
                                        completed: Instant::now(),
                                        deadline,
                                        wire_bytes,
                                        offered_kbps: offered,
                                        ack,
                                    }
                                });
                            }
                        }
                        Err(dropped) => {
                            frames_dropped += dropped;
                            sink.keyframe("format");
                        }
                    }
                } else {
                    frames_dropped += staged_gop.clear();
                }
                let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                emit_status(
                    "format",
                    paused,
                    &audio_state,
                    current_format,
                    last_rate,
                    frames_sent,
                    keyframes_sent,
                    frames_dropped,
                    &audio_counters,
                    rtt_ms,
                    awaiting_keyframe,
                );
            }
            _ = async {
                match drain_deadline {
                    Some(until) => tokio::time::sleep_until(until).await,
                    None => std::future::pending().await,
                }
            }, if drain_deadline.is_some() => {
                // Loop head starts format_update now that drain timeout elapsed.
            }
            _ = async {
                match recovery_deadline {
                    Some(until) => tokio::time::sleep_until(until).await,
                    None => std::future::pending().await,
                }
            }, if recovery_deadline.is_some() => {
                // Loop head checks recovery.check(Instant::now(), rate) and emits viewer_recovery.
            }
            Some(done) = sends.join_next(), if !sends.is_empty() => {
                if let Ok(outcome) = done {
                    if outcome.offered_kbps == last_rate.offered_kbps()
                        && host_grant == *grant_rx.borrow()
                    {
                        uplink.confirmed_with_deadline(
                            outcome.offered_kbps,
                            outcome.started,
                            outcome.completed,
                            outcome.deadline,
                            outcome.wire_bytes,
                            outcome.ack,
                        );
                    }
                    if outcome.ack.is_some() {
                        frames_sent += 1;
                        keyframes_sent += u64::from(outcome.keyframe);
                    } else {
                        frames_dropped += 1;
                        awaiting_keyframe = true;
                        if !paused && drop_pacer.should_request(Instant::now()) {
                            sink.keyframe("delivery_drop");
                        }
                    }
                }
            }
            _ = status_tick.tick() => {
                let now = Instant::now();
                let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                let fresh = RateStatus::compute(
                    requested_kbps,
                    *grant_rx.borrow(),
                    &uplink,
                    *hint_rx.borrow(),
                    manual,
                );
                last_rate = fresh;
                if !paused && recovery.check(now, fresh) {
                    sink.keyframe("viewer_recovery");
                }
                emit_status(
                    "periodic",
                    paused,
                    &audio_state,
                    current_format,
                    last_rate,
                    frames_sent,
                    keyframes_sent,
                    frames_dropped,
                    &audio_counters,
                    rtt_ms,
                    awaiting_keyframe,
                );
            }
            input = input_rx.recv() => match input {
                None | Some(InputEvent::Eof) => {
                    break ("eof", ExitCode::SUCCESS);
                }
                Some(InputEvent::ProtocolError(msg)) => {
                    sink.error("protocol", &msg, true, &secrets);
                    break ("protocol", ExitCode::from(1));
                }
                Some(InputEvent::Packet(Packet::Stop)) => {
                    // Briefly let already-submitted frames finish for clean stops.
                    let drain_end = Instant::now() + STOP_DRAIN_TIMEOUT;
                    while !sends.is_empty() {
                        match tokio::time::timeout_at(drain_end, sends.join_next()).await {
                            Ok(Some(Ok(outcome))) => {
                                if outcome.ack.is_some() {
                                    frames_sent += 1;
                                    keyframes_sent += u64::from(outcome.keyframe);
                                } else {
                                    frames_dropped += 1;
                                }
                            }
                            _ => break,
                        }
                    }
                    break ("stop", ExitCode::SUCCESS);
                }
                Some(InputEvent::Packet(Packet::Pause)) => {
                    paused = true;
                    awaiting_keyframe = true;
                    staged_gop.clear();
                    recovery.on_keyframe();
                    sends.abort_all();
                    if let Some(task) = &audio_task {
                        task.set_paused(true);
                    }
                    let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                    emit_status(
                        "pause",
                        paused,
                        &audio_state,
                        current_format,
                        last_rate,
                        frames_sent,
                        keyframes_sent,
                        frames_dropped,
                        &audio_counters,
                        rtt_ms,
                        awaiting_keyframe,
                    );
                }
                Some(InputEvent::Packet(Packet::Resume)) => {
                    paused = false;
                    awaiting_keyframe = true;
                    startup_grace = true;
                    staged_gop.clear();
                    recovery.on_keyframe();
                    drop_pacer.on_keyframe();
                    if let Some(task) = &audio_task {
                        task.set_paused(false);
                    }
                    sink.keyframe("resume");
                    let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                    emit_status(
                        "resume",
                        paused,
                        &audio_state,
                        current_format,
                        last_rate,
                        frames_sent,
                        keyframes_sent,
                        frames_dropped,
                        &audio_counters,
                        rtt_ms,
                        awaiting_keyframe,
                    );
                }
                Some(InputEvent::Packet(Packet::VideoFormat(next))) => {
                    frames_dropped += staged_gop.clear();
                    current_format = next;
                    let announced = if publisher.fps_updates {
                        next
                    } else {
                        VideoFormat {
                            fps: published_format.fps,
                            ..next
                        }
                    };
                    if announced != published_format && publisher.publication().is_some() {
                        format_update = None;
                        pending_format =
                            Some((next, announced, Instant::now() + FORMAT_DRAIN_TIMEOUT));
                    } else {
                        awaiting_keyframe = true;
                        startup_grace = true;
                        if !paused {
                            sink.keyframe("format");
                        }
                        let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                        emit_status(
                            "format",
                            paused,
                            &audio_state,
                            current_format,
                            last_rate,
                            frames_sent,
                            keyframes_sent,
                            frames_dropped,
                            &audio_counters,
                            rtt_ms,
                            awaiting_keyframe,
                        );
                    }
                }
                Some(InputEvent::Packet(Packet::RateConfig {
                    requested_kbps: req,
                    manual: man,
                })) => {
                    requested_kbps = req;
                    manual = man;
                    wanted_tx.send_replace(WantedRate {
                        requested_kbps,
                        manual,
                    });
                }
                Some(InputEvent::Packet(Packet::AudioConfig { enabled })) => {
                    if enabled {
                        if let Some(audio_track) = cfg.audio_track {
                            if audio_task.is_none() {
                                audio_task = Some(AudioTask::start(
                                    cfg.login.clone(),
                                    cfg.channel,
                                    audio_track,
                                    cfg.track,
                                    publication,
                                    paused,
                                    audio_counters.clone(),
                                ));
                                audio_state = AudioState::Binding;
                            } else if audio_task.as_ref().is_some_and(AudioTask::is_bound) {
                                audio_state = AudioState::Bound;
                            }
                        } else {
                            let msg = "audioTrack was not configured at startup".to_owned();
                            audio_state = AudioState::Failed(msg.clone());
                            sink.error("audio", &msg, false, &secrets);
                        }
                    } else {
                        if let Some(task) = audio_task.take() {
                            task.stop().await;
                        }
                        audio_state = AudioState::Off;
                    }
                    let rtt_ms = publisher.connection.stats().path.rtt.as_millis() as u64;
                    emit_status(
                        "audio",
                        paused,
                        &audio_state,
                        current_format,
                        last_rate,
                        frames_sent,
                        keyframes_sent,
                        frames_dropped,
                        &audio_counters,
                        rtt_ms,
                        awaiting_keyframe,
                    );
                }
                Some(InputEvent::Packet(Packet::AudioPcm(pcm))) => {
                    if !paused && let Some(task) = &audio_task {
                        task.push_pcm(pcm);
                    }
                }
                Some(InputEvent::Packet(Packet::VideoFrame(frame))) => {
                    if paused {
                        continue;
                    }
                    if pending_format.is_some() || format_update.is_some() {
                        frames_dropped += staged_gop.push(frame, Instant::now());
                        continue;
                    }
                    if awaiting_keyframe && !frame.keyframe {
                        frames_dropped += 1;
                        continue;
                    }
                    if sends.len() >= MAX_IN_FLIGHT {
                        frames_dropped += 1;
                        awaiting_keyframe = true;
                        if drop_pacer.should_request(Instant::now()) {
                            sink.keyframe("delivery_drop");
                        }
                        continue;
                    }
                    let now = Instant::now();
                    let budget = if frame.keyframe && startup_grace {
                        FRAME_BUDGET + frame::FIRST_KEYFRAME_GRACE
                    } else {
                        FRAME_BUDGET
                    };
                    let deadline = now + budget;
                    if frame.keyframe {
                        awaiting_keyframe = false;
                        startup_grace = false;
                        recovery.on_keyframe();
                        drop_pacer.on_keyframe();
                    }
                    let seq = sequence;
                    sequence = sequence.wrapping_add(1);
                    let wire_bytes = frame.payload.len() + VIDEO_HEADER;
                    let offered = last_rate.offered_kbps();
                    uplink.submitting_frame(offered, now, sends.len(), wire_bytes);
                    let pub_clone = publisher.clone();
                    sends.spawn(async move {
                        let started = Instant::now();
                        let ack = pub_clone
                            .send_confirmed(
                                seq,
                                frame.rtp_time,
                                frame.keyframe,
                                &frame.payload,
                                deadline,
                            )
                            .await
                            .ok();
                        SendOutcome {
                            keyframe: frame.keyframe,
                            started,
                            completed: Instant::now(),
                            deadline,
                            wire_bytes,
                            offered_kbps: offered,
                            ack,
                        }
                    });
                }
            }
        }
    };

    controls.abort_all();
    sends.abort_all();
    if let Some(task) = audio_task.take() {
        task.stop().await;
    }
    drop(close_guard);
    let _ = tokio::time::timeout(SHUTDOWN_IDLE_TIMEOUT, publisher.endpoint.wait_idle()).await;

    sink.ended(
        end_reason,
        frames_sent,
        keyframes_sent,
        frames_dropped,
        audio_counters.sent(),
        audio_counters.dropped(),
    );
    exit_code
}

async fn feedback_loop(
    publisher: Arc<VideoPublisher>,
    mut wanted: watch::Receiver<WantedRate>,
    grant_tx: watch::Sender<u32>,
    relay_kf_tx: mpsc::Sender<()>,
) -> Result<()> {
    let conn = &publisher.connection;
    let mut open = true;
    loop {
        let requested = wanted.borrow_and_update().requested_kbps;
        let previous = *grant_tx.borrow();
        tokio::select! {
            result = control::next_video_update(conn, requested, previous) => {
                let (keyframe, grant) = result?;
                grant_tx.send_replace(grant.min(requested));
                if keyframe {
                    let _ = relay_kf_tx.try_send(());
                }
            }
            changed = wanted.changed(), if open => {
                open = changed.is_ok();
                let next = wanted.borrow().requested_kbps;
                if open && next != requested {
                    let grant = control::video_target(conn, next).await?;
                    grant_tx.send_replace(grant.min(next));
                }
            }
        }
    }
}

async fn downstream_loop(
    publisher: Arc<VideoPublisher>,
    hint_tx: watch::Sender<Option<u32>>,
    mut wanted: watch::Receiver<WantedRate>,
) -> Result<()> {
    let mut filter = DownstreamFilter::default();
    let mut manual = wanted.borrow_and_update().manual;
    let mut open = true;
    let mut due = Instant::now();
    loop {
        let result = tokio::select! {
            biased;
            changed = wanted.changed(), if open => {
                open = changed.is_ok();
                let next_manual = wanted.borrow_and_update().manual;
                if next_manual != manual {
                    manual = next_manual;
                    filter.reset();
                    hint_tx.send_if_modified(|prev| prev.take().is_some());
                }
                due = Instant::now();
                continue;
            }
            res = async {
                tokio::time::sleep_until(due).await;
                if !manual && publisher.adaptive_viewer_feedback {
                    control::adaptive_viewer_hint(&publisher.connection).await
                } else {
                    control::viewer_hint(&publisher.connection).await
                }
            } => res,
        };
        if manual {
            due = Instant::now() + Duration::from_secs(1);
            continue;
        }
        due = Instant::now() + DownstreamFilter::POLL;
        let Ok(hint) = result else {
            continue;
        };
        let ceiling = filter.sample(hint);
        hint_tx.send_if_modified(|prev| {
            let changed = *prev != ceiling;
            *prev = ceiling;
            changed
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        io::Write,
        process::ExitCode,
        sync::Arc,
        time::Duration,
    };

    use anyhow::{Context, Result};
    use bytes::Bytes;
    use noise_relay::{
        accounts, client, control, identity, invite, product,
        rtc::media::{self, Codec},
        transport::NativeTransport,
    };
    use serde_json::{Value, json};
    use tokio::sync::{mpsc, oneshot};

    use super::{
        EventSink, FRAME_BUDGET, MAX_STAGED_FRAMES, StagedGop, VideoFramePacket, run_cli,
    };
    use crate::protocol::{
        PKT_AUDIO_CONFIG, PKT_AUDIO_PCM, PKT_PAUSE, PKT_RATE_CONFIG, PKT_RESUME, PKT_STOP,
        PKT_VIDEO_FORMAT, encode_packet_frame, encode_video_frame,
    };

    struct TestServer {
        _dir: tempfile::TempDir,
        address: String,
        pin: String,
        session: String,
        channel: i64,
        shutdown: Option<oneshot::Sender<()>>,
        task: Option<tokio::task::JoinHandle<Result<()>>>,
    }

    impl TestServer {
        async fn start() -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let host_dir = dir.path().join("host");
            identity::initialize(&host_dir)?;
            let pin_fp = identity::fingerprint(&host_dir.join("client"))?;
            let pin = invite::format_pin(&pin_fp);
            let invite_token = {
                let mut db = product::open_store(&host_dir, true)?;
                let boot = accounts::bootstrap(&mut db)?;
                boot["invite"]
                    .as_str()
                    .context("missing bootstrap invite")?
                    .to_owned()
            };

            let server_cfg = identity::server_config_for(&host_dir, NativeTransport::Udp)?;
            let endpoint = NativeTransport::Udp.server("127.0.0.1:0".parse()?, server_cfg)?;
            let address = endpoint.local_addr()?.to_string();

            let (tx, rx) = oneshot::channel::<()>();
            let path = host_dir.clone();
            let task = tokio::spawn(async move {
                product::serve_until(
                    endpoint,
                    NativeTransport::Udp,
                    &path,
                    Some(50_000),
                    async move {
                        let _ = rx.await;
                        Ok(())
                    },
                )
                .await
            });

            // Wait until host accepts connections, then redeem the owner invite.
            let session = "mac_publish_test_session_token_0123456789abcdef".to_owned();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok((ep, conn)) =
                    client::connect_with(&address, pin_fp, NativeTransport::Udp).await
                {
                    let req = serde_json::to_vec(&json!({
                        "request": {
                            "area": "account",
                            "command": {
                                "op": "join",
                                "display_name": "MacTester",
                                "join_secret": session,
                                "invite": invite_token,
                            }
                        }
                    }))?;
                    if let Ok(reply_bytes) = product::request(&conn, &req).await {
                        let reply: Value = serde_json::from_slice(&reply_bytes)?;
                        anyhow::ensure!(reply["ok"] == true, "owner join failed: {reply}");
                        ep.close(0u8.into(), b"join complete");
                        break;
                    }
                    ep.close(0u8.into(), b"retry");
                }
                anyhow::ensure!(
                    tokio::time::Instant::now() < deadline,
                    "test host did not become ready"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            Ok(Self {
                _dir: dir,
                address,
                pin,
                session,
                channel: accounts::GENERAL_VOICE,
                shutdown: Some(tx),
                task: Some(task),
            })
        }

        async fn stop(mut self) {
            if let Some(tx) = self.shutdown.take() {
                let _ = tx.send(());
            }
            if let Some(task) = self.task.take() {
                let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
            }
        }
    }

    fn channel_sink() -> (EventSink, mpsc::UnboundedReceiver<Value>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let sink = EventSink(Arc::new(move |val: &Value| {
            // Every emitted JSONL event must serialize cleanly on one line.
            let line = serde_json::to_string(val).expect("serialize event");
            assert!(!line.contains('\n'));
            let _ = tx.send(val.clone());
        }));
        (sink, rx)
    }

    async fn read_event_until(
        events: &mut mpsc::UnboundedReceiver<Value>,
        timeout: Duration,
        pred: impl Fn(&Value) -> bool,
    ) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut seen = Vec::new();
        loop {
            let ev = tokio::time::timeout_at(deadline, events.recv())
                .await
                .with_context(|| format!("timed out waiting for event; saw: {seen:?}"))?
                .with_context(|| format!("event sink closed early; saw: {seen:?}"))?;
            if pred(&ev) {
                return Ok(ev);
            }
            seen.push(ev);
        }
    }

    fn stereo_sine_f32_le(frames: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames * 8);
        for i in 0..frames {
            let t = i as f32 / 48_000.0;
            let sample = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.25;
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&(-sample).to_le_bytes());
        }
        out
    }

    #[tokio::test]
    async fn rejects_cli_args_without_echoing_them() {
        let secret = "super-secret-cli-token";
        let (sink, mut events) = channel_sink();
        let code = run_cli(
            vec![OsString::from(secret)],
            std::io::Cursor::new(Vec::<u8>::new()),
            sink,
        )
        .await;
        assert_ne!(code, ExitCode::SUCCESS);

        let err_ev = events.recv().await.unwrap();
        let end_ev = events.recv().await.unwrap();
        assert_eq!(err_ev["event"], "error");
        assert_eq!(err_ev["fatal"], true);
        assert!(!err_ev.to_string().contains(secret));
        assert_eq!(end_ev["event"], "ended");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_h264_opus_pause_resume_keyframe_and_stop() -> Result<()> {
        let server = TestServer::start().await?;
        let (reader, mut writer) = std::io::pipe()?;
        let (sink, mut events) = channel_sink();

        let helper = tokio::spawn(run_cli(vec![OsString::from("-")], reader, sink));

        let config = json!({
            "host": server.address,
            "pin": server.pin,
            "session": server.session,
            "channel": server.channel,
            "track": 1,
            "audioTrack": 2,
            "audioLane": true,
            "audioEnabled": true,
            "width": 1280,
            "height": 720,
            "fps": 60,
            "requestedKbps": 6000,
            "manual": false,
            "codec": "h264"
        });
        writeln!(writer, "{config}")?;
        writer.flush()?;

        let ready =
            read_event_until(&mut events, Duration::from_secs(5), |e| e["event"] == "ready")
                .await?;
        assert_eq!(ready["track"], 1);
        assert_eq!(ready["codec"], "h264");
        assert!(ready["generation"].as_u64().is_some());

        // Wait for bound game audio status.
        let audio_bound = read_event_until(&mut events, Duration::from_secs(5), |e| {
            e["event"] == "status" && e["audioState"] == "bound"
        })
        .await?;
        assert_eq!(audio_bound["paused"], false);

        // Connect a native QUIC watcher for video track 1 + audio track 2.
        let fp = invite::parse_pin(&server.pin)?;
        let (watch_ep, watch_conn) =
            client::connect_with(&server.address, fp, NativeTransport::Udp).await?;
        let _ = client::publish::member_request(
            &watch_conn,
            &server.session,
            "media",
            json!({"channel": server.channel, "role": {"kind": "watch", "tracks": [1, 2]}}),
        )
        .await?;

        // 1. Pre-keyframe delta must be dropped; keyframe arrives first, then delta arrives intact.
        let annex_b_kf: &[u8] = &[
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0x88,
        ];
        let annex_b_delta: &[u8] = &[0, 0, 0, 1, 0x41, 0x9a, 0x11];
        writer.write_all(&encode_video_frame(false, 1000, annex_b_delta))?;
        writer.write_all(&encode_video_frame(true, 90_000, annex_b_kf))?;
        writer.flush()?;

        let mut kf_stream =
            tokio::time::timeout(Duration::from_secs(3), watch_conn.accept_uni()).await??;
        let kf_unit = media::decode(Bytes::from(kf_stream.read_to_end(256 * 1024).await?))?;
        assert_eq!(kf_unit.codec, Codec::H264);
        assert!(kf_unit.keyframe);
        assert_eq!(kf_unit.rtp_time, 90_000);
        assert_eq!(kf_unit.payload.as_ref(), annex_b_kf);

        writer.write_all(&encode_video_frame(false, 91_500, annex_b_delta))?;
        writer.flush()?;

        let mut delta_stream =
            tokio::time::timeout(Duration::from_secs(3), watch_conn.accept_uni()).await??;
        let delta_unit = media::decode(Bytes::from(delta_stream.read_to_end(256 * 1024).await?))?;
        assert!(!delta_unit.keyframe);
        assert_eq!(delta_unit.rtp_time, 91_500);
        assert_eq!(delta_unit.payload.as_ref(), annex_b_delta);

        // 2. Send 25 ms of stereo 48 kHz Float32 LE PCM (1200 frames -> 2 Opus 10 ms datagrams).
        let pcm = stereo_sine_f32_le(1200);
        writer.write_all(&encode_packet_frame(PKT_AUDIO_PCM, &pcm))?;
        writer.flush()?;
        let audio_dgram =
            tokio::time::timeout(Duration::from_secs(3), watch_conn.read_datagram()).await??;
        let audio_unit = media::decode(audio_dgram)?;
        assert_eq!(audio_unit.track, 2);
        assert_eq!(audio_unit.codec, Codec::Opus);
        assert!(!audio_unit.payload.is_empty());

        // 3. Viewer keyframe feedback reaches stdout JSONL.
        control::request_keyframe(&watch_conn, 1).await?;
        let kf_ev = read_event_until(&mut events, Duration::from_secs(3), |e| {
            e["event"] == "keyframe" && e["reason"] == "viewer"
        })
        .await?;
        assert_eq!(kf_ev["reason"], "viewer");

        // 4. Pause keeps viewer connected, drops frames while paused, never re-sends old frame.
        writer.write_all(&encode_packet_frame(PKT_PAUSE, &[]))?;
        writer.flush()?;
        let paused_ev = read_event_until(&mut events, Duration::from_secs(3), |e| {
            e["event"] == "status" && e["reason"] == "pause" && e["paused"] == true
        })
        .await?;
        assert_eq!(paused_ev["paused"], true);

        let paused_kf: &[u8] = &[0, 0, 0, 1, 0x65, 0xaa, 0xbb];
        writer.write_all(&encode_video_frame(true, 180_000, paused_kf))?;
        writer.flush()?;
        let during_pause =
            tokio::time::timeout(Duration::from_millis(250), watch_conn.accept_uni()).await;
        assert!(
            during_pause.is_err(),
            "no video frame may be sent while paused"
        );
        assert!(
            watch_conn.close_reason().is_none(),
            "viewer must stay connected while paused"
        );

        // 5. Resume emits keyframe feedback, drops deltas until fresh keyframe, delivers fresh keyframe.
        writer.write_all(&encode_packet_frame(PKT_RESUME, &[]))?;
        writer.flush()?;
        let _ = read_event_until(&mut events, Duration::from_secs(3), |e| {
            e["event"] == "keyframe" && e["reason"] == "resume"
        })
        .await?;

        let resumed_kf: &[u8] = &[0, 0, 0, 1, 0x65, 0xcc, 0xdd];
        writer.write_all(&encode_video_frame(false, 200_000, annex_b_delta))?;
        writer.write_all(&encode_video_frame(true, 210_000, resumed_kf))?;
        writer.flush()?;

        let mut stream =
            tokio::time::timeout(Duration::from_secs(3), watch_conn.accept_uni()).await??;
        let resumed_unit = media::decode(Bytes::from(stream.read_to_end(256 * 1024).await?))?;
        assert!(resumed_unit.keyframe);
        assert_eq!(resumed_unit.rtp_time, 210_000);
        assert_eq!(resumed_unit.payload.as_ref(), resumed_kf);

        // 6. Live rate update, format update, and live audio disable.
        let mut rate = Vec::new();
        rate.extend_from_slice(&3_500u32.to_be_bytes());
        rate.push(1);
        writer.write_all(&encode_packet_frame(PKT_RATE_CONFIG, &rate))?;
        writer.flush()?;

        let rate_ev = read_event_until(&mut events, Duration::from_secs(3), |e| {
            e["event"] == "status" && e["requestedKbps"] == 3500 && e["manual"] == true
        })
        .await?;
        assert_eq!(rate_ev["effectiveKbps"], 3500);

        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1920u16.to_be_bytes());
        fmt.extend_from_slice(&1080u16.to_be_bytes());
        fmt.extend_from_slice(&30u16.to_be_bytes());
        writer.write_all(&encode_packet_frame(PKT_VIDEO_FORMAT, &fmt))?;
        writer.flush()?;

        let fmt_ev = read_event_until(&mut events, Duration::from_secs(3), |e| {
            e["event"] == "status" && e["reason"] == "format"
        })
        .await?;
        assert_eq!(fmt_ev["width"], 1920);
        assert_eq!(fmt_ev["height"], 1080);
        assert_eq!(fmt_ev["fps"], 30);

        writer.write_all(&encode_packet_frame(PKT_AUDIO_CONFIG, &[0]))?;
        writer.flush()?;

        let audio_off = read_event_until(&mut events, Duration::from_secs(3), |e| {
            e["event"] == "status" && e["reason"] == "audio" && e["audioState"] == "off"
        })
        .await?;
        assert_eq!(audio_off["audioState"], "off");

        // 7. Clean STOP exits promptly with ended event.
        writer.write_all(&encode_packet_frame(PKT_STOP, &[]))?;
        writer.flush()?;
        let ended =
            read_event_until(&mut events, Duration::from_secs(3), |e| e["event"] == "ended")
                .await?;
        assert_eq!(ended["reason"], "stop");
        assert!(ended["framesSent"].as_u64().unwrap() >= 3);
        assert!(ended["audioPacketsSent"].as_u64().unwrap() >= 2);

        drop(writer);
        let code = tokio::time::timeout(Duration::from_secs(3), helper).await??;
        assert_eq!(code, ExitCode::SUCCESS);

        watch_ep.close(0u8.into(), b"test done");
        server.stop().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audio_off_start_unconfigured_audio_error_keeps_video_and_eof_exits() -> Result<()> {
        let server = TestServer::start().await?;
        let (reader, mut writer) = std::io::pipe()?;
        let (sink, mut events) = channel_sink();

        let helper = tokio::spawn(run_cli(Vec::new(), reader, sink));

        let config = json!({
            "host": server.address,
            "pin": server.pin,
            "session": server.session,
            "channel": server.channel,
            "track": 3,
            "audioEnabled": false,
            "width": 1280,
            "height": 720,
            "fps": 30
        });
        writeln!(writer, "{config}")?;
        writer.flush()?;

        let ready =
            read_event_until(&mut events, Duration::from_secs(5), |e| e["event"] == "ready")
                .await?;
        assert_eq!(ready["audioState"], "off");

        // Trying to enable audio without audioTrack emits non-fatal audio error, keeping video live.
        writer.write_all(&encode_packet_frame(PKT_AUDIO_CONFIG, &[1]))?;
        writer.flush()?;
        let err_ev = read_event_until(&mut events, Duration::from_secs(3), |e| {
            e["event"] == "error" && e["scope"] == "audio"
        })
        .await?;
        assert_eq!(err_ev["fatal"], false);

        // Close stdin abruptly (parent EOF) -> helper exits promptly with reason "eof".
        drop(writer);
        let ended =
            read_event_until(&mut events, Duration::from_secs(3), |e| e["event"] == "ended")
                .await?;
        assert_eq!(ended["reason"], "eof");
        let code = tokio::time::timeout(Duration::from_secs(3), helper).await??;
        assert_eq!(code, ExitCode::SUCCESS);

        server.stop().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bad_pin_connect_error_never_leaks_pin_or_session() -> Result<()> {
        let server = TestServer::start().await?;
        let wrong_pin = if server.pin.starts_with('0') {
            "f".repeat(64)
        } else {
            "0".repeat(64)
        };
        let secret_session = "never-leak-this-mac-session-token-99999999999999";

        let (reader, mut writer) = std::io::pipe()?;
        let (sink, mut events) = channel_sink();
        let helper = tokio::spawn(run_cli(Vec::new(), reader, sink));

        let config = json!({
            "host": server.address,
            "pin": wrong_pin,
            "session": secret_session,
            "channel": server.channel,
            "track": 4,
            "width": 1280,
            "height": 720,
            "fps": 30
        });
        writeln!(writer, "{config}")?;
        writer.flush()?;

        let err_ev = read_event_until(&mut events, Duration::from_secs(5), |e| {
            e["event"] == "error" && e["fatal"] == true
        })
        .await?;
        let end_ev =
            read_event_until(&mut events, Duration::from_secs(3), |e| e["event"] == "ended")
                .await?;
        assert_eq!(end_ev["reason"], "error");
        for ev in [&err_ev, &end_ev] {
            let text = ev.to_string();
            assert!(!text.contains(&wrong_pin), "pin leaked in {text}");
            assert!(!text.contains(secret_session), "session leaked in {text}");
        }

        drop(writer);
        let code = tokio::time::timeout(Duration::from_secs(3), helper).await??;
        assert_ne!(code, ExitCode::SUCCESS);

        server.stop().await;
        Ok(())
    }

    fn make_frame(keyframe: bool, rtp_time: u32, payload: &'static [u8]) -> VideoFramePacket {
        VideoFramePacket {
            keyframe,
            rtp_time,
            payload: Bytes::from_static(payload),
        }
    }

    #[test]
    fn staged_gop_preserves_contiguous_keyframe_and_deltas_within_budget() {
        let mut staged = StagedGop::default();
        let t0 = tokio::time::Instant::now();
        // Leading delta before any keyframe is dropped.
        assert_eq!(staged.push(make_frame(false, 100, &[0x41]), t0), 1);
        // Keyframe + two deltas are staged together with zero drops.
        assert_eq!(staged.push(make_frame(true, 90_000, &[0x65]), t0), 0);
        assert_eq!(
            staged.push(
                make_frame(false, 91_500, &[0x41, 1]),
                t0 + Duration::from_millis(16),
            ),
            0
        );
        assert_eq!(
            staged.push(
                make_frame(false, 93_000, &[0x41, 2]),
                t0 + Duration::from_millis(32),
            ),
            0
        );

        let ready = staged
            .take_ready(t0 + Duration::from_millis(40))
            .expect("contiguous GOP should be ready");
        assert_eq!(ready.len(), 3);
        assert!(ready[0].0.keyframe);
        assert_eq!(ready[0].0.rtp_time, 90_000);
        assert!(!ready[1].0.keyframe);
        assert_eq!(ready[1].0.rtp_time, 91_500);
        assert!(!ready[2].0.keyframe);
        assert_eq!(ready[2].0.rtp_time, 93_000);
    }

    #[test]
    fn staged_gop_discards_whole_gop_on_overflow_or_expired_delta() {
        // Case 1: Overflowing delta invalidates and discards the whole GOP (keyframe included).
        let mut staged = StagedGop::default();
        let t0 = tokio::time::Instant::now();
        assert_eq!(staged.push(make_frame(true, 90_000, &[0x65]), t0), 0);
        for i in 1..MAX_STAGED_FRAMES {
            assert_eq!(
                staged.push(make_frame(false, 90_000 + i as u32 * 1500, &[0x41]), t0),
                0
            );
        }
        // Next delta exceeds MAX_STAGED_FRAMES: drops all staged frames + this delta.
        assert_eq!(
            staged.push(make_frame(false, 120_000, &[0x41]), t0),
            MAX_STAGED_FRAMES as u64 + 1
        );
        assert_eq!(staged.take_ready(t0), Err(0));

        // Case 2: A fresh keyframe resets an invalidated GOP cleanly.
        assert_eq!(staged.push(make_frame(true, 130_000, &[0x65]), t0), 0);
        assert_eq!(staged.push(make_frame(false, 131_500, &[0x41]), t0), 0);
        // Expire the delta (past FRAME_BUDGET = 75ms) while keyframe still has FIRST_KEYFRAME_GRACE:
        // whole GOP must be discarded so the keyframe is never sent without its delta.
        assert_eq!(
            staged.take_ready(t0 + FRAME_BUDGET + Duration::from_millis(5)),
            Err(2)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn format_change_delivers_staged_gop_intact_and_invalidates_on_overflow() -> Result<()> {
        let server = TestServer::start().await?;
        let (reader, mut writer) = std::io::pipe()?;
        let (sink, mut events) = channel_sink();

        let helper = tokio::spawn(run_cli(Vec::new(), reader, sink));

        // Startup declares max 1920x1080, matching a macOS window share start.
        let config = json!({
            "host": server.address,
            "pin": server.pin,
            "session": server.session,
            "channel": server.channel,
            "track": 5,
            "audioEnabled": false,
            "width": 1920,
            "height": 1080,
            "fps": 60
        });
        writeln!(writer, "{config}")?;
        writer.flush()?;

        let _ = read_event_until(&mut events, Duration::from_secs(5), |e| e["event"] == "ready")
            .await?;

        let fp = invite::parse_pin(&server.pin)?;
        let (watch_ep, watch_conn) =
            client::connect_with(&server.address, fp, NativeTransport::Udp).await?;
        let _ = client::publish::member_request(
            &watch_conn,
            &server.session,
            "media",
            json!({"channel": server.channel, "role": {"kind": "watch", "tracks": [5]}}),
        )
        .await?;

        // Establish the watcher past cold-start NEEDS_FIRST gating before testing live format switches.
        writer.write_all(&encode_video_frame(true, 10_000, &[0, 0, 0, 1, 0x65, 0x01]))?;
        writer.flush()?;
        let mut init_stream =
            tokio::time::timeout(Duration::from_secs(3), watch_conn.accept_uni()).await??;
        let init_unit = media::decode(Bytes::from(init_stream.read_to_end(64 * 1024).await?))?;
        assert!(init_unit.keyframe);
        assert_eq!(init_unit.sequence, 0);

        // 1. Send VIDEO_FORMAT (1440x900@60) + keyframe + 2 deltas back-to-back.
        let mut fmt1 = Vec::new();
        fmt1.extend_from_slice(&1440u16.to_be_bytes());
        fmt1.extend_from_slice(&900u16.to_be_bytes());
        fmt1.extend_from_slice(&60u16.to_be_bytes());
        let kf1: &[u8] = &[0, 0, 0, 1, 0x65, 0x11];
        let d1: &[u8] = &[0, 0, 0, 1, 0x41, 0x22];
        let d2: &[u8] = &[0, 0, 0, 1, 0x41, 0x33];
        writer.write_all(&encode_packet_frame(PKT_VIDEO_FORMAT, &fmt1))?;
        writer.write_all(&encode_video_frame(true, 90_000, kf1))?;
        writer.write_all(&encode_video_frame(false, 91_500, d1))?;
        writer.write_all(&encode_video_frame(false, 93_000, d2))?;
        writer.flush()?;

        let fmt1_ev = read_event_until(&mut events, Duration::from_secs(5), |e| {
            e["event"] == "status" && e["reason"] == "format" && e["width"] == 1440
        })
        .await?;
        assert_eq!(fmt1_ev["awaitingKeyframe"], false);

        // Watcher must receive all 3 contiguous frames (kf1, d1, d2) with consecutive sequence numbers.
        let mut got = Vec::new();
        for _ in 0..3 {
            let mut stream =
                tokio::time::timeout(Duration::from_secs(3), watch_conn.accept_uni()).await??;
            got.push(media::decode(Bytes::from(stream.read_to_end(64 * 1024).await?))?);
        }
        got.sort_by_key(|u| u.rtp_time);
        assert_eq!(
            got.iter().map(|u| (u.keyframe, u.sequence, u.rtp_time)).collect::<Vec<_>>(),
            vec![(true, 1, 90_000), (false, 2, 91_500), (false, 3, 93_000)]
        );

        // 2. Send VIDEO_FORMAT (1280x720@30) + keyframe + MAX_STAGED_FRAMES deltas (overflows GOP).
        // The helper must discard the whole partial GOP, stay in awaitingKeyframe, emit keyframe("format"),
        // and drop any following delta until a fresh keyframe arrives.
        let mut fmt2 = Vec::new();
        fmt2.extend_from_slice(&1280u16.to_be_bytes());
        fmt2.extend_from_slice(&720u16.to_be_bytes());
        fmt2.extend_from_slice(&30u16.to_be_bytes());
        writer.write_all(&encode_packet_frame(PKT_VIDEO_FORMAT, &fmt2))?;
        writer.write_all(&encode_video_frame(true, 180_000, &[0, 0, 0, 1, 0x65, 0x44]))?;
        for i in 1..=MAX_STAGED_FRAMES {
            writer.write_all(&encode_video_frame(
                false,
                180_000 + i as u32 * 3000,
                &[0, 0, 0, 1, 0x41, i as u8],
            ))?;
        }
        writer.flush()?;

        let kf_req = read_event_until(&mut events, Duration::from_secs(5), |e| {
            e["event"] == "keyframe" && e["reason"] == "format"
        })
        .await?;
        assert_eq!(kf_req["reason"], "format");

        // Sending a stray delta must be dropped; sending a fresh keyframe recovers cleanly.
        let fresh_kf: &[u8] = &[0, 0, 0, 1, 0x65, 0x99];
        writer.write_all(&encode_video_frame(false, 250_000, d1))?;
        writer.write_all(&encode_video_frame(true, 260_000, fresh_kf))?;
        writer.flush()?;

        let mut stream =
            tokio::time::timeout(Duration::from_secs(3), watch_conn.accept_uni()).await??;
        let recovered = media::decode(Bytes::from(stream.read_to_end(64 * 1024).await?))?;
        assert!(recovered.keyframe);
        assert_eq!(recovered.rtp_time, 260_000);
        assert_eq!(recovered.payload.as_ref(), fresh_kf);

        writer.write_all(&encode_packet_frame(PKT_STOP, &[]))?;
        writer.flush()?;
        let _ = read_event_until(&mut events, Duration::from_secs(3), |e| e["event"] == "ended")
            .await?;

        drop(writer);
        let code = tokio::time::timeout(Duration::from_secs(3), helper).await??;
        assert_eq!(code, ExitCode::SUCCESS);

        watch_ep.close(0u8.into(), b"test done");
        server.stop().await;
        Ok(())
    }
}
