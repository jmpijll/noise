//! Optional server-side AV1 -> lower-resolution AV1 rendition worker.
//!
//! The host passes two already authorised native connections: `watch`
//! (subscribed to the source video track) and `publish` (joined as the output
//! video track). The worker feeds source temporal units to an FFmpeg child
//! (CUDA AV1 decode when available, downscale, frame-rate cap, `av1_nvenc`
//! encode) and publishes its output with the native AV1 envelope. The original
//! source track is untouched; the relay keeps forwarding it.
//!
//! FFmpeg is only started by [`probe`] and [`run`]; a host that never opts in
//! never executes it. Each source sequence header is inspected here, not
//! trusted from metadata: only 8-bit 4:2:0 SDR is accepted.
mod ffmpeg;
use crate::av1::order as gate;

use std::{
    collections::VecDeque,
    fmt,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use quinn::Connection;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::{Instant, interval, timeout},
};

use crate::{
    av1::{self, IVF_FRAME_HEADER_LEN, IVF_HEADER_LEN, IvfHeader, SequenceHeader},
    control, frame,
    rtc::media::{self, Codec},
};
use gate::{Gate, Unit};

/// End the rendition when the source sends nothing usable for this long.
pub const SOURCE_IDLE: Duration = Duration::from_secs(10);
const READ_DEADLINE: Duration = Duration::from_secs(1);
const SEND_DEADLINE: Duration = Duration::from_millis(250);
const WRITE_DEADLINE: Duration = Duration::from_secs(2);
/// Before FFmpeg's first output (CUDA/NVENC cold start measured at 4.6 s on
/// WSL; uncached `scale_cuda` PTX JIT measured at 12-14 s on an RTX 5090)
/// stdin is not drained; allow a longer bounded write.
const STARTUP_WRITE_DEADLINE: Duration = Duration::from_secs(30);
/// Source time an encoder may queue before its first output (cold start).
const STARTUP_BACKLOG: Duration = Duration::from_secs(8);
/// Compressed bytes one encoder may queue (8 s at 64 Mbps). Peak per worker:
/// two encoders during a rate switch, so at most 128 MiB of queued source.
/// When exceeded, the active encoder resumes at the next source key frame and
/// a replacement encoder is abandoned (the active one keeps running).
pub const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;
/// A (re)started encoder is published from its first key frame no older than
/// this behind the newest source unit, so a cold-start backlog is never sent.
const FRESH_90KHZ: u64 = 90_000 * 400 / 1000;
const KEYFRAME_RETRY: Duration = Duration::from_millis(300);
const TICK: Duration = Duration::from_millis(20);
const CONCURRENT_READS: usize = 4;
/// Concurrent output frame sends; covers the catch-up burst after a (re)start
/// (frames within [`FRESH_90KHZ`] of the fresh key frame).
const IN_FLIGHT: usize = 8;
const QUEUE: usize = 8;
const STDERR_TAIL: usize = 2048;
/// How often the requested rate is registered with the host allocator.
pub const TARGET_POLL: Duration = Duration::from_millis(500);
/// At most one encoder rate change per interval (each costs a new FFmpeg).
pub const SWITCH_INTERVAL: Duration = Duration::from_secs(5);
/// A replacement encoder that has not produced a fresh key frame by then is dropped.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Lowest encoder rate applied from an allocation.
const MIN_KBPS: u32 = 50;
/// Output frames above the envelope limit are dropped; anything above this is a broken child.
const MAX_CHILD_FRAME: usize = 16 * 1024 * 1024;

/// A probed FFmpeg installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backend {
    pub ffmpeg: PathBuf,
    /// Decode AV1 with NVDEC (`-hwaccel cuda`); otherwise libdav1d.
    pub gpu_decode: bool,
    /// Scale CUDA frames with `scale_cuda`; otherwise CPU `scale`.
    pub gpu_scale: bool,
}

/// Opt-in only: run bounded real smoke tests of `av1_nvenc`, CUDA decoding and `scale_cuda`.
pub async fn probe(ffmpeg: PathBuf) -> Result<Backend> {
    ffmpeg::probe(ffmpeg).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub track: u8,
    pub width: u16,
    pub height: u16,
    pub fps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Output {
    pub track: u8,
    pub width: u16,
    pub height: u16,
    pub fps: u32,
    pub kbps: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub backend: Backend,
    pub source: Source,
    pub output: Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    WatchClosed,
    PublishClosed,
    SourceIdle,
}

/// A rendition that is refused rather than failed. Recover with
/// `error.downcast_ref::<Declined>()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Declined {
    InvalidConfig(&'static str),
    /// PQ/HLG transfer or BT.2020 primaries/matrix in the actual bitstream.
    Hdr,
    UnsupportedFormat(&'static str),
    /// The bitstream's dimensions differ from the declared source.
    DimensionsMismatch,
}

impl fmt::Display for Declined {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(why) => write!(f, "invalid rendition config: {why}"),
            Self::Hdr => f.write_str("HDR or wide-gamut source is not supported"),
            Self::UnsupportedFormat(why) => write!(f, "unsupported source format: {why}"),
            Self::DimensionsMismatch => {
                f.write_str("source dimensions differ from the declared ones")
            }
        }
    }
}

impl std::error::Error for Declined {}

impl Config {
    pub fn validate(&self) -> Result<(), Declined> {
        let (s, o) = (self.source, self.output);
        let check = |ok: bool, why| {
            if ok {
                Ok(())
            } else {
                Err(Declined::InvalidConfig(why))
            }
        };
        check(s.track != o.track, "source and output track are the same")?;
        check(
            (16..=8192).contains(&s.width) && (16..=8192).contains(&s.height),
            "source dimensions",
        )?;
        check((1..=240).contains(&s.fps), "source fps")?;
        check(
            o.width % 2 == 0 && o.height % 2 == 0,
            "output dimensions must be even",
        )?;
        check(o.width >= 128 && o.height >= 72, "output too small")?;
        check(
            o.width <= s.width && o.height <= s.height,
            "output larger than source",
        )?;
        check((1..=s.fps).contains(&o.fps), "output fps")?;
        check((100..=50_000).contains(&o.kbps), "output bitrate")
    }
}

/// Only 8-bit 4:2:0 SDR with known (or unspecified) colour code points.
fn check_source(h: &SequenceHeader, source: Source) -> Result<(), Declined> {
    let (cp, tc, mc) = (
        h.color_primaries,
        h.transfer_characteristics,
        h.matrix_coefficients,
    );
    if matches!(tc, 16 | 18) || cp == 9 || matches!(mc, 9 | 10 | 14) {
        return Err(Declined::Hdr);
    }
    if h.bit_depth != 8 {
        return Err(Declined::UnsupportedFormat("bit depth"));
    }
    if h.mono_chrome || !(h.subsampling_x && h.subsampling_y) {
        return Err(Declined::UnsupportedFormat("chroma format"));
    }
    if !matches!(cp, 1 | 2 | 5 | 6) || !matches!(tc, 1 | 2 | 6 | 13) || !matches!(mc, 1 | 2 | 5 | 6)
    {
        return Err(Declined::UnsupportedFormat("colour description"));
    }
    if (h.max_width, h.max_height) != (u32::from(source.width), u32::from(source.height)) {
        return Err(Declined::DimensionsMismatch);
    }
    Ok(())
}

/// Output must keep the source colour description and be 8-bit 4:2:0.
fn check_output(h: &SequenceHeader, source: &SequenceHeader, output: Output) -> Result<()> {
    let colour = |h: &SequenceHeader| {
        (
            h.color_primaries,
            h.transfer_characteristics,
            h.matrix_coefficients,
            h.full_range,
        )
    };
    anyhow::ensure!(
        h.bit_depth == 8 && h.subsampling_x && h.subsampling_y && colour(h) == colour(source),
        "encoder changed the colour format"
    );
    anyhow::ensure!(
        (h.max_width, h.max_height) == (u32::from(output.width), u32::from(output.height)),
        "encoder output dimensions differ"
    );
    Ok(())
}

/// Extends the 32-bit RTP clock to a strictly increasing 64-bit one.
#[derive(Default)]
struct Clock(Option<u64>);

impl Clock {
    fn extend(&mut self, rtp: u32) -> u64 {
        let next = match self.0 {
            None => u64::from(rtp),
            Some(last) => {
                let delta = rtp.wrapping_sub(last as u32) as i32;
                last + u64::try_from(delta).ok().filter(|&d| d > 0).unwrap_or(1)
            }
        };
        self.0 = Some(next);
        next
    }
}

/// The encoder rate for a host allocation: `None` (keep the current rate) when
/// nobody watches, otherwise the allocation within `[MIN_KBPS, requested]`.
fn allocated_rate(effective: u32, requested: u32) -> Option<u32> {
    (effective > 0).then(|| effective.clamp(MIN_KBPS.min(requested), requested))
}

/// Restart the encoder only for a material change, or to restore the full rate.
fn worth_switching(applied: u32, wanted: u32, requested: u32) -> bool {
    wanted != applied
        && (wanted == requested
            || u64::from(wanted.abs_diff(applied)) * 100 >= u64::from(applied) * 15)
}

/// Ensure a temporal unit carries a sequence header, inserting `obu` after a
/// leading temporal delimiter when it is missing.
fn with_sequence_header(payload: Bytes, obu: &Bytes) -> Bytes {
    if av1::analyze_av1_temporal_unit(&payload).has_sequence_header {
        return payload;
    }
    let at = if payload.starts_with(&[0x12, 0x00]) {
        2
    } else {
        0
    };
    let mut out = Vec::with_capacity(payload.len() + obu.len());
    out.extend_from_slice(&payload[..at]);
    out.extend_from_slice(obu);
    out.extend_from_slice(&payload[at..]);
    Bytes::from(out)
}

/// Run one rendition until a connection closes, the source idles, the source
/// is declined, or FFmpeg fails. Both connections are closed on return.
/// Dropping the future kills FFmpeg (`kill_on_drop`) and aborts every task.
/// `first_frame` fires once the first encoded frame is submitted to `publish`.
///
/// While running, the worker registers `output.kbps` with the host allocator
/// through `control::video_target` every [`TARGET_POLL`]. A positive
/// allocation that differs materially from the encoder's rate is applied by
/// starting a new encoder at the next source key frame and switching to it at
/// its first key frame (at most once per [`SWITCH_INTERVAL`]); output sequence
/// numbers and source RTP times continue unchanged. An allocation of zero (no
/// viewers yet) keeps the current rate, so the first frame is still produced
/// before anyone subscribes.
pub async fn run(
    config: Config,
    watch: Connection,
    publish: Connection,
    first_frame: Option<oneshot::Sender<()>>,
) -> Result<Exit> {
    run_inner(config, watch, publish, first_frame, None).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Geometry {
    pub input: (u16, u16),
    pub output: (u16, u16),
    // A -> B -> A must still retire the first A decoder if updates coalesce.
    pub revision: u64,
}

pub(crate) struct Resize {
    pub geometry: watch::Receiver<Geometry>,
    pub ready: watch::Sender<Option<Geometry>>,
}

pub(crate) async fn run_inner(
    config: Config,
    watch: Connection,
    publish: Connection,
    first_frame: Option<oneshot::Sender<()>>,
    resize: Option<Resize>,
) -> Result<Exit> {
    let result = match config.validate() {
        Ok(()) => {
            Worker::new(config, &watch, &publish, first_frame)
                .run(resize)
                .await
        }
        Err(declined) => Err(declined.into()),
    };
    watch.close(0u8.into(), b"rendition ended");
    publish.close(0u8.into(), b"rendition ended");
    result
}

/// `(encoder generation, encoder-relative 90 kHz pts, temporal unit)`.
type Encoded = (u32, u64, Bytes);

/// Shared between the worker and one encoder's stdin/stdout tasks.
#[derive(Default)]
struct Pipe {
    /// FFmpeg has produced output: steady-state limits apply.
    started: AtomicBool,
    /// Units accepted for this encoder and not yet written to its stdin.
    queued: AtomicUsize,
    /// Their payload bytes.
    queued_bytes: AtomicUsize,
    // First decoded source timestamp in each output slot. An encoder can
    // start slowly, so keep a bounded history separate from its input queue.
    timestamps: std::sync::Mutex<VecDeque<(u64, u64)>>,
}

struct Child {
    generation: u32,
    pipe: Arc<Pipe>,
    backlog: usize,
    process: tokio::process::Child,
    input: mpsc::Sender<(u64, Bytes, bool)>,
    sequence_header: SequenceHeader,
    kbps: u32,
    /// Base-relative 90 kHz time of the first unit fed to this encoder.
    offset: u64,
    started: Instant,
    /// Published: its output passed [`check_output`] on a fresh key frame.
    verified: bool,
}

impl Pipe {
    fn record_time(&self, slot: u64, source_pts: u64) {
        let mut stamps = self.timestamps.lock().unwrap();
        if stamps.back().is_some_and(|&(last, _)| last == slot) {
            return;
        }
        if stamps.len() == 2048 {
            stamps.pop_front();
        }
        stamps.push_back((slot, source_pts));
    }

    fn source_time(&self, slot: u64) -> Option<u64> {
        let mut stamps = self.timestamps.lock().unwrap();
        while stamps.front().is_some_and(|&(old, _)| old < slot) {
            stamps.pop_front();
        }
        stamps
            .front()
            .filter(|(id, _)| *id == slot)
            .map(|(_, pts)| *pts)
    }
    /// Admit one unit of `size` bytes: up to `backlog` units before the first
    /// output, [`QUEUE`] afterwards, and never more than [`MAX_QUEUED_BYTES`].
    fn reserve(&self, size: usize, backlog: usize) -> bool {
        let limit = if self.started.load(Relaxed) {
            QUEUE
        } else {
            backlog
        };
        if self.queued.load(Relaxed) >= limit
            || self.queued_bytes.load(Relaxed) + size > MAX_QUEUED_BYTES
        {
            return false;
        }
        self.queued.fetch_add(1, Relaxed);
        self.queued_bytes.fetch_add(size, Relaxed);
        true
    }

    fn release(&self, size: usize) {
        self.queued.fetch_sub(1, Relaxed);
        self.queued_bytes.fetch_sub(size, Relaxed);
    }
}

// Keep a recovery keyframe when an earlier input already filled its output
// interval. Reuse the next slot and keep later inputs monotonic. The pipe
// retains the original source timestamp for every selected frame.
fn output_slot(nominal: u64, previous: Option<u64>, keyframe: bool) -> u64 {
    if keyframe && previous == Some(nominal) {
        nominal.saturating_add(1)
    } else {
        nominal.max(previous.unwrap_or(0))
    }
}

impl Child {
    /// Queue a unit without blocking; `false` means the encoder is behind.
    fn send(&self, pts: u64, payload: Bytes, keyframe: bool) -> bool {
        let size = payload.len();
        if !self.pipe.reserve(size, self.backlog) {
            return false;
        }
        let sent = self
            .input
            .try_send((pts - self.offset, payload, keyframe))
            .is_ok();
        if !sent {
            self.pipe.release(size);
        }
        sent
    }

    /// Stop feeding and kill it in the background; the worker's task set reaps it.
    fn retire(self, tasks: &mut JoinSet<()>) {
        let mut process = self.process;
        drop(self.input);
        tasks.spawn(async move {
            let _ = process.start_kill();
            let _ = timeout(Duration::from_secs(2), process.wait()).await;
        });
    }
}

async fn exited(child: &mut Option<Child>) -> std::io::Result<std::process::ExitStatus> {
    match child {
        Some(child) => child.process.wait().await,
        None => std::future::pending().await,
    }
}

struct Worker<'a> {
    config: Config,
    watch: &'a Connection,
    publish: &'a Connection,
    first_frame: Option<oneshot::Sender<()>>,
    tasks: JoinSet<()>,
    gate: Gate,
    clock: Clock,
    base: Option<u64>,
    active: Option<Child>,
    /// A replacement encoder started at a source key frame, not yet published.
    next: Option<Child>,
    generations: u32,
    encoded: mpsc::Sender<Encoded>,
    /// The latest positive host allocation (initially the requested rate).
    rate: u32,
    last_switch: Option<Instant>,
    sequence_header_obu: Option<Bytes>,
    /// Base-relative 90 kHz time of the newest unit fed to an encoder.
    latest_input: u64,
    want_keyframe: bool,
    last_request: Option<Instant>,
    geometry_revision: u64,
    awaiting_geometry: Option<Instant>,
    geometry_ready: Option<watch::Sender<Option<Geometry>>>,
    out_sequence: u8,
    out_last: Option<u64>,
    stderr: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

impl<'a> Worker<'a> {
    fn new(
        config: Config,
        watch: &'a Connection,
        publish: &'a Connection,
        first_frame: Option<oneshot::Sender<()>>,
    ) -> Self {
        let rate = config.output.kbps;
        Self {
            config,
            watch,
            publish,
            first_frame,
            tasks: JoinSet::new(),
            gate: Gate::default(),
            clock: Clock::default(),
            base: None,
            active: None,
            next: None,
            generations: 0,
            encoded: mpsc::channel(1).0,
            rate,
            last_switch: None,
            sequence_header_obu: None,
            latest_input: 0,
            want_keyframe: true,
            last_request: None,
            geometry_revision: 0,
            awaiting_geometry: None,
            geometry_ready: None,
            out_sequence: 0,
            out_last: None,
            stderr: Default::default(),
        }
    }

    async fn run(mut self, resize: Option<Resize>) -> Result<Exit> {
        let geometry = resize.map(|resize| {
            self.geometry_ready = Some(resize.ready);
            resize.geometry
        });
        let result = self.drive(geometry).await;
        self.tasks.abort_all();
        for mut child in [self.active.take(), self.next.take()].into_iter().flatten() {
            drop(child.input);
            let _ = child.process.start_kill();
            let _ = timeout(Duration::from_secs(2), child.process.wait()).await;
        }
        result
    }

    fn failure(&self, status: std::io::Result<std::process::ExitStatus>) -> anyhow::Error {
        let tail = String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned();
        match status {
            Ok(status) => anyhow!("ffmpeg exited ({status}): {}", tail.trim()),
            Err(error) => anyhow!("waiting for ffmpeg failed: {error}"),
        }
    }

    fn geometry(&self) -> Geometry {
        Geometry {
            input: (self.config.source.width, self.config.source.height),
            output: (self.config.output.width, self.config.output.height),
            revision: self.geometry_revision,
        }
    }

    fn set_geometry(&mut self, geometry: Geometry) {
        if self.geometry() == geometry {
            return;
        }
        for child in [self.active.take(), self.next.take()].into_iter().flatten() {
            child.retire(&mut self.tasks);
        }
        (self.config.source.width, self.config.source.height) = geometry.input;
        (self.config.output.width, self.config.output.height) = geometry.output;
        self.gate.reset();
        self.sequence_header_obu = None;
        self.geometry_revision = geometry.revision;
        self.awaiting_geometry = Some(Instant::now());
        self.want_keyframe = true;
        self.last_request = None;
        self.last_switch = None;
        if let Some(ready) = &self.geometry_ready {
            ready.send_replace(None);
        }
    }

    async fn drive(&mut self, mut geometry: Option<watch::Receiver<Geometry>>) -> Result<Exit> {
        let (source, watch, publish) = (self.config.source, self.watch, self.publish);
        let (encoded, mut out_rx) = mpsc::channel::<Encoded>(QUEUE);
        self.encoded = encoded;
        let (key_tx, mut key_rx) = mpsc::channel(1);
        let downstream = publish.clone();
        self.tasks.spawn(async move {
            while control::next_keyframe(&downstream).await.is_ok() {
                if key_tx.send(()).await.is_err() {
                    break;
                }
            }
        });
        // Register the requested rate with the host allocator and follow it.
        let (target_tx, mut target_rx) = mpsc::channel(1);
        let (allocator, requested) = (publish.clone(), self.config.output.kbps);
        self.tasks.spawn(async move {
            while let Ok(kbps) = control::video_target(&allocator, requested).await {
                if target_tx.send(kbps).await.is_err() {
                    break;
                }
                tokio::time::sleep(TARGET_POLL).await;
            }
        });
        let mut reads = JoinSet::new();
        let mut sends = JoinSet::new();
        let mut requests = JoinSet::new();
        let mut tick = interval(TICK);
        let mut last_input = Instant::now();
        loop {
            if let Some(rx) = geometry.as_mut() {
                self.set_geometry(*rx.borrow_and_update());
            }
            tokio::select! {
                changed = async {
                    match geometry.as_mut() {
                        Some(rx) => rx.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if changed.is_err() { return Ok(Exit::PublishClosed); }
                }
                stream = watch.accept_uni(), if reads.len() < CONCURRENT_READS => {
                    let Ok(mut stream) = stream else { return Ok(Exit::WatchClosed) };
                    reads.spawn(async move {
                        timeout(READ_DEADLINE, stream.read_to_end(frame::MAX_FRAME)).await
                    });
                }
                Some(read) = reads.join_next(), if !reads.is_empty() => {
                    let Ok(Ok(Ok(raw))) = read else { continue };
                    let Ok(m) = media::decode(Bytes::from(raw)) else { continue };
                    if m.track != source.track || m.codec != Codec::Av1 {
                        continue;
                    }
                    last_input = Instant::now();
                    // Admission changes the geometry before acknowledging the
                    // publisher. The read and notification can become ready together.
                    if let Some(rx) = geometry.as_mut() {
                        self.set_geometry(*rx.borrow_and_update());
                    }
                    let unit = Unit {
                        sequence: m.sequence,
                        // Trust the bitstream, not the envelope flag.
                        keyframe: av1::analyze_av1_temporal_unit(&m.payload).is_keyframe,
                        rtp_time: m.rtp_time,
                        payload: m.payload,
                    };
                    for unit in self.gate.push(unit, last_input) {
                        self.feed(unit)?;
                    }
                }
                Some(()) = key_rx.recv() => self.want_keyframe = true,
                Some(kbps) = target_rx.recv() => {
                    if let Some(rate) = allocated_rate(kbps, self.config.output.kbps) {
                        self.rate = rate;
                    }
                }
                Some((generation, pts, payload)) = out_rx.recv() => {
                    self.publish_frame(generation, pts, &payload, &mut sends)?;
                }
                Some(_) = sends.join_next(), if !sends.is_empty() => {}
                Some(_) = requests.join_next(), if !requests.is_empty() => {}
                status = exited(&mut self.active) => return Err(self.failure(status)),
                status = exited(&mut self.next) => {
                    eprintln!("rendition encoder switch failed: {:#}", self.failure(status));
                    self.abandon_switch();
                }
                _ = publish.closed() => return Ok(Exit::PublishClosed),
                _ = watch.closed() => return Ok(Exit::WatchClosed),
                _ = tick.tick() => {
                    let now = Instant::now();
                    if now.duration_since(last_input) >= SOURCE_IDLE {
                        return Ok(Exit::SourceIdle);
                    }
                    anyhow::ensure!(
                        self.awaiting_geometry.is_none_or(|since| now.duration_since(since) < SOURCE_IDLE),
                        "timed out waiting for a keyframe at the new source dimensions"
                    );
                    if self
                        .next
                        .as_ref()
                        .is_some_and(|n| now.duration_since(n.started) >= SWITCH_TIMEOUT)
                    {
                        self.abandon_switch();
                    }
                    self.gate.expire(now);
                    if std::mem::take(&mut self.gate.lost) || self.switch_wanted(now) {
                        self.want_keyframe = true;
                    }
                    if self.want_keyframe
                        && requests.is_empty()
                        && self.last_request.is_none_or(|t| now.duration_since(t) >= KEYFRAME_RETRY)
                    {
                        self.last_request = Some(now);
                        let (upstream, track) = (watch.clone(), source.track);
                        requests.spawn(async move {
                            let _ = control::request_keyframe(&upstream, track).await;
                        });
                    }
                }
            }
        }
    }

    /// A rate change is due and allowed now (at most one per [`SWITCH_INTERVAL`]).
    fn switch_wanted(&self, now: Instant) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        self.next.is_none()
            && active.verified
            && worth_switching(active.kbps, self.rate, self.config.output.kbps)
            && self
                .last_switch
                .is_none_or(|t| now.duration_since(t) >= SWITCH_INTERVAL)
    }

    /// Drop a replacement encoder; the active one was fed throughout.
    fn abandon_switch(&mut self) {
        if let Some(next) = self.next.take() {
            next.retire(&mut self.tasks);
            self.last_switch = Some(Instant::now());
        }
    }

    /// Hand one in-order source unit to FFmpeg, starting it on the first key frame.
    fn feed(&mut self, unit: Unit) -> Result<()> {
        if !self.gate.synced() && !unit.keyframe {
            return Ok(()); // Dropped earlier in this batch; wait for a key frame.
        }
        let header = SequenceHeader::find(&unit.payload).transpose()?;
        if self.awaiting_geometry.is_some() {
            let expected = self.geometry().input;
            if !unit.keyframe
                || header.as_ref().is_none_or(|h| {
                    (h.max_width, h.max_height) != (u32::from(expected.0), u32::from(expected.1))
                })
            {
                self.gate.reset();
                return Ok(());
            }
            self.awaiting_geometry = None;
        }
        if let Some(header) = &header {
            check_source(header, self.config.source)?;
            if let Some(child) = &self.active {
                anyhow::ensure!(
                    *header == child.sequence_header,
                    Declined::UnsupportedFormat("source changed format mid-stream")
                );
            }
            self.sequence_header_obu = av1::extract_sequence_header_obu(&unit.payload);
        }
        if unit.keyframe {
            self.want_keyframe = false;
        }
        let pts = self.clock.extend(unit.rtp_time);
        let pts = pts - *self.base.get_or_insert(pts);
        self.latest_input = pts;
        let payload = unit.payload;
        if let Some(active) = &self.active {
            if unit.keyframe
                && self.switch_wanted(Instant::now())
                && let Some(obu) = &self.sequence_header_obu
            {
                // The replacement starts on this key frame and runs beside
                // the active encoder until it yields a fresh key frame.
                let header = active.sequence_header;
                let first = with_sequence_header(payload.clone(), obu);
                self.last_switch = Some(Instant::now());
                let next = self.spawn(header, self.rate, pts)?;
                if next.send(pts, first, true) {
                    self.next = Some(next);
                } else {
                    next.retire(&mut self.tasks);
                }
            } else if let Some(next) = &self.next
                && !next.send(pts, payload.clone(), unit.keyframe)
            {
                self.abandon_switch();
            }
        } else {
            let Some(header) = header else {
                // The decoder needs a sequence header before the first frame.
                self.gate.reset();
                return Ok(());
            };
            self.active = Some(self.spawn(header, self.rate, pts)?);
        }
        if !self
            .active
            .as_ref()
            .expect("started")
            .send(pts, payload, unit.keyframe)
        {
            // FFmpeg is behind: never queue unboundedly; resume at a key frame.
            self.abandon_switch();
            self.gate.reset();
        }
        Ok(())
    }

    fn spawn(&mut self, header: SequenceHeader, kbps: u32, offset: u64) -> Result<Child> {
        let (backend, source) = (&self.config.backend, self.config.source);
        let output = Output {
            kbps,
            ..self.config.output
        };
        let args = ffmpeg::args(backend, &output, &header);
        let mut process = Command::new(&backend.ffmpeg)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", backend.ffmpeg.display()))?;
        let mut stdin = process.stdin.take().context("ffmpeg stdin")?;
        let stdout = process.stdout.take().context("ffmpeg stdout")?;
        let mut stderr = process.stderr.take().context("ffmpeg stderr")?;
        let backlog =
            usize::try_from(u64::from(source.fps) * STARTUP_BACKLOG.as_secs())?.max(QUEUE);
        let (input, mut input_rx) = mpsc::channel::<(u64, Bytes, bool)>(backlog);
        let pipe = Arc::new(Pipe::default());
        let writer = pipe.clone();
        let ivf = IvfHeader {
            width: source.width,
            height: source.height,
            fps_num: output.fps,
            fps_den: 1,
            frame_count: 0,
        };
        self.tasks.spawn(async move {
            let write = async {
                stdin.write_all(&ivf.to_bytes()).await?;
                let mut last_slot = None;
                while let Some((pts, payload, keyframe)) = input_rx.recv().await {
                    let size = u32::try_from(payload.len())?;
                    let nominal = u64::try_from(u128::from(pts) * u128::from(output.fps) / 90_000)?;
                    let slot = output_slot(nominal, last_slot, keyframe);
                    last_slot = Some(slot);
                    writer.record_time(slot, pts);
                    let deadline = if writer.started.load(Relaxed) {
                        WRITE_DEADLINE
                    } else {
                        STARTUP_WRITE_DEADLINE
                    };
                    timeout(deadline, async {
                        stdin
                            .write_all(&av1::ivf_frame_header_bytes(size, slot))
                            .await?;
                        stdin.write_all(&payload).await?;
                        stdin.flush().await
                    })
                    .await??;
                    writer.release(payload.len());
                }
                anyhow::Ok(())
            };
            // On error stdin closes and FFmpeg exits, which the worker reports.
            let _ = write.await;
        });
        self.generations = self.generations.wrapping_add(1);
        let generation = self.generations;
        let encoded = self.encoded.clone();
        let reader = pipe.clone();
        self.tasks.spawn(async move {
            let _ = read_output(stdout, output, generation, &reader, encoded).await;
        });
        let tail = self.stderr.clone();
        self.tasks.spawn(async move {
            let mut buf = [0u8; 512];
            while let Ok(n @ 1..) = stderr.read(&mut buf).await {
                let mut tail = tail.lock().unwrap();
                tail.extend_from_slice(&buf[..n]);
                let excess = tail.len().saturating_sub(STDERR_TAIL);
                tail.drain(..excess);
            }
        });
        Ok(Child {
            generation,
            pipe,
            backlog,
            process,
            input,
            sequence_header: header,
            kbps,
            offset,
            started: Instant::now(),
            verified: false,
        })
    }

    fn publish_frame(
        &mut self,
        generation: u32,
        pts: u64,
        payload: &Bytes,
        sends: &mut JoinSet<Result<()>>,
    ) -> Result<()> {
        let info = av1::analyze_av1_temporal_unit(payload);
        let output = self.config.output;
        let verify = |child: &Child| -> Result<()> {
            let header = SequenceHeader::find(payload)
                .ok_or_else(|| anyhow!("first encoded frame lacks a sequence header"))??;
            check_output(&header, &child.sequence_header, output)
        };
        // A (re)started encoder goes live on a fresh key frame later than
        // anything published; until then its output is discarded.
        let (out_last, latest_input) = (self.out_last, self.latest_input);
        let live = |offset: u64| {
            let pts = offset + pts;
            info.is_keyframe
                && out_last.is_none_or(|last| pts > last)
                && latest_input.saturating_sub(pts) <= FRESH_90KHZ
        };
        let offset = if let Some(next) = self.next.as_ref().filter(|n| n.generation == generation) {
            if !live(next.offset) {
                return Ok(());
            }
            verify(next)?;
            let mut next = self.next.take().expect("matched");
            next.verified = true;
            let offset = next.offset;
            if let Some(old) = self.active.replace(next) {
                old.retire(&mut self.tasks);
            }
            offset
        } else if let Some(active) = self.active.as_mut().filter(|a| a.generation == generation) {
            if !active.verified {
                if !live(active.offset) {
                    return Ok(());
                }
                verify(active)?;
                active.verified = true;
            }
            active.offset
        } else {
            return Ok(()); // From a retired encoder.
        };
        let pts = offset + pts;
        if info.is_keyframe && self.gate.synced() {
            // Satisfies a viewer's request; decoder recovery still needs a source key.
            self.want_keyframe = false;
        }
        if self.out_last.is_some_and(|last| pts <= last) {
            return Ok(()); // Never publish time going backwards.
        }
        self.out_last = Some(pts);
        let sequence = self.out_sequence;
        self.out_sequence = sequence.wrapping_add(1);
        // A skipped sequence number tells viewers to wait for a key frame.
        if payload.len() > media::MAX_VIDEO_PAYLOAD || sends.len() >= IN_FLIGHT {
            return Ok(());
        }
        let rtp_time = (self.base.unwrap_or(0) + pts) as u32;
        let data = media::encode_av1(output.track, sequence, rtp_time, info.is_keyframe, payload)?;
        let publish = self.publish.clone();
        sends.spawn(async move {
            frame::send_video(&publish, data, Instant::now() + SEND_DEADLINE).await
        });
        if let Some(first) = self.first_frame.take() {
            let _ = first.send(());
        }
        if info.is_keyframe
            && let Some(ready) = &self.geometry_ready
        {
            let geometry = self.geometry();
            ready.send_if_modified(|last| {
                if *last == Some(geometry) {
                    return false;
                }
                *last = Some(geometry);
                true
            });
        }
        Ok(())
    }
}

async fn read_output(
    mut stdout: impl AsyncRead + Unpin,
    output: Output,
    generation: u32,
    pipe: &Pipe,
    tx: mpsc::Sender<Encoded>,
) -> Result<()> {
    let mut header = [0u8; IVF_HEADER_LEN];
    stdout.read_exact(&mut header).await?;
    let header = IvfHeader::parse(&header)?;
    anyhow::ensure!(
        (header.width, header.height) == (output.width, output.height),
        "unexpected encoder output size"
    );
    let (num, den) = (u128::from(header.fps_num), u128::from(header.fps_den));
    loop {
        let mut hdr = [0u8; IVF_FRAME_HEADER_LEN];
        stdout.read_exact(&mut hdr).await?;
        let (size, pts) = av1::ivf_frame_header(&hdr);
        anyhow::ensure!(
            (1..=MAX_CHILD_FRAME).contains(&size),
            "invalid encoder frame size"
        );
        let mut payload = vec![0u8; size];
        stdout.read_exact(&mut payload).await?;
        let slot = u64::try_from(u128::from(pts) * den * u128::from(output.fps) / num)?;
        pipe.started.store(true, Relaxed);
        let Some(pts) = pipe.source_time(slot) else {
            continue;
        };
        if tx
            .send((generation, pts, Bytes::from(payload)))
            .await
            .is_err()
        {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests;
