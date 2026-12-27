//! Publish an item chosen in the Windows picker (or the Windows app's own
//! catalogue) on a signed-in media session, with live changes (`publish_live`).
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::Instant,
};

use super::{
    live::{self, Failure, LiveVideo, Readiness},
    selected::{CaptureEvent, SelectedCapture, SelectedEncoder, SelectedSource},
};
use crate::{
    client::{
        Login,
        publish::{VideoPublisher, VideoColor, VideoFormat},
        uplink::Uplink,
    },
    control, frame,
    native_video::encoder::{EncodeTiming, EncodedRate, EncoderConfig, NativeCodec},
    share_bridge::{EncodePeak, NativePipeline},
};

#[derive(Clone, Copy, Debug)]
pub enum CaptureColor {
    Sdr,
    Hdr,
}

#[derive(Clone, Copy)]
pub struct ShareSettings {
    pub fps: u16,
    pub requested_kbps: u32,
    pub color: CaptureColor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShareRateMode {
    #[default]
    Auto,
    Manual,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShareRateStatus {
    pub requested_kbps: u32,
    pub host_grant_kbps: u32,
    pub effective_kbps: u32,
    pub viewer_ceiling_kbps: Option<u32>,
    pub uplink_ceiling_kbps: u32,
    pub sender_uplink_limited: bool,
}

impl ShareRateStatus {
    pub fn from_rates(mode: ShareRateMode, requested: u32, host: u32, uplink: u32, viewer: Option<u32>) -> Self {
        let grant = host.min(requested);
        Self {
            requested_kbps: requested,
            host_grant_kbps: grant,
            viewer_ceiling_kbps: viewer,
            uplink_ceiling_kbps: uplink,
            effective_kbps: match mode {
                ShareRateMode::Auto => uplink.min(grant).min(viewer.unwrap_or(u32::MAX)),
                ShareRateMode::Manual => grant,
            },
            sender_uplink_limited: grant > 0 && uplink < grant,
        }
    }
}

#[derive(Default)]
pub struct ShareRateControl {
    pub mode: ShareRateMode,
    /// Optional subscriber for active encoder targets and a sender uplink warning.
    pub status: Option<watch::Sender<ShareRateStatus>>,
    /// Signal that the first picture WGC delivered encoded to usable output
    /// (a non-empty keyframe), not only that it reached the GPU pipeline.
    pub ready: Option<tokio::sync::oneshot::Sender<()>>,
    /// Identify the selected video to a same-session process-audio publisher.
    pub publication: Option<tokio::sync::oneshot::Sender<crate::client::playback::Publication>>,
}

#[derive(Default, Debug)]
pub struct ShareReport {
    pub frames_sent: u64,
    /// Encoded slots using a new WGC frame and slots repeating the retained texture.
    pub fresh_slots: u64,
    pub repeat_slots: u64,
    /// Slots missed while behind schedule or waiting for a bounded send slot.
    pub skipped_slots: u64,
    /// Last active HDR session's precision mode and reason for a fallback.
    pub hdr_flat_blocks: Option<bool>,
    pub hdr_block_profile: Option<crate::native_video::encoder::HdrBlockProfile>,
    pub hdr_precision_fallback: Option<String>,
    pub missed_delivery: u64,
    pub keyframes_sent: u64,
    pub size_changes: u32,
    pub applied_rate_changes: u64,
    pub lowest_active_rate_kbps: Option<u32>,
    pub last_rate_kbps: Option<u32>,
}

struct Unit {
    encoded_at: Instant,
    sequence: u8,
    timestamp: u32,
    keyframe: bool,
    bytes: Bytes,
    deadline: Instant,
    epoch: u64,
}

fn picture_deadline(origin: Instant, encoding: Duration, startup: bool) -> Instant {
    // At 75+ ms per encode every reference used to expire before submission,
    // forcing another IDR on every slot. Reserve up to 25 ms for transport
    // after a slow encode. Only measured encoder work earns extra time, never
    // time in a queue. Reuse the startup bound without stacking allowances.
    let extra = if startup {
        frame::FIRST_KEYFRAME_GRACE
    } else {
        encoding.saturating_sub(Duration::from_millis(50)).min(frame::FIRST_KEYFRAME_GRACE)
    };
    origin + Duration::from_millis(75) + extra
}

struct Delivery {
    encoded_at: Instant,
    started: Instant,
    completed: Instant,
    deadline: Instant,
    ack: Option<bool>,
}

impl Delivery {
    fn record(&self, stats: &mut NativePipeline, path: &Uplink) {
        stats.max_queue_us = stats.max_queue_us.max(micros(self.started.duration_since(self.encoded_at)));
        if self.started >= self.deadline {
            stats.expired += 1;
        } else if let Some(late) = self.ack {
            stats.delivered += 1;
            stats.late += u32::from(late);
            stats.max_ack_us = stats.max_ack_us.max(micros(self.completed.duration_since(self.started)));
        } else if path.short_budget(self.deadline.duration_since(self.started)) {
            stats.short += 1;
        } else {
            stats.failed += 1;
        }
    }

    fn observe(&self, path: &mut Uplink, grant: u32, bytes: usize) {
        path.confirmed_with_deadline(
            grant, self.started, self.completed, self.deadline, bytes, self.ack,
        );
    }
}

fn micros(d: Duration) -> u32 {
    d.as_micros().min(u32::MAX as u128) as u32
}

fn record_peak(peak: &mut Option<EncodePeak>, elapsed: Duration, rate: Duration, stages: EncodeTiming) {
    let total_us = micros(elapsed);
    if peak.is_none_or(|p| p.total_us < total_us) {
        *peak = Some(EncodePeak {
            total_us,
            rate_us: micros(rate),
            input_us: stages.upload_us.min(u32::MAX.into()) as u32,
            submit_us: stages.submit_us.min(u32::MAX.into()) as u32,
            output_us: stages.bitstream_wait_us.min(u32::MAX.into()) as u32,
        });
    }
}

enum Output {
    Format(VideoFormat),
    Frame(Unit),
    /// Committed live change `seq` switched here: reported to the helper
    /// ([`live::Event::Committed`]) once the format before it was
    /// acknowledged and every earlier picture completed.
    Switched(u64),
}

struct CloseConnection(quinn::Connection);
impl Drop for CloseConnection {
    fn drop(&mut self) {
        self.0.close(0u8.into(), b"end of selected share");
    }
}

/// The live-change link between the capture helper and the capture worker
/// (see [`super::live`]).
pub struct LiveLink {
    pub commands: std::sync::mpsc::Receiver<live::Command<SelectedSource>>,
    pub events: mpsc::UnboundedSender<live::Event>,
}

pub use crate::share_bridge::PauseGate;

/// Send-loop gating state enforcing B1: drop all units while paused, drop any
/// unit encoded before the current resume epoch, and drop post-resume delta
/// frames until a fresh post-resume keyframe arrives.
#[derive(Debug)]
struct SendGateState {
    last_epoch: u64,
    awaiting_keyframe: bool,
}

impl SendGateState {
    fn new(gate: &PauseGate) -> Self {
        Self {
            last_epoch: gate.epoch(),
            awaiting_keyframe: gate.is_paused(),
        }
    }

    fn accept(&mut self, gate: &PauseGate, unit_epoch: u64, keyframe: bool) -> bool {
        if gate.is_paused() {
            self.last_epoch = gate.epoch();
            self.awaiting_keyframe = true;
            return false;
        }
        let current = gate.epoch();
        if current != self.last_epoch {
            self.last_epoch = current;
            self.awaiting_keyframe = true;
        }
        if unit_epoch != current {
            return false;
        }
        if self.awaiting_keyframe {
            if !keyframe {
                return false;
            }
            self.awaiting_keyframe = false;
        }
        true
    }
}

/// How a share starts and what may change while it is live.
pub struct LiveOptions {
    pub codec: NativeCodec,
    /// Frame rate and bitrate must equal the [`ShareSettings`]; the rate
    /// mode replaces [`ShareRateControl::mode`].
    pub video: LiveVideo,
    /// Changes and measurements; without it the share keeps its start
    /// settings and reports nothing.
    pub link: Option<LiveLink>,
    /// Read back a small JPEG of the encoded picture with the measurements
    /// (SDR only).
    pub preview: bool,
    /// Reserve this track for the share's audio with the video join (a
    /// streaming host), audio Off included. `None` joins video only.
    pub audio_lane: Option<u8>,
    /// Shared pause gate checked synchronously across capture, send queue and
    /// in-flight send tasks (N1b B1).
    pub pause_gate: PauseGate,
    /// W170 / N1b I3: whether minimising the shared window pauses capture
    /// (false for known games and game-follow shares).
    pub pause_on_minimize: bool,
}

/// The rate the user asked for, as the worker last applied it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wanted {
    requested_kbps: u32,
    mode: ShareRateMode,
}

impl Wanted {
    fn of(video: &LiveVideo) -> Self {
        Self {
            requested_kbps: video.requested_kbps,
            mode: if video.manual {
                ShareRateMode::Manual
            } else {
                ShareRateMode::Auto
            },
        }
    }
}

impl SelectedSource {
    /// Publish the selected item until the source closes, the caller sends
    /// true or drops its stop sender, or membership/transport is lost. A
    /// resized item updates its existing publication before its next keyframe.
    pub async fn publish(
        &self,
        login: &Login,
        channel: i64,
        track: u8,
        settings: ShareSettings,
        stop: watch::Receiver<bool>,
    ) -> Result<ShareReport> {
        self.publish_with_control(
            login,
            channel,
            track,
            settings,
            stop,
            ShareRateControl::default(),
        )
        .await
    }

    /// Select Manual to retain the requested encoder target when the sender's own
    /// uplink is congested. The host allocation applies in both modes.
    pub async fn publish_with_control(
        &self,
        login: &Login,
        channel: i64,
        track: u8,
        settings: ShareSettings,
        stop: watch::Receiver<bool>,
        control: ShareRateControl,
    ) -> Result<ShareReport> {
        let video = LiveVideo {
            fps: settings.fps,
            requested_kbps: settings.requested_kbps,
            manual: control.mode == ShareRateMode::Manual,
            // The fitted size's short side never exceeds 2160: no cap.
            resolution: 2160,
            // Windows' default for a capture session.
            cursor: true,
            maintain_fps: true,
        };
        let live = LiveOptions {
            codec: NativeCodec::Av1,
            video,
            link: None,
            preview: false,
            audio_lane: None,
            pause_gate: PauseGate::new(false),
            pause_on_minimize: true,
        };
        self.publish_live(login, channel, track, settings, stop, control, live)
            .await
    }

    /// [`Self::publish_with_control`] with a requested resolution, cursor
    /// and "Maintain frame rate", and live changes of the source, frame rate,
    /// resolution, bitrate and rate mode on the same publication (`live`).
    /// The colour (and so the codec profile) is fixed for the publication.
    #[allow(clippy::too_many_arguments)]
    pub async fn publish_live(
        &self,
        login: &Login,
        channel: i64,
        track: u8,
        settings: ShareSettings,
        mut stop: watch::Receiver<bool>,
        mut control: ShareRateControl,
        live: LiveOptions,
    ) -> Result<ShareReport> {
        ensure!(
            (1..=120).contains(&settings.fps) && (1..=1_000_000).contains(&settings.requested_kbps),
            "invalid share rate"
        );
        ensure!(
            live.video.valid()
                && live.video.fps == settings.fps
                && live.video.requested_kbps == settings.requested_kbps,
            "invalid live share settings"
        );
        let mut report = ShareReport::default();
        if *stop.borrow() || stop.has_changed().is_err() {
            return Ok(report);
        }
        let format = video_format(self.size()?, &live.video, settings.color)?;
        ensure!(live.codec == NativeCodec::Av1 || matches!(settings.color, CaptureColor::Sdr),
            "HDR capture requires AV1");
        let join = VideoPublisher::join_video(
            login, channel, track, format, true, live.audio_lane, live.codec.media(),
        );
        let publisher = tokio::select! {
            _ = stop.wait_for(|v| *v) => return Ok(report),
            joined = join => Arc::new(joined?),
        };
        let close = CloseConnection(publisher.connection.clone());
        // Hosts that bind a generation also take live format updates.
        let publication = publisher.publication();
        let formats = publication.is_some();
        let fps_formats = publisher.fps_updates;
        if let (Some(tx), Some(publication)) = (control.publication.take(), publication) {
            let _ = tx.send(publication);
        }
        let granted = control::video_target(&publisher.connection, settings.requested_kbps).await?;
        let (rate_tx, rate_rx) = watch::channel(granted);
        let (grant_tx, mut grant_rx) = watch::channel(granted);
        let (wanted_tx, mut wanted) = watch::channel(Wanted::of(&live.video));
        let idr = Arc::new(AtomicBool::new(true));
        let mut controls = JoinSet::new();
        let (hint_tx, mut hint_rx) = watch::channel(None);
        if publisher.viewer_feedback {
            controls.spawn(downstream(publisher.clone(), hint_tx, grant_rx.clone(), wanted.clone()));
        }
        controls.spawn(feedback(
            publisher.clone(),
            wanted.clone(),
            grant_tx,
            idr.clone(),
        ));
        let (tx, mut rx) = mpsc::channel(2);
        // Never block capture on diagnostics or sample QUIC on every frame.
        let (measurements, mut samples) = mpsc::channel::<live::Measured>(1);
        let mut delivery_stats = NativePipeline::default();
        let mut last_path = publisher.connection.stats().path;
        let mut sample_start = Instant::now();
        let switch_events = live.link.as_ref().map(|l| l.events.clone());
        let pause_gate = live.pause_gate;
        let worker = Worker {
            measurements,
            codec: live.codec,
            source: self.clone(),
            color: settings.color,
            video: live.video,
            published: format,
            formats,
            fps_formats,
            rate: rate_rx,
            wanted: wanted_tx,
            idr: idr.clone(),
            tx,
            ready: control.ready.take(),
            link: live.link,
            preview: live.preview,
            pause_gate: pause_gate.clone(),
            pause_on_minimize: live.pause_on_minimize,
        };
        let worker = tokio::task::spawn_blocking(move || produce(worker));
        let mut sends: JoinSet<(bool, Delivery, usize, u32, bool)> = JoinSet::new();
        let mut send_gate = SendGateState::new(&pause_gate);
        let mut uplink = Uplink::default();
        let mut recovery = ViewerRecovery::default();
        let mut pending_format = None;
        let mut pending_switch = None;
        let mut wanted_open = true;
        let running: Result<()> = async {
            loop {
                // All older units have completed or timed out before the format
                // update. New units stay in the bounded producer queue until
                // the host acknowledges the same publication's new geometry.
                if sends.is_empty() && let Some(next) = pending_format.take() {
                    tokio::select! {
                        _ = stop.wait_for(|v| *v) => break,
                        updated = publisher.update_format(next) => updated?,
                    }
                    report.size_changes += 1;
                }
                // A committed change lands once the host has its format and
                // the pictures before it are done: the app then sends the
                // title, never ahead of the picture.
                if sends.is_empty() && pending_format.is_none() && let Some(seq) = pending_switch.take()
                    && let Some(events) = &switch_events
                {
                    let _ = events.send(live::Event::Committed { seq });
                }
                let host_grant = *grant_rx.borrow_and_update();
                let want = *wanted.borrow_and_update();
                let status = ShareRateStatus::from_rates(want.mode, want.requested_kbps,
                    host_grant, uplink.effective(host_grant), *hint_rx.borrow_and_update());
                // An Auto viewer cap reduces the offered load. Compare ACKs
                // against that offered budget, not the larger host grant.
                let offered = if want.mode == ShareRateMode::Auto {
                    host_grant.min(status.viewer_ceiling_kbps.unwrap_or(u32::MAX))
                } else {
                    host_grant
                };
                if *rate_tx.borrow() != status.effective_kbps {
                    rate_tx.send_replace(status.effective_kbps);
                }
                if recovery.request(Instant::now(), want.mode, status) {
                    idr.store(true, Ordering::Release);
                }
                if let Some(updates) = &control.status {
                    updates.send_if_modified(|previous| {
                        let changed = *previous != status;
                        *previous = status;
                        changed
                    });
                }
                tokio::select! {
                    changed = hint_rx.changed(), if publisher.viewer_feedback => changed.context("viewer feedback ended")?,
                    changed = grant_rx.changed() => changed.context("host allocation subscription ended")?,
                    changed = wanted.changed(), if wanted_open => wanted_open = changed.is_ok(),
                    _ = stop.wait_for(|v| *v) => break,
                    reason = publisher.connection.closed() => bail!("media session ended: {reason}"),
                    Some(status) = controls.join_next() => {
                        status??;
                        bail!("media feedback ended");
                    }
                    Some(mut sample) = samples.recv() => {
                        let now = Instant::now();
                        let path = publisher.connection.stats().path;
                        let mut stats = std::mem::take(&mut delivery_stats);
                        let decisions = uplink.take_decisions();
                        stats.queue_cuts = decisions.queue_cuts;
                        stats.miss_cuts = decisions.miss_cuts;
                        stats.rollbacks = decisions.rollbacks;
                        stats.drains = decisions.drains;
                        stats.span_ms = now.duration_since(sample_start).as_millis().min(u32::MAX.into()) as u32;
                        stats.rtt_ms = path.rtt.as_millis().min(u32::MAX.into()) as u32;
                        stats.sent_packets = path.sent_packets.saturating_sub(last_path.sent_packets).min(u32::MAX.into()) as u32;
                        stats.lost_packets = path.lost_packets.saturating_sub(last_path.lost_packets).min(u32::MAX.into()) as u32;
                        last_path = path;
                        sample_start = now;
                        if let Some(local) = sample.pipeline {
                            stats.peak = local.peak;
                            stats.skipped = local.skipped;
                            stats.fresh = local.fresh;
                            stats.repeats = local.repeats;
                            stats.capture_age_ms = local.capture_age_ms;
                            stats.minimized = local.minimized;
                        }
                        sample.pipeline = Some(stats);
                        if let Some(events) = &switch_events {
                            let _ = events.send(live::Event::Measured(sample));
                        }
                    }
                    Some(done) = sends.join_next() => {
                        let Ok((keyframe, delivery, bytes, submitted_grant, gated_out)) = done else {
                            // Aborted when pause cleared in-flight send tasks.
                            continue;
                        };
                        if gated_out {
                            continue;
                        }
                        delivery.record(&mut delivery_stats, &uplink);
                        if submitted_grant == offered && host_grant == *grant_rx.borrow() {
                            delivery.observe(&mut uplink, submitted_grant, bytes);
                        }
                        if delivery.ack.is_some() {
                            report.frames_sent += 1;
                            report.keyframes_sent += u64::from(keyframe);
                        } else {
                            report.missed_delivery += 1;
                            idr.store(true, Ordering::Release);
                        }
                    }
                    output = rx.recv(), if pending_format.is_none() && pending_switch.is_none() && (sends.len() < 16 || pause_gate.is_paused()) => {
                        let unit = match output {
                            Some(Output::Frame(unit)) => unit,
                            Some(Output::Format(next)) => {
                                pending_format = Some(next);
                                continue;
                            }
                            Some(Output::Switched(seq)) => {
                                pending_switch = Some(seq);
                                continue;
                            }
                            None => break,
                        };
                        let now = Instant::now();
                        if now >= unit.deadline {
                            delivery_stats.expired += 1;
                            delivery_stats.max_queue_us = delivery_stats.max_queue_us.max(micros(now.duration_since(unit.encoded_at)));
                            report.missed_delivery += 1;
                            idr.store(true, Ordering::Release);
                            continue;
                        }
                        // N1b B1: drop queued frames while paused, frames from
                        // before this resume epoch, and deltas before the fresh
                        // post-resume keyframe.
                        if !send_gate.accept(&pause_gate, unit.epoch, unit.keyframe) {
                            if !pause_gate.is_paused() {
                                idr.store(true, Ordering::Release);
                            }
                            continue;
                        }
                        if unit.keyframe {
                            recovery.on_keyframe();
                        }
                        let publisher = publisher.clone();
                        let task_gate = pause_gate.clone();
                        let size = unit.bytes.len() + crate::rtc::media::VIDEO_HEADER;
                        uplink.submitting_frame(offered, now, sends.len(), size);
                        sends.spawn(async move {
                            let started = Instant::now();
                            // Every poll, including a retry after stream credit or
                            // a short write, is inside the same submission gate.
                            let result = task_gate.send_while_live(unit.epoch, publisher.send_confirmed(
                                unit.sequence, unit.timestamp, unit.keyframe, &unit.bytes, unit.deadline,
                            )).await;
                            let gated_out = result.is_none();
                            let ack = result.and_then(Result::ok);
                            let delivery = Delivery {
                                encoded_at: unit.encoded_at,
                                started, completed: Instant::now(), deadline: unit.deadline, ack,
                            };
                            (unit.keyframe, delivery, size, offered, gated_out)
                        });
                    }
                }
            }
            Ok(())
        }
        .await;
        // Receiver closure stops the bounded capture worker on cancellation too.
        drop(rx);
        controls.abort_all();
        sends.abort_all();
        drop(close);
        let result = worker.await?;
        let _ = tokio::time::timeout(Duration::from_secs(2), publisher.endpoint.wait_idle()).await;
        running?;
        let rates = result?;
        report.fresh_slots = rates.fresh;
        report.repeat_slots = rates.repeats;
        report.skipped_slots = rates.skipped;
        report.hdr_flat_blocks = rates.hdr_flat_blocks;
        report.hdr_block_profile = rates.hdr_block_profile;
        report.hdr_precision_fallback = rates.hdr_precision_fallback;
        report.applied_rate_changes = rates.changes;
        report.lowest_active_rate_kbps = rates.lowest_active;
        report.last_rate_kbps = rates.last;
        Ok(report)
    }
}

/// After a substantial viewer-side cut the previous prediction chain may
/// already be lost. Give queued packets time to drain, then refresh once
/// at the reduced rate rather than waiting up to a full GOP for a reference.
#[derive(Default)]
pub struct ViewerRecovery {
    previous: Option<ShareRateStatus>,
    // First step in a cluster of reductions from the same viewer cap.
    falling: Option<(Instant, u32)>,
    pending: Option<Instant>,
    last_request: Option<Instant>,
}

impl ViewerRecovery {
    /// An independent keyframe can satisfy a pending refresh before its
    /// timer expires. Preserve the cooldown on requests already sent.
    pub fn on_keyframe(&mut self) {
        self.pending = None;
    }

    pub fn request(&mut self, now: Instant, mode: ShareRateMode, status: ShareRateStatus) -> bool {
        let active = mode == ShareRateMode::Auto && status.effective_kbps > 0;
        let old = std::mem::replace(&mut self.previous, active.then_some(status));
        let Some(old) = old.filter(|old| active && old.host_grant_kbps == status.host_grant_kbps)
        else {
            self.falling = None;
            self.pending = None;
            return false;
        };
        let rate = status.effective_kbps;
        if status.viewer_ceiling_kbps != Some(rate) || rate > old.effective_kbps {
            self.falling = None;
            self.pending = None;
        } else if rate < old.effective_kbps {
            // A steep drop often arrives in two or three feedback replies.
            // Compare against the rate before the first cut, never against
            // an indefinitely retained peak or a different host grant.
            if self.falling.is_none_or(|(at, _)| now.saturating_duration_since(at) > Duration::from_millis(500)) {
                self.falling = Some((now, old.effective_kbps));
            }
            if self.falling.is_some_and(|(_, from)| u64::from(rate) * 5 <= u64::from(from) * 3)
                && self.last_request.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(2))
            {
                self.pending.get_or_insert(now + Duration::from_millis(100));
            }
        }
        if self.pending.is_some_and(|due| now >= due) {
            self.pending = None;
            self.falling = None;
            self.last_request = Some(now);
            return true;
        }
        false
    }
}

/// Two consecutive low samples are needed before lowering a sender.
/// A recovered path gets at most 25% more per sample. Missing or expired
/// feedback releases the advisory ceiling instead of pinning it indefinitely.
#[derive(Default)]
pub struct Downstream {
    previous: Option<u32>,
    ceiling: Option<u32>,
    // Baseline for the current recovery window and when it may advance.
    constrained: Option<(u32, Instant)>,
    strong_recovery_samples: u8,
    // Measure a sustained jump against the rate at its onset. The normal
    // 10% recovery steps must not move this threshold during confirmation.
    strong_recovery: Option<(Instant, u32)>,
}

impl Downstream {
    pub const POLL: Duration = Duration::from_millis(125);

    /// With a full high-rate grant and live viewer headroom, a single
    /// 125 ms poll gap can fill a short downlink queue. Poll sooner only
    /// while unconstrained, keeping normal recovery and idle cadence.
    pub fn poll_delay(&self, hint: Option<u32>, grant: u32, elapsed: Duration) -> Duration {
        // Count time spent waiting for QUIC against the base interval.
        // On a slow uplink a "fast" poll must never delay the next read.
        let remaining = Self::POLL.saturating_sub(elapsed);
        if self.fast_poll(hint, grant) {
            remaining.min(Duration::from_millis(50))
        } else {
            remaining
        }
    }

    fn fast_poll(&self, hint: Option<u32>, grant: u32) -> bool {
        self.needs_confirmation(hint, grant)
            || (grant >= 6_000
                && self.constrained.is_none()
                && self.ceiling.is_some_and(|kbps| kbps >= grant)
                && hint.is_some_and(|kbps| kbps >= grant))
    }

    /// Recheck a meaningful loss of capacity once, without increasing the
    /// steady polling rate or acting on an unconfirmed drop.
    pub fn needs_confirmation(&self, hint: Option<u32>, grant: u32) -> bool {
        let offered = grant.min(self.ceiling.unwrap_or(u32::MAX));
        // Once constrained, mild probe-overuse dips (e.g. 3.8M -> 2.86M) are
        // often transient single-TWCC artifacts that rebound within one poll;
        // only fast-recheck a fresh collapse of at least 50% while constrained.
        let low = if self.constrained.is_some() {
            offered / 2
        } else {
            offered / 4 * 3
        };
        let Some(v) = hint.filter(|&v| v <= low) else {
            return false;
        };
        match self.previous {
            None => true,
            Some(prev) if prev > low => true,
            // Recheck a steep drop that is still deepening on confirmation.
            Some(prev) => self.ceiling.is_none_or(|c| prev < c) && v <= prev / 8 * 7,
        }
    }

    pub fn sample_for_grant(&mut self, hint: Option<u32>, grant: u32) -> Option<u32> {
        self.sample_at(hint, grant, Instant::now())
    }

    fn sample_at(&mut self, hint: Option<u32>, grant: u32, now: Instant) -> Option<u32> {
        // A probe that barely clears the current payload rate cannot also
        // carry a larger stream plus packet headers and retransmissions.
        // Reserve a fifth on ordinary increases below the grant. After
        // severe cuts require more headroom. Neither limit lowers the
        // current rate on an upward estimate.
        let prior = self.ceiling;
        let previous = self.previous;
        let next = self.sample(hint);
        // After a steep cut, a probe barely clearing the grant is not
        // evidence of spare capacity. Keep a reserve across that
        // boundary and bound each recovery step by elapsed time.
        if let (Some(old), Some(candidate), Some(raw), Some(prev)) =
            (prior, next, hint, previous)
        {
            let confirmed = raw.min(prev);
            // After a deep cut the viewer can probe well above the current
            // payload but plateau just below 125% of the grant. Require a
            // full second of consistent evidence (at least five polls and
            // 1 s elapsed) before returning to the normal 25%-per-step ramp.
            // A single high probe or an estimate merely tracking the 1.5x
            // probe target cannot do it.
            let baseline = self.strong_recovery.map_or(old, |(_, rate)| rate);
            let sustained_headroom = confirmed >= baseline.saturating_mul(2)
                || u64::from(confirmed).saturating_mul(10) >= u64::from(grant).saturating_mul(11);
            // A sustained doubling just below the grant can safely raise
            // the payload under the existing 2/3 reserve. Only a reading
            // at or above the grant may fully release the guard.
            let near_grant = u64::from(confirmed) * 4 >= u64::from(grant) * 3;
            if self.constrained.is_some() && grant > 0 && near_grant && sustained_headroom {
                self.strong_recovery_samples = self.strong_recovery_samples.saturating_add(1);
                self.strong_recovery.get_or_insert((now, old));
            } else {
                self.strong_recovery_samples = 0;
                self.strong_recovery = None;
            }
            let sustained = self.strong_recovery_samples >= 5
                && self
                    .strong_recovery
                    .is_some_and(|(since, _)| now.saturating_duration_since(since) >= Duration::from_secs(1));
            if grant == 0
                || u64::from(confirmed) * 4 >= u64::from(grant) * 5
                || (sustained && confirmed >= grant)
            {
                self.constrained = None;
                self.strong_recovery_samples = 0;
                self.strong_recovery = None;
            } else if candidate <= old.min(grant) / 5 * 3
                || (candidate <= grant / 5 * 3 && old > grant / 5 * 3)
                || (candidate < old && confirmed <= grant / 5 * 3 && old > grant / 5 * 3)
            {
                // Two successive reductions can cross the severe threshold
                // even though neither reduction is steep in isolation, and
                // a confirmed cut whose latest sample already crossed <= 60%
                // of grant must arm the recovery guard even if `old.max(new)`
                // landed just above 60%.
                self.constrained = Some((candidate, now + Duration::from_secs(12)));
            }
            if let Some((base, until)) = &mut self.constrained {
                if now >= *until {
                    // Idle or missed polls cannot accumulate unused increases.
                    *base = old;
                    *until = now + Duration::from_secs(2);
                }
                *base = (*base).min(candidate);
            }
            if candidate > old && (confirmed < grant || self.constrained.is_some()) {
                let mut safe = confirmed / 5 * 4;
                if let Some((floor, _)) = self.constrained {
                    // The viewer probes at 1.5x payload. A shallow rise to
                    // that target is not evidence the payload itself fits.
                    safe = confirmed / 3 * 2;
                    if !sustained {
                        safe = safe.min(floor.saturating_add(floor / 10));
                    }
                }
                self.ceiling = Some(candidate.min(safe.max(old)));
            }
        } else {
            self.constrained = None;
            self.strong_recovery_samples = 0;
            self.strong_recovery = None;
        }
        self.ceiling
    }

    fn sample(&mut self, hint: Option<u32>) -> Option<u32> {
        let sustained = self.previous.zip(hint).map(|(old, new)| {
            // Require agreement in both directions. A single high probe
            // cannot raise the ceiling twice as it passes through the filter.
            match self.ceiling {
                Some(limit) if old > limit && new > limit => old.min(new),
                Some(limit) if old > limit || new > limit => limit,
                _ => old.max(new),
            }
        });
        self.previous = hint;
        self.ceiling = match (self.ceiling, sustained) {
            (Some(old), Some(next)) if old.abs_diff(next) <= old / 20 => Some(old),
            (Some(old), Some(next)) => Some(next.min(old.saturating_add((old / 4).max(1)))),
            (_, next) => next,
        };
        self.ceiling
    }
}

async fn downstream(
    p: Arc<VideoPublisher>,
    hints: watch::Sender<Option<u32>>,
    grant: watch::Receiver<u32>,
    wanted: watch::Receiver<Wanted>,
) -> Result<()> {
    poll_viewer_hints(hints, grant, wanted, move |mode| {
        let p = p.clone();
        async move {
            if mode == ShareRateMode::Auto && p.adaptive_viewer_feedback {
                control::adaptive_viewer_hint(&p.connection).await
            } else {
                control::viewer_hint(&p.connection).await
            }
        }
    }).await
}

async fn poll_viewer_hints<F: Future<Output = Result<Option<u32>>> + Send>(
    hints: watch::Sender<Option<u32>>,
    grant: watch::Receiver<u32>,
    mut wanted: watch::Receiver<Wanted>,
    query: impl Fn(ShareRateMode) -> F,
) -> Result<()> {
    let mut filter = Downstream::default();
    let mut mode = wanted.borrow_and_update().mode;
    let mut open = true;
    let mut due = Instant::now();
    loop {
        // A mode change cancels even a stalled response. Manual still
        // refreshes the gateway's probe headroom, without applying hints.
        let (started, result) = tokio::select! {
            biased;
            changed = wanted.changed(), if open => {
                open = changed.is_ok();
                let next = wanted.borrow_and_update().mode;
                if next != mode {
                    mode = next;
                    filter = Downstream::default();
                    hints.send_if_modified(|previous| previous.take().is_some());
                }
                due = Instant::now();
                continue;
            }
            response = async {
                tokio::time::sleep_until(due).await;
                let started = Instant::now();
                (started, query(mode).await)
            } => response,
        };
        if mode == ShareRateMode::Manual {
            due = Instant::now() + Duration::from_secs(1);
            continue;
        }
        let Ok(hint) = result else {
            due = Instant::now() + Downstream::POLL;
            continue;
        };
        let current = *grant.borrow();
        due = Instant::now() + filter.poll_delay(hint, current, started.elapsed());
        let ceiling = filter.sample_for_grant(hint, current);
        hints.send_if_modified(|previous| {
            let changed = *previous != ceiling;
            *previous = ceiling;
            changed
        });
    }
}

/// Keep the host allocation for the requested rate current. A live change
/// of the request asks the host again at once.
async fn feedback(
    p: Arc<VideoPublisher>,
    mut wanted: watch::Receiver<Wanted>,
    rate: watch::Sender<u32>,
    idr: Arc<AtomicBool>,
) -> Result<()> {
    let conn = &p.connection;
    let mut open = true;
    loop {
        let requested = wanted.borrow_and_update().requested_kbps;
        let previous = *rate.borrow();
        tokio::select! {
            result = control::next_video_update(conn, requested, previous) => {
                let (key, grant) = result?;
                rate.send_replace(grant.min(requested));
                if key {
                    idr.store(true, Ordering::Release);
                }
            }
            changed = wanted.changed(), if open => {
                open = changed.is_ok();
                let next = wanted.borrow().requested_kbps;
                if open && next != requested {
                    rate.send_replace(control::video_target(conn, next).await?.min(next));
                }
            }
        }
    }
}

#[derive(Default)]
struct Rates {
    changes: u64,
    lowest_active: Option<u32>,
    last: Option<u32>,
    fresh: u64,
    repeats: u64,
    skipped: u64,
    hdr_flat_blocks: Option<bool>,
    hdr_block_profile: Option<crate::native_video::encoder::HdrBlockProfile>,
    hdr_precision_fallback: Option<String>,
}

struct SlotClock {
    start: Instant,
    rtp_origin: u64,
    fps: u32,
    next: u64,
    earliest: Instant,
}

impl SlotClock {
    fn due(&self, slot: u64) -> Instant {
        let nanos = (u128::from(slot) * 1_000_000_000).div_ceil(u128::from(self.fps));
        self.start + Duration::from_nanos(nanos as u64)
    }

    // A just-late WGC frame should use its original slot instead of
    // encoding a duplicate and then overwriting the late frame next tick.
    // Bound the wait to less than half a slot so we never move the clock.
    fn ready_at(&self, fresh: bool) -> Instant {
        let delay = if fresh { Duration::ZERO } else {
            Duration::from_nanos(480_000_000 / u64::from(self.fps)).min(Duration::from_millis(8))
        };
        (self.due(self.next) + delay).max(self.earliest)
    }

    fn take(&mut self, now: Instant) -> Option<(Instant, u64, u64)> {
        if now < self.earliest {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.start);
        let slot = (elapsed.as_nanos() * u128::from(self.fps) / 1_000_000_000) as u64;
        let skipped = slot.checked_sub(self.next)?;
        self.next = slot + 1;
        // A late tick near the next boundary must not cause a back-to-back encode.
        self.earliest = now + Duration::from_nanos(500_000_000 / u64::from(self.fps));
        Some((
            self.due(slot),
            self.rtp_origin + slot * 90_000 / u64::from(self.fps),
            skipped,
        ))
    }
}

/// The format to declare for a pipeline encoding `format` on a publication
/// that declared `published`: a host without frame-rate updates keeps the
/// declared frame rate (it refuses a new one and would end the share).
fn announced_format(format: VideoFormat, published: VideoFormat, fps_updates: bool) -> VideoFormat {
    if fps_updates {
        format
    } else {
        VideoFormat { fps: published.fps, ..format }
    }
}

/// A shell animation or a very small window can fall below NVENC's minimum.
/// Check the actual fitted picture, including the even-pixel crop.
pub(super) fn resize_fits(size: (u32, u32), resolution: u16, minimum: (u32, u32)) -> bool {
    super::resize::fitted_size(size).is_ok_and(|fitted| {
        let (width, height) = live::encoded_size(fitted, resolution);
        width >= minimum.0 && height >= minimum.1
    })
}

/// The published format for `size` at the requested resolution.
fn video_format(size: (u32, u32), video: &LiveVideo, color: CaptureColor) -> Result<VideoFormat> {
    let (width, height) = live::encoded_size(super::resize::fitted_size(size)?, video.resolution);
    Ok(VideoFormat {
        width: width.try_into()?,
        height: height.try_into()?,
        fps: video.fps,
        color: match color {
            CaptureColor::Sdr => VideoColor::Sdr,
            CaptureColor::Hdr => VideoColor::Hdr,
        },
    })
}

fn start_capture(source: SelectedSource, color: CaptureColor, fps: u16) -> Result<SelectedCapture> {
    // WGC's minimum interval is a throttle. Present events quantized to
    // display refresh can be much closer together than the source period.
    // Leave room for those events. SlotClock still bounds NVENC and RTP.
    let capture_fps = (u32::from(fps) * 4).min(240);
    match color {
        CaptureColor::Sdr => source.start(capture_fps),
        CaptureColor::Hdr => source.start_hdr(capture_fps),
    }
}

fn live_encoder_config(codec: NativeCodec, format: VideoFormat, kbps: u32) -> Result<EncoderConfig> {
    let config = EncoderConfig {
        width: format.width.into(),
        height: format.height.into(),
        fps: format.fps.into(),
        kbps,
        // A scheduled HEVC IDR spends a single frame's low-delay budget
        // rebuilding the whole picture. This visibly resets detail every
        // second. Keep references until a join, repair or source change
        // asks for a fresh IDR. Zero selects NVENC's infinite GOP.
        gop: match (codec, format.color) {
            (NativeCodec::Hevc, VideoColor::Sdr) => 0,
            _ => format.fps.into(),
        },
    };
    if format.color == VideoColor::Hdr {
        config.with_live_hdr_gop()
    } else {
        Ok(config)
    }
}

fn build_encoder(
    codec: NativeCodec,
    capture: &SelectedCapture,
    color: CaptureColor,
    video: &LiveVideo,
) -> Result<(SelectedEncoder, VideoFormat)> {
    let format = video_format(capture.size(), video, color)?;
    let config = live_encoder_config(codec, format, video.requested_kbps)?;
    let encoder = capture.scaled_encoder_for(config, codec)?;
    Ok((encoder, format))
}

/// The capture clock and arrival of a retained picture.
#[derive(Clone, Copy)]
struct Picture {
    time_100ns: u64,
    at: Instant,
}

/// A replacement capture and encoder, built while the original stays live.
struct Prepared {
    capture_epoch: u64,
    source: SelectedSource,
    capture: SelectedCapture,
    encoder: Option<(SelectedEncoder, VideoFormat)>,
    picture: Option<Picture>,
    video: LiveVideo,
}

struct Preparer {
    gate: PauseGate,
    codec: NativeCodec,
    current: SelectedSource,
    color: CaptureColor,
}

impl live::Preparer for Preparer {
    type Source = SelectedSource;
    type Prepared = Prepared;

    fn source_committed(&mut self) {
        self.gate.advance_still_source();
    }

    fn start(&mut self, source: Option<SelectedSource>, video: &LiveVideo) -> Result<Prepared, Failure> {
        let capture_epoch = self.gate.epoch();
        let source = source.unwrap_or_else(|| self.current.clone());
        let capture = start_capture(source.clone(), self.color, video.fps).map_err(|_| Failure::Source)?;
        capture.set_cursor(video.cursor);
        let encoder = build_encoder(self.codec, &capture, self.color, video).map_err(|_| Failure::Source)?;
        Ok(Prepared {
            capture_epoch,
            source,
            capture,
            encoder: Some(encoder),
            picture: None,
            video: *video,
        })
    }

    fn poll(&mut self, p: &mut Prepared) -> Readiness {
        let resized = match p.capture.next_frame(Duration::ZERO) {
            Ok(CaptureEvent::Frame(frame)) => {
                let (Some((encoder, _)), Ok(time_100ns)) =
                    (p.encoder.as_mut(), u64::try_from(frame.system_relative_100ns))
                else {
                    return Readiness::Lost;
                };
                if encoder.retain_frame(&frame).is_err() {
                    return Readiness::Lost;
                }
                p.picture = Some(Picture {
                    time_100ns,
                    at: Instant::now(),
                });
                return Readiness::Ready;
            }
            Ok(CaptureEvent::Resized(..)) => true,
            Ok(CaptureEvent::Timeout) => false,
            Ok(CaptureEvent::Closed) | Err(_) => return Readiness::Lost,
        };
        if resized {
            // Encode the new size from its first picture.
            p.encoder = build_encoder(self.codec, &p.capture, self.color, &p.video).ok();
            if p.encoder.is_none() {
                return Readiness::Lost;
            }
        }
        Readiness::Waiting
    }
}

/// Whether an encoded unit shows the share works (WP14 item 29): readiness
/// waits for the first picture to come out of the encoder as a keyframe a
/// viewer can start from, so a share whose encoder fails or yields nothing
/// on its first picture never reports ready.
fn usable_first_unit(keyframe: bool, bytes: &[u8]) -> bool {
    keyframe && !bytes.is_empty()
}

/// Report readiness once, after `usable` encoded output.
fn ready_on(ready: &mut Option<tokio::sync::oneshot::Sender<()>>, usable: bool) {
    if usable && let Some(tx) = ready.take() {
        let _ = tx.send(());
    }
}

/// Everything the blocking capture worker owns.
struct Worker {
    measurements: mpsc::Sender<live::Measured>,
    codec: NativeCodec,
    source: SelectedSource,
    color: CaptureColor,
    video: LiveVideo,
    published: VideoFormat,
    formats: bool,
    /// The host takes a new frame rate in a format update (`format_fps`).
    /// An older host refuses one, so the publication keeps declaring its
    /// frame rate while the pictures come at the new rate (the media clock
    /// carries the timing).
    fps_formats: bool,
    rate: watch::Receiver<u32>,
    wanted: watch::Sender<Wanted>,
    idr: Arc<AtomicBool>,
    tx: mpsc::Sender<Output>,
    ready: Option<tokio::sync::oneshot::Sender<()>>,
    link: Option<LiveLink>,
    preview: bool,
    pause_gate: PauseGate,
    pause_on_minimize: bool,
}

/// The worker changes policy at the same instant it installs the replacement.
/// Always report a cleared blocker, even when the new source is exempt from
/// further polling. Restore never opens the pause gate.
#[derive(Default)]
struct MinimizeWatch {
    enabled: bool,
    minimized: bool,
    next: Option<std::time::Instant>,
}

impl MinimizeWatch {
    fn check(
        &mut self,
        now: std::time::Instant,
        replacement: Option<bool>,
        minimized: impl FnOnce() -> Option<bool>,
    ) -> Option<bool> {
        if let Some(enabled) = replacement {
            self.enabled = enabled;
        } else if !self.enabled || self.next.is_some_and(|next| now < next) {
            return None;
        }
        self.next = Some(now + Duration::from_millis(200));
        let current = self.enabled && minimized().unwrap_or(false);
        (std::mem::replace(&mut self.minimized, current) != current).then_some(current)
    }
}

fn produce(mut w: Worker) -> Result<Rates> {
    let _timer_period = super::generated::TimerPeriodGuard::acquire();
    let mut rates = Rates::default();
    #[cfg(test)]
    let mut captures = 0u64;
    let mut previous_timestamp = None::<u64>;
    let mut active = 0;
    let mut first_after_pause = true;
    let mut sequence = 0u8;
    let mut clock: Option<SlotClock> = None;
    let mut switcher = live::Switcher::new(w.video, w.formats);
    let mut preparer = Preparer {
        gate: w.pause_gate.clone(),
        codec: w.codec,
        current: w.source.clone(),
        color: w.color,
    };
    let mut handover: Option<Prepared> = None;
    // A committed replacement, reported once its format went out.
    let mut switched_to: Option<u64> = None;
    let hdr = matches!(w.color, CaptureColor::Hdr);
    // Start paused until the desktop bridge signals that a preview frame is
    // actually visible, so hidden/minimized shares pay zero preview cost.
    let mut preview_wanted = false;
    // When following a game launched from a separate client (e.g. LoL), hold
    // the share open briefly if the game window exits so the shell can switch
    // back to the client without dropping viewers.
    let mut follow_grace = false;
    let mut minimize = MinimizeWatch::default();
    let mut replacement_policy = Some(w.pause_on_minimize);
    while !w.tx.is_closed() {
        let video = *switcher.current();
        // A committed replacement already holds its first picture; otherwise
        // restart capture on the same item so Windows supplies a complete
        // initial texture even when the resized window is stationary.
        let capture_epoch = handover.as_ref().map_or_else(|| w.pause_gate.epoch(), |p| p.capture_epoch);
        let (mut capture, mut encoder, format, picture) = match handover.take() {
            Some(p) => {
                preparer.current = p.source;
                let (encoder, format) = p.encoder.context("prepared share without an encoder")?;
                (p.capture, encoder, format, p.picture)
            }
            None => {
                let capture = start_capture(preparer.current.clone(), w.color, video.fps)?;
                capture.set_cursor(video.cursor);
                let (encoder, format) = build_encoder(w.codec, &capture, w.color, &video)?;
                (capture, encoder, format, None)
            }
        };
        if let Some(link) = &w.link
            && let Some(value) = minimize.check(std::time::Instant::now(), replacement_policy.take(), || {
                preparer.current.minimized()
            })
        {
            w.pause_gate.set_minimized(value);
            let _ = link.events.send(live::Event::Minimized(value));
        }
        let mut pacing = live::Pacing::default();
        // The correction belongs to this encoder. A replacement source can
        // have a different size and frame rate even at the same grant.
        let mut encoded_rate = EncodedRate::default();
        let fps = u32::from(video.fps);
        let announced = announced_format(format, w.published, w.fps_formats);
        if announced != w.published {
            if w.tx.blocking_send(Output::Format(announced)).is_err() {
                return Ok(rates);
            }
            w.published = announced;
        }
        if let Some(seq) = switched_to.take()
            && w.tx.blocking_send(Output::Switched(seq)).is_err()
        {
            return Ok(rates);
        }
        if clock.as_ref().is_some_and(|c| c.fps != fps) {
            clock = None;
        }
        if hdr {
            rates.hdr_flat_blocks = Some(encoder.backend().uses_hdr_flat_blocks());
            rates.hdr_block_profile = encoder.backend().hdr_block_profile();
            rates.hdr_precision_fallback = encoder
                .backend()
                .hdr_precision_fallback_reason()
                .map(str::to_owned);
        }
        let mut preview: Option<super::resize::Preview> = None;
        let mut preview_failed = !w.preview;
        let preview_pixels = if hdr {
            super::SourcePixels::ScRgb16
        } else {
            super::SourcePixels::Bgra8
        };
        let mut preview_pacer = live::PreviewPacer::new_paused(live::PREVIEW_INTERVAL);
        preview_pacer.set_enabled(preview_wanted);
        let preview_encoder = w
            .link
            .as_ref()
            .filter(|_| !preview_failed)
            .map(|l| live::PreviewEncoder::new(l.events.clone()));
        let mut have_picture = picture.is_some();
        let mut undersized = false;
        // A source/size handover must not label previous frames with the new size.
        let mut meter = live::FpsMeter::new(std::time::Instant::now());
        let mut peak = None;
        let mut previous_slots = (rates.skipped, rates.fresh, rates.repeats);
        let mut dirty = have_picture;
        let mut preview_dirty = have_picture;
        // A reconfiguration, a switch or a new capture epoch drops both
        // the demand and any GPU work issued for the old picture.
        let mut still = live::StillRequest::default();
        let mut capture_time_100ns = picture.map_or(0, |p| p.time_100ns);
        let mut captured_at = picture.map_or_else(Instant::now, |p| p.at);
        let mut first_at_size = true;
        'frames: while !w.tx.is_closed() {
            let mut paused = w.pause_gate.is_paused();
            if !paused && !w.pause_gate.allows(capture_epoch) {
                // A prepared picture or a frame still in the WGC pool can
                // predate Resume. Restart on the same verified item, even if
                // an entire pause/resume passed between worker polls.
                first_after_pause = true;
                clock = None;
                break 'frames;
            }
            if let Some(link) = &w.link {
                let now = std::time::Instant::now();
                if let Some(value) = minimize.check(now, None, || preparer.current.minimized()) {
                    w.pause_gate.set_minimized(value);
                    paused = w.pause_gate.is_paused();
                    let _ = link.events.send(live::Event::Minimized(value));
                }
                // Local preview follows tile visibility. A consented room
                // still requests exactly one additional GPU readback.
                if !paused
                    && have_picture
                    && !preview_failed
                    && let Some(preview_enc) = &preview_encoder
                {
                    if let Some(p) = preview.as_mut()
                        && p.has_pending()
                    {
                        match p.poll() {
                            Ok(Some((rgba, size))) => {
                                if let Some(reply) = still.take() {
                                    if preview_wanted {
                                        preview_enc.submit_rgba(rgba.clone(), size);
                                    }
                                    let _ = reply.send((rgba, size));
                                } else if preview_wanted {
                                    preview_enc.submit_rgba(rgba, size);
                                }
                            }
                            Ok(None) => {}
                            Err(err) => {
                                eprintln!("noise-probe: local preview readback failed: {err:#}");
                                preview_failed = true;
                            }
                        }
                    }
                    if !preview_failed
                        && !preview.as_ref().is_some_and(super::resize::Preview::has_pending)
                        && (still.wanted() || (preview_wanted && preview_pacer.due(now, preview_dirty)))
                    {
                        let made = match preview.as_mut() {
                            Some(p) => Ok(p),
                            None => super::resize::Preview::new(
                                capture.device(),
                                capture.context(),
                                (format.width.into(), format.height.into()),
                                preview_pixels,
                            )
                            .map(|p| preview.insert(p)),
                        };
                        match made.and_then(|p| p.enqueue(encoder.retained_texture())) {
                            Ok(true) => {
                                still.enqueued();
                                preview_dirty = false;
                            }
                            Ok(false) => {}
                            Err(err) => {
                                eprintln!("noise-probe: local preview capture failed: {err:#}");
                                preview_failed = true;
                            }
                        }
                    }
                }
                // Measurements, about once a second.
                if let Some(mut sample) = meter.sample(now, format.width.into(), format.height.into()) {
                    sample.pipeline = Some(NativePipeline {
                        peak: peak.take(),
                        skipped: (rates.skipped - previous_slots.0).min(u32::MAX.into()) as u32,
                        fresh: (rates.fresh - previous_slots.1).min(u32::MAX.into()) as u32,
                        repeats: (rates.repeats - previous_slots.2).min(u32::MAX.into()) as u32,
                        capture_age_ms: now.saturating_duration_since(captured_at.into_std())
                            .as_millis().min(u32::MAX.into()) as u32,
                        minimized: preparer.current.minimized(),
                        ..Default::default()
                    });
                    previous_slots = (rates.skipped, rates.fresh, rates.repeats);
                    let _ = w.measurements.try_send(sample);
                }
                // Live changes: prepare beside the running pipeline, switch
                // on commit.
                let mut events = switcher.tick(&mut preparer, now);
                let mut switched = None;
                while let Ok(command) = link.commands.try_recv() {
                    if let live::Command::Preview { enabled } = command {
                        preview_wanted = enabled;
                        preview_pacer.set_enabled(enabled);
                        if enabled && have_picture {
                            preview_dirty = true;
                        }
                        continue;
                    }
                    if let live::Command::Still { stamp, reply } = command {
                        if stamp.epoch == capture_epoch && w.pause_gate.allows(capture_epoch)
                            && stamp == w.pause_gate.still_stamp() && !preview_failed
                        {
                            still.request(reply);
                        }
                        continue;
                    }
                    if let live::Command::FollowGrace { enabled } = command {
                        follow_grace = enabled;
                        continue;
                    }
                    let (more, switch) = switcher.command(&mut preparer, command, now);
                    events.extend(more);
                    if switch.is_some() {
                        switched = switch;
                        break;
                    }
                }
                for event in events {
                    let _ = link.events.send(event);
                }
                if let Some(switch) = switched {
                    w.wanted.send_replace(Wanted::of(&switch.video));
                    match switch.prepared {
                        Some(prepared) => {
                            replacement_policy = switch.pause_on_minimize;
                            handover = Some(prepared);
                            switched_to = Some(switch.seq);
                            break 'frames;
                        }
                        None => {
                            capture.set_cursor(switch.video.cursor);
                            if w.tx.blocking_send(Output::Switched(switch.seq)).is_err() {
                                return Ok(rates);
                            }
                        }
                    }
                }
            }
            let video = *switcher.current();
            let wait = clock
                .as_ref()
                .filter(|_| have_picture)
                .map(|c| {
                    c.ready_at(dirty)
                        .saturating_duration_since(Instant::now())
                })
                .unwrap_or(Duration::from_millis(16))
                .min(Duration::from_millis(16));
            match capture.next_frame(wait)? {
                CaptureEvent::Closed => {
                    if !follow_grace {
                        return Ok(rates);
                    }
                    let Some(link) = &w.link else {
                        return Ok(rates);
                    };
                    let _ = link.events.send(live::Event::SourceClosed);
                    // Keep the publication for up to 30 s across either side
                    // of a lobby/match handover, including a recreated HWND or
                    // slow "Close client during game" relaunch.
                    const FOLLOW_CLOSE_GRACE: Duration = Duration::from_secs(30);
                    let grace_until = std::time::Instant::now() + FOLLOW_CLOSE_GRACE;
                    let mut switched_back = None;
                    while !w.tx.is_closed() && std::time::Instant::now() < grace_until {
                        let now = std::time::Instant::now();
                        let mut events = switcher.tick(&mut preparer, now);
                        while let Ok(command) = link.commands.try_recv() {
                            match command {
                                live::Command::Preview { enabled } => {
                                    preview_wanted = enabled;
                                    preview_pacer.set_enabled(enabled);
                                    continue;
                                }
                                live::Command::FollowGrace { enabled } => {
                                    follow_grace = enabled;
                                    if !enabled {
                                        return Ok(rates);
                                    }
                                    continue;
                                }
                                other => {
                                    let (more, switch) = switcher.command(&mut preparer, other, now);
                                    events.extend(more);
                                    if switch.is_some() {
                                        switched_back = switch;
                                        break;
                                    }
                                }
                            }
                        }
                        for event in events {
                            let _ = link.events.send(event);
                        }
                        if let Some(switch) = switched_back.take() {
                            w.wanted.send_replace(Wanted::of(&switch.video));
                            match switch.prepared {
                                Some(prepared) => {
                                    replacement_policy = switch.pause_on_minimize;
                                    handover = Some(prepared);
                                    switched_to = Some(switch.seq);
                                    break 'frames;
                                }
                                None => {
                                    // The old capture is already closed; settle the
                                    // quality/cursor-only commit so the page does not
                                    // hang while we keep waiting for a source switch.
                                    if w.tx.blocking_send(Output::Switched(switch.seq)).is_err() {
                                        return Ok(rates);
                                    }
                                }
                            }
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    return Ok(rates);
                }
                CaptureEvent::Resized(width, height) => {
                    if resize_fits((width, height), video.resolution, encoder.backend().minimum_size()) {
                        break;
                    }
                    // This is still the same selected source. Keep its last
                    // texture and clock until a usable size arrives. A real
                    // source switch starts with its own prepared picture.
                    undersized = true;
                }
                CaptureEvent::Frame(_) if undersized || paused => {}
                CaptureEvent::Frame(f) => {
                    encoder.retain_frame(&f)?;
                    meter.captured();
                    #[cfg(test)]
                    { captures += 1; }
                    have_picture = true;
                    capture_time_100ns =
                        u64::try_from(f.system_relative_100ns).context("invalid capture clock")?;
                    captured_at = Instant::now();
                    dirty = true;
                    preview_dirty = true;
                }
                CaptureEvent::Timeout => {}
            }
            if paused || !w.pause_gate.allows(capture_epoch) {
                pacing = live::Pacing::default();
                clock = None;
                continue;
            }
            let requested = video.requested_kbps;
            let grant = (*w.rate.borrow()).min(requested);
            if grant != active {
                rates.changes += 1;
                rates.last = Some(grant);
                if grant > 0 {
                    rates.lowest_active = Some(rates.lowest_active.map_or(grant, |n| n.min(grant)));
                }
                if active == 0 {
                    first_after_pause = true;
                    w.idr.store(true, Ordering::Release);
                }
                active = grant;
            }
            if grant == 0 {
                pacing = live::Pacing::default();
                // Nothing goes out without a rate, but readiness still
                // needs the first picture encoded: one keyframe, kept here.
                // The next sent picture is a keyframe anyway (a pause ends
                // with one).
                if have_picture && w.ready.is_some() {
                    let payload = encoder.encode_cached(true)?;
                    ready_on(&mut w.ready, usable_first_unit(encoder.last_keyframe(), &payload));
                }
                clock = None;
                continue;
            }
            if !have_picture {
                continue;
            }
            let now = Instant::now();
            let clock = clock.get_or_insert_with(|| {
                // Anchor on WGC's system-relative clock, including time spent holding
                // the latest texture while the stream had no viewers.
                let age = now.saturating_duration_since(captured_at).as_nanos() / 100;
                let rtp = ((u128::from(capture_time_100ns) + age) * 9 / 1000) as u64;
                SlotClock {
                    start: now,
                    earliest: now,
                    rtp_origin: rtp.max(previous_timestamp.map_or(0, |v| v + 1)),
                    fps,
                    next: 0,
                }
            });
            if !dirty && now < clock.ready_at(false) {
                continue;
            }
            let Some((due, timestamp, skipped)) = clock.take(now) else {
                continue;
            };
            rates.skipped += skipped;
            // "Maintain frame rate" off: every other slot under pressure.
            let divisor = pacing.divisor(video.maintain_fps, video.fps, grant, requested, now.into_std());
            if divisor > 1 && !(clock.next - 1).is_multiple_of(u64::from(divisor)) {
                continue;
            }
            let unit_epoch = capture_epoch;
            if !w.pause_gate.allows(unit_epoch) {
                continue;
            }
            let Ok(permit) = w.tx.try_reserve() else {
                rates.skipped += 1;
                continue;
            };
            let force = w.idr.swap(false, Ordering::AcqRel) || first_at_size || first_after_pause;
            // CBR is approximate on busy content. Apply the same bounded
            // payload correction to every codec, including SDR AV1, where
            // six copies of a 7.5 Mbps target sustained nearly 49 Mbps.
            let target = encoded_rate.target(grant, first_after_pause);
            let encode_kbps = if first_after_pause {
                if hdr {
                    encoder.backend().cold_start_kbps(target)
                } else {
                    target.min((10_000 * fps / 120).max(1))
                }
            } else {
                crate::native_video::encoder::cold_reference_kbps(target, fps, clock.next - 1)
            };
            // The encoder budgets per picture at its configured rate.
            let encoding = std::time::Instant::now();
            encoder.set_bitrate(encode_kbps.saturating_mul(divisor))?;
            let rate_time = encoding.elapsed();
            let payload = encoder.encode_cached(force)?;
            if !w.pause_gate.allows(unit_epoch) {
                continue;
            }
            let encoded_at = Instant::now();
            let elapsed = encoded_at.into_std().saturating_duration_since(encoding);
            record_peak(&mut peak, elapsed, rate_time, encoder.backend().last_timing());
            meter.frame(payload.len(), elapsed);
            if encode_kbps == target {
                encoded_rate.observe(payload.len() + crate::rtc::media::VIDEO_HEADER, fps / divisor);
            }
            let key = encoder.last_keyframe();
            previous_timestamp = Some(timestamp);
            let deadline = picture_deadline(
                if dirty && !force { captured_at } else { due },
                elapsed,
                (first_after_pause || first_at_size) && key,
            );
            ready_on(&mut w.ready, usable_first_unit(key, &payload));
            permit.send(Output::Frame(Unit {
                encoded_at,
                sequence,
                timestamp: timestamp as u32,
                keyframe: key,
                bytes: payload,
                deadline,
                epoch: unit_epoch,
            }));
            first_at_size = false;
            first_after_pause = false;
            sequence = sequence.wrapping_add(1);
            if dirty {
                rates.fresh += 1;
            } else {
                rates.repeats += 1;
            }
            #[cfg(test)]
            if (rates.fresh + rates.repeats).is_multiple_of(u64::from(fps))
                && std::env::var_os("NOISE_TEST_TRACE_PIXELS").is_some()
            {
                eprintln!("capture_totals={}", serde_json::json!({
                    "captures": captures, "fresh": rates.fresh,
                    "repeats": rates.repeats, "skipped": rates.skipped
                }));
            }
            dirty = false;
        }
    }
    Ok(rates)
}

#[cfg(test)]
#[path = "share/browser_fixture.rs"]
mod browser_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_a_minimized_window_recomputes_the_blocker_before_the_next_poll() {
        let mut watch = MinimizeWatch::default();
        let now = std::time::Instant::now();
        assert_eq!(watch.check(now, Some(true), || Some(true)), Some(true));
        // A game is exempt immediately, even before a format ACK.
        assert_eq!(watch.check(now, Some(false), || panic!("game")), Some(false));
        assert_eq!(watch.check(now, Some(true), || Some(true)), Some(true));
        assert_eq!(watch.check(now, Some(true), || Some(false)), Some(false));
        assert_eq!(watch.check(now, Some(true), || Some(true)), Some(true));
        let restore = now + Duration::from_millis(200);
        assert_eq!(watch.check(restore, None, || Some(false)), Some(false));
    }

    #[test]
    fn only_live_sdr_hevc_uses_an_infinite_gop_at_the_requested_rate() -> Result<()> {
        for fps in [30, 60, 120] {
            let format = VideoFormat { width: 2560, height: 1440, fps, color: VideoColor::Sdr };
            for codec in NativeCodec::PREFERENCE {
                let c = live_encoder_config(codec, format, 15_000)?;
                assert_eq!((c.width, c.height, c.fps, c.kbps), (2560, 1440, u32::from(fps), 15_000));
                assert_eq!(c.gop, if codec == NativeCodec::Hevc { 0 } else { c.fps });
            }
        }
        Ok(())
    }

    #[test]
    fn native_pipeline_keeps_one_real_frame_and_separates_misses() {
        let mut peak = None;
        let ms = Duration::from_millis;
        for (total, input, output) in [(12, 1000, 10000), (211, 208000, 1700), (80, 2000, 76000)] {
            record_peak(&mut peak, ms(total), ms(1), EncodeTiming {
                upload_us: input, bitstream_wait_us: output, submit_us: 200, total_us: 0,
            });
        }
        let p = peak.unwrap();
        assert_eq!((p.total_us, p.input_us, p.output_us), (211000, 208000, 1700));
        let mut stats = NativePipeline::default();
        let start = Instant::now();
        for (budget, ack) in [(0, None), (2, None), (60, None), (10, Some(true)), (60, Some(false))] {
            Delivery {
                encoded_at: start,
                started: start + ms(3),
                completed: start + ms(15),
                deadline: start + ms(3 + budget),
                ack,
            }.record(&mut stats, &Uplink::default());
        }
        assert_eq!((stats.expired, stats.short, stats.failed, stats.late, stats.delivered), (1, 1, 1, 1, 2));
        assert_eq!((stats.max_queue_us, stats.max_ack_us), (3000, 12000));
    }

    #[test]
    fn slow_local_encode_keeps_a_bounded_delivery_opportunity() {
        let origin = Instant::now();
        let ms = Duration::from_millis;
        // A 5 fps encoder still needs to get a reference to the viewer.
        // The extra time must never follow a frame through a queue.
        let deadline = |encode_ms, startup| {
            picture_deadline(origin, ms(encode_ms), startup)
        };
        assert_eq!(deadline(12, false), origin + ms(75));
        assert_eq!(deadline(12, true), origin + ms(225));
        assert_eq!(deadline(200, true), origin + ms(225));
        assert_eq!(deadline(200, false), origin + ms(225));
        assert!(deadline(211, false) > origin + ms(211));
        assert!(deadline(300, false) < origin + ms(300));
    }

    #[test]
    fn locally_spent_deadlines_do_not_collapse_the_uplink() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        for (budget, ack) in [(0, None), (2, None), (2, Some(true)), (65, None)] {
            let mut path = Uplink::default();
            for n in 0..180 {
                let sent = start + ms(n * 17);
                let delivery = Delivery {
                    encoded_at: sent,
                    started: sent,
                    completed: sent + ms(if budget == 65 { 80 } else { 5 }),
                    deadline: sent + ms(budget),
                    ack,
                };
                delivery.observe(&mut path, 15_000, 2_000);
            }
            assert_eq!(path.effective(15_000) < 15_000, budget == 65, "{budget} {ack:?}");
        }
    }

    #[tokio::test]
    async fn manual_cancels_stalled_feedback_and_auto_reconfirms_from_scratch() {
        use tokio::sync::oneshot;
        let (hints, mut applied) = watch::channel(None);
        let (_, grant) = watch::channel(12_000);
        let auto = Wanted { requested_kbps: 12_000, mode: ShareRateMode::Auto };
        let (change, wanted) = watch::channel(auto);
        let (tx, mut requests) = mpsc::unbounded_channel();
        let poller = poll_viewer_hints(hints, grant, wanted, |mode| {
            let (send, receive) = oneshot::channel();
            tx.send((mode, send)).unwrap();
            async move { Ok(receive.await.unwrap()) }
        });
        let check = async {
            for _ in 0..2 {
                let (mode, reply) = requests.recv().await.unwrap();
                assert_eq!(mode, ShareRateMode::Auto);
                reply.send(Some(5_400)).unwrap();
            }
            applied.changed().await.unwrap();
            assert_eq!(*applied.borrow_and_update(), Some(5_400));
            let (_, stalled) = requests.recv().await.unwrap();
            change.send_replace(Wanted { mode: ShareRateMode::Manual, ..auto });
            let (mode, manual) = requests.recv().await.unwrap();
            assert_eq!(mode, ShareRateMode::Manual);
            assert!(stalled.is_closed());
            assert_eq!(*applied.borrow_and_update(), None);
            manual.send(Some(1_000)).unwrap();
            change.send_replace(auto);
            for _ in 0..2 {
                let (mode, reply) = requests.recv().await.unwrap();
                assert_eq!(mode, ShareRateMode::Auto);
                assert_eq!(*applied.borrow(), None);
                reply.send(Some(10_000)).unwrap();
            }
            applied.changed().await.unwrap();
            assert_eq!(*applied.borrow(), Some(10_000));
        };
        tokio::select! {
            result = poller => panic!("poller ended: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(3), check) => result.unwrap(),
        }
    }

    #[test]
    fn fast_poll_needs_active_high_rate_headroom_or_a_confirmation() {
        let now = Instant::now();
        let mut filter = Downstream::default();
        assert!(!filter.fast_poll(None, 12_000));
        for _ in 0..2 {
            filter.sample_at(Some(20_000), 12_000, now);
        }
        assert!(filter.fast_poll(Some(20_000), 12_000));
        for (rtt, wait) in [(0, 50), (20, 50), (80, 45), (150, 0)] {
            let elapsed = Duration::from_millis(rtt);
            assert_eq!(filter.poll_delay(Some(20_000), 12_000, elapsed), Duration::from_millis(wait));
            assert_eq!(filter.poll_delay(None, 12_000, elapsed), Downstream::POLL.saturating_sub(elapsed));
        }
        assert!(!filter.fast_poll(Some(20_000), 3_000));
        assert!(!filter.fast_poll(None, 12_000));
        assert!(filter.fast_poll(Some(5_400), 12_000));
        for _ in 0..2 {
            filter.sample_at(Some(5_400), 12_000, now);
        }
        assert!(!filter.fast_poll(Some(5_400), 12_000));
        assert!(!filter.fast_poll(Some(20_000), 12_000));
    }

    #[test]
    fn transient_tiny_resizes_wait_for_an_encodable_picture() {
        let minimum = (145, 49);
        for size in [(1, 200), (100, 40), (145, 100), (160, 49), (5120, 60)] {
            assert!(!resize_fits(size, 1440, minimum), "{size:?}");
        }
        for size in [(146, 50), (2560, 1440), (5120, 1440)] {
            assert!(resize_fits(size, 1440, minimum), "{size:?}");
        }
    }

    /// WP14 item 29. Readiness follows usable encoded output: an empty or
    /// non-key first unit does not report ready; the first usable one does,
    /// once.
    #[test]
    fn readiness_waits_for_a_usable_encoded_keyframe() {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut ready = Some(tx);
        ready_on(&mut ready, usable_first_unit(true, &[]));
        ready_on(&mut ready, usable_first_unit(false, &[1, 2, 3]));
        assert!(ready.is_some() && rx.try_recv().is_err(), "not ready on unusable output");
        ready_on(&mut ready, usable_first_unit(true, &[1, 2, 3]));
        assert!(ready.is_none());
        assert_eq!(rx.try_recv(), Ok(()));
        ready_on(&mut ready, usable_first_unit(true, &[4]));
    }

    #[test]
    fn refresh_after_a_major_viewer_cut_is_delayed_coalesced_and_auto_only() {
        let start = Instant::now();
        let mut repair = ViewerRecovery::default();
        let auto = ShareRateMode::Auto;
        let mut tick = |ms, mode, grant, uplink, viewer| {
            repair.request(start + Duration::from_millis(ms), mode,
                ShareRateStatus::from_rates(mode, 12_000, grant, uplink, viewer))
        };
        assert!(!tick(0, auto, 12_000, 12_000, None));
        assert!(!tick(1, auto, 12_000, 12_000, Some(5_000)));
        assert!(!tick(99, auto, 12_000, 12_000, Some(4_800)));
        assert!(tick(101, auto, 12_000, 12_000, Some(4_800)));
        assert!(!tick(201, auto, 12_000, 12_000, Some(2_000)));
        assert!(!tick(301, auto, 12_000, 12_000, Some(2_000)));
        for (ms, mode, grant, uplink, hint) in [
            (3000, auto, 12_000, 3_000, None),
            (4000, auto, 4_000, 12_000, Some(4_000)),
            (5000, ShareRateMode::Manual, 12_000, 12_000, Some(4_000)),
        ] {
            assert!(!tick(ms, auto, 12_000, 12_000, None));
            assert!(!tick(ms+1, mode, grant, uplink, hint));
            assert!(!tick(ms+201, mode, grant, uplink, hint));
        }
    }

    #[test]
    fn a_keyframe_during_the_drain_cancels_only_the_pending_repair() {
        let start = Instant::now();
        let auto = ShareRateMode::Auto;
        let mut repair = ViewerRecovery::default();
        let status = |viewer| ShareRateStatus::from_rates(auto, 12_000, 12_000, 12_000, viewer);
        assert!(!repair.request(start, auto, status(None)));
        assert!(!repair.request(start + Duration::from_millis(50), auto, status(Some(5_000))));
        repair.on_keyframe();
        assert!(!repair.request(start + Duration::from_millis(151), auto, status(Some(5_000))));
        assert!(!repair.request(start + Duration::from_millis(800), auto, status(Some(2_000))));
        assert!(repair.request(start + Duration::from_millis(900), auto, status(Some(2_000))));
        repair.on_keyframe();
        assert!(!repair.request(start + Duration::from_millis(960), auto, status(Some(900))));
        assert!(!repair.request(start + Duration::from_millis(1060), auto, status(Some(900))));
    }

    #[test]
    fn short_staircase_in_viewer_rate_repairs_once_but_slow_drift_does_not() {
        let start = Instant::now();
        for (interval, expected) in [(52, true), (750, false)] {
            let mut repair = ViewerRecovery::default();
            let mut tick = |ms, hint| {
                let mode = ShareRateMode::Auto;
                let status = ShareRateStatus::from_rates(mode, 12_000, 12_000, 12_000, hint);
                repair.request(start + Duration::from_millis(ms), mode, status)
            };
            // 12 Mbps to 7,343 is just above the 60% threshold. The next
            // confirmed hint at 6,040 is part of the same abrupt drop.
            assert!(!tick(0, None));
            assert!(!tick(589, Some(7_343)));
            assert!(!tick(589 + interval, Some(6_040)));
            assert!(!tick(688 + interval, Some(6_040)));
            assert_eq!(tick(689 + interval, Some(6_040)), expected);
            assert!(!tick(1089 + interval, Some(5_196)));
            assert!(!tick(3500, Some(5_196)));
        }
    }

    #[test]
    fn a_rebound_or_change_in_binding_cap_cancels_the_accumulated_drop() {
        let start = Instant::now();
        for (mode, grant, uplink, hint) in [
            (ShareRateMode::Auto, 12_000, 12_000, Some(8_000)),
            (ShareRateMode::Auto, 12_000, 7_000, None),
            (ShareRateMode::Auto, 0, 0, None),
            (ShareRateMode::Manual, 12_000, 12_000, None),
        ] {
            let mut repair = ViewerRecovery::default();
            let auto = ShareRateMode::Auto;
            for (ms, m, host, upload, viewer) in [
                (0, auto, 12_000, 12_000, None),
                (30, auto, 12_000, 12_000, Some(7_500)),
                (50, mode, grant, uplink, hint),
                (60, auto, 12_000, 12_000, Some(6_000)),
                (200, auto, 12_000, 12_000, Some(6_000)),
            ] {
                let status = ShareRateStatus::from_rates(m, 12_000, host, upload, viewer);
                assert!(!repair.request(start + Duration::from_millis(ms), m, status));
            }
        }
    }

    #[test]
    fn downstream_hint_is_advisory_smoothed_and_reversible() {
        let mut filter = Downstream::default();
        assert_eq!(filter.sample(Some(12_000)), None);
        let hint = filter.sample(Some(11_000));
        assert_eq!(hint, Some(12_000));
        let status = |mode| ShareRateStatus::from_rates(mode, 50_000, 30_000, 18_000, hint);
        assert_eq!(status(ShareRateMode::Auto).effective_kbps, 12_000);
        assert_eq!(status(ShareRateMode::Auto).host_grant_kbps, 30_000);
        assert_eq!(status(ShareRateMode::Manual).effective_kbps, 30_000);
        assert_eq!(filter.sample(Some(12_010)), hint);
        assert_eq!(filter.sample(Some(40_000)), hint);
        assert_eq!(filter.sample(Some(11_000)), hint);
        assert_eq!(filter.sample(Some(40_000)), hint);
        assert_eq!(filter.sample(Some(40_000)), Some(15_000));
        assert_eq!(filter.sample(None), None);
        assert_eq!(filter.sample(Some(40_000)), None);
    }

    #[test]
    fn shallow_growth_after_a_cut_is_bounded_but_not_pinned() {
        let mut filter = Downstream::default();
        let start = Instant::now();
        for v in [14_000, 14_000, 4_000, 4_000] {
            filter.sample_at(Some(v), 12_000, start);
        }
        for i in 1..48 {
            assert!(filter.sample_at(Some(6_500), 12_000, start + Downstream::POLL * i).unwrap() <= 4_400);
        }
        assert_eq!(filter.sample_at(Some(8_100), 12_000, start + Duration::from_secs(12)), Some(4_332));
        assert_eq!(filter.sample_at(Some(8_100), 12_000, start + Duration::from_secs(13)), Some(4_765));
        assert_eq!(filter.sample_at(Some(8_100), 12_000, start + Duration::from_secs(14)), Some(5_241));
        assert_eq!(filter.sample_at(None, 12_000, start + Duration::from_secs(15)), None);
        assert_eq!(filter.constrained, None);
    }

    #[test]
    fn only_a_new_severe_hint_gets_a_fast_recheck() {
        let mut filter = Downstream::default();
        assert!(!filter.needs_confirmation(None, 12_000));
        assert!(!filter.needs_confirmation(Some(5_000), 6_000));
        assert!(filter.needs_confirmation(Some(5_000), 12_000));
        assert_eq!(filter.sample_for_grant(Some(5_000), 12_000), None);
        assert!(!filter.needs_confirmation(Some(5_000), 12_000));
        assert_eq!(filter.sample_for_grant(Some(5_000), 12_000), Some(5_000));
        assert!(!filter.needs_confirmation(Some(4_000), 12_000));
        assert!(filter.needs_confirmation(Some(2_000), 12_000));
    }

    #[test]
    fn staggered_initial_drop_under_shared_grant_triggers_fast_confirmation() {
        let mut filter = Downstream::default();
        let start = Instant::now();
        for rate in [12_000, 12_000] {
            filter.sample_at(Some(rate), 7_500, start);
        }
        // 4_688 / 7_500 = 62.5% (between 60% and 75%): must trigger a 50 ms
        // recheck instead of waiting a full 250 ms poll before confirming.
        assert!(filter.needs_confirmation(Some(4_688), 7_500));
        assert!(!filter.needs_confirmation(Some(6_000), 7_500));
        filter.sample_at(Some(4_688), 7_500, start + Downstream::POLL);
        assert!(!filter.needs_confirmation(Some(4_688), 7_500));
        assert_eq!(
            filter.sample_at(
                Some(4_235),
                7_500,
                start + Downstream::POLL + Duration::from_millis(50),
            ),
            Some(4_688)
        );
    }

    #[test]
    fn two_stage_drop_still_limits_recovery_under_a_shared_grant() {
        let mut filter = Downstream::default();
        let start = Instant::now();
        for rate in [12_000, 12_000, 4688, 4235, 4235] {
            filter.sample_at(Some(rate), 7500, start);
        }
        assert_eq!(filter.ceiling, Some(4235));
        for i in 1..=160 {
            let limit = filter.sample_at(Some(7617), 7500, start + Downstream::POLL * i).unwrap();
            assert!(limit <= 5078);
        }
    }

    #[test]
    fn shared_grant_does_not_release_on_two_marginal_probes() {
        let mut filter = Downstream::default();
        for rate in [13_302, 11_916, 4328, 4328] {
            filter.sample_for_grant(Some(rate), 7500);
        }
        // Two readings over the grant in dayDecodeDual restored the full
        // bitrate despite the persistent bottleneck. A 20% overestimate
        // should also stay inside the recovery budget.
        for rate in [5550, 5829, 6254, 7248, 7785, 7785, 9000, 9000] {
            let limit = filter.sample_for_grant(Some(rate), 7500).unwrap();
            assert!(limit <= 4760, "jump to {limit} at {rate}");
        }
        for _ in 0..6 {
            filter.sample_for_grant(Some(11_250), 7500);
        }
        assert!(filter.ceiling.unwrap() >= 7500);
    }

    #[test]
    fn sustained_headroom_releases_a_deep_cut_without_waiting_for_a_125_percent_probe() {
        let mut filter = Downstream::default();
        let start = Instant::now();
        for rate in [18_500, 18_500, 2_742, 2_742] {
            filter.sample_at(Some(rate), 12_000, start);
        }
        // A brief high estimate during the cap must not release the guard.
        for (i, rate) in [13_070, 13_070, 2_812, 2_812].into_iter().enumerate() {
            let at = start + Downstream::POLL * (i as u32 + 1);
            assert!(filter.sample_at(Some(rate), 12_000, at).unwrap() < 3_100);
        }
        // Both viewers probed above the full grant for four seconds
        // after the limit lifted, yet neither reported 15 Mbps.
        for i in 0..16 {
            let at = start + Duration::from_secs(25) + Downstream::POLL * i;
            filter.sample_at(Some(13_802), 12_000, at);
        }
        assert!(filter.ceiling.unwrap() >= 12_000);
    }

    #[test]
    fn downstream_recovers_without_chasing_probes_above_a_limited_link() {
        let mut filter = Downstream::default();
        let start = Instant::now();
        for hint in [16_000, 16_000, 4_800, 4_800] {
            filter.sample_at(Some(hint), 12_000, start);
        }
        let mut now = start + Duration::from_secs(1);
        for hint in [5_400, 6_000, 6_000, 7_000, 7_000, 7_000] {
            let ceiling = filter.sample_at(Some(hint), 12_000, now).unwrap();
            assert!((4_800..=5_600).contains(&ceiling));
            now += Downstream::POLL;
        }
        for _ in 0..6 {
            filter.sample_at(Some(18_000), 12_000, now);
            now += Downstream::POLL;
        }
        assert!(filter.ceiling.unwrap() >= 12_000);
        assert!(filter.sample_at(None, 12_000, now).is_none());
    }

    #[test]
    fn deepening_drop_rechecks_promptly_and_arms_shared_constraint_across_boundary() {
        // Measured neonFixOne/neonFastOne shape: 12M -> 6204 -> 5140. The
        // confirmation still uses the higher sample, so recheck in 50 ms.
        let mut filter = Downstream::default();
        let start = Instant::now();
        for rate in [18_000, 18_000] {
            filter.sample_at(Some(rate), 12_000, start);
        }
        assert!(filter.needs_confirmation(Some(6_204), 12_000));
        filter.sample_at(Some(6_204), 12_000, start + Downstream::POLL);
        assert!(filter.needs_confirmation(Some(5_140), 12_000));
        assert_eq!(
            filter.sample_at(Some(5_140), 12_000, start + Downstream::POLL + Duration::from_millis(50)),
            Some(6_204)
        );
        assert_eq!(
            filter.sample_at(Some(5_140), 12_000, start + Downstream::POLL + Duration::from_millis(100)),
            Some(5_140)
        );

        // Measured neonFastShared shape: 7500 grant, 11399 -> 4528 -> 4347.
        // Candidate is 4528 (28 kbps above 60% of 7500 = 4500), but confirmed
        // is already 4347 <= 4500, so the post-cut guard must still arm and
        // block marginal 7873 probes from jumping back to 7500 during the cap.
        let mut shared = Downstream::default();
        for rate in [11_399, 11_399, 4_528, 4_347] {
            shared.sample_at(Some(rate), 7_500, start);
        }
        assert_eq!(shared.ceiling, Some(4_528));
        assert!(shared.constrained.is_some());
        for i in 1..=12 {
            let limit = shared
                .sample_at(Some(7_873), 7_500, start + Downstream::POLL * i)
                .unwrap();
            assert!(limit <= 4_980, "shared cap jumped to {limit} at poll {i}");
        }
    }

    #[test]
    fn recovering_payload_does_not_invalidate_sustained_viewer_headroom() {
        let start = Instant::now();
        let mut filter = Downstream::default();
        for rate in [11_250, 11_250, 3_374, 3_374] {
            filter.sample_at(Some(rate), 7_500, start);
        }
        // A 7.5 Mbps grant recovered to 8.144 Mbps of measured capacity.
        // The payload crossed 4.072 Mbps during the confirmation window.
        for i in 0..=8 {
            let at = start + Duration::from_millis(11_500) + Downstream::POLL * i;
            filter.sample_at(Some(8_144), 7_500, at);
            assert!(filter.constrained.is_some());
        }
        assert!(filter.ceiling.unwrap() > 4_072);
        filter.sample_at(Some(8_144), 7_500, start + Duration::from_millis(12_625));
        assert!(filter.constrained.is_none());
    }

    #[test]
    fn sustained_near_grant_plateau_can_recover_partially_without_releasing_the_guard() {
        let start = Instant::now();
        for (estimate, should_climb) in [(11_808, true), (8_600, false), (5_500, false)] {
            let mut filter = Downstream::default();
            for rate in [18_000, 18_000, 3_646, 3_646] {
                filter.sample_at(Some(rate), 12_000, start);
            }
            for i in 1..=24 {
                let ceiling = filter.sample_at(Some(estimate), 12_000, start + Downstream::POLL * i).unwrap();
                assert!(filter.constrained.is_some());
                if !should_climb || i < 10 {
                    assert!(ceiling <= 4_010);
                } else {
                    assert!(ceiling <= estimate / 3 * 2);
                }
            }
            if should_climb {
                assert!(filter.ceiling.unwrap() >= 7_500);
            }
        }
    }

    #[test]
    fn strong_recovery_requires_both_sample_count_and_one_second_elapsed() {
        let mut filter = Downstream::default();
        let start = Instant::now();
        for rate in [18_500, 18_500, 2_742, 2_742] {
            filter.sample_at(Some(rate), 12_000, start);
        }
        // Five rapid high readings within 500 ms (< 1 s) must NOT release the
        // post-cut guard prematurely even with a faster poll cadence.
        for i in 0..6 {
            let at = start + Duration::from_secs(5) + Duration::from_millis(100 * i);
            let limit = filter.sample_at(Some(13_802), 12_000, at).unwrap();
            assert!(limit <= 3_016, "premature release to {limit} at sample {i}");
        }
        assert!(filter.constrained.is_some());
        // Sustaining strong headroom past a full second releases cleanly.
        for i in 6..20 {
            let at = start + Duration::from_secs(5) + Duration::from_millis(100 * i);
            filter.sample_at(Some(13_802), 12_000, at);
        }
        assert!(filter.constrained.is_none());
        assert!(filter.ceiling.unwrap() >= 12_000);
    }

    #[test]
    fn shared_grant_sustained_headroom_releases_above_110_percent_and_skips_mild_constrained_recheck() {
        let mut filter = Downstream::default();
        let start = Instant::now();
        // Shared 7500 grant cut to 4450 kbps: baseline * 2 = 8900 kbps sits
        // near the 125% release threshold (9375), so sustaining >= 110% of
        // grant (8250 kbps) for 1 s must release without waiting for 9375,
        // while brief bursts (< 1 s) and marginal probes (< 8250) stay held.
        for rate in [11_250, 11_250, 4_450, 4_450] {
            filter.sample_at(Some(rate), 7_500, start);
        }
        assert!(filter.constrained.is_some());
        // Measured nextSharedAfter mild probe-overuse dip while constrained
        // (4450 -> 3330, -25%) must not fast-recheck, whereas a >= 50% drop
        // still triggers immediate confirmation.
        assert!(!filter.needs_confirmation(Some(3_330), 7_500));
        assert!(filter.needs_confirmation(Some(2_200), 7_500));
        // Brief < 1 s readings at 8400 kbps stay constrained.
        for i in 0..6 {
            let at = start + Duration::from_secs(5) + Downstream::POLL * i;
            filter.sample_at(Some(8_400), 7_500, at);
        }
        assert!(filter.constrained.is_some());
        // Sustaining 8400 kbps (>= 110% of 7500) across a full second releases.
        for i in 6..16 {
            let at = start + Duration::from_secs(5) + Downstream::POLL * i;
            filter.sample_at(Some(8_400), 7_500, at);
        }
        assert!(filter.constrained.is_none());
        assert!(filter.ceiling.unwrap() >= 7_500);
    }

    #[test]
    fn manual_preserves_the_request_and_reports_sender_pressure_under_the_host_cap() {
        let auto = ShareRateStatus::from_rates(ShareRateMode::Auto, 50_000, 30_000, 18_000, None);
        let manual = ShareRateStatus::from_rates(ShareRateMode::Manual, 50_000, 30_000, 18_000, None);
        assert_eq!(auto.effective_kbps, 18_000);
        assert_eq!(manual.effective_kbps, 30_000);
        assert!(manual.sender_uplink_limited);
        assert_eq!(manual.requested_kbps, 50_000);
        let idle = ShareRateStatus::from_rates(ShareRateMode::Auto, 50_000, 0, 18_000, None);
        assert_eq!(idle.effective_kbps, 0);
        assert!(!idle.sender_uplink_limited);
    }
    use crate::client::publish::member_request;
    use crate::native_video::decoder::{Decoder, Device, HdrOutput, LumaReadback, Picture};
    use crate::window_capture::{checked_marker, generated::GeneratedWindow, pool::Apartment};
    use crate::{accounts, client, identity, invite, product, rtc::media, transport};
    use serde_json::json;

    /// rc.3 F-01. A frame-rate change is declared to a host that takes it,
    /// and kept off a host that would refuse it (and end the share); a new
    /// geometry is declared either way.
    #[test]
    fn a_frame_rate_change_is_declared_only_to_a_host_that_takes_it() {
        let published = VideoFormat { width: 2560, height: 1440, fps: 60, color: VideoColor::Sdr };
        let smooth = VideoFormat { fps: 120, ..published };
        assert!(announced_format(smooth, published, true) == smooth);
        assert!(announced_format(smooth, published, false) == published, "nothing to announce");
        let sharp = VideoFormat { width: 3840, height: 2160, fps: 120, ..published };
        assert!(announced_format(sharp, published, false) == VideoFormat { width: 3840, height: 2160, ..published });
    }

    #[test]
    fn fresh_picture_can_replace_an_imminent_repeat_without_moving_the_rtp_clock() {
        let start = Instant::now();
        let mut clock = SlotClock { start, earliest: start, rtp_origin: 0, fps: 60, next: 0 };
        clock.take(start).unwrap();
        let due = clock.due(1);
        assert_eq!(clock.ready_at(true), due);
        assert_eq!(clock.ready_at(false), due + Duration::from_millis(8));
        assert_eq!(clock.take(due + Duration::from_millis(5)), Some((due, 1500, 0)));
        assert_eq!(clock.ready_at(true), clock.due(2));
        clock.fps = 15;
        assert_eq!(clock.ready_at(false), clock.due(2) + Duration::from_millis(8));
    }

    #[test]
    fn slot_clock_skips_late_ticks_without_emitting_a_burst() {
        let start = Instant::now();
        let mut clock = SlotClock {
            start,
            earliest: start,
            rtp_origin: 123,
            fps: 120,
            next: 0,
        };
        assert_eq!(clock.take(start), Some((start, 123, 0)));
        assert_eq!(clock.take(start + Duration::from_millis(4)), None);
        let late = start + Duration::from_millis(29);
        assert_eq!(
            clock.take(late),
            Some((start + Duration::from_millis(25), 2373, 2))
        );
        assert_eq!(clock.take(late), None);
        let edge = start + Duration::from_micros(41_600);
        assert!(clock.take(edge).is_some());
        assert_eq!(clock.take(edge + Duration::from_micros(100)), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires Windows interactive desktop with AV1 NVENC and NVDEC"]
    async fn selected_source_publishes_with_grants_and_keyframes() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(25), exercise(CaptureColor::Sdr, NativeCodec::Av1)).await?
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires Windows interactive desktop with HEVC NVENC and NVDEC"]
    async fn hevc_share_refreshes_for_late_join_reference_loss_and_resize() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(25), exercise(CaptureColor::Sdr, NativeCodec::Hevc)).await?
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires Windows interactive desktop with 10-bit AV1 NVENC and NVDEC"]
    async fn selected_hdr_source_publishes_with_grants_and_keyframes() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(25), exercise(CaptureColor::Hdr, NativeCodec::Av1)).await?
    }

    fn marker_decoder(color: CaptureColor, codec: NativeCodec, coded: (u32, u32)) -> Result<Decoder> {
        match color {
            CaptureColor::Hdr => Device::prepare()?.open_hdr(coded, HdrOutput::Pq),
            CaptureColor::Sdr => Device::prepare()?.open_codec(
                codec.media(),
                coded,
                LumaReadback {
                    output: (640, 360),
                    region: (512, 16),
                },
            ),
        }
    }

    fn source_id(picture: &Picture) -> Option<u32> {
        let levels = if let Some(hdr) = &picture.hdr {
            // The checked marker's first two bits are always one and zero.
            let [high, low, ..] = hdr.marker;
            if high <= low.saturating_add(50) {
                return None;
            }
            let threshold = (high + low) / 2;
            hdr.marker.map(|n| if n >= threshold { 255 } else { 0 })
        } else {
            std::array::from_fn(|n| picture.luma[8 * 512 + n * 16 + 8])
        };
        checked_marker(&levels).and_then(|(track, id)| (track == 1).then_some(id))
    }

    async fn exercise(color: CaptureColor, codec: NativeCodec) -> Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};
        // Each generated source presents only 30 distinct pictures/second.
        // All generated sources become stationary.
        let fps = match color {
            CaptureColor::Sdr if codec == NativeCodec::Hevc => 60,
            CaptureColor::Sdr => 120,
            CaptureColor::Hdr => 30,
        };
        let temp = tempfile::tempdir()?;
        let state = temp.path().join("identity");
        identity::initialize(&state)?;
        let pin = identity::fingerprint(&state.join("client"))?;
        let owner_session = "A".repeat(43);
        let guest_session = "B".repeat(43);
        {
            let mut db = product::open_store(&state, true)?;
            let owner_invite = accounts::bootstrap(&mut db)?["invite"].clone();
            let join = |invite, session: &str, name: &str| {
                serde_json::from_value(
                    json!({"op":"join","invite":invite,"join_secret":session,"display_name":name}),
                )
            };
            accounts::execute(&mut db, None, join(owner_invite, &owner_session, "Owner")?)?;
            let expiry = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 3600;
            let invite = accounts::execute(
                &mut db,
                Some(&owner_session),
                serde_json::from_value(
                    json!({"op":"create_invite","expires_at":expiry,"max_uses":1}),
                )?,
            )?["invite"]
                .clone();
            accounts::execute(&mut db, None, join(invite, &guest_session, "Guest")?)?;
        }
        let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(&state)?)?;
        let addr = endpoint.local_addr()?.to_string();
        let server = tokio::spawn({
            let ep = endpoint.clone();
            async move { product::serve(ep, &state, Some(2_000)).await }
        });
        let login = Login {
            address: addr.clone(),
            pin: invite::format_pin(&pin),
            invite_hash: String::new(),
            session: owner_session.clone(),
            transport: transport::NativeTransport::configured()?,
        };
        let _apartment = Apartment::enter()?;
        let watch_login = login.clone();
        let mut synthetic = GeneratedWindow::new(1, 640, 360)?;
        let selected = SelectedSource::from_fixture(&synthetic)?;
        let (stop, signal) = watch::channel(false);
        let publisher = tokio::spawn(async move {
            selected
                .publish_live(
                    &login,
                    accounts::GENERAL_VOICE,
                    21,
                    ShareSettings {
                        fps,
                        requested_kbps: 1_800,
                        color,
                    },
                    signal,
                    ShareRateControl::default(),
                    LiveOptions {
                        codec,
                        video: LiveVideo {
                            fps, requested_kbps: 1_800, manual: false, resolution: 2160,
                            cursor: true, maintain_fps: true,
                        },
                        link: None, preview: false, audio_lane: None, pause_gate: PauseGate::new(false), pause_on_minimize: true,
                    },
                )
                .await
        });
        let start = std::time::Instant::now() + Duration::from_millis(150);
        synthetic.start(start, 30, 45)?;
        let (viewer_ep, viewer) = client::connect(&addr, pin).await?;
        let join = json!({"role":{"kind":"watch","tracks":[21]},"channel":accounts::GENERAL_VOICE});
        member_request(&viewer, &owner_session, "media", join.clone()).await?;
        let mut decoder = marker_decoder(color, codec, (640, 360))?;
        let mut ids = std::collections::BTreeSet::new();
        while ids.len() < 5 {
            let bytes = viewer
                .accept_uni()
                .await?
                .read_to_end(frame::MAX_FRAME)
                .await?;
            let unit = media::decode(bytes.into())?;
            ensure!(
                unit.track == 21 && unit.codec == codec.media(),
                "unexpected media"
            );
            for pic in decoder.decode(&unit.payload, unit.rtp_time.into())? {
                if let Some(id) = source_id(&pic) {
                    ids.insert(id);
                }
            }
        }
        let (late_ep, late) = client::connect(&addr, pin).await?;
        member_request(&late, &guest_session, "media", join).await?;
        let (admin_ep, admin) = client::connect(&addr, pin).await?;
        let allocation = |rate| {
            let admin = &admin;
            let session = &owner_session;
            async move {
                loop {
                    let result = member_request(
                        admin,
                        session,
                        "presence",
                        json!({"channel":accounts::GENERAL_VOICE}),
                    )
                    .await?;
                    if result["tracks"].as_array().is_some_and(|v| {
                        v.iter()
                            .any(|t| t["track"] == 21 && t["allocation"]["effective_kbps"] == rate)
                    }) {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        };
        allocation(1_000).await?;
        // Let the worker apply the two-viewer grant before restoring it.
        let first = late
            .accept_uni()
            .await?
            .read_to_end(frame::MAX_FRAME)
            .await?;
        ensure!(
            media::decode(first.into())?.keyframe,
            "joining viewer missed recovery IDR"
        );
        late.close(0u8.into(), b"guest left");
        late_ep.wait_idle().await;
        allocation(1_800).await?;
        // No content changes after the final generated picture. Request an
        // IDR after draining outstanding units and decode it on a fresh decoder.
        let stationary = Instant::from_std(start) + Duration::from_secs(2);
        while let Ok(Ok(mut stream)) =
            tokio::time::timeout_at(stationary, viewer.accept_uni()).await
        {
            let _ = stream.read_to_end(frame::MAX_FRAME).await?;
        }
        control::request_keyframe(&viewer, 21).await?;
        let mut refreshed = marker_decoder(color, codec, (640, 360))?;
        let (held_id, mut timestamp) = loop {
            let bytes = viewer
                .accept_uni()
                .await?
                .read_to_end(frame::MAX_FRAME)
                .await?;
            let unit = media::decode(bytes.into())?;
            if unit.keyframe {
                let frames = refreshed.decode(&unit.payload, unit.rtp_time.into())?;
                let id = frames
                    .iter()
                    .find_map(source_id)
                    .context("invalid static source IDR")?;
                break (id, unit.rtp_time);
            }
        };
        let rtp_step = 90_000 / u32::from(fps);
        let mut consecutive_slots = 0;
        for _ in 0..12 {
            let bytes = viewer
                .accept_uni()
                .await?
                .read_to_end(frame::MAX_FRAME)
                .await?;
            let unit = media::decode(bytes.into())?;
            let delta = unit.rtp_time.wrapping_sub(timestamp);
            ensure!(
                delta > 0 && delta < 90_000 && delta.is_multiple_of(rtp_step),
                "wrong static {fps}fps RTP slot {delta}"
            );
            consecutive_slots += u32::from(delta == rtp_step);
            timestamp = unit.rtp_time;
            let frames = refreshed.decode(&unit.payload, timestamp.into())?;
            ensure!(
                frames.iter().any(|p| source_id(p) == Some(held_id)),
                "static slot changed source identity"
            );
        }
        ensure!(
            consecutive_slots >= 10,
            "only {consecutive_slots}/12 consecutive static slots at {fps} fps"
        );
        // The same selection, account and track must advertise and carry a
        // new IDR when Windows changes the source geometry.
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
        };
        let source_size = match color {
            CaptureColor::Sdr => (5121, 1441),
            CaptureColor::Hdr => (1081, 2561),
        };
        let (wanted_width, wanted_height) =
            crate::window_capture::resize::fitted_size(source_size)?;
        let initial = member_request(
            &admin,
            &owner_session,
            "presence",
            json!({"channel":accounts::GENERAL_VOICE}),
        )
        .await?;
        let generation = initial["tracks"]
            .as_array()
            .and_then(|tracks| tracks.iter().find(|t| t["track"] == 21))
            .and_then(|track| track["generation"].as_u64())
            .context("missing publication generation")?;
        let mut bound =
            client::playback::NativeVideoReceiver::watch(&watch_login, accounts::GENERAL_VOICE, 21)
                .await?;
        let before = tokio::time::timeout(Duration::from_secs(4), bound.next_unit())
            .await
            .context("initial bound IDR timed out")??;
        ensure!(
            before.keyframe && bound.size() == (640, 360),
            "bound watch never acquired the initial format"
        );
        // The ordinary bound viewer now replaces the raw packet observer.
        // Keep a single active viewer through the resize and restore its grant.
        viewer.close(0u8.into(), b"bound viewer ready");
        viewer_ep.wait_idle().await;
        allocation(1_800).await?;
        let mut last = before;
        if codec == NativeCodec::Hevc {
            // Let any coalesced requests from the join clear the relay's
            // 500 ms notification interval before testing steady playback.
            for _ in 0..fps * 2 / 3 {
                bound.next_unit().await?;
            }
            // Cross two former periodic refresh boundaries with no other
            // viewers, then lose the reference and require a real repair.
            for _ in 0..2 * fps {
                last = bound.next_unit().await?;
                ensure!(!last.keyframe, "unsolicited HEVC refresh during steady playback");
            }
            bound.reset_decoder();
            let lost_at = Instant::now();
            last = tokio::time::timeout(Duration::from_millis(750), bound.next_unit())
                .await.context("HEVC repair did not arrive on request")??;
            ensure!(last.keyframe, "receiver resumed without an independent picture");
            let mut fresh = marker_decoder(color, codec, (640, 360))?;
            let repaired = fresh.decode(&last.payload, last.rtp_time.into())?;
            ensure!(repaired.iter().any(|p| source_id(p) == Some(held_id)), "invalid HEVC repair");
            eprintln!("HEVC reference restored in {:?}", lost_at.elapsed());
        }
        unsafe {
            SetWindowPos(
                synthetic.hwnd(),
                None,
                0,
                0,
                source_size.0 as i32,
                source_size.1 as i32,
                SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
        }
        let resize_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if publisher.is_finished() {
                bail!(
                    "selected publisher exited while resizing: {:?}",
                    publisher.await?
                );
            }
            let result = member_request(
                &admin,
                &owner_session,
                "presence",
                json!({"channel":accounts::GENERAL_VOICE}),
            )
            .await?;
            if result["tracks"].as_array().is_some_and(|v| {
                v.iter().any(|t| {
                    t["track"] == 21
                        && t["format"]["width"] == wanted_width
                        && t["format"]["height"] == wanted_height
                        && t["generation"] == generation
                })
            }) {
                break;
            }
            ensure!(
                Instant::now() < resize_deadline,
                "updated publication geometry missing: {result}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        loop {
            let unit = tokio::time::timeout_at(resize_deadline, bound.next_unit())
                .await
                .context("new-size keyframe timed out")??;
            let seq_step = unit.sequence.wrapping_sub(last.sequence);
            let rtp_step = unit.rtp_time.wrapping_sub(last.rtp_time);
            ensure!(
                seq_step == 1 && (1..90_000).contains(&rtp_step),
                "capture clock or sequence reset at resize"
            );
            if unit.keyframe
                && client::playback::bitstream_format(codec.media(), &unit.payload)?.0
                    == (wanted_width, wanted_height)
            {
                let mut resized = marker_decoder(color, codec, (wanted_width, wanted_height))?;
                let pictures = resized.decode(&unit.payload, unit.rtp_time.into())?;
                ensure!(!pictures.is_empty(), "new-size IDR could not be decoded");
                break;
            }
            last = unit;
        }
        stop.send(true)?;
        let report = publisher.await??;
        let departure_deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if let Err(err) = tokio::time::timeout_at(departure_deadline, bound.next_unit())
                .await
                .context("bound watch missed publisher departure")?
            {
                ensure!(
                    matches!(err.downcast_ref::<quinn::ConnectionError>(),Some(quinn::ConnectionError::ApplicationClosed(c)) if c.error_code==0u8.into() && c.reason==b"source ended"[..]),
                    "bound watch failed on departure: {err:#}"
                );
                break;
            }
        }
        ensure!(
            report.size_changes == 1
                && report.fresh_slots >= 5
                && report.repeat_slots >= 4
                && report.frames_sent >= 5
                && report.keyframes_sent >= 2
                && report.lowest_active_rate_kbps == Some(1_000)
                && report.last_rate_kbps == Some(1_800),
            "unexpected share report {report:?}"
        );
        synthetic.end()?;
        viewer_ep.close(0u8.into(), b"done");
        admin_ep.close(0u8.into(), b"done");
        endpoint.close(0u8.into(), b"done");
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn pause_cancels_credit_and_partial_write_waits_before_the_next_submit() {
        for wait_for_credit in [true, false] {
            let gate = PauseGate::default();
            let epoch = gate.epoch();
            let (entered, waiting) = tokio::sync::oneshot::channel();
            let (release, blocked) = tokio::sync::oneshot::channel::<()>();
            let submitted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let sink = submitted.clone();
            let task_gate = gate.clone();
            let send = tokio::spawn(async move {
                task_gate.send_while_live(epoch, async move {
                    if !wait_for_credit {
                        sink.fetch_add(1, Ordering::SeqCst); // already handed to QUIC
                    }
                    entered.send(()).unwrap();
                    let _ = blocked.await;
                    sink.fetch_add(1, Ordering::SeqCst);
                }).await
            });
            waiting.await.unwrap();
            gate.close();
            // The send wakes independently of both credit and the format loop.
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), send).await.unwrap().unwrap(), None);
            assert!(release.send(()).is_err());
            assert_eq!(submitted.load(Ordering::SeqCst), usize::from(!wait_for_credit));
        }
    }

    /// N1b B1: pausing with a full send queue (queued units in `rx` plus
    /// spawned in-flight send tasks) drops every pre-pause unit so zero frames
    /// reach the publisher; resuming drops pre-resume frames and post-resume
    /// delta frames until a fresh post-resume keyframe arrives.
    #[tokio::test]
    async fn pause_gate_drops_full_send_queue_and_resumes_only_on_fresh_keyframe() {
        let gate = PauseGate::new(false);
        let mut send_gate = SendGateState::new(&gate);
        let e0 = gate.epoch();

        // Fill a bounded rx queue AND 16 spawned send tasks with pre-pause units.
        let (tx, mut rx) = mpsc::channel::<(u8, u64, bool)>(4);
        tx.send((1, e0, true)).await.unwrap();
        tx.send((2, e0, false)).await.unwrap();
        tx.send((3, e0, false)).await.unwrap();
        tx.send((4, e0, true)).await.unwrap();

        let delivered = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let barrier = Arc::new(tokio::sync::Barrier::new(17));
        let mut sends = JoinSet::new();
        for seq in 10u8..26u8 {
            let task_gate = gate.clone();
            let sink = delivered.clone();
            let wait = barrier.clone();
            sends.spawn(async move {
                wait.wait().await;
                if task_gate.allows(e0) {
                    sink.lock().unwrap().push(seq);
                }
            });
        }

        // Lock / sleep arrives synchronously BEFORE queued tasks submit.
        gate.close();
        barrier.wait().await;
        while sends.join_next().await.is_some() {}
        while let Ok((seq, epoch, keyframe)) = rx.try_recv() {
            if send_gate.accept(&gate, epoch, keyframe) {
                delivered.lock().unwrap().push(seq);
            }
        }
        assert!(
            delivered.lock().unwrap().is_empty(),
            "no queued or in-flight video unit may reach the publisher while paused"
        );

        // Resume: stale pre-pause units (even keyframes) and post-resume delta
        // frames are dropped until the first post-resume keyframe arrives.
        assert!(gate.request(1, false));
        assert!(gate.resume(1));
        let e_resumed = gate.epoch();
        assert!(!send_gate.accept(&gate, e0, true), "stale pre-pause keyframe must be dropped");
        assert!(!send_gate.accept(&gate, e_resumed, false), "post-resume delta before keyframe must be dropped");
        assert!(send_gate.accept(&gate, e_resumed, true), "first post-resume keyframe passes");
        assert!(send_gate.accept(&gate, e_resumed, false), "subsequent post-resume delta passes");
    }
}
