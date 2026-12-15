//! Capture generated DXGI fixtures, or start a separate user-selected window/display session via [`selected`].
//! Frame identity comes from its captured pixels, independently of API timestamps.
mod display;
mod generated;
pub(crate) mod timer;
#[doc(hidden)]
pub use timer::replay_pacer;
pub mod live;
mod pool;
#[cfg(feature = "native-nvidia")]
pub use pool::{check_native_capture_device, webview_fallback_adapter};
pub(crate) mod texture;
#[cfg(feature = "native-nvidia")]
mod resize;
pub mod selected;
#[cfg(feature = "native-nvidia")]
pub mod share;
#[cfg(feature = "native-nvidia")]
mod sink_observer;
#[cfg(feature = "native-nvidia")]
use crate::native_video::{
    capture::TextureBridge,
    encoder::{Encoder, EncoderConfig},
};
#[cfg(feature = "native-nvidia")]
pub use sink_observer::{
    ObservedFrameEvent, ObservedSlotReport, SinkObservation, SinkObserver, SinkObserverReport,
};

use anyhow::{Context, Result, ensure};
use generated::{GeneratedWindow, Schedule};
#[cfg(feature = "native-nvidia")]
use pool::Captured;
use pool::WindowPool;
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourcePixels {
    Bgra8,
    ScRgb16,
}

impl SourcePixels {
    fn winrt(self) -> windows::Graphics::DirectX::DirectXPixelFormat {
        use windows::Graphics::DirectX::DirectXPixelFormat;
        match self {
            Self::Bgra8 => DirectXPixelFormat::B8G8R8A8UIntNormalized,
            Self::ScRgb16 => DirectXPixelFormat::R16G16B16A16Float,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Config {
    pub track: u8,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u32,
}

impl Config {
    fn validate(self) -> Result<()> {
        ensure!(
            matches!(self.track, 1 | 2),
            "synthetic scene must be 1 or 2"
        );
        ensure!(
            (320..=4096).contains(&self.width)
                && (180..=2160).contains(&self.height)
                && self.width.is_multiple_of(2)
                && self.height.is_multiple_of(2),
            "invalid synthetic window dimensions"
        );
        ensure!(
            (1..=240).contains(&self.fps) && (1..=65_536).contains(&self.frames),
            "unsupported frame rate or marker count"
        );
        Ok(())
    }
}

/// Lowest and highest distinct source pictures per second in variable cadence.
pub const VARIABLE_MIN_FPS: u32 = 70;
pub const VARIABLE_MAX_FPS: u32 = 110;
/// Deterministic per-second distinct-picture rates, cycled. Both extremes occur;
/// the cycle mean is 90 pictures/s. Track 2 starts half a cycle later.
const VARIABLE_RATES: [u32; 8] = [70, 110, 85, 100, 75, 95, 80, 105];
/// A deliberate hold must exceed the 250 ms continuous-motion freeze limit.
pub const MIN_SOURCE_HOLD_MS: u32 = 251;
pub const MAX_SOURCE_HOLD_MS: u32 = 10_000;

/// One deliberate source hold: no new picture is presented during
/// `[at_ms, at_ms + duration_ms)` after the source anchor; the next distinct
/// picture is presented at `at_ms + duration_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct SourceHold {
    pub at_ms: u32,
    pub duration_ms: u32,
}

/// Opt-in variable source cadence. The generated window presents only distinct
/// pictures, 70-110 per second; the sender samples at the fixed `Config::fps`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct VariableCadence {
    pub hold: Option<SourceHold>,
}

/// Due offsets of every distinct picture ID for `seconds` of variable cadence.
pub fn variable_offsets(
    track: u8,
    seconds: u32,
    cadence: VariableCadence,
) -> Result<Vec<Duration>> {
    ensure!(matches!(track, 1 | 2), "synthetic scene must be 1 or 2");
    ensure!(seconds > 0, "variable cadence needs at least one second");
    let end = Duration::from_secs(u64::from(seconds));
    let phase = usize::from(track - 1) * VARIABLE_RATES.len() / 2;
    let mut due = Vec::new();
    for second in 0..seconds {
        let rate = VARIABLE_RATES[(second as usize + phase) % VARIABLE_RATES.len()];
        for picture in 0..rate {
            due.push(
                Duration::from_secs(u64::from(second))
                    + Duration::from_nanos(u64::from(picture) * 1_000_000_000 / u64::from(rate)),
            );
        }
    }
    if let Some(hold) = cadence.hold {
        ensure!(
            (MIN_SOURCE_HOLD_MS..=MAX_SOURCE_HOLD_MS).contains(&hold.duration_ms),
            "source hold must last {MIN_SOURCE_HOLD_MS}..={MAX_SOURCE_HOLD_MS} ms"
        );
        let at = Duration::from_millis(u64::from(hold.at_ms));
        let resume = at + Duration::from_millis(u64::from(hold.duration_ms));
        ensure!(
            hold.at_ms > 0 && resume < end,
            "source hold must start after the first picture and end before the sample ends"
        );
        due.retain(|&offset| offset < at || offset >= resume);
        let index = due.partition_point(|&offset| offset < resume);
        if due.get(index) != Some(&resume) {
            due.insert(index, resume);
        }
    }
    Ok(due)
}

struct HoldWindow {
    /// First picture ID presented after the hold.
    resume_id: u32,
    /// Scheduled interval between `resume_id - 1` and `resume_id`.
    scheduled_gap: Duration,
}

/// Variable-cadence facts recorded alongside the fixed-mode report fields.
#[derive(Serialize)]
pub struct CadenceReport {
    pub mode: &'static str,
    pub min_distinct_fps: u32,
    pub max_distinct_fps: u32,
    pub slot_fps: u32,
    pub scheduled_pictures: u32,
    pub hold: Option<SourceHold>,
    pub hold_resume_id: Option<u32>,
    pub hold_scheduled_gap_us: Option<u64>,
    /// `longest_distinct_gap_us` with the scheduled hold interval removed from
    /// the one gap that spans it. The 250 ms rule applies to this value.
    pub longest_distinct_gap_excluding_hold_us: u64,
}

pub struct Fixture {
    // Release the capture session before the HWND on every exit path.
    pool: Option<WindowPool>,
    window: GeneratedWindow,
    config: Config,
    schedule: Schedule,
    variable: Option<(VariableCadence, Option<HoldWindow>)>,
    start: Option<Instant>,
    frames: Vec<Option<Observation>>,
    last_id: Option<u32>,
    frame_events: u64,
    duplicate_ids: u64,
    backward_ids: u64,
    invalid_markers: u64,
    foreign_ids: u64,
    prestart_events: u64,
    wrong_size: u64,
}

struct Observation {
    received: Instant,
    observed: Instant,
    system_100ns: i64,
}

pub struct Picture {
    pub id: u32,
    pub received: Instant,
    pub observed: Instant,
    #[cfg(feature = "native-nvidia")]
    frame: Captured,
}

/// The encoder accepts pictures from the WGC fixture that owns its D3D device.
#[cfg(feature = "native-nvidia")]
pub struct CaptureEncoder {
    bridge: TextureBridge,
    encoder: Encoder,
}

#[cfg(feature = "native-nvidia")]
impl CaptureEncoder {
    pub fn encode(&mut self, picture: &Picture, force_idr: bool) -> Result<bytes::Bytes> {
        self.encode_sampled(picture, force_idr, None)
    }

    /// Optionally copy reference samples from this generated window's converted
    /// NV12 surface immediately before submitting the same surface to NVENC.
    pub fn encode_sampled(
        &mut self,
        picture: &Picture,
        force_idr: bool,
        sample: Option<&mut Vec<u8>>,
    ) -> Result<bytes::Bytes> {
        self.encode_texture(
            &picture.frame.texture,
            force_idr,
            sample.map(|out| (picture.id, out)),
        )
    }
    fn encode_texture(
        &mut self,
        texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        force_idr: bool,
        sample: Option<(u32, &mut Vec<u8>)>,
    ) -> Result<bytes::Bytes> {
        let stream = self.encoder.cuda_stream().unwrap_or(std::ptr::null_mut());
        self.encoder
            .encode_surface(force_idr, |destination, pitch| {
                // The encoder keeps the CUDA context current and owns the sized
                // NV12/P010 destination until this callback finishes.
                unsafe {
                    self.bridge.convert(texture, destination, pitch, stream)?;
                    if let Some((id, out)) = sample {
                        *out = self.bridge.sample(destination, pitch, id)?;
                    }
                }
                Ok(())
            })
    }
    pub fn encoder(&self) -> &Encoder {
        &self.encoder
    }
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        self.encoder.set_bitrate(kbps)
    }
}

/// An individual frame that actually appeared in the DXGI submission trace.
pub struct SourceFrame {
    pub id: u32,
    pub presented: Instant,
    pub received: Option<Instant>,
    pub observed: Option<Instant>,
}

#[derive(Default, Serialize)]
pub struct Times {
    pub count: usize,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
    pub max_us: Option<u64>,
}

impl Times {
    fn from_values(mut values: Vec<u64>) -> Self {
        if values.is_empty() {
            return Self::default();
        }
        values.sort_unstable();
        let at = |p: usize| Some(values[(values.len() * p).div_ceil(100) - 1]);
        Self {
            count: values.len(),
            p50_us: at(50usize),
            p95_us: at(95),
            p99_us: at(99),
            max_us: values.last().copied(),
        }
    }
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros() as u64
}

#[derive(Serialize)]
pub struct Report {
    pub adapter_name: String,
    pub adapter_luid: i64,
    source_window: generated::GeneratedWindowDiagnostics,
    display_targets: Vec<display::Target>,
    display_query_error: Option<String>,
    pool: pool::PoolTelemetry,
    pub track: u8,
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
    pub sample_seconds: f64,
    pub scheduled_ticks: u32,
    pub successful_presents: usize,
    pub distinct_captured_within_sample: usize,
    pub distinct_captured_including_drain: usize,
    pub distinct_fps: f64,
    pub presented_fps: f64,
    pub frame_events: u64,
    pub duplicate_ids: u64,
    pub backward_ids: u64,
    pub invalid_markers: u64,
    pub foreign_ids: u64,
    pub prestart_events: u64,
    pub size_mismatches: u64,
    pub unconfirmed_presents: u32,
    pub first_capture_after_start_us: Option<u64>,
    pub longest_distinct_gap_us: u64,
    pub present_to_capture_arrival: Times,
    pub source_present_interval: Times,
    pub present_to_marker_readback: Times,
    pub scheduled_to_marker_readback: Times,
    pub capture_arrival_to_marker_readback: Times,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cadence: Option<CadenceReport>,
    pub distinct_system_frame_interval: Times,
    pub nonmonotonic_system_timestamps: u32,
    pub scheduled_to_marker_within_75ms: usize,
    pub cadence_and_deadline_met: bool,
}

pub struct Finished {
    pub report: Report,
    pub presented: Vec<SourceFrame>,
}

fn checked_marker(samples: &[u8; 32]) -> Option<(u8, u32)> {
    let mut word = 0u32;
    for &sample in samples {
        if (80..=176).contains(&sample) {
            return None;
        }
        word = word << 1 | u32::from(sample > 176);
    }
    let [tag, hi, lo, checksum] = word.to_be_bytes();
    if !matches!(tag, 0xa1 | 0xa2) || checksum != tag ^ hi ^ lo ^ 0x5a {
        return None;
    }
    Some((tag & 15, u32::from(u16::from_be_bytes([hi, lo]))))
}

impl Fixture {
    #[cfg(feature = "native-nvidia")]
    pub fn encoder(&self, config: EncoderConfig) -> Result<CaptureEncoder> {
        ensure!(
            (config.width, config.height) == (self.config.width, self.config.height),
            "capture and encoder dimensions differ"
        );
        let pool = self.pool.as_ref().context("capture is closed")?;
        CaptureEncoder::new(pool.device(), pool.context(), config, SourcePixels::Bgra8)
    }
}

#[cfg(feature = "native-nvidia")]
impl CaptureEncoder {
    fn new(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        config: EncoderConfig,
        pixels: SourcePixels,
    ) -> Result<Self> {
        Self::with_codec(device, context, config, pixels, crate::native_video::encoder::NativeCodec::Av1)
    }

    fn with_codec(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        config: EncoderConfig,
        pixels: SourcePixels,
        codec: crate::native_video::encoder::NativeCodec,
    ) -> Result<Self> {
        let encoder = match pixels {
            SourcePixels::Bgra8 => Encoder::new_sdr(config, codec)?,
            SourcePixels::ScRgb16 if codec != crate::native_video::encoder::NativeCodec::Av1 => {
                anyhow::bail!("HDR capture requires AV1")
            }
            SourcePixels::ScRgb16 => Encoder::new_hdr_pq(config)?,
        };
        ensure!(
            encoder.supports_cuda_surface(),
            "window capture needs registered CUDA input: {}",
            encoder
                .cuda_surface_fallback_reason()
                .unwrap_or("host buffer was selected")
        );
        let bridge = TextureBridge::new(device, context, config.width, config.height, pixels)?;
        Ok(CaptureEncoder { bridge, encoder })
    }
}

impl Fixture {
    pub fn open(config: Config) -> Result<Self> {
        config.validate()?;
        let schedule = Schedule::Fixed {
            fps: config.fps,
            frames: config.frames,
        };
        Self::open_scheduled(config, schedule, None)
    }

    /// Open the same owned generated window with variable source cadence for
    /// `seconds`. `config.fps` is the fixed sender slot rate and must exceed
    /// `VARIABLE_MAX_FPS`; `config.frames` is replaced by the number of distinct
    /// scheduled pictures (marker IDs `0..frames()`).
    pub fn open_variable(
        mut config: Config,
        seconds: u32,
        cadence: VariableCadence,
    ) -> Result<Self> {
        ensure!(
            config.fps > VARIABLE_MAX_FPS,
            "variable cadence needs a slot rate above {VARIABLE_MAX_FPS} fps"
        );
        let due = variable_offsets(config.track, seconds, cadence)?;
        config.frames = u32::try_from(due.len()).context("variable schedule too long")?;
        config.validate()?;
        let hold = cadence.hold.map(|hold| {
            let resume = Duration::from_millis(u64::from(hold.at_ms) + u64::from(hold.duration_ms));
            let resume_id = due.partition_point(|&offset| offset < resume);
            HoldWindow {
                resume_id: resume_id as u32,
                scheduled_gap: due[resume_id] - due[resume_id - 1],
            }
        });
        let schedule = Schedule::offsets(due, Duration::from_secs(u64::from(seconds)))?;
        Self::open_scheduled(config, schedule, Some((cadence, hold)))
    }

    /// Number of distinct marker IDs this fixture can present.
    pub fn frames(&self) -> u32 {
        self.config.frames
    }

    fn open_scheduled(
        config: Config,
        schedule: Schedule,
        variable: Option<(VariableCadence, Option<HoldWindow>)>,
    ) -> Result<Self> {
        let window = GeneratedWindow::new(config.track, config.width, config.height)?;
        // The swap chain already paces source submissions. A second interval in
        // the capture session rounds these submissions onto the compositor clock.
        // Variable content can have two new WGC pictures waiting while an older
        // texture is being repeated. Keep one more buffer available to capture.
        let buffers = if variable.is_some() { 4 } else { 2 };
        let pool = WindowPool::open(&window, config.width, config.height, 0, buffers)?;
        Ok(Self {
            pool: Some(pool),
            window,
            config,
            schedule,
            variable,
            start: None,
            frames: (0..config.frames).map(|_| None).collect(),
            last_id: None,
            frame_events: 0,
            duplicate_ids: 0,
            backward_ids: 0,
            invalid_markers: 0,
            foreign_ids: 0,
            prestart_events: 0,
            wrong_size: 0,
        })
    }

    pub fn start(&mut self, start: Instant) -> Result<()> {
        ensure!(self.start.is_none(), "capture has already started");
        self.window.start_schedule(start, self.schedule.clone())?;
        self.start = Some(start);
        Ok(())
    }

    /// Return each advancing ID once. A timed-out poll or duplicate contributes
    /// no additional frame to the source cadence.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Picture>> {
        let start = self.start.context("synthetic capture has not started")?;
        let Some(frame) = self
            .pool
            .as_mut()
            .context("capture is closed")?
            .next(timeout)?
        else {
            return Ok(None);
        };
        if frame.observed < start {
            self.prestart_events += 1;
            return Ok(None);
        }
        self.frame_events += 1;
        if (frame.width, frame.height) != (self.config.width, self.config.height) {
            self.wrong_size += 1;
            return Ok(None);
        }
        let Some((track, id)) = checked_marker(&frame.marker) else {
            self.invalid_markers += 1;
            return Ok(None);
        };
        if track != self.config.track || id >= self.config.frames {
            self.foreign_ids += 1;
            return Ok(None);
        }
        if self.last_id.is_some_and(|prev| id < prev) {
            self.backward_ids += 1;
            return Ok(None);
        }
        if self.last_id == Some(id) {
            self.duplicate_ids += 1;
            return Ok(None);
        }
        self.last_id = Some(id);
        self.frames[id as usize] = Some(Observation {
            received: frame.arrived,
            observed: frame.observed,
            system_100ns: frame.system_relative_100ns,
        });
        Ok(Some(Picture {
            id,
            received: frame.arrived,
            observed: frame.observed,
            #[cfg(feature = "native-nvidia")]
            frame,
        }))
    }

    pub fn finish(mut self, sample_end: Instant) -> Result<Finished> {
        let pool = self.pool.take().context("capture already closed")?;
        let adapter_name = pool.adapter_name().to_owned();
        let adapter_luid = pool.adapter_luid();
        let telemetry = pool.telemetry();
        drop(pool);
        let target_info = display::targets(self.window.display_name());
        self.window.end()?;
        let source_window = self.window.diagnostics();
        let size_mismatches = self.wrong_size + telemetry.size_mismatch_dropped;
        let start = self.start.context("capture never started")?;
        ensure!(sample_end > start, "empty capture sample");
        let duration = sample_end.duration_since(start);
        let cfg = self.config;
        let scheduled = match &self.schedule {
            Schedule::Fixed { .. } => ((duration.as_nanos() * u128::from(cfg.fps))
                .div_ceil(1_000_000_000))
            .min(u128::from(cfg.frames)) as u32,
            // Distinct pictures due inside the sample, whether or not presented.
            Schedule::Offsets { due, .. } => {
                due.partition_point(|&offset| offset < duration) as u32
            }
        };
        let hold = self.variable.as_ref().and_then(|(_, hold)| hold.as_ref());
        let mut rows = Vec::new();
        let mut present_times = Vec::new();
        let mut readbacks = Vec::new();
        let mut scheduled_times = Vec::new();
        let mut mapping = Vec::new();
        let mut intervals = Vec::new();
        let mut last_system = None;
        let mut last_pixel = start;
        let mut nonmonotonic = 0;
        let mut unconfirmed = 0;
        let mut within = 0;
        let mut first = None;
        let mut longest = Duration::ZERO;
        let mut longest_unheld = Duration::ZERO;
        let mut last_observed_id: Option<u32> = None;
        for (id, frame) in self.frames.into_iter().enumerate().take(scheduled as usize) {
            let id = id as u32;
            let Some(presented) = self.window.presented(id) else {
                unconfirmed += u32::from(frame.is_some());
                continue;
            };
            if presented >= sample_end {
                continue;
            }
            rows.push(SourceFrame {
                id,
                presented,
                received: frame.as_ref().map(|f| f.received),
                observed: frame.as_ref().map(|f| f.observed),
            });
            let Some(frame) = frame else { continue };
            let due = self.schedule.due(start, id);
            ensure!(
                frame.observed >= frame.received && frame.received >= presented,
                "captured frame {id} precedes its successful source Present"
            );
            present_times.push(micros(frame.received - presented));
            readbacks.push(micros(frame.observed - presented));
            mapping.push(micros(frame.observed - frame.received));
            scheduled_times.push(micros(frame.observed.saturating_duration_since(due)));
            if let Some(prev) = last_system {
                if frame.system_100ns > prev {
                    intervals.push((frame.system_100ns - prev) as u64 / 10);
                } else {
                    nonmonotonic += 1;
                }
            }
            last_system = Some(frame.system_100ns);
            if frame.observed < sample_end {
                first.get_or_insert(micros(frame.observed - start));
                let gap = frame.observed.saturating_duration_since(last_pixel);
                longest = longest.max(gap);
                // Only the one observed gap that crosses the deliberate hold may
                // exceed the continuous-motion limit, by its scheduled length.
                let unheld = match hold {
                    Some(h)
                        if id >= h.resume_id
                            && last_observed_id.is_some_and(|prev| prev < h.resume_id) =>
                    {
                        gap.saturating_sub(h.scheduled_gap)
                    }
                    _ => gap,
                };
                longest_unheld = longest_unheld.max(unheld);
                within += 1;
                last_pixel = frame.observed;
                last_observed_id = Some(id);
            }
        }
        longest = longest.max(sample_end - last_pixel);
        longest_unheld = longest_unheld.max(sample_end - last_pixel);
        let on_time = scheduled_times.iter().filter(|&&us| us <= 75_000).count();
        let required = (scheduled as usize * 95).div_ceil(100);
        let seconds = duration.as_secs_f64();
        let source_present_interval = inter_present_times(rows.iter().map(|row| row.presented));
        let (display_targets, display_query_error) = match target_info {
            Ok(targets) => (targets, None),
            Err(error) => (Vec::new(), Some(format!("{error:#}"))),
        };
        Ok(Finished {
            report: Report {
                adapter_name,
                adapter_luid,
                source_window,
                display_targets,
                display_query_error,
                pool: telemetry,
                track: cfg.track,
                width: cfg.width,
                height: cfg.height,
                target_fps: cfg.fps,
                sample_seconds: seconds,
                scheduled_ticks: scheduled,
                successful_presents: rows.len(),
                presented_fps: rows.len() as f64 / seconds,
                distinct_captured_within_sample: within,
                distinct_captured_including_drain: readbacks.len(),
                distinct_fps: within as f64 / seconds,
                frame_events: self.frame_events,
                duplicate_ids: self.duplicate_ids,
                backward_ids: self.backward_ids,
                invalid_markers: self.invalid_markers,
                foreign_ids: self.foreign_ids,
                prestart_events: self.prestart_events,
                size_mismatches,
                unconfirmed_presents: unconfirmed,
                first_capture_after_start_us: first,
                longest_distinct_gap_us: micros(longest),
                present_to_capture_arrival: Times::from_values(present_times),
                source_present_interval,
                present_to_marker_readback: Times::from_values(readbacks),
                scheduled_to_marker_readback: Times::from_values(scheduled_times),
                capture_arrival_to_marker_readback: Times::from_values(mapping),
                cadence: self.variable.as_ref().map(|(cadence, hold)| CadenceReport {
                    mode: "variable",
                    min_distinct_fps: VARIABLE_MIN_FPS,
                    max_distinct_fps: VARIABLE_MAX_FPS,
                    slot_fps: cfg.fps,
                    scheduled_pictures: cfg.frames,
                    hold: cadence.hold,
                    hold_resume_id: hold.as_ref().map(|h| h.resume_id),
                    hold_scheduled_gap_us: hold.as_ref().map(|h| micros(h.scheduled_gap)),
                    longest_distinct_gap_excluding_hold_us: micros(longest_unheld),
                }),
                distinct_system_frame_interval: Times::from_values(intervals),
                nonmonotonic_system_timestamps: nonmonotonic,
                scheduled_to_marker_within_75ms: on_time,
                cadence_and_deadline_met: on_time >= required
                    && within >= required
                    && longest_unheld <= Duration::from_millis(250)
                    && self.foreign_ids == 0
                    && unconfirmed == 0
                    && size_mismatches == 0,
            },
            presented: rows,
        })
    }
}

fn inter_present_times(presents: impl Iterator<Item = Instant>) -> Times {
    let mut previous = None;
    let mut gaps = Vec::new();
    for current in presents {
        if let Some(prev) = previous {
            gaps.push(micros(current.duration_since(prev)));
        }
        previous = Some(current);
    }
    Times::from_values(gaps)
}

/// Render the exact same scheduled windows with their capture sessions closed.
/// The caller can sample process or GPU counters across the active interval.
pub fn render_control(
    configs: &[Config],
    duration: Duration,
    sample: impl FnOnce(Instant, Instant) -> Result<serde_json::Value>,
) -> Result<serde_json::Value> {
    let mut windows = Vec::new();
    for config in configs {
        config.validate()?;
        windows.push(GeneratedWindow::new(
            config.track,
            config.width,
            config.height,
        )?);
    }
    let start = Instant::now() + Duration::from_millis(80);
    for (window, config) in windows.iter_mut().zip(configs) {
        window.start(start, config.fps, config.frames)?;
    }
    let counters = sample(start, start + duration)?;
    let mut tracks = Vec::new();
    for (mut window, config) in windows.into_iter().zip(configs) {
        window.end()?;
        let interval =
            inter_present_times((0..config.frames).filter_map(|id| window.presented(id)));
        tracks.push(serde_json::json!({"source_window":window.diagnostics(), "source_present_interval":interval}));
    }
    Ok(
        serde_json::json!({"scope":"generated windows rendering without capture or encoding",
        "sample_seconds":duration.as_secs_f64(),"tracks":tracks,"resources":counters}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(tag: u8, hi: u8, lo: u8) -> [u8; 32] {
        let bits = u32::from_be_bytes([tag, hi, lo, tag ^ hi ^ lo ^ 0x5a]);
        std::array::from_fn(|bit| {
            if bits & (1 << (31 - bit)) != 0 {
                224
            } else {
                32
            }
        })
    }

    #[test]
    fn variable_offsets_are_deterministic_and_bounded() {
        for track in [1, 2] {
            let due = variable_offsets(track, 16, VariableCadence::default()).unwrap();
            assert_eq!(
                due,
                variable_offsets(track, 16, VariableCadence::default()).unwrap()
            );
            assert!(due.windows(2).all(|w| w[0] < w[1]));
            let mut seen = std::collections::BTreeSet::new();
            for second in 0..16u64 {
                let lo = Duration::from_secs(second);
                let hi = Duration::from_secs(second + 1);
                let count = due.iter().filter(|&&d| d >= lo && d < hi).count() as u32;
                assert!((VARIABLE_MIN_FPS..=VARIABLE_MAX_FPS).contains(&count));
                seen.insert(count);
            }
            assert!(seen.contains(&VARIABLE_MIN_FPS) && seen.contains(&VARIABLE_MAX_FPS));
            assert_eq!(due.len(), 16 * 90);
        }
        assert_ne!(
            variable_offsets(1, 2, VariableCadence::default()).unwrap(),
            variable_offsets(2, 2, VariableCadence::default()).unwrap()
        );
    }

    #[test]
    fn variable_hold_presents_nothing_new_for_longer_than_250ms() {
        let hold = SourceHold {
            at_ms: 2_000,
            duration_ms: 400,
        };
        let due = variable_offsets(1, 4, VariableCadence { hold: Some(hold) }).unwrap();
        let at = Duration::from_millis(2_000);
        let resume = Duration::from_millis(2_400);
        assert!(due.windows(2).all(|w| w[0] < w[1]));
        let index = due.partition_point(|&d| d < resume);
        assert_eq!(due[index], resume);
        assert!(due[index - 1] < at);
        assert!(due[index] - due[index - 1] > Duration::from_millis(250));
        assert!(!due.iter().any(|&d| d >= at && d < resume));
        for bad in [
            SourceHold {
                at_ms: 2_000,
                duration_ms: 250,
            },
            SourceHold {
                at_ms: 0,
                duration_ms: 300,
            },
            SourceHold {
                at_ms: 3_800,
                duration_ms: 300,
            },
        ] {
            assert!(variable_offsets(1, 4, VariableCadence { hold: Some(bad) }).is_err());
        }
    }

    #[test]
    fn verify_both_scenes_and_reject_ambiguous_or_corrupt_readbacks() {
        for (tag, id) in [(0xa1, 0u16), (0xa2, u16::MAX)] {
            let [hi, lo] = id.to_be_bytes();
            let good = strip(tag, hi, lo);
            assert_eq!(checked_marker(&good), Some((tag & 15, u32::from(id))));
            for bit in 0..32 {
                let mut changed = good;
                changed[bit] = 128;
                assert_eq!(checked_marker(&changed), None);
                changed[bit] = 255 - good[bit];
                assert_eq!(checked_marker(&changed), None);
            }
        }
        assert_eq!(checked_marker(&strip(0xa3, 0, 1)), None);
    }
}

#[cfg(all(test, feature = "native-nvidia"))]
#[path = "window_capture/sc_rgb_tests.rs"]
mod sc_rgb_tests;

#[cfg(all(test, feature = "native-nvidia"))]
mod h26x_tests;
