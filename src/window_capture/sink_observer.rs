//! Optional downstream Windows Graphics Capture observer for the single
//! side-by-side `PresentationSink` window.
//!
//! Scope & honesty rules:
//! - Only accepts a typed `&PresentationSink` borrow (verified via PID, window
//!   class `"NoiseRelayDecodedPresentationWindow"`, and exact borderless
//!   physical geometry in `pool::verify_presentation_sink` and re-verified on
//!   the observer thread). Never captures displays or other applications.
//! - Cursor capture and secondary windows are disabled via `WindowPool`.
//! - Reads ONE single marker row spanning both tiles per WGC frame, closes the
//!   WinRT frame immediately, and tracks each tile's checked marker IDs,
//!   first-occurrence timestamps, gaps, repeats, foreign tags, and ordering
//!   independently for the Watch window.
//! - Bounded queues (`POOL_BUFFERS = 2` in `WindowPool`, `MAX_RAW_SAMPLES` cap)
//!   and bounded teardown (`<= 20 ms` poll timeout + `Drop` join).

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;

use crate::native_video::decoder::PresentationSink;

use super::pool::{self, PoolTelemetry, VerifiedSinkTarget, WindowPool};
use super::{Times, checked_marker, micros};

/// Short poll timeout so `finish()` / `Drop` always tears down cleanly within ~20 ms.
const POLL_TIMEOUT: Duration = Duration::from_millis(20);

/// Hard memory bound on raw captured WGC frame records (~12.5 MB; >18 min at 240 Hz).
const MAX_RAW_SAMPLES: usize = 262_144;

/// First occurrence of one checked marker ID observed on a tile in the WGC stream
/// after Windows composition.
#[derive(Clone, Copy, Debug)]
pub struct ObservedFrameEvent {
    /// Checked 16-bit marker ID recovered from the WGC captured surface.
    pub marker_id: u16,
    /// Host `Instant` captured in the WGC `FrameArrived` handler right after `TryGetNextFrame`.
    pub arrived: Instant,
    /// Host `Instant` immediately after the dual-tile marker row readback completed.
    pub observed: Instant,
    /// `Direct3D11CaptureFrame::SystemRelativeTime` in 100 ns ticks.
    pub system_relative_100ns: i64,
    /// `true` when `observed <= watch_end`.
    pub within_window: bool,
    /// `true` when the opposite tile simultaneously carried a valid matching-scene marker.
    pub peer_valid: bool,
    /// Opposite tile's valid marker ID on the same WGC frame, if `peer_valid`.
    pub peer_marker_id: Option<u16>,
    /// `true` if this first-occurrence ID was earlier than an already-observed ID on this tile.
    pub out_of_order: bool,
}

/// Independent per-tile summary of checked IDs returned by WGC after composition.
#[derive(Default, Serialize)]
pub struct ObservedSlotReport {
    pub slot: &'static str,
    pub track: u8,
    pub expected_scene: u8,
    pub distinct_within_window: usize,
    pub distinct_including_drain: usize,
    pub distinct_fps: f64,
    /// Consecutive WGC frames where this tile repeated the exact same ID.
    pub repeated_ids: u64,
    /// WGC frames where an already-seen ID reappeared after a different ID.
    pub reappeared_old_ids: u64,
    /// Out-of-order first occurrences plus reappeared older IDs.
    pub backward_ids: u64,
    /// Unreadable/idle markers seen before this tile's first valid frame.
    pub invalid_markers_before_first_valid: u64,
    /// Unreadable/corrupt markers seen after this tile produced a valid frame.
    pub invalid_markers_after_first_valid: u64,
    /// Valid-checksum markers whose scene tag did not match `expected_scene`.
    pub foreign_ids: u64,
    pub first_marker_id: Option<u16>,
    pub last_marker_id: Option<u16>,
    pub first_capture_after_watch_us: Option<u64>,
    pub longest_distinct_gap_us: u64,
    pub distinct_system_frame_interval: Times,
    pub nonmonotonic_system_timestamps: u32,
}

/// Serializable summary of downstream WGC observation of the presentation sink window.
#[derive(Serialize)]
pub struct SinkObserverReport {
    pub adapter_name: String,
    pub adapter_luid: i64,
    pub class_name: String,
    pub window_size: (u32, u32),
    pub tile_size: (u32, u32),
    pool: PoolTelemetry,
    pub sample_seconds: f64,
    pub frame_events: u64,
    pub prestart_events: u64,
    pub postend_events: u64,
    pub both_tiles_valid_frames: u64,
    pub both_tiles_advanced_frames: u64,
    pub one_tile_advanced_frames: u64,
    pub no_tile_advanced_frames: u64,
    pub max_inter_tile_id_skew: Option<u16>,
    pub capture_arrival_to_readback: Times,
    pub wgc_system_frame_interval: Times,
    pub nonmonotonic_wgc_system_timestamps: u32,
    pub sample_buffer_dropped: u64,
    pub window_closed_early: bool,
    pub capture_error: Option<String>,
    pub slots: [ObservedSlotReport; 2],
}

/// Combined summary and per-slot timestamped first-occurrence events for correlation
/// against QPC and source / presentation `Present` ledgers.
pub struct SinkObservation {
    pub report: SinkObserverReport,
    /// Per-slot first-occurrence events `[Left, Right]`.
    pub slots: [Vec<ObservedFrameEvent>; 2],
}

#[derive(Clone, Copy)]
struct RawCapturedSample {
    left: Option<(u8, u16)>,
    right: Option<(u8, u16)>,
    arrived: Instant,
    observed: Instant,
    system_relative_100ns: i64,
}

struct ObserverThreadOutput {
    adapter_name: String,
    adapter_luid: i64,
    pool: PoolTelemetry,
    samples: Vec<RawCapturedSample>,
    sample_buffer_dropped: u64,
    window_closed_early: bool,
    capture_error: Option<String>,
    stopped_at: Instant,
}

#[derive(Clone, Copy)]
struct ObserverMeta {
    class_name: &'static str,
    window_size: (u32, u32),
    tile_size: (u32, u32),
    expected_scenes: [u8; 2],
    tracks: [u8; 2],
}

/// Optional downstream WGC observer targeting exclusively one live `PresentationSink`.
///
/// Stop via `finish()` or `finish_for_window(watch_start, watch_end)` before calling
/// `PresentationSink::finish()`. Dropping stops and joins the observer thread cleanly.
pub struct SinkObserver {
    meta: ObserverMeta,
    started_at: Instant,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<ObserverThreadOutput>>>,
}

impl SinkObserver {
    /// Verify `sink` (PID, window class, borderless physical geometry) and start a
    /// dedicated WGC observer thread capturing only `sink`'s window (cursor disabled).
    /// Returns only after WGC capture is actively running.
    pub fn start(sink: &PresentationSink) -> Result<Self> {
        let target = pool::verify_presentation_sink(sink)?;
        let meta = ObserverMeta {
            class_name: target.class_name(),
            window_size: target.window_size(),
            tile_size: target.tile_size(),
            expected_scenes: target.expected_scenes(),
            tracks: target.tracks(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<()>>(1);
        let handle = thread::Builder::new()
            .name("noise-wgc-sink-obs".to_owned())
            .spawn(move || run_observer_thread(target, thread_stop, init_tx))
            .context("spawning WGC presentation sink observer thread")?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                meta,
                started_at: Instant::now(),
                stop,
                thread: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let err = match handle.join() {
                    Ok(Err(err)) => err,
                    Ok(Ok(_)) => anyhow!("sink observer exited before capture started"),
                    Err(_) => anyhow!("sink observer panicked during startup"),
                };
                Err(err)
            }
        }
    }

    /// Stop capturing, tear down the WGC pool/session, join the observer thread, and
    /// summarize over `[started_at, stopped_at]`.
    pub fn finish(self) -> Result<SinkObservation> {
        let meta = self.meta;
        let started_at = self.started_at;
        let output = self.stop_and_join()?;
        let watch_end = output.stopped_at.max(started_at + Duration::from_nanos(1));
        Ok(summarize_samples(output, meta, started_at, watch_end))
    }

    /// Stop capturing, tear down the WGC pool/session, join the observer thread, and
    /// summarize over the exact `[watch_start, watch_end]` Watch window (counting
    /// frames before `watch_start` as `prestart_events` and frames after `watch_end`
    /// in `distinct_including_drain` / `postend_events`).
    pub fn finish_for_window(
        self,
        watch_start: Instant,
        watch_end: Instant,
    ) -> Result<SinkObservation> {
        ensure!(
            watch_end > watch_start,
            "empty sink observation Watch window"
        );
        let meta = self.meta;
        let output = self.stop_and_join()?;
        Ok(summarize_samples(output, meta, watch_start, watch_end))
    }

    fn stop_and_join(mut self) -> Result<ObserverThreadOutput> {
        let Some(handle) = self.thread.take() else {
            bail!("sink observer already finished");
        };
        self.stop.store(true, AtomicOrdering::Release);
        match handle.join() {
            Ok(res) => res,
            Err(_) => bail!("WGC sink observer thread panicked"),
        }
    }
}

impl Drop for SinkObserver {
    fn drop(&mut self) {
        let Some(handle) = self.thread.take() else {
            return;
        };
        self.stop.store(true, AtomicOrdering::Release);
        let _ = handle.join();
    }
}

fn run_observer_thread(
    target: VerifiedSinkTarget,
    stop: Arc<AtomicBool>,
    init_tx: mpsc::SyncSender<Result<()>>,
) -> Result<ObserverThreadOutput> {
    let tile_width = target.tile_size().0;
    let mut pool = match WindowPool::open_verified_sink(&target) {
        Ok(pool) => {
            if init_tx.send(Ok(())).is_err() {
                drop(pool);
                bail!("sink observer caller dropped during startup");
            }
            pool
        }
        Err(err) => {
            let _ = init_tx.send(Err(err));
            bail!("sink observer initialization failed");
        }
    };

    let mut samples = Vec::new();
    let mut sample_buffer_dropped = 0u64;
    let mut window_closed_early = false;
    let mut capture_error = None;

    while !stop.load(AtomicOrdering::Acquire) {
        match pool.next_dual_tile(POLL_TIMEOUT, tile_width) {
            Ok(Some(frame)) => {
                if samples.len() < MAX_RAW_SAMPLES {
                    let left =
                        checked_marker(&frame.left_marker).map(|(scene, id)| (scene, id as u16));
                    let right =
                        checked_marker(&frame.right_marker).map(|(scene, id)| (scene, id as u16));
                    samples.push(RawCapturedSample {
                        left,
                        right,
                        arrived: frame.arrived,
                        observed: frame.observed,
                        system_relative_100ns: frame.system_relative_100ns,
                    });
                } else {
                    sample_buffer_dropped += 1;
                }
            }
            Ok(None) => {}
            Err(err) => {
                if !pool.window_alive() {
                    window_closed_early = true;
                } else {
                    capture_error = Some(format!("{err:#}"));
                }
                break;
            }
        }
    }

    let stopped_at = Instant::now();
    let adapter_name = pool.adapter_name().to_owned();
    let adapter_luid = pool.adapter_luid();
    let telemetry = pool.telemetry();
    // Bounded teardown: drop `WindowPool` explicitly on its owning capture thread.
    drop(pool);

    Ok(ObserverThreadOutput {
        adapter_name,
        adapter_luid,
        pool: telemetry,
        samples,
        sample_buffer_dropped,
        window_closed_early,
        capture_error,
        stopped_at,
    })
}

struct SlotAccumulator {
    slot_name: &'static str,
    track: u8,
    expected_scene: u8,
    seen: Box<[bool; 65_536]>,
    has_seen_valid: bool,
    last_frame_id: Option<u16>,
    highest_id: Option<u16>,
    first_marker_id: Option<u16>,
    last_marker_id: Option<u16>,
    distinct_within_window: usize,
    distinct_including_drain: usize,
    repeated_ids: u64,
    reappeared_old_ids: u64,
    backward_ids: u64,
    invalid_markers_before_first_valid: u64,
    invalid_markers_after_first_valid: u64,
    foreign_ids: u64,
    first_capture_after_watch_us: Option<u64>,
    last_distinct_at: Instant,
    longest_distinct_gap: Duration,
    last_system_100ns: Option<i64>,
    system_intervals_us: Vec<u64>,
    nonmonotonic_system_timestamps: u32,
    events: Vec<ObservedFrameEvent>,
}

impl SlotAccumulator {
    fn new(slot_name: &'static str, track: u8, expected_scene: u8, watch_start: Instant) -> Self {
        Self {
            slot_name,
            track,
            expected_scene,
            seen: vec![false; 65_536].into_boxed_slice().try_into().unwrap(),
            has_seen_valid: false,
            last_frame_id: None,
            highest_id: None,
            first_marker_id: None,
            last_marker_id: None,
            distinct_within_window: 0,
            distinct_including_drain: 0,
            repeated_ids: 0,
            reappeared_old_ids: 0,
            backward_ids: 0,
            invalid_markers_before_first_valid: 0,
            invalid_markers_after_first_valid: 0,
            foreign_ids: 0,
            first_capture_after_watch_us: None,
            last_distinct_at: watch_start,
            longest_distinct_gap: Duration::ZERO,
            last_system_100ns: None,
            system_intervals_us: Vec::new(),
            nonmonotonic_system_timestamps: 0,
            events: Vec::new(),
        }
    }

    fn observe(
        &mut self,
        marker: Option<(u8, u16)>,
        peer_valid_id: Option<u16>,
        sample: &RawCapturedSample,
        watch_start: Instant,
        watch_end: Instant,
    ) -> bool {
        match marker {
            None => {
                if self.has_seen_valid {
                    self.invalid_markers_after_first_valid += 1;
                } else {
                    self.invalid_markers_before_first_valid += 1;
                }
                self.last_frame_id = None;
                false
            }
            Some((scene, _)) if scene != self.expected_scene => {
                self.foreign_ids += 1;
                self.last_frame_id = None;
                false
            }
            Some((_, id)) => {
                self.has_seen_valid = true;
                let advanced = if !self.seen[usize::from(id)] {
                    self.seen[usize::from(id)] = true;
                    let out_of_order = self
                        .highest_id
                        .is_some_and(|hi| compare_u16_id(hi, id) == Ordering::Less);
                    if out_of_order {
                        self.backward_ids += 1;
                    } else {
                        self.highest_id = Some(id);
                    }
                    self.first_marker_id.get_or_insert(id);
                    self.last_marker_id = Some(id);
                    self.distinct_including_drain += 1;
                    let within_window = sample.observed <= watch_end;
                    if within_window {
                        self.distinct_within_window += 1;
                        self.first_capture_after_watch_us
                            .get_or_insert(micros(sample.observed - watch_start));
                        self.longest_distinct_gap = self.longest_distinct_gap.max(
                            sample
                                .observed
                                .saturating_duration_since(self.last_distinct_at),
                        );
                        self.last_distinct_at = sample.observed;
                    }
                    if let Some(prev_sys) = self.last_system_100ns {
                        if sample.system_relative_100ns > prev_sys {
                            self.system_intervals_us
                                .push((sample.system_relative_100ns - prev_sys) as u64 / 10);
                        } else {
                            self.nonmonotonic_system_timestamps += 1;
                        }
                    }
                    self.last_system_100ns = Some(sample.system_relative_100ns);
                    self.events.push(ObservedFrameEvent {
                        marker_id: id,
                        arrived: sample.arrived,
                        observed: sample.observed,
                        system_relative_100ns: sample.system_relative_100ns,
                        within_window,
                        peer_valid: peer_valid_id.is_some(),
                        peer_marker_id: peer_valid_id,
                        out_of_order,
                    });
                    true
                } else if self.last_frame_id == Some(id) {
                    self.repeated_ids += 1;
                    false
                } else {
                    self.reappeared_old_ids += 1;
                    self.backward_ids += 1;
                    false
                };
                self.last_frame_id = Some(id);
                advanced
            }
        }
    }

    fn finish(
        mut self,
        watch_end: Instant,
        sample_seconds: f64,
    ) -> (ObservedSlotReport, Vec<ObservedFrameEvent>) {
        self.longest_distinct_gap = self
            .longest_distinct_gap
            .max(watch_end.saturating_duration_since(self.last_distinct_at));
        let report = ObservedSlotReport {
            slot: self.slot_name,
            track: self.track,
            expected_scene: self.expected_scene,
            distinct_within_window: self.distinct_within_window,
            distinct_including_drain: self.distinct_including_drain,
            distinct_fps: self.distinct_within_window as f64 / sample_seconds,
            repeated_ids: self.repeated_ids,
            reappeared_old_ids: self.reappeared_old_ids,
            backward_ids: self.backward_ids,
            invalid_markers_before_first_valid: self.invalid_markers_before_first_valid,
            invalid_markers_after_first_valid: self.invalid_markers_after_first_valid,
            foreign_ids: self.foreign_ids,
            first_marker_id: self.first_marker_id,
            last_marker_id: self.last_marker_id,
            first_capture_after_watch_us: self.first_capture_after_watch_us,
            longest_distinct_gap_us: micros(self.longest_distinct_gap),
            distinct_system_frame_interval: Times::from_values(self.system_intervals_us),
            nonmonotonic_system_timestamps: self.nonmonotonic_system_timestamps,
        };
        (report, self.events)
    }
}

fn summarize_samples(
    output: ObserverThreadOutput,
    meta: ObserverMeta,
    watch_start: Instant,
    watch_end: Instant,
) -> SinkObservation {
    let samples = &output.samples;
    let sample_seconds = watch_end
        .saturating_duration_since(watch_start)
        .as_secs_f64()
        .max(1e-9);

    let mut left_acc =
        SlotAccumulator::new("left", meta.tracks[0], meta.expected_scenes[0], watch_start);
    let mut right_acc = SlotAccumulator::new(
        "right",
        meta.tracks[1],
        meta.expected_scenes[1],
        watch_start,
    );

    let mut frame_events = 0u64;
    let mut prestart_events = 0u64;
    let mut postend_events = 0u64;
    let mut both_tiles_valid_frames = 0u64;
    let mut both_tiles_advanced_frames = 0u64;
    let mut one_tile_advanced_frames = 0u64;
    let mut no_tile_advanced_frames = 0u64;
    let mut max_inter_tile_id_skew: Option<u16> = None;
    let mut arrival_to_readback_us = Vec::with_capacity(samples.len());
    let mut wgc_intervals_us = Vec::with_capacity(samples.len());
    let mut last_wgc_sys: Option<i64> = None;
    let mut nonmonotonic_wgc_sys = 0u32;

    for sample in samples {
        if sample.observed < watch_start {
            prestart_events += 1;
            continue;
        }
        frame_events += 1;
        if sample.observed > watch_end {
            postend_events += 1;
        }
        arrival_to_readback_us.push(micros(
            sample.observed.saturating_duration_since(sample.arrived),
        ));
        if let Some(prev) = last_wgc_sys {
            if sample.system_relative_100ns > prev {
                wgc_intervals_us.push((sample.system_relative_100ns - prev) as u64 / 10);
            } else {
                nonmonotonic_wgc_sys += 1;
            }
        }
        last_wgc_sys = Some(sample.system_relative_100ns);

        let left_valid_id = sample
            .left
            .and_then(|(scene, id)| (scene == meta.expected_scenes[0]).then_some(id));
        let right_valid_id = sample
            .right
            .and_then(|(scene, id)| (scene == meta.expected_scenes[1]).then_some(id));
        if let (Some(l), Some(r)) = (left_valid_id, right_valid_id) {
            both_tiles_valid_frames += 1;
            let skew = u16_circular_diff(l, r);
            max_inter_tile_id_skew = Some(max_inter_tile_id_skew.map_or(skew, |m| m.max(skew)));
        }

        let left_adv =
            left_acc.observe(sample.left, right_valid_id, sample, watch_start, watch_end);
        let right_adv =
            right_acc.observe(sample.right, left_valid_id, sample, watch_start, watch_end);
        match (left_adv, right_adv) {
            (true, true) => both_tiles_advanced_frames += 1,
            (true, false) | (false, true) => one_tile_advanced_frames += 1,
            (false, false) => no_tile_advanced_frames += 1,
        }
    }

    let (left_report, left_events) = left_acc.finish(watch_end, sample_seconds);
    let (right_report, right_events) = right_acc.finish(watch_end, sample_seconds);

    SinkObservation {
        report: SinkObserverReport {
            adapter_name: output.adapter_name,
            adapter_luid: output.adapter_luid,
            class_name: meta.class_name.to_owned(),
            window_size: meta.window_size,
            tile_size: meta.tile_size,
            pool: output.pool,
            sample_seconds,
            frame_events,
            prestart_events,
            postend_events,
            both_tiles_valid_frames,
            both_tiles_advanced_frames,
            one_tile_advanced_frames,
            no_tile_advanced_frames,
            max_inter_tile_id_skew,
            capture_arrival_to_readback: Times::from_values(arrival_to_readback_us),
            wgc_system_frame_interval: Times::from_values(wgc_intervals_us),
            nonmonotonic_wgc_system_timestamps: nonmonotonic_wgc_sys,
            sample_buffer_dropped: output.sample_buffer_dropped,
            window_closed_early: output.window_closed_early,
            capture_error: output.capture_error,
            slots: [left_report, right_report],
        },
        slots: [left_events, right_events],
    }
}

fn compare_u16_id(prev: u16, curr: u16) -> Ordering {
    if curr == prev {
        Ordering::Equal
    } else if curr.wrapping_sub(prev) < 0x8000 {
        Ordering::Greater
    } else {
        Ordering::Less
    }
}

fn u16_circular_diff(a: u16, b: u16) -> u16 {
    a.wrapping_sub(b).min(b.wrapping_sub(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_meta() -> ObserverMeta {
        ObserverMeta {
            class_name: "NoiseRelayDecodedPresentationWindow",
            window_size: (1280, 360),
            tile_size: (640, 360),
            expected_scenes: [1, 2],
            tracks: [1, 2],
        }
    }

    fn dummy_output(stopped_at: Instant) -> ObserverThreadOutput {
        ObserverThreadOutput {
            adapter_name: "Test GPU".to_owned(),
            adapter_luid: 42,
            pool: PoolTelemetry::default(),
            samples: Vec::new(),
            sample_buffer_dropped: 0,
            window_closed_early: false,
            capture_error: None,
            stopped_at,
        }
    }

    #[test]
    fn sink_observer_types_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<SinkObserver>();
        assert_send::<SinkObservation>();
        assert_send::<SinkObserverReport>();
        assert_send::<ObservedFrameEvent>();
    }

    #[test]
    fn summarize_tracks_first_occurrence_gaps_repeats_foreign_and_out_of_order() {
        let base = Instant::now();
        let watch_start = base + Duration::from_millis(50);
        let watch_end = watch_start + Duration::from_millis(100);
        let sample = |ms_from_base: u64,
                      left: Option<(u8, u16)>,
                      right: Option<(u8, u16)>,
                      sys_ms: i64| RawCapturedSample {
            left,
            right,
            arrived: base + Duration::from_millis(ms_from_base),
            observed: base + Duration::from_millis(ms_from_base) + Duration::from_micros(200),
            system_relative_100ns: sys_ms * 10_000,
        };

        let samples = vec![
            // Pre-start idle frame -> ignored for Watch first occurrences.
            sample(20, None, None, 20),
            // t=+10ms: Left arrives with ID 5; Right still showing idle invalid marker.
            sample(60, Some((1, 5)), None, 60),
            // t=+25ms: Left repeats 5; Right arrives with ID 4.
            sample(75, Some((1, 5)), Some((2, 4)), 75),
            // t=+40ms: Both advance (Left=6, Right=5).
            sample(90, Some((1, 6)), Some((2, 5)), 90),
            // t=+55ms: Left shows foreign scene 2; Right repeats 5.
            sample(105, Some((2, 99)), Some((2, 5)), 105),
            // t=+70ms: Left reappears old ID 5 (reappeared_old_ids + backward_ids); Right goes backward to new ID 3.
            sample(120, Some((1, 5)), Some((2, 3)), 120),
            // t=+110ms (post-end drain): Left advances to ID 7; Right repeats 3.
            sample(160, Some((1, 7)), Some((2, 3)), 160),
        ];

        let mut output = dummy_output(base + Duration::from_millis(170));
        output.samples = samples;
        let obs = summarize_samples(output, dummy_meta(), watch_start, watch_end);
        let r = &obs.report;
        assert_eq!(r.prestart_events, 1);
        assert_eq!(r.frame_events, 6);
        assert_eq!(r.postend_events, 1);
        assert_eq!(r.both_tiles_valid_frames, 4);
        assert_eq!(r.both_tiles_advanced_frames, 1); // t=+40ms
        assert_eq!(r.one_tile_advanced_frames, 4); // +10ms, +25ms, +70ms (right=3), +110ms (left=7)
        assert_eq!(r.no_tile_advanced_frames, 1); // +55ms (left foreign, right repeat)
        assert_eq!(r.max_inter_tile_id_skew, Some(4)); // |7 - 3| at +110ms

        // Left slot checks
        let l = &r.slots[0];
        assert_eq!(l.distinct_within_window, 2); // 5, 6
        assert_eq!(l.distinct_including_drain, 3); // 5, 6, 7
        assert_eq!(l.repeated_ids, 1); // +25ms
        assert_eq!(l.foreign_ids, 1); // +55ms
        assert_eq!(l.reappeared_old_ids, 1); // +70ms (5 reappeared after foreign/6)
        assert_eq!(l.backward_ids, 1);
        assert_eq!(l.first_marker_id, Some(5));
        assert_eq!(l.last_marker_id, Some(7));
        assert_eq!(obs.slots[0].len(), 3);
        assert!(obs.slots[0][0].within_window && !obs.slots[0][0].peer_valid);
        assert!(obs.slots[0][1].within_window && obs.slots[0][1].peer_valid);
        assert!(!obs.slots[0][2].within_window);
        // Longest gap on Left: from t=+40.2ms (last within-window distinct) to watch_end (+100ms) = 59.8ms.
        assert_eq!(l.longest_distinct_gap_us, 59_800);

        // Right slot checks
        let rt = &r.slots[1];
        assert_eq!(rt.invalid_markers_before_first_valid, 1); // +10ms
        assert_eq!(rt.invalid_markers_after_first_valid, 0);
        assert_eq!(rt.distinct_within_window, 3); // 4, 5, 3
        assert_eq!(rt.distinct_including_drain, 3);
        assert_eq!(rt.repeated_ids, 2); // +55ms (5), +110ms (3)
        assert_eq!(rt.backward_ids, 1); // ID 3 < 5 at +70ms
        assert!(obs.slots[1][2].out_of_order && obs.slots[1][2].marker_id == 3);
    }
}
