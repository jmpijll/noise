//! Same-machine timing for the multiprocess diagnostic. The authenticated
//! publisher and viewer share only a local clock anchor; frame IDs come from
//! decoded pixels. Remote viewers can run without a shared clock directory.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{env, fs::File, path::PathBuf};
use tokio::time::Instant;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
#[cfg(feature = "windows-capture")]
#[path = "local_clock/window.rs"]
mod window;
#[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
pub use window::{AudioAnchor, write_game_clock};
#[cfg(feature = "windows-capture")]
pub use window::{
    capture_scores, write_capture_slots, write_capture_source, write_composed, write_presentation,
};

const CLOCK_DIR: &str = "NOISE_PROBE_LOCAL_CLOCK_DIR";
const DEADLINE_US: i64 = 75_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Reference {
    pub(crate) epoch_us: i64,
    pub(crate) uncertainty_us: i64,
}

pub(crate) fn capture() -> Result<(Instant, Reference)> {
    let (mut freq, mut before, mut after) = (0, 0, 0);
    // Windows QPC has one frequency and clock domain across processes on this host.
    // SAFETY: each call writes one i64 to a valid, exclusively borrowed variable.
    ensure!(
        unsafe { QueryPerformanceFrequency(&mut freq) } != 0 && freq > 0,
        "QPC frequency unavailable"
    );
    ensure!(
        unsafe { QueryPerformanceCounter(&mut before) } != 0,
        "QPC unavailable"
    );
    let instant = Instant::now();
    ensure!(
        unsafe { QueryPerformanceCounter(&mut after) } != 0 && after >= before,
        "invalid QPC sample"
    );
    let micros = |ticks: i64| i128::from(ticks) * 1_000_000 / i128::from(freq);
    let low = i64::try_from(micros(before))?;
    let high = i64::try_from(micros(after))?;
    Ok((
        instant,
        Reference {
            epoch_us: low + (high - low) / 2,
            uncertainty_us: (high - low + 1) / 2 + 1,
        },
    ))
}

fn file(track: u8) -> Option<PathBuf> {
    env::var_os(CLOCK_DIR).map(|dir| PathBuf::from(dir).join(format!("source-{track}.json")))
}

pub fn source_start(track: u8) -> Result<Instant> {
    let Some(path) = file(track) else {
        return Ok(Instant::now());
    };
    let file = File::create_new(path).context("creating private source clock anchor")?;
    let (instant, reference) = capture()?;
    serde_json::to_writer(file, &reference)?;
    Ok(instant)
}

pub struct Observer {
    path: PathBuf,
    instant: Instant,
    reference: Reference,
    samples: Vec<Sample>,
}

#[cfg_attr(feature = "windows-capture", derive(Serialize, Deserialize))]
struct Sample {
    id: u32,
    #[cfg_attr(
        feature = "windows-capture",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    origin_id: Option<u32>,
    input_us: i64,
    pixel_us: Option<i64>,
}

#[derive(Default, Serialize)]
pub struct Stages {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_host_scheduled_to_decoder_input: Option<Score>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_host_scheduled_to_pixel: Option<Score>,
}

#[derive(Serialize)]
pub struct Score {
    scheduled: u64,
    first_scheduled_source_id: u64,
    source_start_relative_to_watch_us: i64,
    matched: usize,
    missing: u64,
    late: usize,
    on_time_75ms: usize,
    scheduled_p95_us: Option<i64>,
    matched_p95_us: Option<i64>,
    clock_uncertainty_us: i64,
    pub(crate) deadline_met: bool,
}

impl Observer {
    pub fn new(track: u8) -> Result<Option<Self>> {
        let Some(path) = file(track) else {
            return Ok(None);
        };
        let (instant, reference) = capture()?;
        Ok(Some(Self {
            path,
            instant,
            reference,
            samples: Vec::new(),
        }))
    }

    fn timestamp(&self, instant: Instant) -> i64 {
        let us = if instant >= self.instant {
            instant.duration_since(self.instant).as_micros() as i64
        } else {
            -(self.instant.duration_since(instant).as_micros() as i64)
        };
        self.reference.epoch_us + us
    }

    pub fn input(&mut self, id: u32, queued: Instant) -> Result<()> {
        ensure!(
            self.samples.last().is_none_or(|last| last.id < id),
            "decoder input source IDs must advance"
        );
        self.samples.push(Sample {
            id,
            origin_id: None,
            input_us: self.timestamp(queued),
            pixel_us: None,
        });
        Ok(())
    }

    pub fn pixel(&mut self, id: u32, origin_id: Option<u32>, now: Instant) -> Result<()> {
        let pixel_us = self.timestamp(now);
        let input = self
            .samples
            .last_mut()
            .context("unexpected output without decoder input")?;
        ensure!(
            input.id == id && input.pixel_us.is_none() && pixel_us >= input.input_us,
            "pixel did not match its decoder input"
        );
        input.pixel_us = Some(pixel_us);
        input.origin_id = origin_id;
        Ok(())
    }

    pub fn finish(self, requested: Instant, end: Instant, fps: u32) -> Result<Stages> {
        self.finish_with_ledger(requested, end, fps, true)
    }

    fn finish_with_ledger(
        self,
        requested: Instant,
        end: Instant,
        fps: u32,
        _record_decoder_input: bool,
    ) -> Result<Stages> {
        let source: Reference = serde_json::from_reader(File::open(&self.path)?)?;
        // Count every source tick due from Watch until the last tick given a
        // full 75 ms to arrive. The observation stays open for that final 75 ms.
        let tick_at = |us: i64| {
            let elapsed = us.saturating_sub(source.epoch_us).max(0) as u64;
            (elapsed * u64::from(fps)).div_ceil(1_000_000)
        };
        let watch_us = self.timestamp(requested);
        let first = tick_at(watch_us);
        let end_us = self.timestamp(end);
        #[cfg(feature = "windows-capture")]
        if _record_decoder_input && env::var_os("NOISE_PROBE_WINDOW_TIMING").is_some() {
            window::write_view(
                &self.path,
                &self.samples,
                watch_us,
                end_us,
                self.reference.uncertainty_us,
                fps,
            )?;
        }
        let until = tick_at(end_us - DEADLINE_US);
        ensure!(until > first, "no scheduled ticks in same-host observation");
        let scheduled = until - first;
        let uncertainty = self.reference.uncertainty_us + source.uncertainty_us + 2;
        let mut inputs = Vec::new();
        let mut pixels = Vec::new();
        for sample in self.samples {
            let id = u64::from(sample.id);
            if (first..until).contains(&id) {
                let due = source.epoch_us + (id * 1_000_000 / u64::from(fps)) as i64;
                ensure!(
                    sample.input_us + uncertainty >= due,
                    "decoder input preceded its source tick"
                );
                if sample.input_us <= end_us {
                    inputs.push(sample.input_us - due + uncertainty);
                }
                if let Some(pixel_us) = sample.pixel_us.filter(|time| *time <= end_us) {
                    pixels.push(pixel_us - due + uncertainty);
                }
            }
        }
        let rank = usize::try_from((scheduled * 95).div_ceil(100))?;
        let score = |mut latencies: Vec<i64>| {
            latencies.sort_unstable();
            let on_time = latencies.partition_point(|v| *v <= DEADLINE_US);
            Score {
                scheduled,
                first_scheduled_source_id: first,
                source_start_relative_to_watch_us: source.epoch_us - watch_us,
                matched: latencies.len(),
                missing: scheduled - latencies.len() as u64,
                late: latencies.len() - on_time,
                on_time_75ms: on_time,
                scheduled_p95_us: latencies.get(rank - 1).copied(),
                matched_p95_us: (latencies.len() * 95)
                    .div_ceil(100)
                    .checked_sub(1)
                    .and_then(|i| latencies.get(i).copied()),
                clock_uncertainty_us: uncertainty,
                deadline_met: on_time >= rank,
            }
        };
        Ok(Stages {
            same_host_scheduled_to_decoder_input: Some(score(inputs)),
            same_host_scheduled_to_pixel: Some(score(pixels)),
        })
    }
}

#[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
#[derive(Serialize)]
pub struct PresentedTiming {
    track: u8,
    same_host_source_tick_to_present_return: Option<Score>,
    max_progress_gap_us: u64,
    pub deadline_met: Option<bool>,
}

#[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
pub fn score_presented(
    slot: &noise_relay::native_video::decoder::SlotReport,
    requested: Instant,
    end: Instant,
    fps: u32,
) -> Result<PresentedTiming> {
    let mut observer = Observer::new(slot.track)?;
    let mut last = requested;
    let mut max_gap = 0;
    for event in &slot.events {
        let presented = Instant::from_std(event.present_return);
        if presented < requested || presented > end {
            continue;
        }
        max_gap = max_gap.max(presented.saturating_duration_since(last).as_micros() as u64);
        last = presented;
        if let Some(o) = &mut observer {
            let id = u32::from(event.marker_id);
            o.input(id, Instant::from_std(event.decoded_at))?;
            o.pixel(id, None, presented)?;
        }
    }
    max_gap = max_gap.max(end.saturating_duration_since(last).as_micros() as u64);
    let score = observer
        .map(|o| o.finish_with_ledger(requested, end, fps, false))
        .transpose()?
        .and_then(|s| s.same_host_scheduled_to_pixel);
    Ok(PresentedTiming {
        track: slot.track,
        deadline_met: score.as_ref().map(|s| s.deadline_met && max_gap <= 250_000),
        same_host_source_tick_to_present_return: score,
        max_progress_gap_us: max_gap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn schedule_includes_missing_ids_and_counts_the_clock_bound() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("anchor.json");
        serde_json::to_writer(
            File::create(&path).unwrap(),
            &Reference {
                epoch_us: 1_000_000,
                uncertainty_us: 1,
            },
        )
        .unwrap();
        let requested = Instant::now();
        let build = |last: u32| {
            let mut viewer = Observer {
                path: path.clone(),
                instant: requested,
                reference: Reference {
                    epoch_us: 1_000_000,
                    uncertainty_us: 1,
                },
                samples: Vec::new(),
            };
            for seq in 0..last {
                viewer
                    .input(
                        seq,
                        requested + Duration::from_millis(u64::from(seq) * 50 + 10),
                    )
                    .unwrap();
                viewer
                    .pixel(
                        seq,
                        None,
                        requested + Duration::from_millis(u64::from(seq) * 50 + 20),
                    )
                    .unwrap();
            }
            // The last scheduled frame arrives at exactly 75ms by point estimate.
            // Include clock uncertainty in its deadline test.
            viewer
                .input(19, requested + Duration::from_millis(965))
                .unwrap();
            viewer
                .pixel(19, None, requested + Duration::from_millis(1025))
                .unwrap();
            viewer
                .finish(requested, requested + Duration::from_millis(1075), 20)
                .unwrap()
        };
        let passing = build(19);
        let input = passing.same_host_scheduled_to_decoder_input.unwrap();
        let passing = passing.same_host_scheduled_to_pixel.unwrap();
        assert_eq!(
            (input.scheduled, input.matched, input.on_time_75ms),
            (20, 20, 20)
        );
        assert_eq!(
            (passing.scheduled, passing.matched, passing.on_time_75ms),
            (20, 20, 19)
        );
        assert!(passing.deadline_met);
        let failed = build(16).same_host_scheduled_to_pixel.unwrap();
        assert_eq!(
            (failed.scheduled, failed.matched, failed.on_time_75ms),
            (20, 17, 16)
        );
        assert!(!failed.deadline_met && failed.scheduled_p95_us.is_none());
    }
}
