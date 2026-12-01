use super::*;
use noise_relay::native_video::decoder::PresentEvent;
use noise_relay::window_capture::SourceFrame;
use std::{collections::BTreeMap, io::BufWriter, io::Write, path::Path};
#[path = "window/variable.rs"]
mod variable;

// Metadata only. Both sets of pixels are independently identified by their
// checked markers. The private benchmark harness removes the clock directory.
#[derive(Serialize, Deserialize)]
struct Submitted {
    id: u32,
    present_offset_us: i64,
    arrival_offset_us: Option<i64>,
    captured_offset_us: Option<i64>,
    encoded_offset_us: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct View<T> {
    #[serde(default)]
    fps: u32,
    watch_us: i64,
    end_us: i64,
    uncertainty_us: i64,
    samples: T,
}

#[derive(Serialize, Deserialize)]
struct Presented {
    id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot_id: Option<u32>,
    begin_us: i64,
    success_us: i64,
}

#[derive(Serialize, Deserialize)]
pub struct AudioAnchor {
    pub input_after_watch_us: i64,
    pub pcm_after_watch_us: Option<i64>,
}

#[cfg(feature = "opus-audio")]
pub fn write_game_clock(track: u8, fps: u32, anchors: &[AudioAnchor]) -> Result<()> {
    let Some(path) = file(track) else {
        return Ok(());
    };
    sidecar(&path, "game.json", &(fps, anchors))
}

fn av_offsets(
    anchors: &[AudioAnchor],
    fps: u32,
    view: &View<Vec<Sample>>,
    source: &Reference,
    rows: &[Submitted],
    dxgi: Option<&(i64, Vec<Presented>)>,
    observed_window: Option<&BTreeMap<u32, i64>>,
) -> serde_json::Value {
    let pixels: BTreeMap<_, _> = view
        .samples
        .iter()
        .filter_map(|s| Some((s.id, s.pixel_us?)))
        .collect();
    let displayed: BTreeMap<_, _> = dxgi
        .into_iter()
        .flat_map(|(_, v)| v)
        .map(|p| (p.id, p.success_us))
        .collect();
    let mut pixel_delta = Vec::new();
    let mut display_delta = Vec::new();
    let mut observed_delta = Vec::new();
    let mut input_phase = Vec::new();
    let mut available = 0;
    for anchor in anchors {
        let audio_input = view.watch_us + anchor.input_after_watch_us;
        if audio_input >= view.end_us - DEADLINE_US {
            continue;
        }
        available += 1;
        let Some(pcm) = anchor
            .pcm_after_watch_us
            .filter(|&t| view.watch_us + t <= view.end_us)
        else {
            continue;
        };
        let offset = audio_input - source.epoch_us;
        let ix = rows.partition_point(|r| r.present_offset_us < offset);
        let nearest = ix
            .checked_sub(1)
            .and_then(|i| rows.get(i))
            .into_iter()
            .chain(rows.get(ix))
            .min_by_key(|r| (r.present_offset_us - offset).abs());
        let Some(row) = nearest else { continue };
        let present = source.epoch_us + row.present_offset_us;
        if !(view.watch_us..view.end_us - DEADLINE_US).contains(&present)
            || (present - audio_input).unsigned_abs() > 1_000_000 / u64::from(fps)
        {
            continue;
        }
        let audio_latency = pcm - anchor.input_after_watch_us;
        input_phase.push(present - audio_input);
        if let Some(&pixel) = pixels.get(&row.id).filter(|t| **t <= view.end_us) {
            pixel_delta.push((pixel - present) - audio_latency);
        }
        if let Some(&t) = observed_window.and_then(|observed| observed.get(&row.id)) {
            observed_delta.push(t - present - audio_latency);
        }
        if let Some(&submit) = displayed.get(&row.id).filter(|t| **t <= view.end_us) {
            display_delta.push((submit - present) - audio_latency);
        }
    }
    fn distribution(mut values: Vec<i64>) -> serde_json::Value {
        values.sort_unstable();
        let at = |v: &[i64], p: usize| {
            (v.len() * p)
                .div_ceil(100usize)
                .checked_sub(1)
                .map(|i| v[i])
        };
        let median = at(&values, 50usize);
        let range = [values.first().copied(), values.last().copied()];
        values.iter_mut().for_each(|d| *d = d.abs());
        values.sort_unstable();
        serde_json::json!({"matched_anchors":values.len(),"median_signed_us":median,"signed_range_us":range,"p95_absolute_us":at(&values,95)})
    }
    let mut result = serde_json::json!({"eligible_100ms_anchors":available,"input_phase_video_minus_audio":distribution(input_phase),
        "decoded_pixel_minus_pcm_latency":distribution(pixel_delta),"viewer_present_return_minus_pcm_latency":distribution(display_delta),
        "interpretation":"video delay minus selected stereo delay; positive means video later; each audio anchor paired with the nearest source Present within one video period"});
    if observed_window.is_some() {
        result["viewer_wgc_readback_minus_pcm_latency"] = distribution(observed_delta);
    }
    result
}

fn timestamp_mapper() -> Result<(i64, impl Fn(std::time::Instant) -> i64)> {
    let (now, reference) = capture()?;
    Ok((reference.uncertainty_us, move |t: std::time::Instant| {
        let t = Instant::from_std(t);
        if t <= now {
            reference.epoch_us - (now - t).as_micros() as i64
        } else {
            reference.epoch_us + (t - now).as_micros() as i64
        }
    }))
}

pub fn write_composed(
    track: u8,
    events: &[noise_relay::window_capture::ObservedFrameEvent],
) -> Result<()> {
    let Some(path) = file(track) else {
        return Ok(());
    };
    let (bound, timestamp) = timestamp_mapper()?;
    let rows = events
        .iter()
        .map(|e| {
            (
                u32::from(e.marker_id),
                timestamp(e.arrived),
                timestamp(e.observed),
            )
        })
        .collect::<Vec<_>>();
    sidecar(&path, "composed.json", &(bound, rows))
}

pub fn write_presentation(
    track: u8,
    events: &[PresentEvent],
    fps: u32,
    variable: bool,
) -> Result<()> {
    let Some(path) = file(track) else {
        return Ok(());
    };
    let (uncertainty, timestamp) = timestamp_mapper()?;
    let mut rows = Vec::with_capacity(events.len());
    for event in events {
        let id = u32::try_from((event.decoder_timestamp * i64::from(fps) + 45_000) / 90_000)?;
        ensure!(
            variable || event.marker_id == id as u16,
            "presented marker disagrees with source RTP timestamp"
        );
        rows.push(Presented {
            id: if variable {
                u32::from(event.marker_id)
            } else {
                id
            },
            slot_id: variable.then_some(id),
            begin_us: timestamp(event.present_start),
            success_us: timestamp(event.present_return),
        });
    }
    sidecar(&path, "dxgi.json", &(uncertainty, rows))
}

fn sidecar(path: &Path, extension: &str, value: &impl Serialize) -> Result<()> {
    let mut writer = BufWriter::new(File::create_new(path.with_extension(extension))?);
    serde_json::to_writer(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}

pub(super) fn write_view(
    path: &Path,
    samples: &[Sample],
    watch_us: i64,
    end_us: i64,
    uncertainty_us: i64,
    fps: u32,
) -> Result<()> {
    sidecar(
        path,
        "view.json",
        &View {
            fps,
            watch_us,
            end_us,
            uncertainty_us,
            samples,
        },
    )
}

pub fn write_capture_source(
    track: u8,
    start: Instant,
    frames: &[SourceFrame],
    encoded_at: &[Option<std::time::Instant>],
) -> Result<()> {
    let Some(path) = file(track) else {
        return Ok(());
    };
    let offset = |instant: std::time::Instant| -> Result<i64> {
        let elapsed = instant
            .checked_duration_since(start.into_std())
            .context("capture time before source clock")?;
        Ok(i64::try_from(elapsed.as_micros())?)
    };
    let rows = frames
        .iter()
        .map(|frame| -> Result<_> {
            Ok(Submitted {
                id: frame.id,
                present_offset_us: offset(frame.presented)?,
                arrival_offset_us: frame.received.map(offset).transpose()?,
                captured_offset_us: frame.observed.map(offset).transpose()?,
                encoded_offset_us: encoded_at[frame.id as usize].map(offset).transpose()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    sidecar(&path, "presents.json", &rows)
}

/// Variable-cadence sender slots: numeric slot, RTP and marker IDs only.
/// Written as `source-{track}.slots.json` next to `presents.json`.
pub fn write_capture_slots(track: u8, slots: &impl Serialize) -> Result<()> {
    let Some(path) = file(track) else {
        return Ok(());
    };
    sidecar(&path, "slots.json", slots)
}

#[derive(Serialize)]
struct Stage {
    eligible_ids: usize,
    matched: usize,
    missing: usize,
    on_time_75ms: usize,
    all_id_p95_us: Option<i64>,
    matched_p95_us: Option<i64>,
    matched_p50_us: Option<i64>,
    matched_max_us: Option<i64>,
    deadline_met: bool,
}

fn stage(total: usize, mut latencies: Vec<i64>) -> Stage {
    latencies.sort_unstable();
    let rank = (total * 95).div_ceil(100);
    let on_time = latencies.partition_point(|&d| d <= DEADLINE_US);
    Stage {
        eligible_ids: total,
        matched: latencies.len(),
        missing: total - latencies.len(),
        on_time_75ms: on_time,
        all_id_p95_us: rank.checked_sub(1).and_then(|i| latencies.get(i).copied()),
        matched_p95_us: (latencies.len() * 95)
            .div_ceil(100)
            .checked_sub(1)
            .and_then(|i| latencies.get(i).copied()),
        matched_p50_us: latencies
            .len()
            .div_ceil(2)
            .checked_sub(1)
            .map(|i| latencies[i]),
        matched_max_us: latencies.last().copied(),
        deadline_met: total > 0 && on_time >= rank,
    }
}

pub fn capture_scores(track: u8) -> Result<serde_json::Value> {
    let path = file(track).context("missing private same-host clock directory")?;
    let source: Reference = serde_json::from_reader(File::open(&path)?)?;
    let rows: Vec<Submitted> =
        serde_json::from_reader(File::open(path.with_extension("presents.json"))?)?;
    let mut view: View<Vec<Sample>> =
        serde_json::from_reader(File::open(path.with_extension("view.json"))?)?;
    let presentation = path.with_extension("dxgi.json");
    let dxgi: Option<(i64, Vec<Presented>)> = if presentation.try_exists()? {
        Some(serde_json::from_reader(File::open(presentation)?)?)
    } else {
        None
    };
    let composed = path.with_extension("composed.json");
    let slots = path.with_extension("slots.json");
    let variable = if slots.try_exists()? {
        Some(variable::prepare(
            &slots,
            track,
            source.epoch_us,
            &rows,
            &mut view,
            dxgi.as_ref(),
        )?)
    } else {
        ensure!(
            std::env::var_os("NOISE_PROBE_VARIABLE_CONTENT").is_none(),
            "missing variable source slot ledger"
        );
        None
    };
    let hold = variable.as_ref().and_then(|(_, h)| *h);
    let dxgi_continuity = dxgi.as_ref().map(|(_, events)| {
        variable::continuity(
            view.watch_us,
            view.end_us,
            events.iter().map(|e| (e.id, e.success_us)),
            hold,
        )
    });
    let present_active_gap = dxgi.as_ref().map(|(_, events)| {
        variable::active_gap(
            view.watch_us,
            view.end_us,
            events.iter().map(|e| (e.id, e.success_us)),
            hold,
        )
    });
    let window_scores = if composed.try_exists()? {
        let (uncertainty, mut events): (i64, Vec<(u32, i64, i64)>) =
            serde_json::from_reader(File::open(composed)?)?;
        events.retain(|&(_, _, t)| (view.watch_us..=view.end_us).contains(&t));
        ensure!(
            events.windows(2).all(|p| p[0].0 < p[1].0),
            "viewer capture IDs moved backward or repeated"
        );
        let (dxgi_uncertainty, presented) = dxgi
            .as_ref()
            .context("viewer capture needs its DXGI submission ledger")?;
        let submissions: BTreeMap<_, _> = presented.iter().map(|e| (e.id, e.begin_us)).collect();
        let times: BTreeMap<_, _> = events
            .iter()
            .map(|&(id, _, observed)| (id, observed))
            .collect();
        ensure!(
            times.len() == events.len(),
            "duplicate first observations in viewer capture"
        );
        let mut last = view.watch_us;
        let mut gap = 0;
        for (id, arrived, observed) in events {
            ensure!(
                observed >= last
                    && observed >= arrived
                    && observed <= view.end_us
                    && submissions
                        .get(&id)
                        .is_some_and(|t| *t <= observed + uncertainty + dxgi_uncertainty + 2),
                "viewer capture ID {id} lacks a preceding matching Present"
            );
            gap = gap.max(observed - last);
            last = observed;
        }
        let bound = source.uncertainty_us + uncertainty + 2;
        let eligible = rows
            .iter()
            .map(|r| (r.id, source.epoch_us + r.present_offset_us))
            .filter(|(_, p)| (view.watch_us..view.end_us - DEADLINE_US).contains(p))
            .collect::<Vec<_>>();
        let delays = eligible
            .iter()
            .filter_map(|(id, start)| times.get(id).map(|end| end - start + bound))
            .collect();
        Some((
            stage(eligible.len(), delays),
            gap.max(view.end_us - last),
            bound,
            times,
        ))
    } else {
        None
    };
    let game = path.with_extension("game.json");
    let av = if game.try_exists()? {
        let (fps, anchors): (u32, Vec<AudioAnchor>) = serde_json::from_reader(File::open(game)?)?;
        ensure!(fps > 0, "invalid source rate for game audio");
        Some(av_offsets(
            &anchors,
            fps,
            &view,
            &source,
            &rows,
            dxgi.as_ref(),
            window_scores.as_ref().map(|(_, _, _, times)| times),
        ))
    } else {
        None
    };
    let wgc_active_gap = window_scores.as_ref().map(|(_, _, _, times)| {
        variable::active_gap(
            view.watch_us,
            view.end_us,
            times.iter().map(|(&id, &t)| (id, t)),
            hold,
        )
    });
    let duration = view.end_us - DEADLINE_US - view.watch_us;
    let wgc_continuity = window_scores.as_ref().map(|(_, _, _, times)| {
        variable::continuity(
            view.watch_us,
            view.end_us,
            times.iter().map(|(&id, &t)| (id, t)),
            hold,
        )
    });
    ensure!(duration > 0, "source cadence window is empty");
    let fixed_cadence = (variable.is_none() && view.fps != 0).then(|| {
        let tick = |time: i64| {
            ((time - source.epoch_us).max(0) as u64 * u64::from(view.fps)).div_ceil(1_000_000)
        };
        let start = tick(view.watch_us);
        let end = tick(view.end_us - DEADLINE_US);
        let submitted = rows
            .iter()
            .filter(|r| (start..end).contains(&u64::from(r.id)))
            .count();
        (end - start, submitted)
    });
    let mut report = compare(track, source, rows, view, dxgi)?;
    if let Some(value) = dxgi_continuity {
        report["viewer_present_continuity"] = value;
    }
    if let Some(value) = wgc_continuity {
        report["viewer_capture_continuity"] = value;
    }
    report["source_measurement_window_us"] = duration.into();
    report["distinct_source_presents_per_second"] =
        (report["eligible_successful_presents"].as_u64().unwrap_or(0) as f64 * 1_000_000.0
            / duration as f64)
            .into();
    if let Some((planned, submitted)) = fixed_cadence {
        report["scheduled_source_presents"] = planned.into();
        report["missing_scheduled_source_presents"] = (planned - submitted as u64).into();
    }
    if let Some((mut cadence, _)) = variable {
        report["scheduled_source_presents"] = cadence["scheduled_source_pictures"].clone();
        report["missing_scheduled_source_presents"] =
            cadence["missing_scheduled_source_presents"].clone();
        cadence["max_active_viewer_present_gap_us"] = serde_json::json!(present_active_gap);
        cadence["max_active_viewer_wgc_gap_us"] = serde_json::json!(wgc_active_gap);
        report["variable_cadence"] = cadence;
    }
    if let Some((observed, gap, bound, _)) = window_scores {
        report["present_to_viewer_wgc_readback"] = serde_json::to_value(observed)?;
        report["max_viewer_wgc_gap_us"] = gap.into();
        report["viewer_wgc_clock_uncertainty_us"] = bound.into();
    }
    if let Some(av) = av {
        report["game_av_timing"] = av;
    }
    Ok(report)
}

fn compare(
    track: u8,
    source: Reference,
    rows: Vec<Submitted>,
    view: View<Vec<Sample>>,
    dxgi: Option<(i64, Vec<Presented>)>,
) -> Result<serde_json::Value> {
    ensure!(
        rows.windows(2).all(|pair| pair[0].id < pair[1].id
            && pair[0].present_offset_us <= pair[1].present_offset_us),
        "source Present ledger out of order"
    );
    let bound = source.uncertainty_us + view.uncertainty_us + 2;
    ensure!(
        view.samples
            .windows(2)
            .all(|p| p[0].id < p[1].id && p[0].input_us <= p[1].input_us),
        "decoder timeline contains duplicate or backward IDs or times"
    );
    if let Some((_, events)) = &dxgi {
        ensure!(
            events
                .windows(2)
                .all(|p| p[0].id < p[1].id && p[0].success_us <= p[1].begin_us),
            "viewer Present timeline contains duplicate or backward IDs or times"
        );
    }
    let samples: BTreeMap<_, _> = view.samples.into_iter().map(|x| (x.id, x)).collect();
    let mut from_present = Vec::new();
    let mut from_capture = Vec::new();
    let mut to_capture = Vec::new();
    let mut to_input = Vec::new();
    let mut to_encoded = Vec::new();
    let mut presents = 0;
    let mut captured = 0;
    let mut from_source_to_submit = Vec::new();
    let mut from_source_to_return = Vec::new();
    let mut longest_present_gap = 0;
    let mut previous_present = view.watch_us;
    let dxgi = dxgi.map(|(uncertainty, events)| {
        for event in events
            .iter()
            .filter(|e| (view.watch_us..=view.end_us).contains(&e.success_us))
        {
            longest_present_gap = longest_present_gap.max(event.success_us - previous_present);
            previous_present = event.success_us;
        }
        longest_present_gap = longest_present_gap.max(view.end_us - previous_present);
        (
            source.uncertainty_us + uncertainty + 2,
            events
                .into_iter()
                .map(|e| (e.id, e))
                .collect::<BTreeMap<_, _>>(),
        )
    });
    for row in rows {
        let present = source.epoch_us + row.present_offset_us;
        if !(view.watch_us..view.end_us - DEADLINE_US).contains(&present) {
            continue;
        }
        presents += 1;
        if let Some((bound, events)) = &dxgi
            && let Some(event) = events.get(&row.id)
            && event.success_us <= view.end_us
        {
            let input = samples
                .get(&row.id)
                .context("presented ID was never submitted to decoder")?;
            ensure!(
                event.begin_us + bound >= present
                    && event.success_us >= event.begin_us
                    && event.begin_us + bound + view.uncertainty_us >= input.input_us,
                "viewer Present precedes its input"
            );
            from_source_to_submit.push(event.begin_us - present + bound);
            from_source_to_return.push(event.success_us - present + bound);
        }
        let observed = row.captured_offset_us.map(|t| source.epoch_us + t);
        if let Some(encoded) = row.encoded_offset_us {
            ensure!(
                row.captured_offset_us.is_some_and(|c| c <= encoded),
                "encoder output preceded capture"
            );
            if source.epoch_us + encoded <= view.end_us {
                to_encoded.push(encoded - row.present_offset_us + 1);
            }
        }
        if let Some(c) = observed.filter(|&t| t <= view.end_us) {
            ensure!(c >= present, "capture preceded matching Present");
            captured += 1;
            // Both timestamps are from the same publisher clock.
            to_capture.push(c - present + 1);
        }
        let Some(sample) = samples.get(&row.id) else {
            continue;
        };
        let observed = observed.context("viewer received a source ID missing from capture")?;
        ensure!(
            sample.input_us + bound >= observed,
            "decoder input preceded matching capture"
        );
        if sample.input_us <= view.end_us {
            to_input.push(sample.input_us - present + bound);
        }
        if let Some(pixel) = sample.pixel_us.filter(|&t| t <= view.end_us) {
            ensure!(
                pixel + bound >= observed,
                "viewer pixel preceded matching capture"
            );
            from_present.push(pixel - present + bound);
            if observed <= view.end_us {
                from_capture.push(pixel - observed + bound);
            }
        }
    }
    let mut output = serde_json::json!({ "track": track, "eligible_successful_presents":presents,
        "eligible_distinct_captures":captured, "clock_uncertainty_us":bound,
        "present_to_capture_marker":stage(presents, to_capture),
        "present_to_encoder_output":stage(presents, to_encoded),
        "present_to_decoder_input":stage(presents, to_input),
        "present_to_decoded_pixel":stage(presents, from_present),
        "capture_marker_to_decoded_pixel":stage(captured, from_capture),
        "source_denominator":"successful DXGI Presents during Watch with 75 ms available for delivery" });
    if let Some((bound, _)) = dxgi {
        output["present_to_viewer_present_start"] =
            serde_json::to_value(stage(presents, from_source_to_submit))?;
        output["present_to_viewer_present_return"] =
            serde_json::to_value(stage(presents, from_source_to_return))?;
        output["viewer_present_clock_uncertainty_us"] = bound.into();
        output["max_viewer_present_gap_us"] = longest_present_gap.into();
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_phase_is_removed_from_audio_video_differential() {
        let source = Reference {
            epoch_us: 0,
            uncertainty_us: 1,
        };
        let rows = [Submitted {
            id: 10,
            present_offset_us: 10_000,
            arrival_offset_us: Some(11_000),
            captured_offset_us: Some(12_000),
            encoded_offset_us: Some(15_000),
        }];
        let view = View {
            fps: 120,
            watch_us: 0,
            end_us: 500_000,
            uncertainty_us: 1,
            samples: vec![Sample {
                id: 10,
                origin_id: None,
                input_us: 40_000,
                pixel_us: Some(50_000),
            }],
        };
        let anchors = [
            AudioAnchor {
                input_after_watch_us: 12_000,
                pcm_after_watch_us: Some(49_000),
            },
            AudioAnchor {
                input_after_watch_us: 112_000,
                pcm_after_watch_us: None,
            },
        ];
        let dxgi = (
            1,
            vec![Presented {
                id: 10,
                slot_id: None,
                begin_us: 52_000,
                success_us: 53_000,
            }],
        );
        let observed = BTreeMap::from([(10, 57_000)]);
        let av = av_offsets(
            &anchors,
            120,
            &view,
            &source,
            &rows,
            Some(&dxgi),
            Some(&observed),
        );
        assert_eq!(
            av["viewer_wgc_readback_minus_pcm_latency"]["median_signed_us"],
            10_000
        );
        assert_eq!(av["eligible_100ms_anchors"], 2);
        assert_eq!(
            av["input_phase_video_minus_audio"]["median_signed_us"],
            -2000
        );
        assert_eq!(
            av["decoded_pixel_minus_pcm_latency"]["median_signed_us"],
            3000
        );
        assert_eq!(
            av["viewer_present_return_minus_pcm_latency"]["median_signed_us"],
            6000
        );
        assert_eq!(
            av["viewer_present_return_minus_pcm_latency"]["matched_anchors"],
            1
        );
        let score = compare(21, source, rows.into(), view, Some(dxgi)).unwrap();
        assert_eq!(
            score["present_to_viewer_present_return"]["all_id_p95_us"],
            43_004
        );
        assert_eq!(score["max_viewer_present_gap_us"], 447_000);
    }
    #[test]
    fn missing_capture_and_missing_output_count_against_distinct_stages() {
        let rows = (0..20)
            .map(|id| Submitted {
                id,
                present_offset_us: i64::from(id) * 1000,
                arrival_offset_us: (id > 0).then_some(i64::from(id) * 1000 + 80),
                captured_offset_us: (id > 0).then_some(i64::from(id) * 1000 + 100),
                encoded_offset_us: (id > 1).then_some(i64::from(id) * 1000 + 150),
            })
            .collect();
        let samples = (2..20)
            .map(|id| Sample {
                id,
                origin_id: None,
                input_us: i64::from(id) * 1000 + 200,
                pixel_us: Some(i64::from(id) * 1000 + 500),
            })
            .collect();
        let result = compare(
            1,
            Reference {
                epoch_us: 0,
                uncertainty_us: 1,
            },
            rows,
            View {
                fps: 120,
                watch_us: 0,
                end_us: 100000,
                uncertainty_us: 2,
                samples,
            },
            None,
        )
        .unwrap();
        assert_eq!(result["present_to_capture_marker"]["on_time_75ms"], 19);
        assert_eq!(result["present_to_encoder_output"]["matched_max_us"], 151);
        assert_eq!(result["present_to_decoded_pixel"]["missing"], 2);
        assert!(result["present_to_decoded_pixel"]["all_id_p95_us"].is_null());
        assert_eq!(result["capture_marker_to_decoded_pixel"]["missing"], 1);
        assert_eq!(
            result["capture_marker_to_decoded_pixel"]["matched_p95_us"],
            405
        );
    }
}
