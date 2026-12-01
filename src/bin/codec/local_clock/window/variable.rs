use super::*;
use noise_relay::window_capture::{SourceHold, VariableCadence, variable_offsets};

#[derive(Deserialize)]
struct Slot {
    slot: u32,
    rtp: u32,
    id: u32,
    fresh: bool,
    encoded_offset_us: i64,
}

#[derive(Deserialize)]
struct Slots {
    slot_fps: u32,
    scheduled_slots: u32,
    scheduled_pictures: u32,
    hold: Option<SourceHold>,
    submitted: Vec<Slot>,
}

/// Only the picture actually held by the source can suspend the freeze timer.
#[derive(Clone, Copy)]
pub(super) struct Hold {
    id: u32,
    begin: i64,
    end: i64,
}

pub(super) fn active_gap(
    start: i64,
    end: i64,
    events: impl Iterator<Item = (u32, i64)>,
    hold: Option<Hold>,
) -> i64 {
    let mut last = start;
    let mut displayed = None;
    let mut maximum = 0;
    for (id, now) in events
        .filter(|&(_, t)| (start..=end).contains(&t))
        .map(|(id, t)| (Some(id), t))
        .chain(std::iter::once((None, end)))
    {
        let paused = hold
            .filter(|h| Some(h.id) == displayed)
            .map_or(0, |h| (now.min(h.end) - last.max(h.begin)).max(0));
        maximum = maximum.max(now - last - paused);
        displayed = id;
        last = now;
    }
    maximum
}

/// Charge a quiet tail to playback after the first displayed picture. A run
/// with no visible picture cannot establish a steady playback interval.
pub(super) fn continuity(
    start: i64,
    end: i64,
    events: impl Iterator<Item = (u32, i64)> + Clone,
    hold: Option<Hold>,
) -> serde_json::Value {
    let Some((_, first)) = events.clone().find(|&(_, t)| (start..=end).contains(&t)) else {
        return serde_json::json!({"startup_us": null, "longest_after_first_us": null,
            "limit_after_first_us": 100_000, "within_limit": false});
    };
    let longest = active_gap(first, end, events, hold);
    serde_json::json!({"startup_us": first - start, "longest_after_first_us": longest,
        "limit_after_first_us": 100_000, "within_limit": longest <= 100_000})
}

/// Join the *observed* pixel marker to its submitted wire slot before reducing
/// the timeline to first observations of each distinct source picture.
pub(super) fn prepare(
    path: &Path,
    track: u8,
    epoch: i64,
    rows: &[Submitted],
    view: &mut View<Vec<Sample>>,
    dxgi: Option<&(i64, Vec<Presented>)>,
) -> Result<(serde_json::Value, Option<Hold>)> {
    let ledger: Slots = serde_json::from_reader(File::open(path)?)?;
    let fps = ledger.slot_fps;
    ensure!(
        fps == 120 && ledger.scheduled_slots.is_multiple_of(fps),
        "variable output requires a 120 Hz slot clock"
    );
    let schedule = variable_offsets(
        2 - track % 2,
        ledger.scheduled_slots / fps,
        VariableCadence { hold: ledger.hold },
    )?;
    ensure!(
        schedule.len() == ledger.scheduled_pictures as usize,
        "source schedule disagrees with ledger"
    );
    let source: BTreeMap<_, _> = rows.iter().map(|r| (r.id, r)).collect();
    let mut origins = BTreeMap::new();
    let mut last = None;
    for s in &ledger.submitted {
        let presented = source
            .get(&s.id)
            .context("encoded slot lacks a successful source Present")?;
        ensure!(
            s.slot < ledger.scheduled_slots
                && s.rtp == s.slot * (90_000 / fps)
                && presented
                    .captured_offset_us
                    .is_some_and(|t| t <= s.encoded_offset_us)
                && last.is_none_or(|(slot, id)| slot < s.slot && id <= s.id)
                && s.fresh == last.is_none_or(|(_, id)| id != s.id),
            "invalid slot, content ID, or capture time at slot {}",
            s.slot
        );
        last = Some((s.slot, s.id));
        origins.insert(s.slot, s.id);
    }
    let received_slots = view.samples.len();
    let mut verified_outputs = 0;
    let mut first = BTreeMap::<u32, Sample>::new();
    for sample in view.samples.drain(..) {
        let &id = origins
            .get(&sample.id)
            .context("decoder input lacks an encoded slot")?;
        if sample.pixel_us.is_some() {
            ensure!(
                sample.origin_id == Some(id),
                "decoded pixel identity differs from source slot {}",
                sample.id
            );
            verified_outputs += 1;
        }
        let s = first.entry(id).or_insert(Sample {
            id,
            origin_id: None,
            input_us: sample.input_us,
            pixel_us: None,
        });
        s.pixel_us = s.pixel_us.or(sample.pixel_us);
    }
    view.samples = first.into_values().collect();
    if let Some((_, events)) = dxgi {
        for e in events {
            ensure!(
                e.slot_id.and_then(|slot| origins.get(&slot)) == Some(&e.id),
                "viewer backbuffer marker differs from encoded slot {:?}",
                e.slot_id
            );
        }
    }
    let hold = ledger.hold.and_then(|h| {
        let begin = epoch + i64::from(h.at_ms) * 1000;
        let end = begin + i64::from(h.duration_ms) * 1000;
        let resume = schedule.partition_point(|t| t.as_micros() < (end - epoch) as u128) as u32;
        let before = rows.iter().rev().find(|r| r.id < resume)?;
        let actual_resume = rows
            .iter()
            .find(|r| r.id >= resume)
            .map_or(end, |r| epoch + r.present_offset_us);
        Some(Hold {
            id: before.id,
            begin: begin.max(epoch + before.present_offset_us),
            end: end.min(actual_resume),
        })
    });
    let window = view.watch_us..view.end_us - DEADLINE_US;
    let eligible = ledger
        .submitted
        .iter()
        .filter(|s| window.contains(&(epoch + i64::from(s.slot) * 1_000_000 / i64::from(fps))));
    let issued = eligible.clone().count();
    let fresh = eligible.filter(|s| s.fresh).count();
    let scheduled = schedule
        .iter()
        .enumerate()
        .filter(|(_, d)| window.contains(&(epoch + d.as_micros() as i64)));
    let expected = scheduled.clone().count();
    let missing_presents = scheduled
        .filter(|(id, _)| !source.contains_key(&(*id as u32)))
        .count();
    let expected_slots = (0..ledger.scheduled_slots)
        .filter(|&s| window.contains(&(epoch + i64::from(s) * 1_000_000 / i64::from(fps))))
        .count();
    Ok((
        serde_json::json!({
            "slot_fps":fps, "scheduled_output_slots":expected_slots, "encoded_output_slots":issued,
            "fresh_encoded_slots":fresh, "repeat_encoded_slots":issued-fresh, "scheduled_source_pictures":expected,
            "missing_scheduled_source_presents":missing_presents,
            "decoder_inputs_during_watch":received_slots, "verified_pixel_outputs_during_watch":verified_outputs,
            "hold":ledger.hold, "held_source_id":hold.map(|h|h.id)
        }),
        hold,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuity_separates_join_time_and_detects_a_midplay_stall() {
        let result = continuity(
            0,
            340_000,
            [(1, 178_000), (2, 190_000), (3, 320_000)].into_iter(),
            None,
        );
        assert_eq!(result["startup_us"], 178_000);
        assert_eq!(result["longest_after_first_us"], 130_000);
        assert_eq!(result["within_limit"], false);
        let hold = Some(Hold {
            id: 2,
            begin: 200_000,
            end: 300_000,
        });
        let result = continuity(
            0,
            340_000,
            [(1, 178_000), (2, 190_000), (3, 320_000)].into_iter(),
            hold,
        );
        assert_eq!(result["longest_after_first_us"], 30_000);
        assert_eq!(result["within_limit"], true);
        assert_eq!(
            continuity(0, 340_000, std::iter::empty(), None)["within_limit"],
            false
        );
    }
    #[test]
    fn only_a_caught_up_viewer_can_pause_during_a_source_hold() {
        let hold = Some(Hold {
            id: 12,
            begin: 100_000,
            end: 500_000,
        });
        let gap = |events: [(u32, i64); 2]| active_gap(0, 600_000, events.into_iter(), hold);
        assert_eq!(gap([(12, 125_000), (13, 550_000)]), 125_000);
        assert_eq!(gap([(11, 125_000), (13, 550_000)]), 425_000);
        assert_eq!(
            active_gap(0, 900_000, [(12, 125_000)].into_iter(), hold),
            400_000
        );
    }
}
