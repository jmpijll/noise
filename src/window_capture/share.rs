//! Publish an item chosen in the Windows picker on a signed-in media session.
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

use super::selected::{CaptureEvent, SelectedSource};
use crate::{
    client::{
        Login,
        publish::{Av1Publisher, VideoColor, VideoFormat},
        uplink::Uplink,
    },
    control, frame,
    native_video::encoder::{EncodedRate, EncoderConfig},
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

impl ShareSettings {
    fn format(self, size: (u32, u32)) -> Result<VideoFormat> {
        let (width, height) = super::resize::fitted_size(size)?;
        Ok(VideoFormat {
            width: width.try_into()?,
            height: height.try_into()?,
            fps: self.fps,
            color: match self.color {
                CaptureColor::Sdr => VideoColor::Sdr,
                CaptureColor::Hdr => VideoColor::Hdr,
            },
        })
    }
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
    pub sender_uplink_limited: bool,
}

impl ShareRateStatus {
    fn from_rates(mode: ShareRateMode, requested: u32, host: u32, uplink: u32) -> Self {
        let grant = host.min(requested);
        Self {
            requested_kbps: requested,
            host_grant_kbps: grant,
            effective_kbps: match mode {
                ShareRateMode::Auto => uplink.min(grant),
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
    /// Signal that WGC delivered the first picture to the initialized GPU pipeline.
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
    sequence: u8,
    timestamp: u32,
    keyframe: bool,
    bytes: Bytes,
    deadline: Instant,
}

enum Output {
    Format(VideoFormat),
    Frame(Unit),
}

struct CloseConnection(quinn::Connection);
impl Drop for CloseConnection {
    fn drop(&mut self) {
        self.0.close(0u8.into(), b"end of selected share");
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
        mut stop: watch::Receiver<bool>,
        mut control: ShareRateControl,
    ) -> Result<ShareReport> {
        ensure!(
            (1..=120).contains(&settings.fps) && (1..=1_000_000).contains(&settings.requested_kbps),
            "invalid share rate"
        );
        let mut report = ShareReport::default();
        if *stop.borrow() || stop.has_changed().is_err() {
            return Ok(report);
        }
        let format = settings.format(self.size()?)?;
        let join = Av1Publisher::join(login, channel, track, format, true);
        let publisher = tokio::select! {
            _ = stop.wait_for(|v| *v) => return Ok(report),
            joined = join => Arc::new(joined?),
        };
        let close = CloseConnection(publisher.connection.clone());
        if let (Some(tx), Some(publication)) = (control.publication.take(), publisher.publication()) {
            let _ = tx.send(publication);
        }
        let granted = control::video_target(&publisher.connection, settings.requested_kbps).await?;
        let (rate_tx, rate_rx) = watch::channel(granted);
        let (grant_tx, mut grant_rx) = watch::channel(granted);
        let idr = Arc::new(AtomicBool::new(true));
        let mut controls = JoinSet::new();
        controls.spawn(feedback(
            publisher.clone(),
            settings.requested_kbps,
            grant_tx,
            idr.clone(),
        ));
        let (tx, mut rx) = mpsc::channel(2);
        let source = self.clone();
        let request = idr.clone();
        let ready = control.ready.take();
        let worker = tokio::task::spawn_blocking(move || {
            produce(source, settings, format, rate_rx, request, tx, ready)
        });
        let mut sends = JoinSet::new();
        let mut uplink = Uplink::default();
        let mut pending_format = None;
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
                let host_grant = *grant_rx.borrow_and_update();
                let status = ShareRateStatus::from_rates(control.mode, settings.requested_kbps,
                    host_grant, uplink.effective(host_grant));
                if *rate_tx.borrow() != status.effective_kbps {
                    rate_tx.send_replace(status.effective_kbps);
                }
                if let Some(updates) = &control.status {
                    updates.send_if_modified(|previous| {
                        let changed = *previous != status;
                        *previous = status;
                        changed
                    });
                }
                tokio::select! {
                    changed = grant_rx.changed() => changed.context("host allocation subscription ended")?,
                    _ = stop.wait_for(|v| *v) => break,
                    reason = publisher.connection.closed() => bail!("media session ended: {reason}"),
                    Some(status) = controls.join_next() => {
                        status??;
                        bail!("media feedback ended");
                    }
                    Some(done) = sends.join_next() => {
                        let (keyframe, started, bytes, ack, submitted_grant) = done?;
                        if submitted_grant == *grant_rx.borrow() {
                            uplink.confirmed(submitted_grant, started, Instant::now(), bytes, ack);
                        }
                        if ack.is_some() {
                            report.frames_sent += 1;
                            report.keyframes_sent += u64::from(keyframe);
                        } else {
                            report.missed_delivery += 1;
                            idr.store(true, Ordering::Release);
                        }
                    }
                    output = rx.recv(), if pending_format.is_none() && sends.len() < 16 => {
                        let unit = match output {
                            Some(Output::Frame(unit)) => unit,
                            Some(Output::Format(next)) => {
                                pending_format = Some(next);
                                continue;
                            }
                            None => break,
                        };
                        let publisher = publisher.clone();
                        let started = Instant::now();
                        uplink.submitting(host_grant, started, sends.len());
                        sends.spawn(async move {
                            let size = unit.bytes.len() + crate::rtc::media::VIDEO_HEADER;
                            let ack = publisher.send_confirmed(unit.sequence, unit.timestamp,
                                unit.keyframe, &unit.bytes, unit.deadline).await.ok();
                            (unit.keyframe, started, size, ack, host_grant)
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

async fn feedback(
    p: Arc<Av1Publisher>,
    requested: u32,
    rate: watch::Sender<u32>,
    idr: Arc<AtomicBool>,
) -> Result<()> {
    let conn = &p.connection;
    loop {
        let (key, grant) = if p.video_updates {
            let previous = *rate.borrow();
            control::next_video_update(conn, requested, previous).await?
        } else {
            let keyframe = async {
                if p.keyframe_target {
                    control::next_keyframe_target(conn, requested).await
                } else {
                    control::next_keyframe(conn).await?;
                    control::video_target(conn, requested).await
                }
            };
            tokio::pin!(keyframe);
            loop {
                tokio::select! {
                    target = &mut keyframe => break (true,target?),
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {
                        rate.send_replace(control::video_target(conn,requested).await?.min(requested));
                    }
                }
            }
        };
        rate.send_replace(grant.min(requested));
        if key {
            idr.store(true, Ordering::Release);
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

fn produce(
    source: SelectedSource,
    settings: ShareSettings,
    mut published_format: VideoFormat,
    rate: watch::Receiver<u32>,
    idr: Arc<AtomicBool>,
    tx: mpsc::Sender<Output>,
    mut ready: Option<tokio::sync::oneshot::Sender<()>>,
) -> Result<Rates> {
    let _timer_period = super::generated::TimerPeriodGuard::acquire();
    let mut rates = Rates::default();
    let mut previous_timestamp = None::<u64>;
    let mut active = 0;
    let mut encoded_rate = EncodedRate::default();
    let mut first_after_pause = true;
    let mut sequence = 0u8;
    let mut clock: Option<SlotClock> = None;
    while !tx.is_closed() {
        // Restart capture on the same OS-selected item so Windows supplies a
        // complete initial texture even when the resized window is stationary.
        let mut capture = match settings.color {
            CaptureColor::Sdr => source.clone().start(settings.fps.into())?,
            CaptureColor::Hdr => source.clone().start_hdr(settings.fps.into())?,
        };
        let format = settings.format(capture.size())?;
        let config = EncoderConfig {
            width: format.width.into(),
            height: format.height.into(),
            fps: settings.fps.into(),
            kbps: settings.requested_kbps,
            gop: settings.fps.into(),
        };
        let mut encoder = capture.encoder(match settings.color {
            CaptureColor::Hdr => config.with_live_hdr_gop()?,
            CaptureColor::Sdr => config,
        })?;
        if (format.width, format.height) != (published_format.width, published_format.height) {
            if tx.blocking_send(Output::Format(format)).is_err() {
                return Ok(rates);
            }
            published_format = format;
        }
        if matches!(settings.color, CaptureColor::Hdr) {
            rates.hdr_flat_blocks = Some(encoder.backend().uses_hdr_flat_blocks());
            rates.hdr_block_profile = encoder.backend().hdr_block_profile();
            rates.hdr_precision_fallback = encoder
                .backend()
                .hdr_precision_fallback_reason()
                .map(str::to_owned);
        }
        let mut have_picture = false;
        let mut dirty = false;
        let mut capture_time_100ns = 0u64;
        let mut captured_at = Instant::now();
        let mut first_at_size = true;
        while !tx.is_closed() {
            let wait = clock
                .as_ref()
                .filter(|_| have_picture)
                .map(|c| {
                    c.due(c.next)
                        .max(c.earliest)
                        .saturating_duration_since(Instant::now())
                })
                .unwrap_or(Duration::from_millis(16))
                .min(Duration::from_millis(16));
            match capture.next_frame(wait)? {
                CaptureEvent::Closed => return Ok(rates),
                CaptureEvent::Resized(..) => break,
                CaptureEvent::Frame(f) => {
                    encoder.retain_frame(&f)?;
                    if let Some(tx) = ready.take() {
                        let _ = tx.send(());
                    }
                    have_picture = true;
                    capture_time_100ns =
                        u64::try_from(f.system_relative_100ns).context("invalid capture clock")?;
                    captured_at = Instant::now();
                    dirty = true;
                }
                CaptureEvent::Timeout => {}
            }
            let grant = (*rate.borrow()).min(settings.requested_kbps);
            if grant != active {
                rates.changes += 1;
                rates.last = Some(grant);
                if grant > 0 {
                    rates.lowest_active = Some(rates.lowest_active.map_or(grant, |n| n.min(grant)));
                }
                if active == 0 {
                    first_after_pause = true;
                    idr.store(true, Ordering::Release);
                }
                active = grant;
            }
            if grant == 0 {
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
                    fps: config.fps,
                    next: 0,
                }
            });
            let Some((due, timestamp, skipped)) = clock.take(now) else {
                continue;
            };
            rates.skipped += skipped;
            let Ok(permit) = tx.try_reserve() else {
                rates.skipped += 1;
                continue;
            };
            let force = idr.swap(false, Ordering::AcqRel) || first_at_size;
            let hdr = matches!(settings.color, CaptureColor::Hdr);
            let target = if hdr {
                encoded_rate.target(grant, first_after_pause)
            } else {
                grant
            };
            let encode_kbps = if first_after_pause {
                if hdr {
                    encoder.backend().cold_start_kbps(target)
                } else {
                    target.min((10_000 * config.fps / 120).max(1))
                }
            } else {
                crate::native_video::encoder::cold_reference_kbps(
                    target,
                    config.fps,
                    clock.next - 1,
                )
            };
            encoder.set_bitrate(encode_kbps)?;
            let payload = encoder.encode_cached(force)?;
            if hdr && encode_kbps == target {
                encoded_rate.observe(payload.len() + crate::rtc::media::VIDEO_HEADER, config.fps);
            }
            let key = encoder.last_keyframe();
            previous_timestamp = Some(timestamp);
            let deadline = (if dirty && !force { captured_at } else { due })
                + Duration::from_millis(75)
                + if (first_after_pause || first_at_size) && key {
                    frame::FIRST_KEYFRAME_GRACE
                } else {
                    Duration::ZERO
                };
            permit.send(Output::Frame(Unit {
                sequence,
                timestamp: timestamp as u32,
                keyframe: key,
                bytes: payload,
                deadline,
            }));
            first_at_size = false;
            first_after_pause = false;
            sequence = sequence.wrapping_add(1);
            if dirty {
                rates.fresh += 1;
            } else {
                rates.repeats += 1;
            }
            dirty = false;
        }
    }
    Ok(rates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_preserves_the_request_and_reports_sender_pressure_under_the_host_cap() {
        let auto = ShareRateStatus::from_rates(ShareRateMode::Auto, 50_000, 30_000, 18_000);
        let manual = ShareRateStatus::from_rates(ShareRateMode::Manual, 50_000, 30_000, 18_000);
        assert_eq!(auto.effective_kbps, 18_000);
        assert_eq!(manual.effective_kbps, 30_000);
        assert!(manual.sender_uplink_limited);
        assert_eq!(manual.requested_kbps, 50_000);
        let idle = ShareRateStatus::from_rates(ShareRateMode::Auto, 50_000, 0, 18_000);
        assert_eq!(idle.effective_kbps, 0);
        assert!(!idle.sender_uplink_limited);
    }
    use crate::client::publish::member_request;
    use crate::native_video::decoder::{Decoder, Device, HdrOutput, LumaReadback, Picture};
    use crate::window_capture::{checked_marker, generated::GeneratedWindow, pool::Apartment};
    use crate::{accounts, client, identity, invite, product, rtc::media, transport};
    use serde_json::json;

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
        tokio::time::timeout(Duration::from_secs(25), exercise(CaptureColor::Sdr)).await?
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires Windows interactive desktop with 10-bit AV1 NVENC and NVDEC"]
    async fn selected_hdr_source_publishes_with_grants_and_keyframes() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(25), exercise(CaptureColor::Hdr)).await?
    }

    fn marker_decoder(color: CaptureColor, coded: (u32, u32)) -> Result<Decoder> {
        match color {
            CaptureColor::Hdr => Device::prepare()?.open_hdr(coded, HdrOutput::Pq),
            CaptureColor::Sdr => Decoder::new(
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

    async fn exercise(color: CaptureColor) -> Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};
        // Each generated source presents only 30 distinct pictures/second.
        // The SDR case requests 120 native slots; both sources become stationary.
        let fps = match color {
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
                .publish(
                    &login,
                    accounts::GENERAL_VOICE,
                    21,
                    ShareSettings {
                        fps,
                        requested_kbps: 1_800,
                        color,
                    },
                    signal,
                )
                .await
        });
        let start = std::time::Instant::now() + Duration::from_millis(150);
        synthetic.start(start, 30, 45)?;
        let (viewer_ep, viewer) = client::connect(&addr, pin).await?;
        let join = json!({"role":{"kind":"watch","tracks":[21]},"channel":accounts::GENERAL_VOICE});
        member_request(&viewer, &owner_session, "media", join.clone()).await?;
        let mut decoder = marker_decoder(color, (640, 360))?;
        let mut ids = std::collections::BTreeSet::new();
        while ids.len() < 5 {
            let bytes = viewer
                .accept_uni()
                .await?
                .read_to_end(frame::MAX_FRAME)
                .await?;
            let unit = media::decode(bytes.into())?;
            ensure!(
                unit.track == 21 && unit.codec == media::Codec::Av1,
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
        let mut refreshed = marker_decoder(color, (640, 360))?;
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
                && crate::av1::SequenceHeader::find(&unit.payload)
                    .transpose()?
                    .is_some_and(|header| {
                        (header.max_width, header.max_height) == (wanted_width, wanted_height)
                    })
            {
                let mut resized = marker_decoder(color, (wanted_width, wanted_height))?;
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
}
