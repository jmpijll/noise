//! Live changes to a running native share (WP8): the update protocol between
//! the capture helper (`share-native`) and the capture worker, with no
//! capture or GPU code so every rule is unit tested with fakes.
//!
//! A change is prepared while the original stream stays live. Changes that
//! keep the pipeline (bitrate, rate mode, cursor, "Maintain frame rate",
//! audio) are ready at once. A new source, frame rate or resolution starts a
//! replacement capture and encoder; it is ready once it holds its first
//! picture. `commit` switches to it atomically on the same publication (the
//! worker then announces the new geometry and sends a keyframe); `abort`
//! drops it. Codec and HDR are fixed for the publication.
//!
//! The helper reports a change prepared only when its replacement audio is
//! open too, and committed (`committed`) only once it has landed
//! ([`Handover`]): the host acknowledged the new video format
//! ([`Event::Committed`]) and the audio binding, when the audio changed,
//! switched to the new audio (held silent from the commit until then) or
//! failed. The app sends the title to the host only after that.
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Requested picture heights (the short side of portrait sources).
pub const RESOLUTIONS: [u16; 4] = [720, 1080, 1440, 2160];
/// A replacement that shows no picture within this time fails.
pub const PREPARE_TIMEOUT: Duration = Duration::from_secs(5);

/// The video settings a live share may change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveVideo {
    pub fps: u16,
    pub requested_kbps: u32,
    pub manual: bool,
    pub resolution: u16,
    pub cursor: bool,
    pub maintain_fps: bool,
}

impl LiveVideo {
    /// Whether `next` needs a new capture and encoder (with `source_change`).
    pub fn needs_pipeline(&self, next: &Self, source_change: bool) -> bool {
        source_change || self.fps != next.fps || self.resolution != next.resolution
    }

    pub fn valid(&self) -> bool {
        RESOLUTIONS.contains(&self.resolution)
            && (1..=120).contains(&self.fps)
            && (1..=1_000_000).contains(&self.requested_kbps)
    }
}

/// The encoded size for a source whose fitted size is `fitted`: the
/// short side is capped at `resolution`, keeping the aspect, with even
/// dimensions. Never larger than `fitted` (no upscaling).
pub fn encoded_size(fitted: (u32, u32), resolution: u16) -> (u32, u32) {
    let (w, h) = fitted;
    let cap = u32::from(resolution);
    let short = w.min(h);
    if short <= cap || short == 0 {
        return (w & !1, h & !1);
    }
    let scale = |n: u32| (2 * ((u64::from(n) * u64::from(cap) + u64::from(short)) / (2 * u64::from(short)))).max(2) as u32;
    if w <= h {
        (cap & !1, scale(h).min(h & !1))
    } else {
        (scale(w).min(w & !1), cap & !1)
    }
}

/// Why a change could not be prepared (the helper's `update-failed` reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// This publication cannot take the change (codec or HDR differs, or
    /// the host cannot announce a new geometry).
    Unsupported,
    /// The new source could not be captured.
    Source,
}

impl Failure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Source => "source",
        }
    }
}

/// The source a change asks for (`share_bridge::helper_command`'s `source`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRequest {
    /// Keep the current source.
    Keep,
    /// The Windows system picker.
    Picker,
    Window { hwnd: isize, pid: u32 },
    Display(String),
}

impl SourceRequest {
    pub fn parse(source: &Value) -> Option<Self> {
        if source.is_null() {
            return Some(Self::Keep);
        }
        if source.as_str() == Some("picker") {
            return Some(Self::Picker);
        }
        if let (Some(hwnd), Some(pid)) = (source["window"].as_i64(), source["pid"].as_u64()) {
            let pid = u32::try_from(pid).ok().filter(|p| *p != 0)?;
            return Some(Self::Window {
                hwnd: isize::try_from(hwnd).ok()?,
                pid,
            });
        }
        source["display"].as_str().map(|d| Self::Display(d.to_owned()))
    }
}

/// What the publication was started with and may not change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    pub codec: String,
    pub hdr: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrepareRequest {
    pub seq: u64,
    pub video: LiveVideo,
    pub source: SourceRequest,
}

/// Read the video part of a `prepare` command. `None` without a sequence
/// number (nothing to answer); `Err` carries the answer for a refused one.
pub fn parse_prepare(
    command: &Value,
    locked: &Locked,
) -> Option<Result<PrepareRequest, (u64, Failure)>> {
    let seq = command["seq"].as_u64()?;
    let number = |k: &str| command[k].as_u64();
    let flag = |k: &str| command[k].as_bool();
    let fields = (|| {
        Some(LiveVideo {
            fps: u16::try_from(number("fps")?).ok()?,
            requested_kbps: u32::try_from(number("kbps")?).ok()?,
            manual: flag("manual")?,
            resolution: u16::try_from(number("resolution")?).ok()?,
            cursor: flag("cursor")?,
            maintain_fps: flag("maintainFps")?,
        })
    })();
    let (Some(video), Some(source)) = (
        fields.filter(LiveVideo::valid),
        SourceRequest::parse(&command["source"]),
    ) else {
        return Some(Err((seq, Failure::Unsupported)));
    };
    if command["codec"].as_str() != Some(locked.codec.as_str()) || flag("hdr") != Some(locked.hdr) {
        return Some(Err((seq, Failure::Unsupported)));
    }
    Some(Ok(PrepareRequest { seq, video, source }))
}

/// One asynchronous readback for an opted-in room preview. The reply never
/// travels through the local preview event stream.
pub type StillFrame = (Vec<u8>, (u32, u32));
pub type StillReply = tokio::sync::oneshot::Sender<StillFrame>;

#[derive(Default)]
pub(super) struct StillRequest {
    wanted: Option<StillReply>,
    pending: Option<StillReply>,
}

impl StillRequest {
    pub fn request(&mut self, reply: StillReply) {
        self.wanted = Some(reply);
    }

    pub fn wanted(&self) -> bool {
        self.wanted.as_ref().is_some_and(|sender| !sender.is_closed())
    }

    pub fn enqueued(&mut self) {
        self.pending = self.wanted.take();
    }

    pub fn take(&mut self) -> Option<StillReply> {
        self.pending.take().filter(|reply| !reply.is_closed())
    }
}

/// A command for the capture worker. `S` is the platform source.
pub enum Command<S> {
    /// `source: None` keeps the current source.
    Prepare { seq: u64, source: Option<S>, video: LiveVideo },
    Commit { seq: u64, pause_on_minimize: Option<bool> },
    Abort { seq: u64 },
    /// Enable or pause local self-preview production (GPU copy + JPEG encode).
    /// Disabled while no preview frame is visible so gaming streams pay zero
    /// preview cost when the app is minimized or the preview tile is hidden.
    Preview { enabled: bool },
    Still { stamp: crate::share_bridge::StillStamp, reply: StillReply },
    /// Hold the share open briefly when the currently captured window closes
    /// (for example a League of Legends match exiting while the desktop shell
    /// switches back to the launcher client).
    FollowGrace { enabled: bool },
}

/// Encoder measurements the worker reports about once a second.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    pub pipeline: Option<crate::share_bridge::NativePipeline>,
    /// Fresh WGC pictures retained, independent of repeated encoded frames.
    pub capture_fps: f64,
    /// Mean wall time in rate setup and encode_cached, absent for an idle encoder.
    pub encode_ms: Option<f64>,
    /// Encoded pictures per second over the last window.
    pub fps: f64,
    /// Encoded megabits per second over the same window.
    pub mbps: f64,
    /// The size the encoder actually encodes.
    pub width: u32,
    pub height: u32,
    /// A local preview (base64 JPEG), only for the sharer's own app.
    pub jpeg: Option<String>,
}

impl Measured {
    /// The helper's `metrics` line: measured values only. A window with no
    /// encoded bytes reports 0 Mbps, never the allocator's target.
    pub fn line(&self, codec: crate::rtc::media::Codec) -> Value {
        let mut line = json!({"event": "metrics", "codec": codec.name(), "hw": true,
            "captureFps": (self.capture_fps * 10.0).round() / 10.0,
            "fps": (self.fps * 10.0).round() / 10.0,
            "mbps": (self.mbps.max(0.0) * 100.0).round() / 100.0,
            "width": self.width, "height": self.height});
        if let Some(ms) = self.encode_ms {
            line["encodeMs"] = json!((ms * 1000.0).round() / 1000.0);
        }
        if let Some(pipeline) = self.pipeline {
            line["pipeline"] = json!(pipeline);
        }
        if let Some(jpeg) = &self.jpeg {
            line["jpeg"] = json!(jpeg);
        }
        line
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Prepared { seq: u64 },
    Failed { seq: u64, reason: Failure },
    Measured(Measured),
    /// A local preview picture (base64 JPEG), emitted independently of the
    /// once-per-second metrics so the Windows self-preview stays smooth.
    Preview(String),
    /// Committed change `seq` reached the host: the host acknowledged the
    /// replacement's format and every picture sent before it completed (in
    /// place: the earlier pictures completed).
    Committed { seq: u64 },
    /// The currently captured window closed while `FollowGrace` is active;
    /// the worker is waiting briefly for a replacement `Prepare`/`Commit`.
    SourceClosed,
    /// A catalogue-selected window was minimised (`true`) or restored (`false`)
    /// (W170). When minimised, the worker pauses frame delivery immediately.
    Minimized(bool),
}

/// The helper's `preview` line for a local self-preview picture.
pub fn preview_line(jpeg: &str) -> Value {
    json!({"event": "preview", "jpeg": jpeg})
}

/// One live change in the helper, from prepare to landing, so that the
/// source, its audio and the title commit together:
/// - `prepared` is reported only once the replacement video holds its first
///   picture *and* the replacement audio is open (a change that keeps its
///   audio has nothing to open). Audio that cannot open fails the change
///   before anything switched: the old stream goes on unchanged;
/// - at commit the old audio is held silent ([`Step::Hold`]) while the video
///   switches, so the new picture never plays with the old audio;
/// - once the host has the new video format (the worker's
///   [`Event::Committed`]), the new audio goes in ([`Step::Install`]);
/// - the change lands when that audio is live, or failed (an explicit
///   downgrade). Only then does the app send the title to the host.
#[derive(Debug, PartialEq, Eq)]
pub struct Handover {
    seq: u64,
    audio_changes: bool,
    video_ready: bool,
    audio_ready: bool,
    failed: bool,
    reported: bool,
    committed: bool,
    video_landed: bool,
    landed: bool,
}

/// What the helper does next for a [`Handover`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Report `prepared`: video and audio are both ready.
    Prepared { seq: u64 },
    /// The replacement audio could not open: abort the video preparation
    /// and report the change failed (`audio`).
    Failed { seq: u64 },
    /// At commit: silence the old audio binding.
    Hold,
    /// The host has the new picture: switch the audio binding to the
    /// prepared audio (or end it for Off).
    Install,
    /// Report `committed`: everything switched; `audio` is false when the
    /// new audio could not start.
    Landed { seq: u64, audio: bool },
}

impl Handover {
    pub fn new(seq: u64, audio_changes: bool) -> Self {
        Self {
            seq,
            audio_changes,
            video_ready: false,
            audio_ready: !audio_changes,
            failed: false,
            reported: false,
            committed: false,
            video_landed: false,
            landed: false,
        }
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn audio_changes(&self) -> bool {
        self.audio_changes
    }

    fn prepared(&mut self) -> Option<Step> {
        if self.failed || self.reported || !(self.video_ready && self.audio_ready) {
            return None;
        }
        self.reported = true;
        Some(Step::Prepared { seq: self.seq })
    }

    /// The worker reported [`Event::Prepared`] for this change.
    pub fn video_prepared(&mut self) -> Option<Step> {
        self.video_ready = true;
        self.prepared()
    }

    /// The replacement audio opened (`ok`) or could not.
    pub fn audio_prepared(&mut self, ok: bool) -> Option<Step> {
        if self.failed || self.audio_ready {
            return None;
        }
        if !ok {
            self.failed = true;
            return Some(Step::Failed { seq: self.seq });
        }
        self.audio_ready = true;
        self.prepared()
    }

    /// The app committed the change: `None` unless it was reported
    /// prepared; the steps to take now otherwise.
    pub fn commit(&mut self) -> Option<Vec<Step>> {
        if !self.reported || self.committed {
            return None;
        }
        self.committed = true;
        Some(if self.audio_changes { vec![Step::Hold] } else { Vec::new() })
    }

    /// The worker reported [`Event::Committed`] for `seq`: the host has the
    /// new format. A retained audio binding may have ended since prepare.
    pub fn video_landed(&mut self, seq: u64, retained_audio_ok: bool) -> Option<Step> {
        if seq != self.seq || !self.committed || self.video_landed {
            return None;
        }
        self.video_landed = true;
        if self.audio_changes {
            return Some(Step::Install);
        }
        self.landed = true;
        Some(Step::Landed { seq: self.seq, audio: retained_audio_ok })
    }

    /// The new audio is live (`ok`) or could not start.
    pub fn audio_installed(&mut self, ok: bool) -> Option<Step> {
        if !self.video_landed || self.landed {
            return None;
        }
        self.landed = true;
        Some(Step::Landed { seq: self.seq, audio: ok })
    }
}

/// A replacement's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Waiting,
    /// It holds its first picture.
    Ready,
    /// The source closed or failed.
    Lost,
}

/// Builds replacement pipelines (the worker's capture and encoder).
pub trait Preparer {
    type Source;
    type Prepared;
    /// Start capturing `source` (or the current source) for `video`.
    fn start(&mut self, source: Option<Self::Source>, video: &LiveVideo)
    -> Result<Self::Prepared, Failure>;
    fn poll(&mut self, prepared: &mut Self::Prepared) -> Readiness;
    /// Called once on an accepted source commit, including game handovers.
    fn source_committed(&mut self);
}

/// A committed change for the worker to apply now. With `prepared`, the
/// worker replaces its capture and encoder; without, only `video`'s
/// in-place settings (bitrate, mode, cursor, maintain) change.
pub struct Switch<P> {
    pub seq: u64,
    pub video: LiveVideo,
    pub prepared: Option<P>,
    pub pause_on_minimize: Option<bool>,
}

struct Pending<P> {
    seq: u64,
    video: LiveVideo,
    source_change: bool,
    prepared: Option<P>,
    ready: bool,
    started: Instant,
}

/// The worker's side of the update protocol: one change at a time.
pub struct Switcher<P> {
    current: LiveVideo,
    /// Whether the host takes a new geometry or frame rate on the same
    /// publication (`video_format`). Without it only in-place changes work.
    formats: bool,
    pending: Option<Pending<P>>,
}

impl<P> Switcher<P> {
    pub fn new(current: LiveVideo, formats: bool) -> Self {
        Self {
            current,
            formats,
            pending: None,
        }
    }

    pub fn current(&self) -> &LiveVideo {
        &self.current
    }

    pub fn preparing(&self) -> Option<u64> {
        self.pending.as_ref().map(|p| p.seq)
    }

    pub fn command<R: Preparer<Prepared = P>>(
        &mut self,
        preparer: &mut R,
        command: Command<R::Source>,
        now: Instant,
    ) -> (Vec<Event>, Option<Switch<P>>) {
        match command {
            Command::Prepare { seq, source, video } => {
                // A newer change replaces one still preparing.
                self.pending = None;
                if !video.valid() {
                    return (vec![Event::Failed { seq, reason: Failure::Unsupported }], None);
                }
                let source_change = source.is_some();
                let pipeline = self.current.needs_pipeline(&video, source_change);
                if pipeline && !self.formats {
                    return (vec![Event::Failed { seq, reason: Failure::Unsupported }], None);
                }
                let prepared = if pipeline {
                    match preparer.start(source, &video) {
                        Ok(p) => Some(p),
                        Err(reason) => return (vec![Event::Failed { seq, reason }], None),
                    }
                } else {
                    None
                };
                let ready = prepared.is_none();
                self.pending = Some(Pending {
                    seq,
                    video,
                    source_change,
                    prepared,
                    ready,
                    started: now,
                });
                let mut events = Vec::new();
                if ready {
                    events.push(Event::Prepared { seq });
                } else {
                    events.extend(self.tick(preparer, now));
                }
                (events, None)
            }
            Command::Commit { seq, pause_on_minimize } => {
                let Some(pending) = self.pending.take_if(|p| p.seq == seq && p.ready) else {
                    return (Vec::new(), None);
                };
                if pending.source_change {
                    preparer.source_committed();
                }
                self.current = pending.video;
                (
                    Vec::new(),
                    Some(Switch {
                        seq,
                        video: pending.video,
                        prepared: pending.prepared,
                        pause_on_minimize,
                    }),
                )
            }
            Command::Abort { seq } => {
                self.pending.take_if(|p| p.seq == seq);
                (Vec::new(), None)
            }
            Command::Preview { .. } | Command::Still { .. } | Command::FollowGrace { .. } => (Vec::new(), None),
        }
    }

    /// Poll a replacement still waiting for its first picture.
    pub fn tick<R: Preparer<Prepared = P>>(&mut self, preparer: &mut R, now: Instant) -> Vec<Event> {
        let Some(pending) = self.pending.as_mut().filter(|p| !p.ready) else {
            return Vec::new();
        };
        let seq = pending.seq;
        let state = match pending.prepared.as_mut() {
            Some(prepared) => preparer.poll(prepared),
            None => Readiness::Ready,
        };
        match state {
            Readiness::Ready => {
                pending.ready = true;
                vec![Event::Prepared { seq }]
            }
            Readiness::Waiting if now.saturating_duration_since(pending.started) < PREPARE_TIMEOUT => {
                Vec::new()
            }
            Readiness::Waiting | Readiness::Lost => {
                self.pending = None;
                vec![Event::Failed { seq, reason: Failure::Source }]
            }
        }
    }
}

/// Encoded pictures and bytes per second, sampled about once a second.
pub struct FpsMeter {
    since: Instant,
    captures: u32,
    encoding: Duration,
    frames: u32,
    bytes: u64,
}

impl FpsMeter {
    pub fn new(now: Instant) -> Self {
        Self {
            since: now,
            captures: 0,
            encoding: Duration::ZERO,
            frames: 0,
            bytes: 0,
        }
    }

    pub fn captured(&mut self) {
        self.captures += 1;
    }

    /// One encoded picture of `bytes`.
    pub fn frame(&mut self, bytes: usize, encoding: Duration) {
        self.encoding += encoding;
        self.frames += 1;
        self.bytes += bytes as u64;
    }

    /// Pictures per second and encoded Mbps over the window ending now,
    /// once at least a second passed.
    pub fn sample(&mut self, now: Instant, width: u32, height: u32) -> Option<Measured> {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let seconds = elapsed.as_secs_f64();
        let rates = Measured {
            pipeline: None,
            capture_fps: f64::from(self.captures) / seconds,
            encode_ms: (self.frames > 0).then(|| self.encoding.as_secs_f64() * 1000.0 / f64::from(self.frames)),
            fps: f64::from(self.frames) / seconds,
            mbps: self.bytes as f64 * 8.0 / 1_000_000.0 / seconds,
            width,
            height,
            jpeg: None,
        };
        *self = Self::new(now);
        Some(rates)
    }
}

/// With frame-rate priority off, trade cadence for detail only after sustained
/// pressure. The encoder still obeys every bitrate cut immediately.
#[derive(Default)]
pub struct Pacing {
    halved: bool,
    since: Option<Instant>,
}

impl Pacing {
    pub fn divisor(&mut self, maintain_fps: bool, fps: u16, grant: u32, requested: u32, now: Instant) -> u32 {
        if maintain_fps || fps <= 30 || grant == 0 {
            *self = Self::default();
            return 1;
        }
        let (grant, requested) = (u64::from(grant), u64::from(requested));
        let (changing, dwell) = if self.halved {
            (grant * 3 > requested * 2, Duration::from_secs(5))
        } else {
            (grant * 2 < requested, Duration::from_secs(1))
        };
        if !changing {
            self.since = None;
        } else if now.saturating_duration_since(*self.since.get_or_insert(now)) >= dwell {
            self.halved = !self.halved;
            self.since = None;
        }
        if self.halved { 2 } else { 1 }
    }
}

/// A preview JPEG is at most this size (16:9 720p box), and its base64 text
/// at most `share_bridge::MAX_JPEG_CHARS` characters.
pub const PREVIEW_BOX: (u32, u32) = (960, 540);
pub use noise_preview::MAX_PREVIEW_CHARS;
use noise_preview::{preview_jpeg_into, preview_rgba_jpeg_into};
/// Target interval between local preview updates (~24 fps, smooth without
/// adding measurable work to the real capture/encode path).
pub const PREVIEW_INTERVAL: Duration = Duration::from_millis(42);

/// Decides when the capture loop should grab a local preview copy.
#[derive(Debug)]
pub struct PreviewPacer {
    interval: Duration,
    last: Option<Instant>,
    enabled: bool,
}

impl PreviewPacer {
    pub fn new(interval: Duration) -> Self {
        Self { interval, last: None, enabled: true }
    }

    pub fn new_paused(interval: Duration) -> Self {
        Self { interval, last: None, enabled: false }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enable or pause preview grabs. Re-enabling resets the timer so the
    /// next available picture is previewed immediately.
    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled && !self.enabled {
            self.last = None;
        }
        self.enabled = enabled;
    }

    /// True when enabled, on the first picture, and afterwards whenever a new
    /// picture arrived and at least `interval` elapsed since the last grab.
    pub fn due(&mut self, now: Instant, has_new_frame: bool) -> bool {
        if !self.enabled || !has_new_frame {
            return false;
        }
        match self.last {
            None => {
                self.last = Some(now);
                true
            }
            Some(prev) if now.saturating_duration_since(prev) >= self.interval => {
                self.last = Some(now);
                true
            }
            Some(_) => false,
        }
    }
}

struct PreviewFrame {
    pixels: Vec<u8>,
    size: (u32, u32),
    /// True when `pixels` is tightly packed RGBA8 (`w * 4` stride, ready for
    /// `JpegEncoder` with zero CPU channel swizzle).
    is_rgba: bool,
    stride: usize,
}

struct PreviewMailbox {
    slot: std::sync::Mutex<Option<PreviewFrame>>,
    ready: std::sync::Condvar,
    closed: std::sync::atomic::AtomicBool,
}

/// Offloads local preview JPEG encoding onto a dedicated background thread with
/// a single latest-frame slot so the capture/encode worker never blocks or
/// builds a backlog.
pub struct PreviewEncoder {
    mailbox: std::sync::Arc<PreviewMailbox>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl PreviewEncoder {
    pub fn new(events: tokio::sync::mpsc::UnboundedSender<Event>) -> Self {
        let mailbox = std::sync::Arc::new(PreviewMailbox {
            slot: std::sync::Mutex::new(None),
            ready: std::sync::Condvar::new(),
            closed: std::sync::atomic::AtomicBool::new(false),
        });
        let shared = mailbox.clone();
        let worker = std::thread::Builder::new()
            .name("noise-preview".into())
            .spawn(move || {
                let mut rgb = Vec::new();
                let mut jpeg_buf = Vec::new();
                loop {
                    let frame = {
                        let mut guard = shared.slot.lock().unwrap();
                        loop {
                            if let Some(frame) = guard.take() {
                                break Some(frame);
                            }
                            if shared.closed.load(std::sync::atomic::Ordering::Acquire) {
                                break None;
                            }
                            guard = shared.ready.wait(guard).unwrap();
                        }
                    };
                    let Some(frame) = frame else { break };
                    let encoded = if frame.is_rgba {
                        preview_rgba_jpeg_into(frame.pixels, frame.size, &mut jpeg_buf)
                    } else {
                        preview_jpeg_into(
                            &frame.pixels,
                            frame.stride,
                            frame.size,
                            &mut rgb,
                            &mut jpeg_buf,
                        )
                    };
                    if let Some(jpeg) = encoded
                        && events.send(Event::Preview(jpeg)).is_err()
                    {
                        break;
                    }
                }
            })
            .ok();
        Self { mailbox, worker }
    }

    /// Hand a newly read-back tightly-packed RGBA8 frame to the encoder thread,
    /// overwriting any older unseen frame. Never blocks the capture/encode loop.
    pub fn submit_rgba(&self, rgba: Vec<u8>, size: (u32, u32)) {
        if let Ok(mut guard) = self.mailbox.slot.lock() {
            *guard = Some(PreviewFrame {
                pixels: rgba,
                stride: size.0 as usize * 4,
                size,
                is_rgba: true,
            });
            self.mailbox.ready.notify_one();
        }
    }

    /// Hand a newly read-back BGRA8 frame to the encoder thread, overwriting
    /// any older unseen frame. Never blocks the capture/encode loop.
    pub fn submit(&self, bgra: Vec<u8>, stride: usize, size: (u32, u32)) {
        if let Ok(mut guard) = self.mailbox.slot.lock() {
            *guard = Some(PreviewFrame {
                pixels: bgra,
                stride,
                size,
                is_rgba: false,
            });
            self.mailbox.ready.notify_one();
        }
    }
}

impl Drop for PreviewEncoder {
    fn drop(&mut self) {
        self.mailbox
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        if let Ok(mut guard) = self.mailbox.slot.lock() {
            *guard = None;
            self.mailbox.ready.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The preview size for an encoded picture: fit inside [`PREVIEW_BOX`],
/// keeping the aspect, never upscaled, at least 2×2 and even.
pub fn preview_size((w, h): (u32, u32)) -> (u32, u32) {
    let (bw, bh) = PREVIEW_BOX;
    if w <= bw && h <= bh {
        return ((w & !1).max(2), (h & !1).max(2));
    }
    let (w64, h64) = (u64::from(w), u64::from(h));
    let (pw, ph) = if w64 * u64::from(bh) >= h64 * u64::from(bw) {
        (u64::from(bw), (h64 * u64::from(bw) / w64).max(2))
    } else {
        ((w64 * u64::from(bh) / h64).max(2), u64::from(bh))
    };
    ((pw as u32 & !1).max(2), (ph as u32 & !1).max(2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn video() -> LiveVideo {
        LiveVideo {
            fps: 60,
            requested_kbps: 15_000,
            manual: false,
            resolution: 1440,
            cursor: false,
            maintain_fps: true,
        }
    }

    /// A fake pipeline: sources are names; a prepared replacement becomes
    /// ready after `frames_after` polls, or is lost.
    #[derive(Default)]
    struct Fake {
        started: Vec<(Option<&'static str>, u16)>,
        frames_after: u32,
        lose: bool,
        refuse: bool,
        gate: crate::share_bridge::PauseGate,
    }

    struct Prepared {
        source: Option<&'static str>,
        polls: u32,
    }

    impl Preparer for Fake {
        type Source = &'static str;
        type Prepared = Prepared;
        fn source_committed(&mut self) {
            self.gate.advance_still_source();
        }
        fn start(&mut self, source: Option<&'static str>, video: &LiveVideo) -> Result<Prepared, Failure> {
            if self.refuse {
                return Err(Failure::Source);
            }
            self.started.push((source, video.fps));
            Ok(Prepared { source, polls: 0 })
        }
        fn poll(&mut self, prepared: &mut Prepared) -> Readiness {
            if self.lose {
                return Readiness::Lost;
            }
            prepared.polls += 1;
            if prepared.polls > self.frames_after { Readiness::Ready } else { Readiness::Waiting }
        }
    }

    fn prepare(seq: u64, source: Option<&'static str>, video: LiveVideo) -> Command<&'static str> {
        Command::Prepare { seq, source, video }
    }

    #[test]
    fn in_place_changes_are_ready_at_once_and_switch_without_a_pipeline() {
        let (mut fake, now) = (Fake::default(), Instant::now());
        let mut s = Switcher::new(video(), true);
        let next = LiveVideo { requested_kbps: 8_000, manual: true, cursor: true, maintain_fps: false, ..video() };
        let (events, switch) = s.command(&mut fake, prepare(1, None, next), now);
        assert_eq!(events, vec![Event::Prepared { seq: 1 }]);
        assert!(switch.is_none() && fake.started.is_empty());
        // The original stays current until the commit.
        assert_eq!(s.current().requested_kbps, 15_000);
        let (_, switch) = s.command(&mut fake, Command::Commit { seq: 1, pause_on_minimize: None }, now);
        let switch = switch.unwrap();
        assert!(switch.prepared.is_none());
        assert_eq!((switch.seq, switch.video), (1, next));
        assert_eq!(*s.current(), next);
    }

    #[test]
    fn only_a_source_commit_retires_stills_including_both_game_handovers() {
        let now = Instant::now();
        let mut fake = Fake::default();
        let mut switcher = Switcher::new(video(), true);
        let gate = fake.gate.clone();
        let first = gate.still_stamp();
        assert_eq!(first.source, 0);
        for (seq, source, fps, revision) in [
            (1, None, 120, 0),                 // new encoder, same source
            (2, Some("game"), 120, 1),         // client -> game
            (3, None, 120, 1),                 // in-place change
            (4, Some("client"), 60, 2),         // game closed, grace -> client
        ] {
            let before = gate.still_stamp();
            let next = LiveVideo { fps, cursor: true, ..video() };
            switcher.command(&mut fake, prepare(seq, source, next), now);
            assert_eq!(gate.still_stamp(), before, "preparation must keep the original live");
            let commit = || Command::Commit { seq, pause_on_minimize: Some(false) };
            assert!(switcher.command(&mut fake, commit(), now).1.is_some());
            assert!(switcher.command(&mut fake, commit(), now).1.is_none());
            assert_eq!(gate.still_stamp().source, revision);
            assert!(gate.allows(first.epoch), "no pause during a game handover");
        }
        switcher.command(&mut fake, prepare(5, Some("cancelled"), video()), now);
        switcher.command(&mut fake, Command::Abort { seq: 5 }, now);
        assert_eq!(gate.still_stamp().source, 2);
    }

    #[test]
    fn source_fps_and_resolution_changes_wait_for_the_first_picture() {
        let now = Instant::now();
        let mut fake = Fake { frames_after: 2, ..Fake::default() };
        let mut s = Switcher::new(video(), true);
        let (events, _) = s.command(&mut fake, prepare(4, Some("game"), video()), now);
        assert!(events.is_empty(), "not ready before its first picture");
        // A commit before the replacement is ready does nothing.
        assert!(s.command(&mut fake, Command::Commit { seq: 4, pause_on_minimize: None }, now).1.is_none());
        assert_eq!(s.preparing(), Some(4));
        assert!(s.tick(&mut fake, now).is_empty());
        assert_eq!(s.tick(&mut fake, now), vec![Event::Prepared { seq: 4 }]);
        assert!(s.tick(&mut fake, now).is_empty(), "announced once");
        let switch = s.command(&mut fake, Command::Commit { seq: 4, pause_on_minimize: Some(false) }, now).1.unwrap();
        assert_eq!(switch.pause_on_minimize, Some(false));
        assert_eq!(switch.prepared.unwrap().source, Some("game"));
        // Frame rate and resolution changes rebuild on the current source.
        for next in [LiveVideo { fps: 120, ..video() }, LiveVideo { resolution: 720, ..video() }] {
            let (events, _) = s.command(&mut fake, prepare(5, None, next), now);
            assert!(events.is_empty());
            assert_eq!(fake.started.last().unwrap().0, None);
            s.command(&mut fake, Command::Abort { seq: 5 }, now);
        }
        assert_eq!(fake.started, vec![(Some("game"), 60), (None, 120), (None, 60)]);
    }

    #[test]
    fn abort_drops_only_the_named_change_and_a_newer_prepare_replaces_it() {
        let now = Instant::now();
        let mut fake = Fake { frames_after: 0, ..Fake::default() };
        let mut s = Switcher::new(video(), true);
        let (events, _) = s.command(&mut fake, prepare(1, Some("a"), video()), now);
        assert_eq!(events, vec![Event::Prepared { seq: 1 }]);
        s.command(&mut fake, Command::Abort { seq: 9 }, now);
        assert_eq!(s.preparing(), Some(1));
        s.command(&mut fake, Command::Abort { seq: 1 }, now);
        assert_eq!(s.preparing(), None);
        assert!(s.command(&mut fake, Command::Commit { seq: 1, pause_on_minimize: None }, now).1.is_none());
        s.command(&mut fake, prepare(2, Some("b"), video()), now);
        s.command(&mut fake, prepare(3, Some("c"), video()), now);
        assert!(s.command(&mut fake, Command::Commit { seq: 2, pause_on_minimize: None }, now).1.is_none());
        let switch = s.command(&mut fake, Command::Commit { seq: 3, pause_on_minimize: None }, now).1.unwrap();
        assert_eq!(switch.prepared.unwrap().source, Some("c"));
        assert_eq!(*s.current(), video());
    }

    #[test]
    fn lost_slow_and_refused_replacements_fail_and_keep_the_original() {
        let now = Instant::now();
        let mut s = Switcher::new(video(), true);
        let mut lost = Fake { lose: true, ..Fake::default() };
        let (events, _) = s.command(&mut lost, prepare(1, Some("gone"), video()), now);
        assert_eq!(events, vec![Event::Failed { seq: 1, reason: Failure::Source }]);
        let mut slow = Fake { frames_after: 1000, ..Fake::default() };
        s.command(&mut slow, prepare(2, Some("slow"), video()), now);
        assert!(s.tick(&mut slow, now + Duration::from_secs(4)).is_empty());
        assert_eq!(
            s.tick(&mut slow, now + PREPARE_TIMEOUT),
            vec![Event::Failed { seq: 2, reason: Failure::Source }]
        );
        let mut refuse = Fake { refuse: true, ..Fake::default() };
        let (events, _) = s.command(&mut refuse, prepare(3, None, LiveVideo { fps: 30, ..video() }), now);
        assert_eq!(events, vec![Event::Failed { seq: 3, reason: Failure::Source }]);
        assert_eq!(s.preparing(), None);
        assert_eq!(*s.current(), video());
        let invalid = LiveVideo { resolution: 900, ..video() };
        let (events, _) = s.command(&mut refuse, prepare(4, None, invalid), now);
        assert_eq!(events, vec![Event::Failed { seq: 4, reason: Failure::Unsupported }]);
    }

    #[test]
    fn a_host_without_format_updates_takes_only_in_place_changes() {
        let now = Instant::now();
        let mut fake = Fake::default();
        let mut s = Switcher::new(video(), false);
        for (source, next) in [(Some("b"), video()), (None, LiveVideo { fps: 30, ..video() }), (None, LiveVideo { resolution: 1080, ..video() })] {
            let (events, _) = s.command(&mut fake, prepare(1, source, next), now);
            assert_eq!(events, vec![Event::Failed { seq: 1, reason: Failure::Unsupported }]);
        }
        assert!(fake.started.is_empty());
        let (events, _) = s.command(&mut fake, prepare(2, None, LiveVideo { requested_kbps: 9_000, ..video() }), now);
        assert_eq!(events, vec![Event::Prepared { seq: 2 }]);
    }

    #[test]
    fn prepare_commands_are_parsed_with_codec_and_hdr_locked() {
        let locked = Locked { codec: "av1".into(), hdr: false };
        let base = json!({"op": "prepare", "seq": 7, "change": "quality", "resolution": 1080,
            "codec": "av1", "fps": 120, "kbps": 20000, "manual": true, "hdr": false, "cursor": true,
            "maintainFps": false, "audio": {"mode": "off"}, "source": null});
        let ok = parse_prepare(&base, &locked).unwrap().unwrap();
        assert_eq!(ok.seq, 7);
        assert_eq!(ok.source, SourceRequest::Keep);
        assert_eq!(ok.video, LiveVideo { fps: 120, requested_kbps: 20_000, manual: true, resolution: 1080, cursor: true, maintain_fps: false });
        let with = |k: &str, v: Value| {
            let mut c = base.clone();
            c[k] = v;
            parse_prepare(&c, &locked).unwrap()
        };
        assert_eq!(with("codec", json!("h264")), Err((7, Failure::Unsupported)));
        assert_eq!(with("hdr", json!(true)), Err((7, Failure::Unsupported)));
        assert_eq!(with("resolution", json!(900)), Err((7, Failure::Unsupported)));
        assert_eq!(with("fps", json!(0)), Err((7, Failure::Unsupported)));
        assert_eq!(with("source", json!({"window": 5})), Err((7, Failure::Unsupported)));
        assert_eq!(with("source", json!("picker")).unwrap().source, SourceRequest::Picker);
        assert_eq!(with("source", json!({"window": 66, "pid": 9})).unwrap().source, SourceRequest::Window { hwnd: 66, pid: 9 });
        assert_eq!(with("source", json!({"window": 66, "pid": 0})), Err((7, Failure::Unsupported)));
        assert_eq!(with("source", json!({"display": "\\\\.\\DISPLAY2"})).unwrap().source, SourceRequest::Display("\\\\.\\DISPLAY2".into()));
        let mut no_seq = base.clone();
        no_seq.as_object_mut().unwrap().remove("seq");
        assert!(parse_prepare(&no_seq, &locked).is_none());
    }

    #[test]
    fn requested_resolution_caps_the_short_side_without_upscaling() {
        for (fitted, res, out) in [
            ((3840, 2160), 2160, (3840, 2160)),
            ((3840, 2160), 1440, (2560, 1440)),
            ((3840, 2160), 1080, (1920, 1080)),
            ((3840, 2160), 720, (1280, 720)),
            ((2560, 1440), 2160, (2560, 1440)),
            ((1280, 720), 1080, (1280, 720)),
            ((3840, 1080), 720, (2560, 720)),
            ((1216, 2160), 1080, (1080, 1918)),
            ((1440, 2560), 1080, (1080, 1920)),
            ((3440, 1440), 1080, (2580, 1080)),
            ((1366, 768), 720, (1280, 720)),
        ] {
            let got = encoded_size(fitted, res);
            assert_eq!(got, out, "{fitted:?} at {res}");
            assert!(got.0.is_multiple_of(2) && got.1.is_multiple_of(2) && got.0 <= fitted.0 && got.1 <= fitted.1);
        }
    }

    #[test]
    fn measured_fps_counts_encoded_pictures_per_window() {
        let start = Instant::now();
        let mut meter = FpsMeter::new(start);
        for _ in 0..30 {
            meter.captured();
            meter.frame(25_000, Duration::from_millis(2));
            meter.frame(25_000, Duration::from_millis(5));
        }
        assert_eq!(meter.sample(start + Duration::from_millis(900), 1280, 720), None);
        let s = meter.sample(start + Duration::from_secs(1), 1280, 720).unwrap();
        assert_eq!((s.fps, s.mbps, s.capture_fps, s.encode_ms), (60.0, 12.0, 30.0, Some(3.5)));
        let line = s.line(crate::rtc::media::Codec::H264);
        assert_eq!(line["captureFps"], 30.0);
        assert_eq!(line["encodeMs"], 3.5);
        meter.frame(500_000, Duration::from_millis(1));
        let s = meter.sample(start + Duration::from_secs(3), 1280, 720).unwrap();
        assert_eq!((s.fps, s.mbps, s.capture_fps, s.encode_ms), (0.5, 2.0, 0.0, Some(1.0)));
        meter.captured();
        let idle = meter.sample(start + Duration::from_secs(4), 1280, 720).unwrap();
        assert_eq!((idle.capture_fps, idle.fps, idle.encode_ms), (1.0, 0.0, None));
        assert!(idle.line(crate::rtc::media::Codec::H264).get("encodeMs").is_none());
    }

    #[test]
    fn maintain_frame_rate_keeps_every_slot_and_off_halves_with_hysteresis() {
        let mut p = Pacing::default();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        assert_eq!(p.divisor(true, 60, 1_000, 15_000, t), 1);
        assert_eq!(p.divisor(false, 30, 1_000, 15_000, t), 1);
        assert_eq!(p.divisor(false, 60, 7_000, 15_000, t), 1);
        assert_eq!(p.divisor(false, 60, 8_000, 15_000, at(1)), 1);
        assert_eq!(p.divisor(false, 60, 7_000, 15_000, at(2)), 1);
        assert_eq!(p.divisor(false, 60, 7_000, 15_000, at(3)), 2);
        assert_eq!(p.divisor(false, 60, 10_500, 15_000, at(4)), 2);
        assert_eq!(p.divisor(false, 60, 9_000, 15_000, at(8)), 2);
        assert_eq!(p.divisor(false, 60, 10_500, 15_000, at(9)), 2);
        assert_eq!(p.divisor(false, 60, 10_500, 15_000, at(13)), 2);
        assert_eq!(p.divisor(false, 60, 10_500, 15_000, at(14)), 1);
        assert_eq!(p.divisor(false, 120, 1_000, 15_000, at(15)), 1);
        assert_eq!(p.divisor(false, 120, 1_000, 15_000, at(16)), 2);
        assert_eq!(p.divisor(true, 120, 1_000, 15_000, at(16)), 1);
        assert_eq!(p.divisor(false, 120, 0, 15_000, at(17)), 1);
    }

    #[test]
    fn short_grant_swings_cannot_toggle_native_frame_rate() {
        let t = Instant::now();
        let mut p = Pacing::default();
        for n in 0..120 {
            let grant = if n % 2 == 0 { 4_000 } else { 11_000 };
            assert_eq!(p.divisor(false, 60, grant, 15_000, t + Duration::from_millis(n * 500)), 1);
        }
    }

    #[test]
    fn a_commit_lands_only_after_the_video_switch_and_the_audio_binding() {
        // Prepared only once both the picture and the new audio are ready.
        let mut h = Handover::new(4, true);
        assert_eq!(h.commit(), None, "nothing to commit before prepared");
        assert_eq!(h.video_prepared(), None, "audio still opening");
        assert_eq!(h.audio_prepared(true), Some(Step::Prepared { seq: 4 }));
        // Commit holds the old audio silent; the new audio goes in only once
        // the host has the new picture; then the change lands.
        assert_eq!(h.commit(), Some(vec![Step::Hold]));
        assert_eq!(h.commit(), None);
        assert_eq!(h.audio_installed(true), None, "audio before the picture");
        assert_eq!(h.video_landed(3, false), None, "another change's switch");
        assert_eq!(h.video_landed(4, false), Some(Step::Install));
        assert_eq!(h.audio_installed(true), Some(Step::Landed { seq: 4, audio: true }));
        // Audio that cannot open fails the change before anything switched.
        let mut h = Handover::new(5, true);
        assert_eq!(h.video_prepared(), None);
        assert_eq!(h.audio_prepared(false), Some(Step::Failed { seq: 5 }));
        assert_eq!(h.commit(), None);
        // New audio that cannot start after the switch: an explicit downgrade.
        let mut h = Handover::new(6, true);
        h.audio_prepared(true);
        h.video_prepared();
        h.commit();
        h.video_landed(6, false);
        assert_eq!(h.audio_installed(false), Some(Step::Landed { seq: 6, audio: false }));
        // Audio unchanged: nothing to open or hold; the switch lands it.
        let mut h = Handover::new(7, false);
        assert_eq!(h.video_prepared(), Some(Step::Prepared { seq: 7 }));
        assert_eq!(h.commit(), Some(vec![]));
        assert_eq!(h.video_landed(7, true), Some(Step::Landed { seq: 7, audio: true }));
        let mut h = Handover::new(8, false);
        h.video_prepared();
        h.commit();
        assert_eq!(h.video_landed(8, false), Some(Step::Landed { seq: 8, audio: false }));
        // The worker reports the switch only when it applies the commit.
        let mut switcher = Switcher::new(video(), true);
        let mut preparer = Fake::default();
        let now = Instant::now();
        let (events, _) = switcher.command(&mut preparer, Command::Prepare { seq: 1, source: None, video: LiveVideo { requested_kbps: 9000, ..video() } }, now);
        assert_eq!(events, vec![Event::Prepared { seq: 1 }]);
        let (events, switch) = switcher.command(&mut preparer, Command::Commit { seq: 1, pause_on_minimize: None }, now);
        assert!(events.is_empty() && switch.is_some());
    }

    #[test]
    fn metrics_report_measured_output_only() {
        let idle = Measured { pipeline: None, capture_fps: 0.0, encode_ms: None, fps: 0.0, mbps: 0.0, width: 2560, height: 1440, jpeg: None };
        let line = idle.line(crate::rtc::media::Codec::Av1);
        assert_eq!(line["mbps"], json!(0.0), "never the allocator target");
        assert_eq!(line["fps"], json!(0.0));
        let busy = Measured { fps: 59.94, mbps: 14.237, jpeg: Some("/9j/QQ==".into()), ..idle };
        let line = busy.line(crate::rtc::media::Codec::H265);
        assert_eq!(line["codec"], "h265");
        assert_eq!((line["fps"].clone(), line["mbps"].clone()), (json!(59.9), json!(14.24)));
        assert_eq!(line["jpeg"], "/9j/QQ==");
        assert_eq!(line["event"], "metrics");
    }

    #[test]
    fn previews_fit_the_box_and_encode_as_bounded_jpeg() {
        assert_eq!(preview_size((3840, 2160)), (960, 540));
        assert_eq!(preview_size((2560, 1440)), (960, 540));
        assert_eq!(preview_size((1920, 1080)), (960, 540));
        assert_eq!(preview_size((2560, 1080)), (960, 404));
        assert_eq!(preview_size((1080, 1920)), (302, 540));
        assert_eq!(preview_size((640, 361)), (640, 360));
        let (w, h) = (64u32, 36u32);
        let stride = 64 * 4 + 16;
        let bgra: Vec<u8> = (0..stride * h as usize).map(|i| (i * 7 % 251) as u8).collect();
        let jpeg = preview_jpeg_into(&bgra, stride, (w, h), &mut Vec::new(), &mut Vec::new()).unwrap();
        assert!(jpeg.starts_with("/9j/") && jpeg.len() <= MAX_PREVIEW_CHARS);
        assert!(preview_jpeg_into(&bgra[..100], stride, (w, h), &mut Vec::new(), &mut Vec::new()).is_none());
    }

    #[test]
    fn still_requests_wait_for_a_fresh_readback_even_without_a_local_preview() {
        let mut still = StillRequest::default();
        still.enqueued(); // earlier local tile readback
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        still.request(reply);
        assert!(still.take().is_none());
        assert!(still.wanted());
        still.enqueued();
        assert!(!still.wanted());
        still.take().unwrap().send((vec![7; 4], (1, 1))).unwrap();
        assert_eq!(rx.try_recv().unwrap().0, [7; 4]);
        assert!(still.take().is_none());
        let (reply, rx) = tokio::sync::oneshot::channel();
        still.request(reply);
        drop(rx);
        assert!(!still.wanted(), "expired demand must not enable capture");
    }

    #[test]
    fn preview_pacer_and_encoder_deliver_smooth_qhd_without_blocking() {
        use base64::Engine;
        let _timer = crate::window_capture::generated::TimerPeriodGuard::acquire();
        let mut pacer = PreviewPacer::new(PREVIEW_INTERVAL);
        let t0 = Instant::now();
        assert!(!pacer.due(t0, false));
        assert!(pacer.due(t0, true));
        assert!(!pacer.due(t0 + Duration::from_millis(16), true));
        assert!(pacer.due(t0 + PREVIEW_INTERVAL, true));
        assert!(!pacer.due(t0 + PREVIEW_INTERVAL * 2, false));

        // Feed synthetic 720p frames at 60 Hz cadence through PreviewPacer + PreviewEncoder
        // and verify delivered fps, decoded resolution, and non-blocking submit time.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let encoder = PreviewEncoder::new(tx);
        let size = preview_size((2560, 1440));
        assert_eq!(size, (960, 540));
        let stride = size.0 as usize * 4;
        let mut template = vec![0u8; stride * size.1 as usize];
        for (y, row) in template.chunks_exact_mut(stride).enumerate() {
            for (x, px) in row.chunks_exact_mut(4).enumerate() {
                px[0] = ((x / 8) & 255) as u8;
                px[1] = ((y / 8) & 255) as u8;
                px[2] = (((x + y) / 16) & 255) as u8;
                px[3] = 255;
            }
        }
        let mut pacer = PreviewPacer::new(PREVIEW_INTERVAL);
        let started = Instant::now();
        let mut max_submit = Duration::ZERO;
        let mut submitted = 0u32;
        while started.elapsed() < Duration::from_millis(750) {
            let now = Instant::now();
            if pacer.due(now, true) {
                let mut frame = template.clone();
                frame[0] = (submitted & 255) as u8;
                let s0 = Instant::now();
                encoder.submit_rgba(frame, size);
                max_submit = max_submit.max(s0.elapsed());
                submitted += 1;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        drop(encoder);
        let elapsed_s = started.elapsed().as_secs_f64();
        let mut delivered = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let Event::Preview(jpeg) = ev {
                delivered.push(jpeg);
            }
        }
        let fps = delivered.len() as f64 / elapsed_s;
        assert!(
            (15.0..=32.0).contains(&fps),
            "expected smooth 15-30 fps preview, got {fps:.1} fps (delivered={}, submitted={submitted})",
            delivered.len()
        );
        assert!(
            max_submit < Duration::from_millis(5),
            "submit blocked capture loop: {max_submit:?}"
        );
        let raw = base64::engine::general_purpose::STANDARD
            .decode(&delivered[0])
            .unwrap();
        let img = image::load_from_memory(&raw).unwrap();
        assert_eq!((img.width(), img.height()), (960, 540));
    }

    #[test]
    fn preview_pacer_stops_when_paused_and_resumes_immediately() {
        let mut pacer = PreviewPacer::new_paused(PREVIEW_INTERVAL);
        let t0 = Instant::now();
        assert!(!pacer.is_enabled());
        // Produces zero preview grabs while no preview frame is visible.
        assert!(!pacer.due(t0, true));
        assert!(!pacer.due(t0 + Duration::from_secs(5), true));

        // Enabling produces a preview immediately on the next available frame.
        pacer.set_enabled(true);
        assert!(pacer.is_enabled());
        assert!(pacer.due(t0 + Duration::from_secs(5), true));
        assert!(!pacer.due(t0 + Duration::from_secs(5) + Duration::from_millis(10), true));
        assert!(pacer.due(t0 + Duration::from_secs(5) + PREVIEW_INTERVAL, true));

        // Pausing stops further grabs immediately.
        pacer.set_enabled(false);
        assert!(!pacer.due(t0 + Duration::from_secs(10), true));

        // Re-enabling produces a fresh preview immediately without waiting an interval.
        pacer.set_enabled(true);
        assert!(pacer.due(t0 + Duration::from_secs(10) + Duration::from_millis(1), true));
    }
}
