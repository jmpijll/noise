//! Publish the actual WGC texture, using its pixel marker as the source clock.
use super::*;
use noise_relay::window_capture::{Config, Fixture, SourceHold, VariableCadence};
use serde::Serialize;

/// Opt-in source cadence: unset or `fixed` keeps the historical path;
/// `variable` presents 70-110 distinct pictures/s and submits every slot.
const CADENCE_ENV: &str = "NOISE_SOURCE_CADENCE";
/// Both required together, and only with `variable`: hold start after the
/// source anchor and hold length in milliseconds (length > 250).
const HOLD_AT_ENV: &str = "NOISE_SOURCE_HOLD_AT_MS";
const HOLD_MS_ENV: &str = "NOISE_SOURCE_HOLD_MS";

fn env_text(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("{name} is not UTF-8")),
    }
}

fn parse_cadence(
    cadence: Option<&str>,
    hold_at: Option<&str>,
    hold_ms: Option<&str>,
) -> Result<Option<VariableCadence>> {
    let variable = match cadence {
        None | Some("fixed") => false,
        Some("variable") => true,
        Some(_) => anyhow::bail!("{CADENCE_ENV} must be fixed or variable"),
    };
    let hold = match (hold_at, hold_ms) {
        (None, None) => None,
        (Some(at), Some(ms)) => Some(SourceHold {
            at_ms: at
                .parse()
                .with_context(|| format!("invalid {HOLD_AT_ENV}"))?,
            duration_ms: ms
                .parse()
                .with_context(|| format!("invalid {HOLD_MS_ENV}"))?,
        }),
        _ => anyhow::bail!("{HOLD_AT_ENV} and {HOLD_MS_ENV} must be set together"),
    };
    ensure!(
        variable || hold.is_none(),
        "a source hold requires {CADENCE_ENV}=variable"
    );
    Ok(variable.then_some(VariableCadence { hold }))
}

fn cadence_from_env() -> Result<Option<VariableCadence>> {
    parse_cadence(
        env_text(CADENCE_ENV)?.as_deref(),
        env_text(HOLD_AT_ENV)?.as_deref(),
        env_text(HOLD_MS_ENV)?.as_deref(),
    )
}

/// RTP time of a fixed sender slot. Distinct and increasing per slot, so the
/// decoder receives each repeat as its own picture.
fn slot_rtp(slot: u32, fps: u32) -> u32 {
    (u64::from(slot) * 90_000 / u64::from(fps)) as u32
}

/// The next slot to submit after `slot`: never earlier than `slot + 1`, and the
/// current wall-clock slot when late, without catch-up bursts.
fn next_slot(slot: u32, elapsed: Duration, fps: u32) -> u32 {
    let current = (elapsed.as_nanos() * u128::from(fps) / 1_000_000_000).min(u128::from(u32::MAX));
    (current as u32).max(slot + 1)
}

/// One encoded packet submitted on a fixed slot. `id` is the checked marker ID
/// read back from the captured pixels that were encoded. `fresh` is true only on
/// the first slot that carries that ID; every later slot is a repeat.
#[derive(Serialize)]
struct SubmittedSlot {
    slot: u32,
    rtp: u32,
    sequence: u8,
    id: u32,
    fresh: bool,
    idr: bool,
    encoded_offset_us: i64,
}

#[derive(Default, Serialize)]
struct SlotLedger {
    mode: &'static str,
    slot_fps: u32,
    rtp_clock_hz: u32,
    scheduled_slots: u32,
    scheduled_pictures: u32,
    hold: Option<SourceHold>,
    /// Slots before the first captured picture: nothing to send.
    empty_slots: u32,
    /// Slots passed over because the sender was late (no catch-up).
    skipped_slots: u32,
    /// Captured distinct pictures replaced by a newer capture before any slot.
    superseded_captures: u32,
    fresh_slots: u32,
    repeat_slots: u32,
    submitted: Vec<SubmittedSlot>,
}

// A cold TCP carrier can accept a small IDR and still lose the reference
// pictures behind it if both 4K publishers immediately send at full rate.
// Give it roughly four shaped RTTs to grow; every source tick remains due.
fn starting_bitrate(granted: u32, fps: u32, since_resume: u32) -> u32 {
    // The first access unit crosses two cold TCP legs on Docker Desktop.
    // Budget the first picture and the following reference frames separately.
    // A grant below 25 Mbps can still overload a newly opened viewer path.
    if since_resume == 0 {
        return granted.min(10_000 * fps / 120);
    }
    noise_relay::native_video::encoder::cold_reference_kbps(granted, fps, since_resume.into())
}

pub(super) fn produce(
    track: u8,
    config: EncoderConfig,
    seconds: u32,
    target: Arc<Mutex<VideoControl>>,
    tx: mpsc::Sender<Picture>,
    ready: oneshot::Sender<()>,
) -> Result<SourceStats> {
    if let Some(cadence) = cadence_from_env()? {
        return produce_variable(track, config, seconds, cadence, target, tx, ready);
    }
    let frames = seconds
        .checked_mul(config.fps)
        .context("capture frame count overflow")?;
    let mut fixture = Fixture::open(Config {
        track: scene_id_for_track(track),
        width: config.width,
        height: config.height,
        fps: config.fps,
        frames,
    })?;
    let mut encoder = fixture.encoder(config)?;
    let anchor = crate::local_clock::source_start(track)?;
    fixture.start(anchor.into_std())?;
    let end = anchor + Duration::from_secs(u64::from(seconds));
    let _ = ready.send(());
    let mut stats = SourceStats {
        composition: "windows_graphics_capture",
        nvenc_input: encoder.encoder().input_path().as_str(),
        nvenc_preset: encoder.encoder().preset().as_str(),
        quarter_resolution_rate_analysis: encoder.encoder().quarter_resolution_rate_analysis(),
        surface_pitch_bytes: encoder.encoder().cuda_surface_pitch(),
        ..SourceStats::default()
    };
    let mut active_rate = None;
    let mut resumed_at_id = 0;
    let mut encoded_rate = EncodedRate::default();
    let mut sequence = 0u8;
    let mut fills = Vec::new();
    let mut submits = Vec::new();
    let mut locks = Vec::new();
    let mut totals = Vec::new();
    let mut schedule = Vec::new();
    let mut encoded_at = vec![None; frames as usize];
    let mut quality = crate::quality_samples::Ledger::open(track, "input")?;
    let sending = (|| -> Result<()> {
        while !tx.is_closed() && Instant::now() < end {
            let Some(picture) = fixture.next(Duration::from_millis(16))? else {
                continue;
            };
            let (rate, keyframe) = {
                let mut control = target.lock().unwrap();
                (
                    control.effective().min(config.kbps),
                    control.rate > 0 && std::mem::take(&mut control.keyframe),
                )
            };
            if rate == 0 {
                active_rate = None;
                continue;
            }
            let resuming = active_rate.is_none();
            if resuming {
                resumed_at_id = picture.id;
            }
            let corrected = encoded_rate.target(rate, resuming);
            let setting = starting_bitrate(corrected, config.fps, picture.id - resumed_at_id);
            if active_rate != Some(setting) {
                encoder.set_bitrate(setting)?;
                active_rate = Some(setting);
                println!("live_encoder_kbps={setting} requested_kbps={}", config.kbps);
            }
            let due = anchor
                + Duration::from_nanos(
                    u64::from(picture.id) * 1_000_000_000 / u64::from(config.fps),
                );
            let mut samples = Vec::new();
            let sample = quality.is_some()
                && (resuming
                    || keyframe
                    || noise_relay::native_video::quality::due(picture.id, config.fps));
            let unit = encoder.encode_sampled(
                &picture,
                resuming || keyframe,
                sample.then_some(&mut samples),
            )?;
            if sample && let Some(ledger) = quality.as_mut() {
                ledger.record(picture.id, &samples)?;
            }
            if setting == corrected {
                encoded_rate.observe(unit.len() + 8, config.fps);
            }
            let output = Instant::now();
            encoded_at[picture.id as usize] = Some(output.into_std());
            let timing = encoder.encoder().last_timing();
            fills.push(timing.upload_us);
            submits.push(timing.submit_us);
            locks.push(timing.bitstream_wait_us);
            totals.push(timing.total_us);
            schedule.push(output.saturating_duration_since(due).as_micros() as u64);
            let idr = encoder.encoder().last_keyframe();
            ensure!(
                !(resuming || keyframe) || idr,
                "hardware did not emit a requested capture keyframe"
            );
            // Source tick gaps describe capture cadence. A transport sequence
            // gap describes lost AV1 references. They have distinct clocks.
            let rtp = (u64::from(picture.id) * 90_000 / u64::from(config.fps)) as u32;
            let packet = media::encode_av1(track, sequence, rtp, idr, &unit)?;
            sequence = sequence.wrapping_add(1);
            let mut deadline = due + Duration::from_millis(75);
            if resuming {
                deadline += frame::FIRST_KEYFRAME_GRACE;
            }
            if tx.blocking_send(Picture { packet, deadline }).is_err() {
                break;
            }
        }
        Ok(())
    })();
    if let Some(ledger) = quality {
        ledger.finish()?;
    }
    let finish = Instant::now().min(end);
    drop(encoder);
    let finished = fixture.finish(finish.into_std())?;
    crate::local_clock::write_capture_source(track, anchor, &finished.presented, &encoded_at)?;
    stats.skipped_source_ticks = u64::from(finished.report.scheduled_ticks)
        .saturating_sub(finished.report.successful_presents as u64);
    stats.surface_fill_p95_us = p95(&mut fills);
    stats.nvenc_submit_p95_us = p95(&mut submits);
    stats.bitstream_wait_p95_us = p95(&mut locks);
    stats.encode_p95_us = p95(&mut totals);
    stats.rate_adjustments = encoded_rate.adjustments();
    stats.scheduled_to_encoder_output_p95_us = p95(&mut schedule);
    stats.capture = Some(finished.report);
    sending?;
    Ok(stats)
}

/// Variable source cadence at a fixed slot rate (`config.fps`, e.g. 120).
/// The generated window presents only distinct pictures; every slot encodes the
/// newest captured picture again, keeping its original pixel marker ID.
fn produce_variable(
    track: u8,
    config: EncoderConfig,
    seconds: u32,
    cadence: VariableCadence,
    target: Arc<Mutex<VideoControl>>,
    tx: mpsc::Sender<Picture>,
    ready: oneshot::Sender<()>,
) -> Result<SourceStats> {
    let slots = seconds
        .checked_mul(config.fps)
        .context("capture slot count overflow")?;
    let mut fixture = Fixture::open_variable(
        Config {
            track: scene_id_for_track(track),
            width: config.width,
            height: config.height,
            fps: config.fps,
            frames: 0,
        },
        seconds,
        cadence,
    )?;
    let mut encoder = fixture.encoder(config)?;
    let anchor = crate::local_clock::source_start(track)?;
    fixture.start(anchor.into_std())?;
    let end = anchor + Duration::from_secs(u64::from(seconds));
    let _ = ready.send(());
    let mut stats = SourceStats {
        composition: "windows_graphics_capture",
        nvenc_input: encoder.encoder().input_path().as_str(),
        nvenc_preset: encoder.encoder().preset().as_str(),
        quarter_resolution_rate_analysis: encoder.encoder().quarter_resolution_rate_analysis(),
        surface_pitch_bytes: encoder.encoder().cuda_surface_pitch(),
        ..SourceStats::default()
    };
    let mut ledger = SlotLedger {
        mode: "variable",
        slot_fps: config.fps,
        rtp_clock_hz: 90_000,
        scheduled_slots: slots,
        scheduled_pictures: fixture.frames(),
        hold: cadence.hold,
        ..SlotLedger::default()
    };
    let slot_due = |slot: u32| {
        anchor + Duration::from_nanos(u64::from(slot) * 1_000_000_000 / u64::from(config.fps))
    };
    let mut active_rate = None;
    let mut resumed_at_slot = 0;
    let mut encoded_rate = EncodedRate::default();
    let mut sequence = 0u8;
    let mut fills = Vec::new();
    let mut submits = Vec::new();
    let mut locks = Vec::new();
    let mut totals = Vec::new();
    let mut schedule = Vec::new();
    // Indexed by origin marker ID: first (fresh) encode only, never repeats.
    let mut encoded_at = vec![None; fixture.frames() as usize];
    let mut latest: Option<noise_relay::window_capture::Picture> = None;
    let mut pending = std::collections::VecDeque::with_capacity(2);
    let mut slot = 0u32;
    let sending = (|| -> Result<()> {
        while !tx.is_closed() && slot < slots && Instant::now() < end {
            let due = slot_due(slot);
            // Capture notifications can arrive together across a compositor
            // interval. Give both distinct pictures a slot while still timely.
            loop {
                let wait = due.saturating_duration_since(Instant::now());
                if let Some(picture) = fixture.next(wait)? {
                    if pending.len() == 2 {
                        pending.pop_front();
                        ledger.superseded_captures += 1;
                    }
                    pending.push_back(picture);
                } else if Instant::now() >= due {
                    break;
                }
            }
            let advance = |slot: u32| {
                next_slot(
                    slot,
                    Instant::now().saturating_duration_since(anchor),
                    config.fps,
                )
            };
            if latest.is_none() && pending.is_empty() {
                ledger.empty_slots += 1;
                let next = advance(slot);
                ledger.skipped_slots += next - slot - 1;
                slot = next;
                continue;
            }
            let (rate, keyframe) = {
                let mut control = target.lock().unwrap();
                (
                    control.effective().min(config.kbps),
                    control.rate > 0 && std::mem::take(&mut control.keyframe),
                )
            };
            if rate == 0 {
                // Paused by the host: this slot is not submitted. A pending fresh
                // picture stays pending and is counted on the slot that sends it.
                active_rate = None;
                let next = advance(slot);
                ledger.skipped_slots += next - slot - 1;
                slot = next;
                continue;
            }
            let resuming = active_rate.is_none();
            if resuming {
                resumed_at_slot = slot;
            }
            if pending.len() > 1
                && (resuming || pending[0].observed.elapsed() > Duration::from_millis(20))
            {
                pending.pop_front();
                ledger.superseded_captures += 1;
            }
            let fresh = if let Some(picture) = pending.pop_front() {
                latest = Some(picture);
                true
            } else {
                false
            };
            let picture = latest
                .as_ref()
                .context("missing captured picture for output slot")?;
            let corrected = encoded_rate.target(rate, resuming);
            let setting = starting_bitrate(corrected, config.fps, slot - resumed_at_slot);
            if active_rate != Some(setting) {
                encoder.set_bitrate(setting)?;
                active_rate = Some(setting);
                println!("live_encoder_kbps={setting} requested_kbps={}", config.kbps);
            }
            let unit = encoder.encode(picture, resuming || keyframe)?;
            if setting == corrected {
                encoded_rate.observe(unit.len() + 8, config.fps);
            }
            let output = Instant::now();
            if fresh {
                let first = &mut encoded_at[picture.id as usize];
                ensure!(
                    first.is_none(),
                    "marker ID {} encoded fresh twice",
                    picture.id
                );
                *first = Some(output.into_std());
                ledger.fresh_slots += 1;
            } else {
                ledger.repeat_slots += 1;
            }
            let timing = encoder.encoder().last_timing();
            fills.push(timing.upload_us);
            submits.push(timing.submit_us);
            locks.push(timing.bitstream_wait_us);
            totals.push(timing.total_us);
            schedule.push(output.saturating_duration_since(due).as_micros() as u64);
            let idr = encoder.encoder().last_keyframe();
            ensure!(
                !(resuming || keyframe) || idr,
                "hardware did not emit a requested capture keyframe"
            );
            let rtp = slot_rtp(slot, config.fps);
            let packet = media::encode_av1(track, sequence, rtp, idr, &unit)?;
            ledger.submitted.push(SubmittedSlot {
                slot,
                rtp,
                sequence,
                id: picture.id,
                fresh,
                idr,
                encoded_offset_us: i64::try_from(
                    output.saturating_duration_since(anchor).as_micros(),
                )?,
            });
            sequence = sequence.wrapping_add(1);
            let mut deadline = due + Duration::from_millis(75);
            if resuming {
                deadline += frame::FIRST_KEYFRAME_GRACE;
            }
            if tx.blocking_send(Picture { packet, deadline }).is_err() {
                break;
            }
            let next = advance(slot);
            ledger.skipped_slots += next - slot - 1;
            slot = next;
        }
        Ok(())
    })();
    let finish = Instant::now().min(end);
    drop(latest);
    drop(pending);
    drop(encoder);
    let finished = fixture.finish(finish.into_std())?;
    crate::local_clock::write_capture_source(track, anchor, &finished.presented, &encoded_at)?;
    crate::local_clock::write_capture_slots(track, &ledger)?;
    println!(
        "track={track} source_cadence=variable scheduled_pictures={} successful_presents={} slots_submitted={} fresh_slots={} repeat_slots={} empty_slots={} skipped_slots={} superseded_captures={}",
        ledger.scheduled_pictures,
        finished.report.successful_presents,
        ledger.submitted.len(),
        ledger.fresh_slots,
        ledger.repeat_slots,
        ledger.empty_slots,
        ledger.skipped_slots,
        ledger.superseded_captures,
    );
    stats.skipped_source_ticks = u64::from(finished.report.scheduled_ticks)
        .saturating_sub(finished.report.successful_presents as u64);
    stats.surface_fill_p95_us = p95(&mut fills);
    stats.nvenc_submit_p95_us = p95(&mut submits);
    stats.bitstream_wait_p95_us = p95(&mut locks);
    stats.encode_p95_us = p95(&mut totals);
    stats.rate_adjustments = encoded_rate.adjustments();
    stats.scheduled_to_encoder_output_p95_us = p95(&mut schedule);
    stats.capture = Some(finished.report);
    sending?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_is_opt_in_and_hold_needs_variable() {
        assert_eq!(parse_cadence(None, None, None).unwrap(), None);
        assert_eq!(parse_cadence(Some("fixed"), None, None).unwrap(), None);
        assert_eq!(
            parse_cadence(Some("variable"), None, None).unwrap(),
            Some(VariableCadence { hold: None })
        );
        assert_eq!(
            parse_cadence(Some("variable"), Some("5000"), Some("400")).unwrap(),
            Some(VariableCadence {
                hold: Some(SourceHold {
                    at_ms: 5000,
                    duration_ms: 400
                })
            })
        );
        assert!(parse_cadence(Some("vrr"), None, None).is_err());
        assert!(parse_cadence(None, Some("5000"), Some("400")).is_err());
        assert!(parse_cadence(Some("variable"), Some("5000"), None).is_err());
        assert!(parse_cadence(Some("variable"), Some("x"), Some("400")).is_err());
    }

    #[test]
    fn slots_have_distinct_increasing_rtp_and_skip_without_bursting() {
        let rtps: Vec<u32> = (0..240).map(|slot| slot_rtp(slot, 120)).collect();
        assert!(rtps.windows(2).all(|w| w[1] == w[0] + 750));
        let ms = Duration::from_millis;
        assert_eq!(next_slot(0, ms(1), 120), 1);
        assert_eq!(next_slot(3, ms(30), 120), 4);
        // Late at 50 ms (slot 6): slots 4 and 5 are skipped, not burst.
        assert_eq!(next_slot(3, ms(50), 120), 6);
    }
    #[test]
    fn keep_the_first_references_within_the_cold_carrier_rate() {
        let rates = [0, 3, 4, 8, 12, 1200].map(|n| starting_bitrate(100_000, 120, n));
        assert_eq!(rates, [10_000, 8_000, 26_400, 44_800, 63_200, 100_000]);
        assert_eq!(starting_bitrate(6_000, 120, 1), 6_000);
        assert_eq!(starting_bitrate(100_000, 30, 5), 100_000);
    }
}
