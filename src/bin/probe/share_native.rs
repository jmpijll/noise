//! Go live for the Windows app's v1 streaming bridge (WP8).
//!
//! The shell (`src/desktop/native_share.rs`) starts `share-native -` with
//! two stdin lines, the login and the share configuration built by
//! `noise_relay::share_bridge::helper_config`, then sends command lines
//! (`helper_command`); `stop` or the end of stdin ends the share. Events go
//! to stdout as one JSON object per line (`share_bridge::parse_helper_line`).
//! Diagnostics go to stderr, which the shell discards.
//!
//! The source is the window or display the user chose in the app's own
//! catalogue (revalidated here: the window must still belong to the same
//! process), or the Windows system picker. The requested resolution caps
//! the encoded picture's short side; the cursor and "Maintain frame rate"
//! apply as chosen.
//!
//! Live changes (`prepare`, then `commit` or `abort`) keep the same video
//! publication: a new source (catalogue or system picker), frame rate or
//! resolution is prepared as a second capture and encoder while the
//! original stays live and answered `prepared` once it holds its first
//! picture; bitrate, rate mode, cursor and "Maintain frame rate" are ready
//! at once. A change of audio (off, the chosen window's process tree, or
//! system loopback without Noise's own process tree) opens the new audio
//! capture during the preparation too, and `prepared` waits for both;
//! audio that cannot open fails the change (`audio`) before anything
//! switched. `commit` holds the old audio silent and switches the video
//! (the worker announces the new format, then sends a keyframe); once the
//! host acknowledged that format, the same binding on the reserved lane
//! takes the new audio (or ends, for Off). `committed` is reported only
//! then (`live::Handover`), and the app sends the title after it. Codec and
//! HDR changes are refused as `unsupported` (see
//! `noise_relay::window_capture::live`).
//!
//! The share's first audio binding is reported too (`audio`: bound or
//! failed, within [`AUDIO_BIND`]); the app reports ready only after it.
//!
//! About once a second the helper reports measured encoded fps and Mbps
//! (0 when nothing was encoded), the encoded size and (SDR) a small local
//! preview JPEG.
use std::{
    ffi::OsString,
    future::Future,
    io::{BufRead, Read},
    pin::Pin,
};

use anyhow::{Context, Result, ensure};
use noise_relay::{
    client::{Login, playback::Publication},
    native_audio::{self, Capture, Feed, Source as AudioSource},
    native_video::encoder::{NativeCodec, probe_capture_codecs},
    share_bridge::pause_ack::PauseAck,
    window_capture::{
        live::{self, Handover, LiveVideo, Locked, SourceRequest, Step},
        selected::SelectedSource,
        share::{
            CaptureColor, LiveLink, LiveOptions, PauseGate, ShareRateControl, ShareRateMode,
            ShareRateStatus, ShareSettings,
        },
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use windows::Win32::{
    Foundation::HWND,
    System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize},
};

#[path = "share_stills.rs"]
mod share_stills;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "lowercase")]
enum Audio {
    Off,
    App { pid: u32 },
    System { exclude: u32 },
}

impl Audio {
    fn valid(&self) -> bool {
        match self {
            Self::Off => true,
            Self::App { pid } => *pid != 0,
            Self::System { exclude } => *exclude != 0,
        }
    }

    /// What to capture, or `None` for Off.
    fn source(&self) -> Option<AudioSource> {
        match self {
            Self::Off => None,
            Self::App { pid } => Some(AudioSource::ProcessTree(*pid)),
            Self::System { exclude } => Some(AudioSource::SystemExceptTree(*exclude)),
        }
    }
}

/// The video settings a share starts with.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Video {
    resolution: u16,
    codec: String,
    fps: u16,
    kbps: u32,
    manual: bool,
    hdr: bool,
    cursor: bool,
    maintain_fps: bool,
}

impl Video {
    fn live(&self) -> LiveVideo {
        LiveVideo {
            fps: self.fps,
            requested_kbps: self.kbps,
            manual: self.manual,
            resolution: self.resolution,
            cursor: self.cursor,
            maintain_fps: self.maintain_fps,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    channel: i64,
    track: u8,
    audio_track: u8,
    /// Reserve the audio lane with the video join (a streaming host).
    #[serde(default)]
    audio_lane: bool,
    /// Start paused immediately if the PC locked/slept while starting (N1b B1).
    #[serde(default)]
    paused: bool,
    /// A desktop-owned, per-helper receipt counter. Standalone probes may omit it.
    pause_ack: Option<String>,
    /// W170 / N1b I3: whether minimising the shared window pauses capture
    /// (false for known games and active game-follow shares).
    #[serde(default = "default_true")]
    pause_on_minimize: bool,
    source: Value,
    #[serde(flatten)]
    video: Video,
    audio: Audio,
}

fn emit(value: Value) {
    println!("{value}");
}

fn read_line(limit: u64) -> Result<Vec<u8>> {
    // Stdin owns its shared buffer; the command reader started later sees
    // anything already buffered after these lines.
    let mut line = Vec::new();
    std::io::stdin()
        .lock()
        .take(limit + 1)
        .read_until(b'\n', &mut line)?;
    ensure!(
        line.len() as u64 <= limit && line.ends_with(b"\n"),
        "invalid stdin line"
    );
    Ok(line)
}

/// The stdin reader never waits for the async command loop, a capture stop
/// or stdout. A full command queue ends the share with both lanes closed.
fn route_command(
    line: String,
    gate: &PauseGate,
    commands: &mpsc::Sender<String>,
    ack: Option<&PauseAck>,
) -> bool {
    if line == "stop" {
        return false;
    }
    if let Ok(command) = serde_json::from_str::<Value>(&line)
        && command["op"] == "pause"
    {
        let (Some(seq), Some(paused)) = (command["seq"].as_u64(), command["paused"].as_bool()) else {
            return false;
        };
        let accepted = if let Some(ack) = ack {
            let due = command["due"].as_u64().unwrap_or(0);
            let Ok(accepted) = ack.request(gate, seq, paused, due) else {
                // A missed command or deadline is terminal. Do not let a
                // subsequent Resume hide the miss while the watchdog wakes.
                return false;
            };
            accepted
        } else {
            gate.request(seq, paused)
        };
        if !accepted {
            return true;
        }
    }
    commands.try_send(line).is_ok()
}

fn share_commands(gate: PauseGate, ack: Option<PauseAck>) -> mpsc::Receiver<String> {
    let (commands, rx) = mpsc::channel(16);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let line = line.trim_start_matches('\u{feff}').trim_end_matches('\r').to_owned();
            if !route_command(line, &gate, &commands, ack.as_ref()) {
                break;
            }
        }
        gate.close();
    });
    rx
}

/// Print what this machine can encode for the bridge's `getState`.
pub fn caps(report_adapter: bool) -> Result<()> {
    if report_adapter {
        // Even looking up the CUDA adapter can hang or fault. Give the
        // shell its independent D3D11 result before entering that driver.
        let fallback = noise_relay::window_capture::webview_fallback_adapter();
        println!("webview-adapter {}", json!(fallback));
        std::io::Write::flush(&mut std::io::stdout())?;
    }
    noise_relay::window_capture::check_native_capture_device()
        .context("native sharing requires D3D11 on the CUDA adapter")?;
    let (available, hdr) = probe_capture_codecs()?;
    let codecs: Vec<_> = available.iter().map(|codec| codec.media().name()).collect();
    emit(json!({"codecs": codecs, "encoder": "NVENC", "hdr": hdr}));
    Ok(())
}

type AudioRun<'a> = Pin<Box<dyn Future<Output = Result<u64>> + 'a>>;

/// How long an audio binding may take (join and capture open), or a live
/// change's new audio capture to open, before it counts as failed.
const AUDIO_BIND: std::time::Duration = std::time::Duration::from_secs(5);
/// How long a stopped audio binding may take to end (WP14 item 28). One
/// that does not answer its stop (still joining past [`AUDIO_BIND`], say)
/// is dropped there, so the share's loop never waits on it for good.
const AUDIO_STOP: std::time::Duration = std::time::Duration::from_secs(2);

struct AudioTask<'a> {
    stop: Option<oneshot::Sender<()>>,
    run: AudioRun<'a>,
    /// Until the binding is live: signalled once joined and capturing.
    bound: Option<oneshot::Receiver<()>>,
    deadline: tokio::time::Instant,
    /// The committed change this binding belongs to (`None`: the share's
    /// first binding).
    change: Option<u64>,
    /// Replaces what the binding sends (`native_audio::Feed`).
    feeds: std::sync::mpsc::Sender<Feed>,
    /// Last feed accepted by this binding, including while it is joining.
    held: bool,
}

impl AudioTask<'_> {
    /// Send `feed` to a live binding; returns the unsent `Feed` if there is
    /// no live binding or its worker already exited so callers can recover
    /// an already-opened [`Capture`] instead of dropping it.
    fn feed(task: &mut Option<Self>, feed: Feed) -> std::result::Result<(), Feed> {
        match task.as_mut().filter(|t| t.bound.is_none()) {
            Some(t) => t.queue(feed),
            None => Err(feed),
        }
    }

    fn queue(&mut self, feed: Feed) -> std::result::Result<(), Feed> {
        let held = matches!(feed, Feed::Hold);
        self.feeds.send(feed).map_err(|err| err.0)?;
        self.held = held;
        Ok(())
    }

    fn hold_any(task: &mut Option<Self>) {
        if let Some(t) = task.as_mut() {
            t.reconcile(true, &Audio::Off);
        }
    }

    /// Bound and Resume can arrive in either order. Never reopen an old
    /// source during a handover or replace an already live prepared capture.
    fn reconcile(&mut self, paused: bool, current: &Audio) {
        match current.source().filter(|_| !paused) {
            None if !self.held => { let _ = self.queue(Feed::Hold); }
            Some(source) if self.held && self.bound.is_none() => {
                let _ = self.queue(Feed::Open(source));
            }
            _ => {}
        }
    }

    fn on_bound(&mut self, paused: bool, current: &Audio) -> Option<u64> {
        self.bound = None;
        self.reconcile(paused, current);
        self.change
    }
}

/// Pure B1 audio-feed policy at publication announcement: when paused, always
/// bind in `Feed::Hold` so zero capture opens or sends before Resume.
fn initial_audio_feed(paused: bool, source: AudioSource) -> Feed {
    if paused {
        Feed::Hold
    } else {
        Feed::Open(source)
    }
}

/// Pure B1 decision when `Step::Install` lands on a committed source/audio
/// switch: while paused, drop the prepared capture instead of sending
/// `Feed::Capture`, keep the audio lane held, and still commit `audio_now` so
/// Resume opens the new source cleanly.
fn should_install_capture_now(paused: bool) -> bool {
    !paused
}

/// What the share's audio task did.
enum AudioEvent {
    Bound,
    /// The binding failed: the task ended (`ended`) or was too slow.
    Failed { ended: bool },
    /// A live binding ended on its own.
    Ended,
}

fn start_audio<'a>(
    login: &'a Login,
    channel: i64,
    track: u8,
    video: Publication,
    first: Feed,
    change: Option<u64>,
    gate: PauseGate,
) -> AudioTask<'a> {
    let (stop, stopped) = oneshot::channel::<()>();
    let (bound, binding) = oneshot::channel::<()>();
    let (feeds, feed) = std::sync::mpsc::channel();
    let held = matches!(first, Feed::Hold);
    let run = native_audio::publish_game_live_gated(
        login,
        channel,
        track,
        video,
        first,
        async move {
            let _ = stopped.await;
        },
        Some(bound),
        feed,
        gate,
    );
    AudioTask {
        stop: Some(stop),
        run: Box::pin(run),
        bound: Some(binding),
        deadline: tokio::time::Instant::now() + AUDIO_BIND,
        change,
        feeds,
        held,
    }
}

/// Open a live change's new audio capture beside the running share.
type AudioOpen = Pin<Box<dyn Future<Output = Option<Capture>>>>;

fn open_audio(source: AudioSource) -> AudioOpen {
    /// Cancels the open when the future is dropped (a timeout, a stop or a
    /// newer change): the blocking job ends within 10 ms instead of after
    /// the activation's own limit (WP14 round 2).
    struct Cancel(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    Box::pin(async move {
        let cancel = Cancel(Default::default());
        let flag = cancel.0.clone();
        let open = tokio::task::spawn_blocking(move || {
            Capture::open_until(source, &|| flag.load(std::sync::atomic::Ordering::Acquire)).ok()
        });
        let opened = tokio::time::timeout(AUDIO_BIND, open).await.ok()?.ok()?;
        drop(cancel);
        opened
    })
}

fn emit_committed(seq: u64, audio: bool) {
    emit(json!({"event": "committed", "seq": seq, "audio": audio}));
}

/// Report an audio binding: the share's first (`audio`) or the one a
/// committed change started after its picture switched (`committed`).
fn settle_audio(change: Option<u64>, ok: bool, landing: &mut Option<Change>) {
    match change {
        None => emit(json!({"event": "audio", "state": if ok { "bound" } else { "failed" }})),
        Some(seq) => {
            if let Some(l) = landing.as_mut().filter(|l| l.handover.seq() == seq)
                && let Some(Step::Landed { seq, audio }) = l.handover.audio_installed(ok)
            {
                emit_committed(seq, audio);
                *landing = None;
            }
        }
    }
}

async fn stop_audio(task: &mut Option<AudioTask<'_>>) {
    stop_audio_within(task, AUDIO_STOP).await;
}

/// Stop the audio binding and wait at most `limit` for it to end; past
/// that its future is dropped, which cancels it and frees what it holds.
async fn stop_audio_within(task: &mut Option<AudioTask<'_>>, limit: std::time::Duration) {
    if let Some(mut task) = task.take() {
        if let Some(stop) = task.stop.take() {
            let _ = stop.send(());
        }
        let _ = tokio::time::timeout(limit, task.run).await;
    }
}

/// A live change in the helper: its audio, the system picker's title for a
/// source chosen there, the new audio capture once open, and where it is
/// between prepare and landing.
struct Change {
    audio: Audio,
    title: Option<String>,
    capture_epoch: u64,
    capture: Option<Capture>,
    handover: Handover,
}

impl Change {
    /// Start tracking change `seq` to `audio`; with `current` the audio
    /// live now. Returns the audio to open first, if it changes.
    fn new(seq: u64, audio: Audio, title: Option<String>, current: &Audio, capture_epoch: u64) -> (Self, Option<AudioOpen>) {
        let mut handover = Handover::new(seq, audio != *current);
        let open = if handover.audio_changes() {
            match audio.source() {
                Some(source) => Some(open_audio(source)),
                None => {
                    // Off has nothing to open.
                    handover.audio_prepared(true);
                    None
                }
            }
        } else {
            None
        };
        (Self { audio, title, capture_epoch, capture: None, handover }, open)
    }

    fn report(&self, step: Option<Step>) {
        if let Some(Step::Prepared { seq }) = step {
            let mut prepared = json!({"event": "prepared", "seq": seq});
            if let Some(title) = &self.title {
                prepared["title"] = json!(title);
            }
            emit(prepared);
        }
    }
}

type PickRun = Pin<Box<dyn Future<Output = Result<Option<SelectedSource>>>>>;

/// The Windows system picker, open for a source change.
struct Picking {
    seq: u64,
    video: LiveVideo,
    audio: Audio,
    /// Any message closes the picker.
    cancel: mpsc::Sender<String>,
    run: PickRun,
}

fn failed(seq: u64, reason: &str) {
    emit(json!({"event": "update-failed", "seq": seq, "reason": reason}));
}

pub async fn run(args: &[OsString]) -> Result<()> {
    ensure!(
        matches!(args, [arg] if arg == "-"),
        "share-native - (login and configuration on stdin)"
    );
    let login: Login = serde_json::from_slice(&read_line(4096)?)
        .map_err(|_| anyhow::anyhow!("invalid stdin login JSON"))?;
    let config: Config = serde_json::from_slice(&read_line(16 * 1024)?)
        .map_err(|_| anyhow::anyhow!("invalid share configuration"))?;
    let codec = NativeCodec::PREFERENCE.into_iter()
        .find(|c| c.media().name() == config.video.codec)
        .context("unsupported native capture codec")?;
    let start = config.video.live();
    ensure!(
        config.channel > 0
            && config.track != config.audio_track
            && start.valid()
            && (!config.video.hdr || codec == NativeCodec::Av1)
            && config.audio.valid(),
        "invalid share configuration"
    );
    let locked = Locked {
        codec: config.video.codec.clone(),
        hdr: config.video.hdr,
    };
    unsafe {
        RoInitialize(RO_INIT_SINGLETHREADED)?;
    }
    let _apartment = super::share_picker::Apartment;
    let pause_gate = PauseGate::new(config.paused);
    let ack = config.pause_ack.as_deref().map(PauseAck::open).transpose()?;
    let mut commands = share_commands(pause_gate.clone(), ack);
    let source = match SourceRequest::parse(&config.source) {
        Some(SourceRequest::Picker) => {
            emit(json!({"event": "picking"}));
            let Some(source) = super::share_picker::pick(&mut commands).await? else {
                emit(json!({"event": "cancelled"}));
                return Ok(());
            };
            // The system picker's item is opaque: a title, no process.
            emit(json!({"event": "source", "title": source.display_name().unwrap_or_default()}));
            source
        }
        Some(SourceRequest::Window { hwnd, pid }) => SelectedSource::for_window(HWND(hwnd as *mut _), pid)?,
        Some(SourceRequest::Display(device)) => SelectedSource::for_display(&device)?,
        _ => anyhow::bail!("unknown share source"),
    };
    let settings = ShareSettings {
        fps: start.fps,
        requested_kbps: start.requested_kbps,
        color: if config.video.hdr {
            CaptureColor::Hdr
        } else {
            CaptureColor::Sdr
        },
    };
    let (stop, cancelled) = watch::channel(false);
    let (ready, initialized) = oneshot::channel();
    let (announce, announced) = oneshot::channel();
    let (status, mut rates) = watch::channel(ShareRateStatus::default());
    let (worker, worker_commands) = std::sync::mpsc::channel();
    let (worker_events, mut events) = mpsc::unbounded_channel();
    let sharing = source.publish_live(
        &login,
        config.channel,
        config.track,
        settings,
        cancelled,
        ShareRateControl {
            mode: if start.manual {
                ShareRateMode::Manual
            } else {
                ShareRateMode::Auto
            },
            status: Some(status),
            publication: Some(announce),
            ready: Some(ready),
        },
        LiveOptions {
            codec,
            video: start,
            link: Some(LiveLink {
                commands: worker_commands,
                events: worker_events,
            }),
            // Local preview works for both SDR (BGRA8) and HDR (tone-mapped scRGB16).
            preview: true,
            audio_lane: config.audio_lane.then_some(config.audio_track),
            pause_gate: pause_gate.clone(),
            pause_on_minimize: config.pause_on_minimize,
        },
    );
    tokio::pin!(sharing);
    tokio::pin!(initialized);
    tokio::pin!(announced);
    let mut publication: Option<Publication> = None;
    let mut stills: Pin<Box<dyn Future<Output = ()>>> = Box::pin(std::future::pending());
    let mut audio_now = config.audio.clone();
    let mut audio: Option<AudioTask<'_>> = None;
    // A change preparing, the new audio it is opening, and a committed
    // change until it landed.
    let mut change: Option<Change> = None;
    let mut opening: Option<(u64, AudioOpen)> = None;
    let mut landing: Option<Change> = None;
    let mut picking: Option<Picking> = None;
    let (mut announced_done, mut ready_done, mut rates_open, mut events_open) = (false, false, true, true);
    loop {
        tokio::select! {
            _ = &mut stills => { stills = Box::pin(std::future::pending()); }
            report = &mut sharing => {
                stop_audio(&mut audio).await;
                report?;
                return Ok(());
            }
            video = &mut announced, if !announced_done => {
                announced_done = true;
                let video = video.context("missing video publication")?;
                emit(json!({"event": "published", "track": video.track, "generation": video.generation}));
                publication = Some(video);
                stills = Box::pin(share_stills::run(
                    login.clone(), config.channel, video, worker.clone(), pause_gate.clone(),
                ));
                audio = audio_now.source().map(|source| {
                    // N1b B1: start held when paused before announcement.
                    let first = initial_audio_feed(pause_gate.is_paused(), source);
                    start_audio(
                        &login,
                        config.channel,
                        config.audio_track,
                        video,
                        first,
                        None,
                        pause_gate.clone(),
                    )
                });
            }
            first = &mut initialized, if !ready_done => {
                ready_done = true;
                if first.is_ok() {
                    emit(json!({"event": "ready"}));
                }
            }
            changed = rates.changed(), if rates_open => {
                rates_open = changed.is_ok();
                rates.borrow_and_update();
            }
            event = events.recv(), if events_open => match event {
                // Measured over the last second: encoded pictures, the
                // encoded size and the bitrate actually produced.
                Some(live::Event::Measured(m)) => {
                    let mut line = m.line(codec.media());
                    let rate = *rates.borrow();
                    // A valid request is positive. Until the first allocator
                    // update, the default status is unknown, not a zero grant.
                    if rate.requested_kbps == 0 {
                        line["requested_kbps"] = json!(start.requested_kbps);
                    } else {
                        line["requested_kbps"] = json!(rate.requested_kbps);
                        line["host_grant_kbps"] = json!(rate.host_grant_kbps);
                        line["viewer_ceiling_kbps"] = json!(rate.viewer_ceiling_kbps);
                        line["uplink_ceiling_kbps"] = json!(rate.uplink_ceiling_kbps);
                        line["effective_kbps"] = json!(rate.effective_kbps);
                    }
                    emit(line);
                }
                // Smooth local self-preview picture (~24 fps, up to 720p).
                Some(live::Event::Preview(jpeg)) => emit(live::preview_line(&jpeg)),
                // The host has the committed change's picture: its audio
                // goes in now, then the change has landed.
                Some(live::Event::Committed { seq }) => {
                    let step = landing.as_mut().and_then(|l| {
                        l.handover.video_landed(seq, l.audio == audio_now)
                    });
                    let mut installed = None;
                    match step {
                        Some(Step::Landed { seq, audio }) => {
                            emit_committed(seq, audio);
                            landing = None;
                        }
                        Some(Step::Install) => {
                            let l = landing.as_mut().expect("landing change");
                            let paused_now = pause_gate.is_paused();
                            match (l.audio.source(), l.capture.take()) {
                                (None, _) => {
                                    stop_audio(&mut audio).await;
                                    audio_now = Audio::Off;
                                    installed = Some(true);
                                }
                                (Some(_), Some(_capture)) if !should_install_capture_now(paused_now) => {
                                    // N1b B1: never install a live capture on
                                    // the audio lane while paused; record the
                                    // target source and keep the lane held until
                                    // explicit Resume.
                                    AudioTask::hold_any(&mut audio);
                                    audio_now = l.audio.clone();
                                    installed = Some(true);
                                }
                                (Some(source), Some(capture)) => {
                                    // Never drain PCM prepared before or during a pause
                                    // into the resumed binding. Reopen the chosen source.
                                    let feed = if pause_gate.allows(l.capture_epoch) {
                                        Feed::Capture(capture)
                                    } else {
                                        Feed::Open(source)
                                    };
                                    audio_now = l.audio.clone();
                                    match AudioTask::feed(&mut audio, feed) {
                                        Ok(()) => installed = Some(true),
                                        Err(feed) => {
                                            stop_audio(&mut audio).await;
                                            audio = publication.map(|video| start_audio(
                                                &login, config.channel, config.audio_track, video,
                                                feed, Some(seq), pause_gate.clone()));
                                            if audio.is_none() {
                                                audio_now = Audio::Off;
                                                installed = Some(false);
                                            }
                                        }
                                    }
                                }
                                (Some(_), None) => {
                                    audio_now = Audio::Off;
                                    installed = Some(false);
                                }
                            }
                        }
                        _ => {}
                    }
                    if let Some(ok) = installed
                        && let Some(Step::Landed { seq, audio }) = landing.as_mut().and_then(|l| l.handover.audio_installed(ok))
                    {
                        emit_committed(seq, audio);
                        landing = None;
                    }
                }
                Some(live::Event::Prepared { seq }) => {
                    if let Some(c) = change.as_mut().filter(|c| c.handover.seq() == seq) {
                        let step = c.handover.video_prepared();
                        c.report(step);
                    }
                }
                Some(live::Event::Failed { seq, reason }) => {
                    if change.take_if(|c| c.handover.seq() == seq).is_some() {
                        opening = None;
                        failed(seq, reason.as_str());
                    }
                }
                Some(live::Event::SourceClosed) => {
                    emit(json!({"event": "source-closed"}));
                }
                Some(live::Event::Minimized(minimized)) => {
                    if minimized && pause_gate.is_paused() {
                        AudioTask::hold_any(&mut audio);
                    }
                    emit(json!({"event": "minimized", "minimized": minimized}));
                }
                None => events_open = false,
            },
            picked = async {
                match picking.as_mut() {
                    Some(p) => p.run.as_mut().await,
                    None => std::future::pending().await,
                }
            }, if picking.is_some() => {
                let p = picking.take().expect("picking");
                match picked {
                    Ok(Some(next)) => {
                        let title = next.display_name().ok();
                        let _ = worker.send(live::Command::Prepare { seq: p.seq, source: Some(next), video: p.video });
                        let (next, open) = Change::new(p.seq, p.audio, title, &audio_now, pause_gate.epoch());
                        change = Some(next);
                        opening = open.map(|o| (p.seq, o));
                    }
                    // Dismissed: the change is cancelled, the original share goes on.
                    Ok(None) => failed(p.seq, "cancelled"),
                    Err(_) => failed(p.seq, "source"),
                }
            }
            opened = async {
                match opening.as_mut() {
                    Some((_, open)) => open.as_mut().await,
                    None => std::future::pending().await,
                }
            }, if opening.is_some() => {
                let (seq, _) = opening.take().expect("opening");
                if let Some(c) = change.as_mut().filter(|c| c.handover.seq() == seq) {
                    let ok = opened.is_some();
                    c.capture = opened;
                    match c.handover.audio_prepared(ok) {
                        // The new audio cannot open: nothing switched, the
                        // share goes on as it was.
                        Some(Step::Failed { seq }) => {
                            change = None;
                            let _ = worker.send(live::Command::Abort { seq });
                            failed(seq, "audio");
                        }
                        step => c.report(step),
                    }
                }
            }
            happened = async {
                match audio.as_mut() {
                    Some(task) => match task.bound.as_mut() {
                        Some(binding) => tokio::select! {
                            bound = tokio::time::timeout_at(task.deadline, binding) => match bound {
                                Ok(Ok(())) => AudioEvent::Bound,
                                _ => AudioEvent::Failed { ended: false },
                            },
                            _ = task.run.as_mut() => AudioEvent::Failed { ended: true },
                        },
                        None => {
                            let _ = task.run.as_mut().await;
                            AudioEvent::Ended
                        }
                    },
                    None => std::future::pending().await,
                }
            }, if audio.is_some() => match happened {
                AudioEvent::Bound => {
                    let task = audio.as_mut().expect("audio task");
                    let change = task.on_bound(pause_gate.is_paused(), &audio_now);
                    settle_audio(change, true, &mut landing);
                }
                AudioEvent::Failed { ended } => {
                    let tag = audio.as_ref().and_then(|t| t.change);
                    if ended {
                        audio = None; // Its future is finished: never poll it again.
                    } else {
                        stop_audio(&mut audio).await;
                    }
                    audio_now = Audio::Off;
                    settle_audio(tag, false, &mut landing);
                }
                // Only an end nobody asked for arrives here (a requested
                // stop awaits the task directly). If a committed handover is
                // actively replacing audio, suppress the dying predecessor's
                // loss notice so Install can rebind cleanly without flashing Off.
                AudioEvent::Ended => {
                    audio = None;
                    audio_now = Audio::Off;
                    if !landing.as_ref().is_some_and(|l| l.handover.audio_changes()) {
                        emit(json!({"event": "audio-unavailable"}));
                    }
                }
            },
            line = commands.recv() => {
                let Some(line) = line else {
                    if let Some(p) = picking.take() {
                        let _ = p.cancel.try_send("stop".into());
                    }
                    stop.send_replace(true);
                    stop_audio(&mut audio).await;
                    sharing.await?;
                    return Ok(());
                };
                let Ok(command) = serde_json::from_str::<Value>(&line) else { continue };
                if command["op"].as_str() == Some("preview") {
                    if let Some(enabled) = command["enabled"].as_bool() {
                        let _ = worker.send(live::Command::Preview { enabled });
                    }
                    continue;
                }
                if command["op"].as_str() == Some("follow-grace") {
                    if let Some(enabled) = command["enabled"].as_bool() {
                        let _ = worker.send(live::Command::FollowGrace { enabled });
                    }
                    continue;
                }
                let Some(seq) = command["seq"].as_u64() else { continue };
                if command["op"] == "pause" {
                    if command["paused"] == true {
                        // Already fenced and acknowledged by the reader. Retire
                        // the old PCM queue before allowing a matching Resume.
                        AudioTask::hold_any(&mut audio);
                    } else if pause_gate.resume(seq) {
                        if let Some(task) = audio.as_mut() {
                            task.reconcile(false, &audio_now);
                        } else if let Some(source) = audio_now.source()
                            && let Some(video) = publication
                        {
                            audio = Some(start_audio(
                                &login, config.channel, config.audio_track, video,
                                Feed::Open(source), None, pause_gate.clone(),
                            ));
                        }
                    }
                    continue;
                }
                match command["op"].as_str() {
                    Some("prepare") => {
                        // A newer change replaces one still preparing.
                        if let Some(p) = picking.take() {
                            let _ = p.cancel.try_send("abort".into());
                            failed(p.seq, "source");
                        }
                        change = None;
                        opening = None;
                        let request = match live::parse_prepare(&command, &locked) {
                            Some(Ok(request)) => request,
                            Some(Err((seq, reason))) => {
                                failed(seq, reason.as_str());
                                continue;
                            }
                            None => continue,
                        };
                        let Some(next_audio) = Audio::deserialize(&command["audio"]).ok().filter(Audio::valid) else {
                            failed(seq, "audio");
                            continue;
                        };
                        let next = match request.source {
                            SourceRequest::Keep => None,
                            SourceRequest::Picker => {
                                let (cancel, mut closed) = mpsc::channel(1);
                                let run: PickRun = Box::pin(async move { super::share_picker::pick(&mut closed).await });
                                picking = Some(Picking { seq, video: request.video, audio: next_audio, cancel, run });
                                continue;
                            }
                            SourceRequest::Window { hwnd, pid } => match SelectedSource::for_window(HWND(hwnd as *mut _), pid) {
                                Ok(next) => Some(next),
                                Err(_) => {
                                    failed(seq, "source");
                                    continue;
                                }
                            },
                            SourceRequest::Display(device) => match SelectedSource::for_display(&device) {
                                Ok(next) => Some(next),
                                Err(_) => {
                                    failed(seq, "source");
                                    continue;
                                }
                            },
                        };
                        let _ = worker.send(live::Command::Prepare { seq, source: next, video: request.video });
                        let (next, open) = Change::new(seq, next_audio, None, &audio_now, pause_gate.epoch());
                        change = Some(next);
                        opening = open.map(|o| (seq, o));
                    }
                    Some("commit") => {
                        let Some(mut c) = change.take_if(|c| c.handover.seq() == seq) else { continue };
                        // Only a change reported prepared (video and audio).
                        let Some(steps) = c.handover.commit() else {
                            change = Some(c);
                            continue;
                        };
                        if steps.contains(&Step::Hold) {
                            // The old audio goes silent while the picture
                            // switches; a first binding still joining ends.
                            if audio.as_ref().is_some_and(|t| t.bound.is_some()) {
                                settle_audio(audio.as_ref().and_then(|t| t.change), false, &mut landing);
                                stop_audio(&mut audio).await;
                            } else if AudioTask::feed(&mut audio, Feed::Hold).is_err() {
                                stop_audio(&mut audio).await;
                            }
                            // The old source is no longer a valid Resume target.
                            // Install selects the replacement once its picture lands.
                            audio_now = Audio::Off;
                        }
                        let _ = worker.send(live::Command::Commit {
                            seq,
                            pause_on_minimize: command["pauseOnMinimize"].as_bool(),
                        });
                        landing = Some(c);
                    }
                    Some("abort") => {
                        if let Some(p) = picking.take_if(|p| p.seq == seq) {
                            let _ = p.cancel.try_send("abort".into());
                        }
                        if change.take_if(|c| c.handover.seq() == seq).is_some() {
                            opening = None;
                            let _ = worker.send(live::Command::Abort { seq });
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use noise_relay::share_bridge::pause_ack::{SECOND, awake_ticks};

    #[test]
    fn audio_switch_checks_the_included_or_excluded_process_tree() {
        let app = Audio::App { pid: 40 };
        let system = Audio::System { exclude: 81 };
        assert_eq!(app.source(), Some(AudioSource::ProcessTree(40)));
        assert_eq!(system.source(), Some(AudioSource::SystemExceptTree(81)));
        assert_eq!(Audio::Off.source(), None);
        assert!(!Audio::App { pid: 0 }.valid());
        assert!(!Audio::System { exclude: 0 }.valid());
        for (old, next, changes, opens) in [
            (&app, app.clone(), false, false),
            (&app, Audio::App { pid: 99 }, true, true),
            (&app, system.clone(), true, true),
            (&system, system.clone(), false, false),
            (&system, Audio::System { exclude: 82 }, true, true),
            (&system, Audio::Off, true, false),
            (&Audio::Off, app.clone(), true, true),
        ] {
            // Preparation is lazy. Never poll a device-open future here.
            let (change, open) = Change::new(1, next, None, old, 0);
            assert_eq!(change.handover.audio_changes(), changes);
            assert_eq!(open.is_some(), opens);
        }
    }

    #[test]
    fn reader_closes_and_confirms_before_a_blocked_command_and_supersedes_stale_resume() {
        let gate = PauseGate::default();
        let (tx, mut commands) = mpsc::channel(8);
        let (confirmations, id) = PauseAck::create().unwrap();
        let ack = PauseAck::open(&id).unwrap();
        let read = |command: Value| route_command(command.to_string(), &gate, &tx, Some(&ack));
        let pause = |seq: u64, paused: bool| read(json!({
            "op":"pause", "seq":seq, "paused":paused, "due":awake_ticks() + SECOND
        }));
        assert!(read(json!({"op":"commit","seq":10})));
        // No consumer has taken even the first command.
        assert!(pause(1, true));
        assert!(gate.is_paused());
        let epoch = gate.epoch();
        assert!(confirmations.confirmed(1));
        assert!(pause(1, true));
        assert_eq!(gate.epoch(), epoch);
        assert!(confirmations.confirmed(1) && !confirmations.confirmed(2));
        assert!(pause(2, false));
        assert!(gate.is_paused(), "Resume waits for the async Hold");
        assert!(pause(3, true));
        assert!(commands.try_recv().unwrap().contains("commit"));
        assert!(!gate.resume(2), "an earlier Resume cannot undo pause 3");
        assert!(pause(2, false));
        assert!(gate.is_paused());
        assert!(pause(4, false));
        assert!(gate.resume(4));
        assert!(pause(3, true));
        assert!(!gate.is_paused(), "late pause cannot override a newer Resume");
        assert!(pause(5, true));
        assert!(pause(6, false));
        gate.set_minimized(true);
        assert!(!gate.resume(6));
        assert!(pause(7, false)); // still in the pipe when the window minimised
        gate.set_minimized(false);
        assert!(!gate.resume(7));
        assert!(gate.is_paused());
        assert!(pause(8, false));
        assert!(gate.resume(8));
    }

    #[test]
    fn full_command_queue_cannot_block_a_pause() {
        let gate = PauseGate::default();
        let (tx, _rx) = mpsc::channel(1);
        let (confirmations, id) = PauseAck::create().unwrap();
        let ack = PauseAck::open(&id).unwrap();
        tx.try_send("busy".to_owned()).unwrap();
        let line = json!({"op":"pause","seq":1,"paused":true,"due":awake_ticks() + SECOND}).to_string();
        assert!(!route_command(line, &gate, &tx, Some(&ack)));
        assert!(gate.is_paused());
        assert!(confirmations.confirmed(1));
    }

    /// Exercise the actual stdin thread, with stdout unavailable in the
    /// child and no stdout reader in the parent. Stderr is just a barrier.
    #[test]
    fn pause_receipt_crosses_processes_while_stdout_is_locked() {
        use std::{io::{BufReader, Write}, os::windows::process::CommandExt, process::{Command, Stdio}};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        const CHILD: &str = "NOISE_TEST_PAUSE_RECEIPT";
        if let Ok(id) = std::env::var(CHILD) {
            let gate = PauseGate::default();
            let ack = PauseAck::open(&id).unwrap();
            let _blocked = std::io::stdout().lock();
            let mut commands = share_commands(gate.clone(), Some(ack));
            eprintln!("ready");
            assert!(commands.blocking_recv().is_some());
            assert!(gate.is_paused());
            eprintln!("closed");
            assert!(commands.blocking_recv().is_none());
            return;
        }

        let (watch, id) = PauseAck::create().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "share_native::tests::pause_receipt_crosses_processes_while_stdout_is_locked", "--nocapture"])
            .env(CHILD, id)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (signal, events) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if signal.send(line).is_err() { break; }
            }
        });
        let event = || events.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        assert_eq!(event(), "ready");
        let pause = json!({"op":"pause", "seq":1, "paused":true, "due":awake_ticks() + SECOND});
        writeln!(child.stdin.as_mut().unwrap(), "{pause}").unwrap();
        assert_eq!(event(), "closed");
        assert!(watch.confirmed(1) && !watch.confirmed(2));
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }

    /// WP14 item 28. A binding that ignores its stop (stuck past the
    /// binding deadline) is dropped within the bound, not awaited for good.
    #[tokio::test]
    async fn a_binding_that_ignores_its_stop_is_dropped_within_the_bound() {
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let held = Dropped(dropped.clone());
        let (stop, _ignored) = oneshot::channel::<()>();
        let (_never, bound) = oneshot::channel::<()>();
        let (feeds, _feed) = std::sync::mpsc::channel();
        let run: AudioRun<'static> = Box::pin(async move {
            let _held = held;
            std::future::pending::<()>().await;
            Ok(0)
        });
        let mut task = Some(AudioTask {
            stop: Some(stop),
            run,
            bound: Some(bound),
            deadline: tokio::time::Instant::now(),
            change: None,
            feeds,
            held: false,
        });
        let started = std::time::Instant::now();
        let outer = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stop_audio_within(&mut task, std::time::Duration::from_millis(200)),
        )
        .await;
        assert!(outer.is_ok(), "the stop waited on the binding for good");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
        assert!(task.is_none());
        assert!(dropped.load(Ordering::SeqCst), "the binding's future was dropped");
    }

    #[test]
    fn audio_task_feed_returns_unsent_feed_when_binding_missing_or_exited() {
        assert!(matches!(AudioTask::feed(&mut None, Feed::Hold), Err(Feed::Hold)));

        let (feeds, rx) = std::sync::mpsc::channel();
        drop(rx);
        let mut task = Some(AudioTask {
            stop: None,
            run: Box::pin(async { Ok(0) }),
            bound: None,
            deadline: tokio::time::Instant::now(),
            change: None,
            feeds,
            held: false,
        });
        // Disconnected receiver (old audio worker exited) returns the feed so
        // callers recover an already-opened Capture and rebind cleanly.
        assert!(matches!(AudioTask::feed(&mut task, Feed::Hold), Err(Feed::Hold)));
    }

    /// A single Resume suffices even if the binding finishes later.
    #[test]
    fn resume_and_bound_in_either_order_reopen_only_the_current_audio_once() {
        for initially_held in [false, true] {
            for resume_first in [false, true] {
                let (feeds, rx) = std::sync::mpsc::channel();
                let (_tx, bound) = oneshot::channel();
                let mut task = AudioTask {
                    stop: None,
                    run: Box::pin(async { Ok(0) }),
                    bound: Some(bound),
                    deadline: tokio::time::Instant::now(),
                    change: Some(5),
                    feeds,
                    held: initially_held,
                };
                let current = Audio::App { pid: 42 };
                task.reconcile(true, &current);
                if !initially_held {
                    assert!(matches!(rx.try_recv(), Ok(Feed::Hold)));
                }
                if resume_first {
                    task.reconcile(false, &current);
                    assert!(rx.try_recv().is_err(), "still binding");
                }
                assert_eq!(task.on_bound(!resume_first, &current), Some(5));
                if !resume_first {
                    assert!(rx.try_recv().is_err(), "still paused when Bound arrived");
                    task.reconcile(false, &current);
                }
                // In the Resume-first case, Bound itself must have sent Open.
                assert!(matches!(rx.try_recv(), Ok(Feed::Open(AudioSource::ProcessTree(42)))));
                task.reconcile(false, &current);
                assert!(rx.try_recv().is_err(), "already open");
                task.reconcile(true, &current);
                task.reconcile(false, &Audio::Off);
                assert!(matches!(rx.try_recv(), Ok(Feed::Hold)));
                assert!(rx.try_recv().is_err(), "source change must not revive the old app");
            }
        }
    }

    /// Startup paused before announcement binds audio in Hold. A handover
    /// committed while paused must also wait for an explicit Resume.
    #[test]
    fn pause_holds_audio_at_announcement_and_skips_install_while_paused() {
        assert!(matches!(
            initial_audio_feed(true, AudioSource::ProcessTree(42)),
            Feed::Hold
        ));
        assert!(matches!(
            initial_audio_feed(false, AudioSource::ProcessTree(42)),
            Feed::Open(AudioSource::ProcessTree(42))
        ));
        assert!(!should_install_capture_now(true));
        assert!(should_install_capture_now(false));

        // hold_any delivers Feed::Hold even while the audio task is still binding.
        let (feeds, rx) = std::sync::mpsc::channel();
        let (_bound_tx, bound_rx) = oneshot::channel();
        let mut task = Some(AudioTask {
            stop: None,
            run: Box::pin(async { Ok(0) }),
            bound: Some(bound_rx),
            deadline: tokio::time::Instant::now(),
            change: Some(1),
            feeds,
            held: false,
        });
        AudioTask::hold_any(&mut task);
        assert!(matches!(rx.try_recv(), Ok(Feed::Hold)));
    }
}
