//! Windows app streaming bridge v1 (work package 8): the desktop's trust
//! boundary and share transactions, with no platform code, so every rule can
//! be unit tested without a window, a GPU or a capture source.
//!
//! The Windows shell (`desktop/mod.rs`) owns one [`Bridge`] on its UI thread.
//! It classifies each IPC message's document ([`classify`]), calls the method
//! for the command and carries out the returned [`Effect`]s: IPC replies and
//! `noise-desktop-share` events for the current document, commands for the
//! capture helper, helper kills and `streaming.set_publication` writes to the
//! host. Asynchronous results come back with the transaction's token, and the
//! bridge checks that identity again before anything commits.
//!
//! Contract: `docs/ux-hillclimb/IMPLEMENTATION.md`, WP8, "Host and native
//! contract" (Desktop trust boundary and the IPC table).

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use serde::Deserialize;
use serde_json::{Map, Value, json};

// The desktop shell and standalone capture helper can be built separately.
#[cfg(all(windows, any(feature = "windows-desktop", feature = "windows-capture")))]
#[path = "desktop/pause_ack.rs"]
pub mod pause_ack;

/// One gate per native share. A watch read guard covers only a synchronous
/// submit (one transport poll or datagram), never an await or an encode.
/// Closing takes the write side, invalidates the epoch and wakes blocked sends.
#[derive(Clone, Debug)]
pub struct PauseGate(tokio::sync::watch::Sender<GateState>);

/// A readback belongs to one source and one uninterrupted live interval.
/// Video and audio use only the epoch and continue through a source switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StillStamp {
    pub epoch: u64,
    pub source: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GatePhase {
    Live,
    Paused,
    // A window can minimise while an older Resume is still in the pipe.
    Minimized,
    // The stdin reader accepted Resume. Stay closed until the helper loop
    // has processed the preceding Hold and checks the sequence again.
    Resuming,
}

#[derive(Clone, Copy, Debug)]
struct GateState {
    sequence: u64,
    epoch: u64,
    source: u64,
    phase: GatePhase,
}

impl GateState {
    fn still_stamp(&self) -> StillStamp {
        StillStamp { epoch: self.epoch, source: self.source }
    }

    fn transition(&mut self, phase: GatePhase) {
        if (self.phase == GatePhase::Live) != (phase == GatePhase::Live) {
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.phase = phase;
    }

    fn allows(&self, epoch: u64) -> bool {
        self.phase == GatePhase::Live && self.epoch == epoch
    }
}

impl Default for PauseGate {
    fn default() -> Self {
        Self::new(false)
    }
}

impl PauseGate {
    pub fn new(paused: bool) -> Self {
        let phase = if paused { GatePhase::Paused } else { GatePhase::Live };
        Self(tokio::sync::watch::channel(GateState { sequence: 0, epoch: 0, source: 0, phase }).0)
    }

    /// The reader closes immediately. Stale input cannot change the gate,
    /// even if the async command loop is still draining a previous update.
    pub fn request(&self, seq: u64, paused: bool) -> bool {
        self.request_with_receipt(seq, paused, || {})
    }

    fn request_with_receipt(&self, seq: u64, paused: bool, record: impl FnOnce()) -> bool {
        self.0.send_if_modified(|state| {
            if seq <= state.sequence {
                return false;
            }
            state.sequence = seq;
            if state.phase != GatePhase::Minimized {
                if paused {
                    state.transition(GatePhase::Paused);
                } else if state.phase != GatePhase::Live {
                    state.transition(GatePhase::Resuming);
                }
            }
            // The writer excludes every submission. Record closure before
            // releasing the gate or waking transport tasks.
            record();
            true
        })
    }

    pub fn resume(&self, seq: u64) -> bool {
        self.0.send_if_modified(|state| {
            if state.sequence != seq || state.phase != GatePhase::Resuming {
                return false;
            }
            state.transition(GatePhase::Live);
            true
        })
    }

    /// The capture worker owns this blocker. A restore permits a new
    /// numbered Resume, never the one that raced with minimisation.
    pub fn set_minimized(&self, minimized: bool) {
        self.0.send_if_modified(|state| {
            if (state.phase == GatePhase::Minimized) == minimized {
                return false;
            }
            state.transition(if minimized { GatePhase::Minimized } else { GatePhase::Paused });
            true
        });
    }

    /// Lost input supersedes any queued Resume.
    pub fn close(&self) {
        self.0.send_if_modified(|state| {
            if state.phase == GatePhase::Paused {
                return false;
            }
            state.transition(GatePhase::Paused);
            true
        });
    }

    pub fn is_paused(&self) -> bool {
        self.0.borrow().phase != GatePhase::Live
    }

    pub fn epoch(&self) -> u64 {
        self.0.borrow().epoch
    }

    pub fn allows(&self, epoch: u64) -> bool {
        self.0.borrow().allows(epoch)
    }

    pub fn submit<T>(&self, epoch: u64, send: impl FnOnce() -> T) -> Option<T> {
        let state = self.0.borrow();
        state.allows(epoch).then(send)
    }

    pub fn still_stamp(&self) -> StillStamp {
        self.0.borrow().still_stamp()
    }

    /// The capture worker holds the write side at the exact source commit.
    /// This also wakes a sleeping publisher and cancels any in-flight JPEG.
    pub fn advance_still_source(&self) {
        self.0.send_modify(|state| state.source += 1);
    }

    pub async fn still_changed(&self, stamp: StillStamp) {
        let _ = self.0.subscribe().wait_for(|state| state.still_stamp() != stamp).await;
    }

    pub async fn send_still<T>(&self, stamp: StillStamp, send: impl Future<Output = T>) -> Option<T> {
        self.send_guarded(|state| state.allows(stamp.epoch) && state.source == stamp.source, send).await
    }

    /// A frame send may wait for stream credit, a partial write or the ACK.
    /// Drop it on closure, even if the publishing loop itself cannot run.
    pub async fn send_while_live<T>(&self, epoch: u64, send: impl Future<Output = T>) -> Option<T> {
        self.send_guarded(|state| state.allows(epoch), send).await
    }

    async fn send_guarded<T>(
        &self,
        allows: impl Fn(&GateState) -> bool,
        send: impl Future<Output = T>,
    ) -> Option<T> {
        use std::{future::poll_fn, task::Poll};
        let mut changes = self.0.subscribe();
        tokio::pin!(send);
        tokio::select! {
            biased;
            _ = changes.wait_for(|state| !allows(state)) => None,
            result = poll_fn(|cx| {
                let state = self.0.borrow();
                if allows(&state) {
                    send.as_mut().poll(cx).map(Some)
                } else {
                    Poll::Ready(None)
                }
            }) => result,
        }
    }
}

/// Catalogue bound per listing.
pub const MAX_SOURCES: usize = 64;
/// Source titles, in Unicode scalar values.
pub const MAX_TITLE_CHARS: usize = 128;
/// Base64 thumbnail / local preview bound, in characters.
pub const MAX_JPEG_CHARS: usize = 360_000;
/// Largest native dimension a source may report (8K is 7680×4320; larger
/// multi-monitor spans still fit).
pub const MAX_SOURCE_DIMENSION: u32 = 32_768;
/// Requested picture heights the client offers.
pub const RESOLUTIONS: [u16; 4] = [720, 1080, 1440, 2160];
/// Shown when Windows cannot name the source.
pub const FALLBACK_TITLE: &str = "Screen";
/// Audio notice for a source without a proven process.
pub const APP_AUDIO_UNAVAILABLE: &str = "App audio unavailable for this source";
/// Audio notice when whole-system loopback cannot exclude Noise's own playback.
pub const SYSTEM_AUDIO_UNAVAILABLE: &str =
    "Windows can’t exclude Noise from system audio. System audio is off.";

/// Which kind of document sent a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentClass {
    /// A picker or preview document from the desktop bundle, served by the
    /// app on its own origin inside a direct child frame of the host page:
    /// the only documents that see the source catalogue and local preview
    /// pictures.
    Bundle,
    /// The client served by the active saved host (the top-level page). It
    /// opens the picker frame, confirms a choice and gets back an opaque
    /// single-use handle with the chosen source's kind and title only; it
    /// starts, updates and stops shares, and never sees the catalogue or
    /// preview pictures.
    Host,
}

/// A message's document: its class, the host navigation epoch it belongs
/// to and, for a bundled frame, the frame document's number (unique for
/// each frame navigation; 0 is the top-level page).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Document {
    pub epoch: u64,
    pub class: DocumentClass,
    pub frame: u64,
}

/// Bundled frame documents, by exact path on the bundle origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramePage {
    /// The source catalogue in the Go live sheet.
    Picker,
    /// The local preview of the user's own share.
    Preview,
}

impl FramePage {
    pub fn path(self) -> &'static str {
        match self {
            Self::Picker => "/picker.html",
            Self::Preview => "/preview.html",
        }
    }
}

/// How long the picker frame must have shown the selected source, fully
/// visible and unobscured, before a confirmation in the frame counts.
pub const PICKER_VISIBLE_MS: u64 = 500;
/// How long a confirmation in the picker frame stays valid for the host
/// page's `selectShareSource`.
pub const PICKER_CONFIRM_MS: u64 = 60_000;
/// Preview frames per share.
pub const MAX_PREVIEWS: usize = 4;
/// List IDs one picker keeps for sources no longer listed (WP14 item 24): a
/// source that comes back within this many keeps its ID; past it, the IDs
/// of the sources unseen longest go, so a picker left open while windows
/// come and go holds a bounded map.
pub const MAX_RETAINED_IDS: usize = 4 * MAX_SOURCES;
/// Source handles the page holds but has not used (WP14 item 24): a new
/// selection past this many drops the oldest unused one.
pub const MAX_HANDLES: usize = 4;

fn origin_and_path(raw: &str) -> Option<(String, String)> {
    let url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    Some((url.origin().ascii_serialization(), url.path().to_owned()))
}

/// Classify the top-level document that posted an IPC message (`page_url`
/// is WebView2's `WebMessageReceived` source).
///
/// * `Host`: the active server's exact origin (never the launcher).
/// * The bundle origin never runs top level: refused like anything else.
pub fn classify(
    page_url: &str,
    active_url: &str,
    bundle_origin: Option<&str>,
) -> Option<DocumentClass> {
    let (origin, _) = origin_and_path(page_url)?;
    if let Some(bundle) = bundle_origin
        && origin_and_path(bundle).is_some_and(|(b, _)| b == origin)
    {
        return None;
    }
    let (active, _) = origin_and_path(active_url)?;
    let launcher = matches!(
        active.as_str(),
        "http://noise.localhost" | "https://noise.localhost"
    );
    (!launcher && origin == active).then_some(DocumentClass::Host)
}

/// Classify the document of a frame message (`frame_url` is the frame's
/// `WebMessageReceived` source): exactly the bundle origin at one of the
/// bundled paths, with no query. The shell checks separately that the frame
/// is a direct child of the current host page.
pub fn classify_frame(frame_url: &str, bundle_origin: Option<&str>) -> Option<FramePage> {
    let bundle = origin_and_path(bundle_origin?)?.0;
    let url = url::Url::parse(frame_url).ok()?;
    let (origin, path) = origin_and_path(frame_url)?;
    if origin != bundle || url.query().is_some() || !url.username().is_empty() {
        return None;
    }
    [FramePage::Picker, FramePage::Preview]
        .into_iter()
        .find(|page| page.path() == path)
}

/// What the encoder side can do (`getState().streaming`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Installed codecs, in Auto preference order. Never empty.
    pub codecs: Vec<String>,
    pub encoder: String,
    /// 10-bit PQ AV1.
    pub hdr: bool,
}

impl Caps {
    /// Read the capture helper's capability line. Only known codecs, at
    /// most five, in the helper's order; HDR only with AV1.
    pub fn from_json(value: &Value) -> Option<Self> {
        let mut codecs = Vec::new();
        for codec in value.get("codecs")?.as_array()? {
            let codec = codec.as_str()?;
            if matches!(codec, "av1" | "h264" | "h265" | "vp9" | "vp8")
                && !codecs.iter().any(|c| c == codec)
            {
                codecs.push(codec.to_owned());
            }
        }
        let encoder = value.get("encoder")?.as_str()?;
        let encoder: String = encoder
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
            .take(24)
            .collect();
        if codecs.is_empty() || codecs.len() > 5 || encoder.is_empty() {
            return None;
        }
        let hdr = value.get("hdr").and_then(Value::as_bool) == Some(true)
            && codecs.iter().any(|c| c == "av1");
        Some(Self {
            codecs,
            encoder,
            hdr,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({"version": 1, "codecs": self.codecs, "encoder": self.encoder, "hdr": self.hdr})
    }

    fn resolve(&self, codec: &str) -> Option<String> {
        if codec == "auto" {
            return self.codecs.first().cloned();
        }
        self.codecs.iter().find(|c| *c == codec).cloned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Game,
    Window,
    Screen,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Window => "window",
            Self::Screen => "screen",
        }
    }
}

/// One capture source as the platform enumerated it. `key` (a window or
/// monitor identity) and `pid` never reach the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSource<K> {
    pub key: K,
    pub kind: SourceKind,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub fps: Option<u16>,
    pub jpeg: Option<String>,
    /// The process that owns the window, proven by the platform from the
    /// window itself. Screens have none.
    pub pid: Option<u32>,
}

/// A plain display label: no control characters, at most 128 characters,
/// "Screen" when nothing is left.
pub fn clean_title(raw: &str) -> String {
    let text: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let title: String = text.trim().chars().take(MAX_TITLE_CHARS).collect();
    let title = title.trim_end();
    if title.is_empty() {
        FALLBACK_TITLE.to_owned()
    } else {
        title.to_owned()
    }
}

fn clean_jpeg(jpeg: Option<String>) -> Option<String> {
    jpeg.filter(|j| {
        !j.is_empty()
            && j.len() <= MAX_JPEG_CHARS
            && j.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    })
}

/// A random, unguessable identifier (128 bits, hex).
pub fn nonce() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .expect("system random source");
    crate::hex_lower(&bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioMode {
    Off,
    App,
    System,
}

impl AudioMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "app" => Some(Self::App),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::App => "app",
            Self::System => "system",
        }
    }
}

/// What the helper captures for the reserved audio lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioPlan {
    /// Video only; the audio lane stays reserved for this share.
    Off,
    /// The proven process tree of the chosen window.
    App(u32),
    /// All system playback except Noise, only when the user chose it.
    System,
}

impl AudioPlan {
    pub fn mode(self) -> AudioMode {
        match self {
            Self::Off => AudioMode::Off,
            Self::App(_) => AudioMode::App,
            Self::System => AudioMode::System,
        }
    }
}

/// App audio needs a process proven from the chosen window; a screen or an
/// opaque system-picker result has none, so app audio falls back to Off
/// with a notice. System loopback is used only when asked for explicitly.
pub fn resolve_audio<K>(
    requested: AudioMode,
    source: Option<&NativeSource<K>>,
) -> (AudioPlan, Option<&'static str>) {
    match requested {
        AudioMode::Off => (AudioPlan::Off, None),
        AudioMode::System => (AudioPlan::System, None),
        AudioMode::App => match source {
            Some(s) if s.kind != SourceKind::Screen => match s.pid {
                Some(pid) if pid != 0 => (AudioPlan::App(pid), None),
                _ => (AudioPlan::Off, Some(APP_AUDIO_UNAVAILABLE)),
            },
            _ => (AudioPlan::Off, Some(APP_AUDIO_UNAVAILABLE)),
        },
    }
}

/// The process a source's app audio may capture: a catalogue window's,
/// proven from the window itself; screens and system-picker results have
/// none.
fn proven_pid<K>(source: &SourcePlan<K>) -> Option<u32> {
    match source {
        SourcePlan::Chosen(s) if s.kind != SourceKind::Screen => s.pid.filter(|p| *p != 0),
        _ => None,
    }
}

/// Where the helper's picture comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourcePlan<K> {
    /// A catalogue source, revalidated at selection.
    Chosen(NativeSource<K>),
    /// The Windows system picker (a null handle).
    SystemPicker,
}

/// Capture settings shared by start and update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub resolution: u16,
    pub codec: String,
    pub fps: u16,
    pub kbps: u32,
    pub manual: bool,
    pub hdr: bool,
    pub cursor: bool,
    pub maintain_fps: bool,
}

/// Everything the shell needs to launch the helper for a new share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartPlan<K> {
    pub token: u64,
    pub share_id: String,
    pub channel: i64,
    pub video_track: u8,
    pub audio_track: u8,
    pub pin: String,
    pub session: String,
    pub source: SourcePlan<K>,
    pub settings: Settings,
    pub audio: AudioPlan,
}

/// Everything the helper needs to prepare a live change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePlan<K> {
    pub token: u64,
    pub seq: u64,
    pub change: Change,
    /// Only for a source change.
    pub source: Option<SourcePlan<K>>,
    pub settings: Settings,
    pub audio: AudioPlan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Source,
    Quality,
    Audio,
}

impl Change {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Quality => "quality",
            Self::Audio => "audio",
        }
    }
}

/// A `streaming.set_publication` write the shell sends to the active host
/// through the page's own authenticated request path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationWrite {
    pub token: u64,
    /// The update this write commits, or `None` for the initial publication.
    pub update: Option<u64>,
    pub channel: i64,
    pub track: u8,
    pub generation: u64,
    pub title: String,
    pub requested_kbps: u32,
    pub pin: String,
    pub session: String,
    /// The Stop fence (`end_publication`) instead of a title and target:
    /// the last write of an ended share, sent through the share's ordered
    /// queue once the write already in flight completed, with every write
    /// not yet sent dropped. The host closes the root, so nothing applies
    /// for this generation after it (see the host request in
    /// `docs/ux-hillclimb/IMPLEMENTATION.md`, WP8 native rounds 3 and 4).
    pub end: bool,
}

impl PublicationWrite {
    /// The `/api/v1/request` body.
    pub fn body(&self) -> Value {
        if self.end {
            return json!({"session": self.session, "request": {"area": "streaming", "command": {
                "op": "end_publication", "channel": self.channel, "track": self.track,
                "generation": self.generation}}});
        }
        json!({"session": self.session, "request": {"area": "streaming", "command": {
            "op": "set_publication", "channel": self.channel, "track": self.track,
            "generation": self.generation, "title": self.title,
            "requested_kbps": self.requested_kbps}}})
    }
}

/// How the host answered a publication write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    Written,
    /// Not written: the host's presence does not advertise
    /// `streaming_version:1` (a stock host cannot show a title or take a
    /// live target), so the share goes on without them.
    Unsupported,
    Refused(String),
}

impl WriteOutcome {
    /// Read an `/api/v1/request` reply from a host that advertises
    /// streaming: every error refuses (`forbidden` for a wrong session,
    /// track or generation; `invalid_request` for a bad field).
    pub fn from_reply(reply: &Value) -> Self {
        if reply.get("ok") == Some(&Value::Bool(true)) {
            return Self::Written;
        }
        match reply.get("error").and_then(Value::as_str) {
            Some(code) => Self::Refused(code.chars().take(64).collect()),
            None => Self::Refused("unknown_error".into()),
        }
    }
}

/// The `/api/v1/request` body that reads a room's presence: the shell
/// probes it before launching the helper, because support for streaming is
/// advertised there (`streaming_version:1`), never inferred from refusals.
pub fn presence_body(session: &str, channel: i64) -> Value {
    json!({"session": session, "request": {"area": "presence", "command": {"channel": channel}}})
}

/// Whether a presence reply advertises streaming v1.
pub fn advertises_streaming(reply: &Value) -> bool {
    reply.get("ok") == Some(&Value::Bool(true))
        && reply.pointer("/result/streaming_version").and_then(Value::as_u64) == Some(1)
}

/// A command for the share's capture helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperCommand<K> {
    /// Prepare a live change while the original stays live.
    Prepare(UpdatePlan<K>),
    /// Switch to the prepared change.
    Commit { seq: u64 },
    /// Discard a prepared or preparing change.
    Abort { seq: u64 },
    /// Toggle local self-preview production in the helper.
    Preview { enabled: bool },
    /// Toggle follow-the-game close grace in the helper.
    FollowGrace { enabled: bool },
}

/// What the shell must do, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect<K> {
    /// Resolve or reject IPC call `id` of the current document.
    Reply { id: u64, ok: bool, value: Value },
    /// Dispatch `noise-desktop-share` with this detail to the current document.
    Event(Value),
    Helper { token: u64, command: HelperCommand<K> },
    /// End the helper process at once (prepared capture, audio and
    /// publications with it).
    Kill { token: u64 },
    /// Send this host write now. A share's writes go out one at a time, in
    /// order (see [`Bridge::write_done`]).
    Write(PublicationWrite),
    /// The ended share `token` has nothing more for the host (its fence
    /// completed or timed out): forget the server its writes went to.
    Release { token: u64 },
    /// Read the host's presence for the pending start `token` now: the
    /// fences of earlier shares completed.
    Probe { token: u64 },
    /// Post a message to this bundled frame document only (the catalogue
    /// to the picker, preview pictures to a preview).
    Frame { doc: Document, message: Value },
    /// Dispatch `noise-desktop-picker` to the current host document: the
    /// picker frame bound (`ready`), asked for the system picker, confirmed
    /// its selection or cancelled. It carries the picker ID and the action,
    /// never source data.
    PickerAction(Value),
}

/// All times belong to the same slowest picture, never independent maxima.
/// These are wall times, including any scheduling or driver waits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct EncodePeak {
    pub total_us: u32,
    pub rate_us: u32,
    pub input_us: u32,
    pub submit_us: u32,
    pub output_us: u32,
}

/// Numeric only. Shared by the helper, the desktop IPC filter and host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct NativePipeline {
    pub span_ms: u32,
    pub fresh: u32,
    pub repeats: u32,
    pub capture_age_ms: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimized: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak: Option<EncodePeak>,
    pub skipped: u32,
    pub expired: u32,
    pub short: u32,
    pub failed: u32,
    pub late: u32,
    pub delivered: u32,
    pub max_queue_us: u32,
    pub max_ack_us: u32,
    pub rtt_ms: u32,
    pub sent_packets: u32,
    pub lost_packets: u32,
    pub queue_cuts: u32,
    pub miss_cuts: u32,
    pub rollbacks: u32,
    pub drains: u32,
}

/// Encoder measurements from the helper; unknown values are omitted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metrics {
    pub pipeline: Option<NativePipeline>,
    pub codec: Option<String>,
    pub capture_fps: Option<f64>,
    pub encode_ms: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub mbps: Option<f64>,
    pub hw: Option<bool>,
    pub rates: [Option<u32>; 5],
}

impl Metrics {
    const RATE_FIELDS: [&'static str; 5] = [
        "requested_kbps", "host_grant_kbps", "viewer_ceiling_kbps",
        "uplink_ceiling_kbps", "effective_kbps",
    ];

    pub fn from_json(value: &Value) -> Self {
        let dim = |k: &str, max: u64| {
            value
                .get(k)
                .and_then(Value::as_u64)
                .filter(|v| (1..=max).contains(v))
                .map(|v| v as u32)
        };
        let finite = |k: &str, max: f64| {
            value
                .get(k)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && (0.0..=max).contains(v))
        };
        Self {
            pipeline: value.get("pipeline").and_then(|v| serde_json::from_value(v.clone()).ok()),
            codec: value
                .get("codec")
                .and_then(Value::as_str)
                .filter(|c| matches!(*c, "av1" | "h264" | "h265" | "vp9" | "vp8"))
                .map(str::to_owned),
            width: dim("width", 7680),
            height: dim("height", 4320),
            fps: finite("fps", 240.0),
            capture_fps: finite("captureFps", 1000.0),
            encode_ms: finite("encodeMs", 100_000.0),
            mbps: finite("mbps", 1000.0),
            hw: value.get("hw").and_then(Value::as_bool),
            rates: Self::RATE_FIELDS.map(|name| {
                value.get(name)?.as_u64()?.try_into().ok()
            }),
        }
    }

    fn to_json(&self) -> Value {
        let mut out = Map::new();
        if let Some(pipeline) = self.pipeline {
            out.insert("pipeline".into(), json!(pipeline));
        }
        if let Some(v) = &self.codec {
            out.insert("codec".into(), json!(v));
        }
        if let Some(v) = self.width {
            out.insert("width".into(), json!(v));
        }
        if let Some(v) = self.height {
            out.insert("height".into(), json!(v));
        }
        if let Some(v) = self.fps {
            out.insert("fps".into(), json!((v * 10.0).round() / 10.0));
        }
        if let Some(v) = self.capture_fps {
            out.insert("captureFps".into(), json!((v * 10.0).round() / 10.0));
        }
        if let Some(v) = self.encode_ms {
            out.insert("encodeMs".into(), json!((v * 1000.0).round() / 1000.0));
        }
        if let Some(v) = self.mbps {
            out.insert("mbps".into(), json!((v * 100.0).round() / 100.0));
        }
        if let Some(v) = self.hw {
            out.insert("hw".into(), json!(v));
        }
        for (name, value) in Self::RATE_FIELDS.into_iter().zip(self.rates) {
            if let Some(rate) = value {
                out.insert(name.into(), json!(rate));
            }
        }
        Value::Object(out)
    }
}

/// Whether an open picker selects a video capture source or an audio-only app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PickerPurpose {
    #[default]
    Video,
    Audio,
}

impl PickerPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }
}

struct Picker<K> {
    id: String,
    doc: Document,
    purpose: PickerPurpose,
    /// The bundled picker frame showing this catalogue (first to load wins).
    frame: Option<Document>,
    entries: Vec<(String, NativeSource<K>)>,
    /// Each source's list ID and the listing that last showed it.
    ids: HashMap<K, (String, u64)>,
    next: u64,
    /// Listings so far.
    listings: u64,
    /// The list ID the frame shows as selected.
    selected: Option<String>,
    /// Since when (shell clock, ms) the frame has reported its source list
    /// fully visible without interruption.
    visible_since: Option<u64>,
    /// The list ID the user confirmed inside the frame (a trusted click or
    /// key press there), and when. Only this releases a source to the host
    /// page; the host page alone never can.
    confirmed: Option<(String, u64)>,
}

/// What a bundled frame message asks of the shell.
#[derive(Debug, PartialEq)]
pub enum FrameStep<K> {
    Effects(Vec<Effect<K>>),
    /// Enumerate sources for the picker frame.
    Enumerate,
}

/// What the picker frame asks the host page to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerAction {
    /// The frame bound to the picker: it shows the catalogue and its own
    /// Windows picker link.
    Ready,
    /// "Not listed? Use the Windows picker".
    System,
    /// The frame's Go live / Apply (a trusted click, double click or Enter
    /// in the frame), accepted by [`Bridge::frame_confirm`].
    Confirm,
    /// Esc in the frame: close the sheet.
    Cancel,
}

struct Chosen<K> {
    doc: Document,
    purpose: PickerPurpose,
    source: NativeSource<K>,
    /// Issue order, so the oldest unused handle goes first.
    issued: u64,
}

/// A local identity for the committed picture. Window keys and process IDs
/// never cross IPC. Even a switch back to the same window gets a new revision.
struct AudioTarget<K> {
    window: Option<(K, u32)>,
    game: bool,
}

impl<K: Clone> AudioTarget<K> {
    fn new(source: &SourcePlan<K>) -> Self {
        match (source, proven_pid(source)) {
            (SourcePlan::Chosen(s), Some(pid)) => Self {
                window: Some((s.key.clone(), pid)),
                game: s.kind == SourceKind::Game && s.title != FALLBACK_TITLE,
            },
            _ => Self { window: None, game: false },
        }
    }
}

struct PendingUpdate<K> {
    seq: u64,
    request_id: String,
    /// `Some(id)` for a page-initiated `updateNativeShare`, `None` for an
    /// automatic game-follow source switch.
    reply: Option<u64>,
    committed: bool,
    /// The host accepted the title and target (or has no streaming v1).
    written: bool,
    /// The helper switched the video and settled the audio binding
    /// (`committed`): whether the requested audio is live.
    landed: Option<bool>,
    title: String,
    settings: Settings,
    audio: AudioPlan,
    follow_app_audio: bool,
    /// Cleaned title of a pinned separate app audio source (`audioSourceHandle`).
    custom_audio: Option<String>,
    notice: Option<&'static str>,
    /// For a source change, the new source's proven process.
    target: Option<AudioTarget<K>>,
}

/// The host writes of one share, in order: one in flight at a time. When
/// the share ends, the writes not yet sent are dropped and its fence goes
/// last; the share's server and session stay until the fence completed or
/// timed out (the transport answers within 10 s).
#[derive(Default)]
struct WriteQueue {
    in_flight: Option<PublicationWrite>,
    queued: VecDeque<PublicationWrite>,
    /// The share ended: only its fence may still go out.
    ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewFrame {
    doc: Document,
    visible: bool,
}

struct Share<K> {
    token: u64,
    start_id: String,
    share_id: String,
    doc: Document,
    /// The pending `startNativeShare` call; `None` once committed.
    reply: Option<u64>,
    channel: i64,
    video_track: u8,
    pin: String,
    session: String,
    settings: Settings,
    audio: AudioPlan,
    /// A process ending releases its binding, not the user's choice to
    /// follow app audio. Never use this to restore system loopback.
    follow_app_audio: bool,
    /// Cleaned title of a pinned separate app audio source (`audioSourceHandle`).
    custom_audio: Option<String>,
    /// One video-only retry for a revalidated follow target whose app
    /// audio could not open. Explicit page changes never use this.
    failed_follow_audio_pid: Option<u32>,
    notice: Option<&'static str>,
    /// The committed source's proven process (a catalogue window), kept
    /// apart from the audio plan: app audio can come back after Off.
    target: AudioTarget<K>,
    source_revision: u64,
    /// The helper reported the audio binding (always true for Off): ready
    /// waits for it.
    audio_settled: bool,
    title: String,
    publication: Option<(u8, u64)>,
    writing: bool,
    picture: bool,
    /// Whether the host advertises streaming v1 (title, live target and
    /// the reserved audio lane). Set by [`Bridge::host_probed`] before the
    /// helper launches.
    host_streaming: bool,
    ready_sent: bool,
    jpeg: Option<String>,
    metrics: Option<Metrics>,
    update: Option<PendingUpdate<K>>,
    /// Bundled preview frames of the owning document, with their visibility.
    previews: Vec<PreviewFrame>,
    /// Last `HelperCommand::Preview { enabled }` state sent to the helper.
    preview_enabled: bool,
}

impl<K> Share<K> {
    fn committed(&self) -> bool {
        self.reply.is_none()
    }

    /// The Stop fence (`end_publication`) for a publication on a streaming
    /// host: the share's last host write.
    fn fence(&self) -> Option<PublicationWrite> {
        let (track, generation) = self.publication.filter(|_| self.host_streaming)?;
        Some(PublicationWrite {
            token: self.token,
            update: None,
            channel: self.channel,
            track,
            generation,
            title: String::new(),
            requested_kbps: 0,
            pin: self.pin.clone(),
            session: self.session.clone(),
            end: true,
        })
    }

    /// Ready once the host committed the publication, the first picture
    /// exists and the audio binding settled (or was downgraded to Off).
    fn maybe_ready(&mut self, epoch: u64) -> Vec<Effect<K>> {
        if !self.committed() || !self.picture || !self.audio_settled || self.ready_sent {
            return Vec::new();
        }
        self.ready_sent = true;
        if self.doc.epoch != epoch {
            return Vec::new();
        }
        vec![Effect::Event(self.picture_event("ready"))]
    }

    fn event(&self, state: &str) -> Map<String, Value> {
        let mut detail = Map::new();
        detail.insert("startId".into(), json!(self.start_id));
        detail.insert("shareId".into(), json!(self.share_id));
        detail.insert("state".into(), json!(state));
        detail
    }

    // Both the status event and the update reply can reach the page last.
    // They must agree on whether a muted binding can resume automatically.
    fn describe_audio(&self, detail: &mut Map<String, Value>) {
        detail.insert("audioMode".into(), json!(self.audio.mode().as_str()));
        detail.insert("sourceRevision".into(), json!(self.source_revision));
        if self.target.game {
            detail.insert("gameAudioAvailable".into(), json!(true));
        }
        if self.audio == AudioPlan::Off && self.follow_app_audio {
            detail.insert("appAudioPaused".into(), json!(true));
        }
        if let (AudioPlan::App(_), Some(title)) = (self.audio, self.custom_audio.as_deref()) {
            detail.insert("audioSource".into(), json!("custom"));
            detail.insert("audioTitle".into(), json!(title));
        }
        if let Some(notice) = self.notice {
            detail.insert("audioNotice".into(), json!(notice));
        }
    }

    fn picture_event(&mut self, state: &str) -> Value {
        let mut detail = self.event(state);
        detail.insert("title".into(), json!(self.title));
        self.describe_audio(&mut detail);
        // Local pictures never go to the host page: only to the owning
        // document's bundled preview frames (`Effect::Frame`).
        // A sample may precede ready. Deliver it exactly once. Audio loss
        // and source changes also send status, but are not measurements.
        if let Some(metrics) = self.metrics.take() {
            detail.insert("metrics".into(), metrics.to_json());
        }
        Value::Object(detail)
    }
}

/// The start request (`startNativeShare`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartRequest {
    start_id: String,
    channel: i64,
    track: u8,
    audio_track: u8,
    pin: String,
    session: String,
    #[serde(default)]
    source_handle: Option<String>,
    resolution: u16,
    codec: String,
    fps: u16,
    kbps: u32,
    mode: String,
    color: String,
    #[serde(default)]
    cursor: bool,
    #[serde(default)]
    maintain_fps: bool,
    audio_mode: String,
}

/// The update request (`updateNativeShare`). Identity fields (start ID,
/// pin, session, channel, tracks) are unknown fields here: refused.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateRequest {
    share_id: String,
    request_id: String,
    change: String,
    #[serde(default)]
    source_handle: Option<String>,
    #[serde(default)]
    audio_source_handle: Option<String>,
    #[serde(default)]
    source_revision: Option<u64>,
    resolution: u16,
    codec: String,
    fps: u16,
    kbps: u32,
    mode: String,
    color: String,
    #[serde(default)]
    cursor: bool,
    #[serde(default)]
    maintain_fps: bool,
    audio_mode: String,
}

fn token_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_graphic())
}

/// Validate the settings both requests share. `hdr_allowed` is the
/// advertised capability.
#[allow(clippy::too_many_arguments)]
fn settings(
    caps: &Caps,
    resolution: u16,
    codec: &str,
    fps: u16,
    kbps: u32,
    mode: &str,
    color: &str,
    cursor: bool,
    maintain_fps: bool,
) -> Result<Settings, &'static str> {
    if !RESOLUTIONS.contains(&resolution)
        || !(1..=120).contains(&fps)
        || !(1..=1_000_000).contains(&kbps)
    {
        return Err("Invalid capture settings");
    }
    let manual = match mode {
        "auto" => false,
        "manual" => true,
        _ => return Err("Invalid capture settings"),
    };
    let hdr = match color {
        "sdr" => false,
        "hdr" => true,
        _ => return Err("Invalid capture settings"),
    };
    let codec = caps.resolve(codec).ok_or("This codec is not available")?;
    if hdr && (!caps.hdr || codec != "av1") {
        return Err("HDR requires 10-bit PQ AV1");
    }
    Ok(Settings {
        resolution,
        codec,
        fps,
        kbps,
        manual,
        hdr,
        cursor,
        maintain_fps,
    })
}

/// The bridge state for one WebView. `K` is the platform's source identity.
pub struct Bridge<K> {
    epoch: u64,
    caps: Option<Caps>,
    /// The bundle origin the app serves its picker and preview frames on.
    bundle: Option<String>,
    picker: Option<Picker<K>>,
    handles: HashMap<String, Chosen<K>>,
    /// Handles issued so far.
    issued: u64,
    share: Option<Share<K>>,
    /// Host writes per share token, kept past the share's end until its
    /// fence completed.
    writes: HashMap<u64, WriteQueue>,
    /// Starts whose presence probe waits for earlier shares' fences.
    waiting_probe: Vec<u64>,
    next_token: u64,
    next_seq: u64,
}

impl<K: Clone + Eq + Hash> Default for Bridge<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Clone + Eq + Hash> Bridge<K> {
    pub fn new() -> Self {
        Self {
            epoch: 1,
            caps: None,
            bundle: None,
            picker: None,
            handles: HashMap::new(),
            issued: 0,
            share: None,
            writes: HashMap::new(),
            waiting_probe: Vec::new(),
            next_token: 0,
            next_seq: 0,
        }
    }

    /// The document a message from a page of `class` belongs to now.
    pub fn document(&self, class: DocumentClass) -> Document {
        Document {
            epoch: self.epoch,
            class,
            frame: 0,
        }
    }

    /// The document of a bundled frame created in the current host
    /// document; `frame` is the shell's number for the frame's document.
    pub fn frame_document(&self, frame: u64) -> Document {
        Document {
            epoch: self.epoch,
            class: DocumentClass::Bundle,
            frame,
        }
    }

    pub fn set_caps(&mut self, caps: Option<Caps>) {
        self.caps = caps;
    }

    /// The origin the app serves its bundled frames on (an exact
    /// `scheme://host` origin), or `None` when it serves none.
    pub fn set_bundle(&mut self, origin: Option<&str>) {
        self.bundle = origin
            .and_then(origin_and_path)
            .map(|(origin, _)| origin);
    }

    /// `getState().streaming` for this document: the encoder capabilities
    /// and, when the app serves them, the bundled frame URLs.
    pub fn streaming_state(&self, _doc: Document) -> Option<Value> {
        let mut state = self.caps.as_ref().map(Caps::to_json)?;
        if let Some(origin) = &self.bundle {
            state["pickerFrame"] = json!(format!("{origin}{}", FramePage::Picker.path()));
            state["previewFrame"] = json!(format!("{origin}{}", FramePage::Preview.path()));
            state["audioSourceSwitch"] = json!(true);
        }
        Some(state)
    }

    /// Whether any share (starting or live) exists.
    pub fn busy(&self) -> bool {
        self.share.is_some()
    }

    /// Active committed share's `(token, title)`, if any.
    pub fn active_share_summary(&self) -> Option<(u64, &str)> {
        self.share
            .as_ref()
            .filter(|s| s.committed())
            .map(|s| (s.token, s.title.as_str()))
    }

    /// Whether share `token` currently has a visible preview frame requesting
    /// local preview pictures (used when the helper launches after a preview
    /// frame already attached).
    pub fn preview_wanted(&self, token: u64) -> bool {
        let epoch = self.epoch;
        self.share
            .as_ref()
            .is_some_and(|s| s.token == token && s.doc.epoch == epoch && s.preview_enabled)
    }

    /// Stop whichever share is currently active (for example from the tray
    /// menu's "Stop sharing" action).
    pub fn stop_active(&mut self) -> Vec<Effect<K>> {
        self.end("ended", None, true)
    }

    /// Navigation started, a new document committed, the server was
    /// switched or the app signs out: retire every picker, handle, preview
    /// and pending call of the old document, and end its share. Replies for
    /// the old document are dropped (its call IDs mean nothing to the next).
    pub fn retire(&mut self) -> Vec<Effect<K>> {
        self.epoch += 1;
        self.picker = None;
        self.handles.clear();
        self.waiting_probe.clear();
        let Some(share) = self.share.take() else {
            return Vec::new();
        };
        let mut effects = self.close_writes(share.token, share.fence());
        effects.push(Effect::Kill { token: share.token });
        effects
    }

    /// The page lost access to a room while its share elsewhere (`keep`)
    /// stays live: close the picker and drop every unused source handle,
    /// as [`Bridge::retire`] would, without ending that share. Until the
    /// start reply arrives, the owning document only knows the start ID.
    pub fn retire_selections(&mut self, doc: Document, keep: &str, start: &str) -> Option<Vec<Effect<K>>> {
        let kept = self.share.as_ref().is_some_and(|s| {
            s.doc == doc && (s.share_id == keep || (keep.is_empty() && s.start_id == start))
        });
        if !self.current(doc) || !kept {
            return None;
        }
        self.handles.clear();
        let frame = self.picker.take().and_then(|p| p.frame);
        Some(
            frame
                .map(|doc| Effect::Frame { doc, message: json!({"op": "closed"}) })
                .into_iter()
                .collect(),
        )
    }

    // ---- Host writes ----

    /// Queue a host write for its share: it goes out now if none of that
    /// share's writes is in flight, otherwise after them, in order.
    fn send(&mut self, write: PublicationWrite) -> Vec<Effect<K>> {
        let queue = self.writes.entry(write.token).or_default();
        if queue.ended && !write.end {
            return Vec::new();
        }
        if queue.in_flight.is_some() {
            queue.queued.push_back(write);
            return Vec::new();
        }
        queue.in_flight = Some(write.clone());
        vec![Effect::Write(write)]
    }

    /// Share `token` ended: drop its writes not yet sent and queue its
    /// fence after the one in flight. Its identity is released once
    /// nothing is left in flight.
    fn close_writes(&mut self, token: u64, fence: Option<PublicationWrite>) -> Vec<Effect<K>> {
        let queue = self.writes.entry(token).or_default();
        queue.ended = true;
        queue.queued.clear();
        let mut effects = fence.map(|f| self.send(f)).unwrap_or_default();
        effects.extend(self.release_if_idle(token));
        effects
    }

    fn release_if_idle(&mut self, token: u64) -> Vec<Effect<K>> {
        let idle = self
            .writes
            .get(&token)
            .is_some_and(|q| q.ended && q.in_flight.is_none() && q.queued.is_empty());
        if !idle {
            return Vec::new();
        }
        self.writes.remove(&token);
        let mut effects = vec![Effect::Release { token }];
        if !self.fencing() {
            let pending = self.share.as_ref().filter(|s| !s.committed()).map(|s| s.token);
            effects.extend(
                self.waiting_probe
                    .drain(..)
                    .filter(|t| Some(*t) == pending)
                    .map(|token| Effect::Probe { token }),
            );
        }
        effects
    }

    /// Whether an ended share's fence has not completed yet.
    fn fencing(&self) -> bool {
        self.writes.values().any(|q| q.ended)
    }

    /// Whether the shell may read the host's presence for the pending
    /// start `token` now. Not while an earlier share's fence is still on
    /// its way: a quick Stop and start again then reserves the tracks only
    /// after the host closed the old root ([`Effect::Probe`] follows).
    pub fn may_probe(&mut self, token: u64) -> bool {
        if !self.fencing() {
            return true;
        }
        self.waiting_probe.push(token);
        false
    }

    fn current(&self, doc: Document) -> bool {
        doc.epoch == self.epoch
    }

    // ---- Picker ----
    //
    // The host page opens a picker and shows the bundled picker frame; the
    // frame binds to it, lists sources (titles, thumbnails) and reports the
    // user's selection and whether its source list is fully visible. The
    // user confirms inside the frame (its Go live / Apply, a double click or
    // Enter: trusted input in a document the host page cannot script); only
    // then does the host page's `selectShareSource` get an opaque single-use
    // handle with the chosen source's kind and title, nothing else.

    /// `openSharePicker()` from the host page.
    pub fn open_picker(&mut self, doc: Document) -> Result<String, &'static str> {
        self.open_picker_for(doc, PickerPurpose::Video)
    }

    /// `openSharePicker({ purpose })` from the host page.
    pub fn open_picker_for(
        &mut self,
        doc: Document,
        purpose: PickerPurpose,
    ) -> Result<String, &'static str> {
        if !self.current(doc)
            || doc.class != DocumentClass::Host
            || doc.frame != 0
            || self.bundle.is_none()
        {
            return Err("Use the Windows picker");
        }
        if self.caps.is_none() {
            return Err("Native capture is unavailable");
        }
        let id = nonce();
        self.picker = Some(Picker {
            id: id.clone(),
            doc,
            purpose,
            frame: None,
            entries: Vec::new(),
            ids: HashMap::new(),
            next: 0,
            listings: 0,
            selected: None,
            visible_since: None,
            confirmed: None,
        });
        Ok(id)
    }

    /// Purpose of the open picker owned by `doc` and named `picker_id`, if any.
    pub fn open_picker_purpose(&self, doc: Document, picker_id: &str) -> Option<PickerPurpose> {
        self.picker_open(doc, picker_id)
            .then(|| self.picker.as_ref().map(|p| p.purpose))
            .flatten()
    }

    /// Purpose of the open picker bound to `frame`, if any.
    pub fn picker_purpose(&self, frame: Document) -> Option<PickerPurpose> {
        self.picker_frame(frame)
            .then(|| self.picker.as_ref().map(|p| p.purpose))
            .flatten()
    }

    /// Whether `picker_id` is the open picker of this host document.
    pub fn picker_open(&self, doc: Document, picker_id: &str) -> bool {
        self.current(doc)
            && self
                .picker
                .as_ref()
                .is_some_and(|p| p.id == picker_id && p.doc == doc)
    }

    fn bundled_frame(&self, frame: Document) -> bool {
        self.current(frame) && frame.class == DocumentClass::Bundle && frame.frame != 0
    }

    /// A bundled picker frame of the current host document loaded: it binds
    /// to the open picker if no frame holds it. Returns whether `frame` is
    /// the picker's frame now.
    pub fn attach_picker_frame(&mut self, frame: Document) -> bool {
        if !self.bundled_frame(frame) {
            return false;
        }
        match self.picker.as_mut() {
            Some(p) if p.doc.epoch == frame.epoch && p.frame.is_none() => {
                p.frame = Some(frame);
                true
            }
            Some(p) => p.frame == Some(frame),
            None => false,
        }
    }

    /// Whether `frame` is the open picker's frame; the shell enumerates
    /// sources only for it.
    pub fn picker_frame(&self, frame: Document) -> bool {
        self.bundled_frame(frame)
            && self
                .picker
                .as_ref()
                .is_some_and(|p| p.frame == Some(frame))
    }

    /// The picker frame's listing: bound and clean the freshly enumerated
    /// catalogue, for the frame only. List IDs are stable per source for the
    /// life of the picker and mean nothing outside it.
    pub fn list_sources(
        &mut self,
        frame: Document,
        found: Vec<NativeSource<K>>,
    ) -> Result<Value, &'static str> {
        if !self.picker_frame(frame) {
            return Err("Picker closed");
        }
        let picker = self.picker.as_mut().expect("open picker");
        picker.listings += 1;
        let listing = picker.listings;
        let mut entries = Vec::new();
        for mut source in found {
            if entries.len() == MAX_SOURCES {
                break;
            }
            if picker.purpose == PickerPurpose::Audio
                && (source.kind == SourceKind::Screen || source.pid.is_none_or(|p| p == 0))
            {
                continue;
            }
            if source.width == 0
                || source.height == 0
                || source.width > MAX_SOURCE_DIMENSION
                || source.height > MAX_SOURCE_DIMENSION
            {
                continue;
            }
            source.title = clean_title(&source.title);
            source.jpeg = clean_jpeg(source.jpeg.take());
            source.fps = source.fps.filter(|f| (1..=1000).contains(f));
            let id = match picker.ids.get_mut(&source.key) {
                Some((id, seen)) => {
                    *seen = listing;
                    id.clone()
                }
                None => {
                    picker.next += 1;
                    let id = picker.next.to_string();
                    picker.ids.insert(source.key.clone(), (id.clone(), listing));
                    id
                }
            };
            entries.push((id, source));
        }
        if picker.ids.len() > MAX_RETAINED_IDS {
            // The current listing (at most MAX_SOURCES) always stays.
            let mut stale: Vec<(u64, K)> = picker
                .ids
                .iter()
                .filter(|(_, (_, seen))| *seen != listing)
                .map(|(key, (_, seen))| (*seen, key.clone()))
                .collect();
            stale.sort_by_key(|(seen, _)| *seen);
            let excess = picker.ids.len() - MAX_RETAINED_IDS;
            for (_, key) in stale.into_iter().take(excess) {
                picker.ids.remove(&key);
            }
        }
        let sources: Vec<Value> = entries
            .iter()
            .map(|(id, s)| {
                json!({"id": id, "kind": s.kind.as_str(), "title": s.title,
                    "width": s.width, "height": s.height, "fps": s.fps, "jpeg": s.jpeg})
            })
            .collect();
        picker.entries = entries;
        if let Some(selected) = &picker.selected
            && !picker.entries.iter().any(|(id, _)| id == selected)
        {
            picker.selected = None;
            picker.confirmed = None;
        }
        Ok(json!({"op": "sources", "sources": sources}))
    }

    /// The picker frame's state: the selected list ID and whether its source
    /// list is fully visible and unobscured (IntersectionObserver v2), at
    /// `now_ms` on the shell's monotonic clock. A selection the frame did
    /// not list is ignored.
    pub fn frame_state(&mut self, frame: Document, selected: Option<&str>, visible: bool, now_ms: u64) {
        if !self.picker_frame(frame) {
            return;
        }
        let picker = self.picker.as_mut().expect("open picker");
        picker.selected = selected
            .filter(|s| picker.entries.iter().any(|(id, _)| id == s))
            .map(str::to_owned);
        // Another selection withdraws an earlier confirmation.
        if picker.confirmed.as_ref().map(|(id, _)| id) != picker.selected.as_ref() {
            picker.confirmed = None;
        }
        picker.visible_since = match (visible, picker.visible_since) {
            (true, Some(since)) => Some(since),
            (true, None) => Some(now_ms),
            (false, _) => None,
        };
    }

    /// The user confirmed `selected` inside the picker frame. It counts only
    /// for the frame's current selection, shown fully visible for at least
    /// [`PICKER_VISIBLE_MS`]; then the host page is told to finish (Go live
    /// / Apply), and its `selectShareSource` may take this source. Anything
    /// else is answered `unconfirmed` to the frame only.
    pub fn frame_confirm(&mut self, frame: Document, selected: Option<&str>, now_ms: u64) -> Vec<Effect<K>> {
        if !self.picker_frame(frame) {
            return Vec::new();
        }
        let picker = self.picker.as_mut().expect("open picker");
        let shown = picker
            .visible_since
            .is_some_and(|since| now_ms.saturating_sub(since) >= PICKER_VISIBLE_MS);
        match selected.filter(|s| shown && picker.selected.as_deref() == Some(*s)) {
            Some(id) => {
                picker.confirmed = Some((id.to_owned(), now_ms));
                self.frame_action(frame, PickerAction::Confirm)
            }
            None => vec![Effect::Frame {
                doc: frame,
                message: json!({"op": "unconfirmed"}),
            }],
        }
    }

    /// The picker frame asked the host page for the system picker or to
    /// close the sheet, or confirmed (after [`Bridge::frame_confirm`]).
    pub fn frame_action(&self, frame: Document, action: PickerAction) -> Vec<Effect<K>> {
        if !self.picker_frame(frame) {
            return Vec::new();
        }
        let picker = self.picker.as_ref().expect("open picker");
        let action = match action {
            PickerAction::Ready => "ready",
            PickerAction::System => "system",
            PickerAction::Confirm => "confirm",
            PickerAction::Cancel => "cancel",
        };
        vec![Effect::PickerAction(json!({"pickerId": picker.id, "action": action}))]
    }

    /// The source `selectShareSource(pickerId)` takes: only the one the user
    /// confirmed inside the picker frame ([`Bridge::frame_confirm`]), within
    /// [`PICKER_CONFIRM_MS`]. A selection, however long it was shown, is not
    /// a confirmation. The shell revalidates the source next.
    pub fn picker_choice(
        &self,
        doc: Document,
        picker_id: &str,
        now_ms: u64,
    ) -> Result<NativeSource<K>, &'static str> {
        if !self.picker_open(doc, picker_id) {
            return Err("Invalid selection");
        }
        let picker = self.picker.as_ref().expect("open picker");
        let confirmed = picker
            .frame
            .and(picker.confirmed.as_ref())
            .filter(|(_, at)| now_ms.saturating_sub(*at) < PICKER_CONFIRM_MS)
            .ok_or("Choose Go live in the source list")?;
        picker
            .entries
            .iter()
            .find(|(id, _)| *id == confirmed.0)
            .map(|(_, s)| s.clone())
            .ok_or("Choose a source")
    }

    /// Confirm the picker's choice after the shell revalidated it (`fresh`:
    /// still there, same process). Returns `{handle, kind, title}` (a random
    /// single-use handle) and closes the picker.
    pub fn select_source(
        &mut self,
        doc: Document,
        picker_id: &str,
        now_ms: u64,
        fresh: Option<NativeSource<K>>,
    ) -> Result<Value, &'static str> {
        let listed = self.picker_choice(doc, picker_id, now_ms)?;
        let purpose = self.picker.as_ref().expect("open picker").purpose;
        let Some(mut fresh) = fresh.filter(|f| {
            f.key == listed.key
                && (purpose != PickerPurpose::Audio
                    || (f.kind != SourceKind::Screen && f.pid.is_some_and(|p| p != 0)))
        }) else {
            return Err("Source unavailable");
        };
        fresh.title = clean_title(&fresh.title);
        fresh.jpeg = None;
        let handle = nonce();
        let value = json!({"handle": handle, "kind": fresh.kind.as_str(), "title": fresh.title});
        // A page that keeps selecting and never starts holds at most
        // MAX_HANDLES: the oldest unused handle goes.
        self.handles.retain(|_, chosen| chosen.doc == doc);
        while self.handles.len() >= MAX_HANDLES {
            let oldest = self
                .handles
                .iter()
                .min_by_key(|(_, chosen)| chosen.issued)
                .map(|(handle, _)| handle.clone())
                .expect("a handle");
            self.handles.remove(&oldest);
        }
        self.issued += 1;
        self.handles.insert(
            handle,
            Chosen {
                doc,
                purpose,
                source: fresh,
                issued: self.issued,
            },
        );
        self.picker = None;
        Ok(value)
    }

    /// `closeSharePicker(id)`: release the catalogue. Unknown IDs are ignored.
    pub fn close_picker(&mut self, doc: Document, picker_id: &str) {
        if self.picker_open(doc, picker_id) {
            self.picker = None;
        }
    }

    /// A bundled frame document navigated away or was destroyed: it loses
    /// the picker (another frame may bind) and its previews.
    pub fn frame_gone(&mut self, frame: Document) -> Vec<Effect<K>> {
        if let Some(picker) = self.picker.as_mut()
            && picker.frame == Some(frame)
        {
            picker.frame = None;
            picker.selected = None;
            picker.visible_since = None;
            picker.confirmed = None;
        }
        if let Some(share) = self.share.as_mut() {
            share.previews.retain(|p| p.doc != frame);
            return self.sync_preview_wanted().into_iter().collect();
        }
        Vec::new()
    }

    /// Emit `HelperCommand::Preview` whenever the aggregate preview visibility
    /// changes (`any visible` <-> `none visible`).
    fn sync_preview_wanted(&mut self) -> Option<Effect<K>> {
        let epoch = self.epoch;
        let share = self.share.as_mut()?;
        let wanted = share.doc.epoch == epoch && share.previews.iter().any(|p| p.visible);
        if wanted == share.preview_enabled {
            return None;
        }
        share.preview_enabled = wanted;
        Some(Effect::Helper {
            token: share.token,
            command: HelperCommand::Preview { enabled: wanted },
        })
    }

    /// Attach or update a bundled preview frame with its initial visibility.
    pub fn attach_preview_visible(&mut self, frame: Document, visible: bool) -> Vec<Effect<K>> {
        if !self.bundled_frame(frame) {
            return Vec::new();
        }
        let Some(share) = self.share.as_mut().filter(|s| s.doc.epoch == frame.epoch) else {
            return Vec::new();
        };
        if let Some(existing) = share.previews.iter_mut().find(|p| p.doc == frame) {
            existing.visible = visible;
        } else {
            if share.previews.len() == MAX_PREVIEWS {
                share.previews.remove(0);
            }
            share.previews.push(PreviewFrame { doc: frame, visible });
        }
        let cached = visible.then(|| share.jpeg.clone()).flatten();
        self.preview_effects(frame, cached)
    }

    /// A bundled preview frame reported a visibility change (minimized,
    /// switched away from the voice stage, or shown again).
    pub fn set_preview_visible(&mut self, frame: Document, visible: bool) -> Vec<Effect<K>> {
        if !self.bundled_frame(frame) {
            return Vec::new();
        }
        let Some(share) = self.share.as_mut().filter(|s| s.doc.epoch == frame.epoch) else {
            return Vec::new();
        };
        let became_visible = if let Some(existing) = share.previews.iter_mut().find(|p| p.doc == frame) {
            let was = existing.visible;
            existing.visible = visible;
            visible && !was
        } else if visible {
            if share.previews.len() == MAX_PREVIEWS {
                share.previews.remove(0);
            }
            share.previews.push(PreviewFrame { doc: frame, visible: true });
            true
        } else {
            false
        };
        let cached = became_visible.then(|| share.jpeg.clone()).flatten();
        self.preview_effects(frame, cached)
    }

    /// The preview command the frames now want, then `cached` (the latest
    /// picture) for `frame`.
    fn preview_effects(&mut self, frame: Document, cached: Option<String>) -> Vec<Effect<K>> {
        let mut effects = Vec::new();
        if let Some(cmd) = self.sync_preview_wanted() {
            effects.push(cmd);
        }
        if let Some(jpeg) = cached {
            effects.push(Effect::Frame {
                doc: frame,
                message: json!({"op": "picture", "jpeg": jpeg}),
            });
        }
        effects
    }

    /// Take a video handle once. `None` means the Windows system picker.
    fn take_handle(
        &mut self,
        doc: Document,
        handle: Option<&str>,
    ) -> Result<SourcePlan<K>, &'static str> {
        let Some(handle) = handle else {
            return Ok(SourcePlan::SystemPicker);
        };
        match self.handles.remove(handle) {
            Some(chosen) if chosen.doc == doc && chosen.purpose == PickerPurpose::Video => {
                Ok(SourcePlan::Chosen(chosen.source))
            }
            _ => Err("Source selection expired"),
        }
    }

    /// Take an audio-only handle once, returning its proven process ID and
    /// cleaned display title.
    fn take_audio_handle(
        &mut self,
        doc: Document,
        handle: &str,
    ) -> Result<(u32, String), &'static str> {
        match self.handles.remove(handle) {
            Some(chosen)
                if chosen.doc == doc
                    && chosen.purpose == PickerPurpose::Audio
                    && chosen.source.kind != SourceKind::Screen =>
            {
                let pid = chosen
                    .source
                    .pid
                    .filter(|&p| p != 0)
                    .ok_or(APP_AUDIO_UNAVAILABLE)?;
                Ok((pid, clean_title(&chosen.source.title)))
            }
            _ => Err("Source selection expired"),
        }
    }

    /// Route one message from a bundled frame document (`page` is its
    /// classified URL). `Enumerate` asks the shell to list sources on a
    /// worker and hand them to [`Bridge::list_sources`].
    pub fn frame_message(
        &mut self,
        frame: Document,
        page: FramePage,
        message: &Value,
        now_ms: u64,
    ) -> FrameStep<K> {
        let op = message.get("op").and_then(Value::as_str).unwrap_or("");
        let post = |message: Value| FrameStep::Effects(vec![Effect::Frame { doc: frame, message }]);
        match (page, op) {
            (FramePage::Picker, "hello") => {
                if self.attach_picker_frame(frame) {
                    // The host page hides its own Windows picker fallback
                    // only once the frame is there to offer it. Carry the
                    // authoritative picker purpose here so the frame never
                    // relies on the untrusted host URL fragment.
                    let purpose = self
                        .picker_purpose(frame)
                        .unwrap_or(PickerPurpose::Video)
                        .as_str();
                    let mut effects = vec![Effect::Frame {
                        doc: frame,
                        message: json!({"op": "bound", "purpose": purpose}),
                    }];
                    effects.extend(self.frame_action(frame, PickerAction::Ready));
                    FrameStep::Effects(effects)
                } else {
                    post(json!({"op": "closed"}))
                }
            }
            (FramePage::Picker, "list") if self.picker_frame(frame) => FrameStep::Enumerate,
            (FramePage::Picker, "list") => post(json!({"op": "closed"})),
            (FramePage::Picker, "state") => {
                let selected = message.get("selected").and_then(Value::as_str);
                let visible = message.get("visible").and_then(Value::as_bool) == Some(true);
                self.frame_state(frame, selected, visible, now_ms);
                FrameStep::Effects(Vec::new())
            }
            (FramePage::Picker, "system") => {
                if self.picker_purpose(frame) == Some(PickerPurpose::Audio) {
                    FrameStep::Effects(Vec::new())
                } else {
                    FrameStep::Effects(self.frame_action(frame, PickerAction::System))
                }
            }
            (FramePage::Picker, "confirm") => {
                let Some(expected) = self.picker_purpose(frame) else {
                    return FrameStep::Effects(Vec::new());
                };
                let selected = message.get("selected").and_then(Value::as_str);
                let purpose = message.get("purpose").and_then(Value::as_str);
                let purpose_ok = match expected {
                    PickerPurpose::Audio => purpose == Some("audio"),
                    PickerPurpose::Video => purpose.is_none() || purpose == Some("video"),
                };
                if purpose_ok {
                    FrameStep::Effects(self.frame_confirm(frame, selected, now_ms))
                } else {
                    post(json!({"op": "unconfirmed"}))
                }
            }
            (FramePage::Picker, "cancel") => {
                FrameStep::Effects(self.frame_action(frame, PickerAction::Cancel))
            }
            (FramePage::Preview, "hello") => {
                let visible = message.get("visible").and_then(Value::as_bool).unwrap_or(true);
                FrameStep::Effects(self.attach_preview_visible(frame, visible))
            }
            (FramePage::Preview, "visible") => {
                let visible = message.get("visible").and_then(Value::as_bool) == Some(true);
                FrameStep::Effects(self.set_preview_visible(frame, visible))
            }
            _ => FrameStep::Effects(Vec::new()),
        }
    }

    // ---- Start and stop ----

    /// `startNativeShare(...)` (v1, with a `startId`). On success the shell
    /// launches the helper for the plan and keeps call `reply` open until
    /// the publication commits.
    pub fn start(
        &mut self,
        doc: Document,
        payload: &Value,
        reply: u64,
    ) -> Result<StartPlan<K>, &'static str> {
        if !self.current(doc) {
            return Err("Document retired");
        }
        if doc.class != DocumentClass::Host || doc.frame != 0 {
            return Err("Inactive server");
        }
        let caps = self.caps.clone().ok_or("Native capture is unavailable")?;
        let request = StartRequest::deserialize(payload).map_err(|_| "Invalid native share options")?;
        if !token_text(&request.start_id, 128) {
            return Err("Invalid native share options");
        }
        if self.share.is_some() {
            return Err("Native capture is already running");
        }
        if request.channel <= 0 {
            return Err("Invalid capture settings");
        }
        // Two distinct lanes, reserved for the whole share, audio Off too.
        if request.track == request.audio_track {
            return Err("Choose separate video and audio tracks");
        }
        if !token_text(&request.pin, 512) || !token_text(&request.session, 512) {
            return Err("Invalid native login");
        }
        let requested_audio = AudioMode::parse(&request.audio_mode).ok_or("Invalid audio mode")?;
        let settings = settings(
            &caps,
            request.resolution,
            &request.codec,
            request.fps,
            request.kbps,
            &request.mode,
            &request.color,
            request.cursor,
            request.maintain_fps,
        )?;
        let source = self.take_handle(doc, request.source_handle.as_deref())?;
        let (audio, notice) = resolve_audio(
            requested_audio,
            match &source {
                SourcePlan::Chosen(s) => Some(s),
                SourcePlan::SystemPicker => None,
            },
        );
        let title = match &source {
            SourcePlan::Chosen(s) => s.title.clone(),
            SourcePlan::SystemPicker => FALLBACK_TITLE.to_owned(),
        };
        let target = AudioTarget::new(&source);
        self.next_token += 1;
        let token = self.next_token;
        let share_id = nonce();
        self.share = Some(Share {
            token,
            start_id: request.start_id,
            share_id: share_id.clone(),
            doc,
            reply: Some(reply),
            channel: request.channel,
            video_track: request.track,
            pin: request.pin.clone(),
            session: request.session.clone(),
            settings: settings.clone(),
            audio,
            follow_app_audio: matches!(audio, AudioPlan::App(_)),
            custom_audio: None,
            failed_follow_audio_pid: None,
            notice,
            target,
            source_revision: 0,
            audio_settled: audio == AudioPlan::Off,
            title,
            publication: None,
            writing: false,
            picture: false,
            host_streaming: true,
            ready_sent: false,
            jpeg: None,
            metrics: None,
            update: None,
            previews: Vec::new(),
            preview_enabled: false,
        });
        Ok(StartPlan {
            token,
            share_id,
            channel: request.channel,
            video_track: request.track,
            audio_track: request.audio_track,
            pin: request.pin,
            session: request.session,
            source,
            settings,
            audio,
        })
    }

    fn share_mut(&mut self, token: u64) -> Option<&mut Share<K>> {
        self.share.as_mut().filter(|s| s.token == token)
    }

    /// End a share and settle everything still open for it.
    fn end(&mut self, state: &str, message: Option<&str>, kill: bool) -> Vec<Effect<K>> {
        let Some(share) = self.share.take() else {
            return Vec::new();
        };
        // Its host writes end with the fence; the helper ends at once.
        let mut effects = self.close_writes(share.token, share.fence());
        if kill {
            effects.push(Effect::Kill { token: share.token });
        }
        if share.doc.epoch != self.epoch {
            return effects;
        }
        if let Some(reply) = share.update.as_ref().and_then(|u| u.reply) {
            effects.push(Effect::Reply {
                id: reply,
                ok: true,
                value: json!({"state": "cancelled"}),
            });
        }
        match share.reply {
            // Never committed: the start call fails (or reports cancelled).
            Some(reply) if state == "cancelled" => {
                effects.push(Effect::Reply {
                    id: reply,
                    ok: true,
                    value: json!({"shareId": share.share_id}),
                });
                effects.push(Effect::Event(Value::Object(share.event("cancelled"))));
            }
            Some(reply) => effects.push(Effect::Reply {
                id: reply,
                ok: false,
                value: json!(message.unwrap_or("Native capture stopped")),
            }),
            None => {
                let mut detail = share.event(state);
                if let Some(message) = message {
                    detail.insert("message".into(), json!(message));
                }
                effects.push(Effect::Event(Value::Object(detail)));
            }
        }
        effects
    }

    /// `stopNativeShare({startId})`: invalidates the named pending or live
    /// transaction synchronously (helper, prepared captures, audio lane and
    /// outstanding updates), so no later result can commit it. A stale
    /// start ID never stops a later share.
    pub fn stop(&mut self, doc: Document, payload: &Value) -> Vec<Effect<K>> {
        let start_id = payload.get("startId").and_then(Value::as_str);
        let matches = self
            .share
            .as_ref()
            .is_some_and(|s| Some(s.start_id.as_str()) == start_id && s.doc == doc);
        if !self.current(doc) || !matches {
            return Vec::new();
        }
        self.end("ended", None, true)
    }

    /// The shell read the host's presence for share `token` (`streaming`:
    /// it advertises streaming v1). Returns whether the share still waits
    /// for its helper; if not (stopped or retired meanwhile), the shell
    /// drops the plan without launching anything.
    pub fn host_probed(&mut self, token: u64, streaming: bool) -> bool {
        match self.share_mut(token) {
            Some(share) if !share.committed() && share.publication.is_none() => {
                share.host_streaming = streaming;
                true
            }
            _ => false,
        }
    }

    /// The shell could not launch the helper for `token`.
    pub fn launch_failed(&mut self, token: u64, message: &str) -> Vec<Effect<K>> {
        if self.share_mut(token).is_none() {
            return Vec::new();
        }
        self.end("error", Some(message), false)
    }

    /// The helper named the system picker's choice (an opaque source: no
    /// process, so app audio stays unavailable).
    pub fn helper_source(&mut self, token: u64, title: &str) {
        if let Some(share) = self.share_mut(token)
            && !share.committed()
        {
            share.title = clean_title(title);
        }
    }

    /// The Windows system picker was dismissed before anything was shared.
    pub fn helper_cancelled(&mut self, token: u64) -> Vec<Effect<K>> {
        match self.share_mut(token) {
            Some(share) if !share.committed() => self.end("cancelled", None, true),
            _ => Vec::new(),
        }
    }

    /// The helper's video publication exists: write its title and target
    /// to the host (still uncommitted; a stop before the write returns wins).
    pub fn helper_published(&mut self, token: u64, track: u8, generation: u64) -> Vec<Effect<K>> {
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        if share.publication.is_some() || share.committed() || track != share.video_track {
            return self.end("error", Some("Native capture published the wrong track"), true);
        }
        share.publication = Some((track, generation));
        share.writing = true;
        if !share.host_streaming {
            // Nothing to write on a stock host: commit at once.
            return self.written(token, None, WriteOutcome::Unsupported);
        }
        let write = PublicationWrite {
            token,
            update: None,
            channel: share.channel,
            track,
            generation,
            title: share.title.clone(),
            requested_kbps: share.settings.kbps,
            pin: share.pin.clone(),
            session: share.session.clone(),
            end: false,
        };
        self.send(write)
    }

    /// The first usable picture reached the encoder.
    pub fn helper_picture(&mut self, token: u64) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        share.picture = true;
        share.maybe_ready(epoch)
    }

    /// The helper bound the share's audio on its lane (`ok`) or could not
    /// (the process has no audio session, the lane was refused): ready
    /// then reports Off with a notice instead of the requested audio.
    pub fn helper_audio(&mut self, token: u64, ok: bool) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        if share.audio_settled {
            // A later failure is audio that ended on its own.
            return if ok { Vec::new() } else { self.audio_lost(token) };
        }
        share.audio_settled = true;
        if !ok {
            share.notice = Some(audio_unavailable_notice(share.audio));
            share.audio = AudioPlan::Off;
        }
        share.maybe_ready(epoch)
    }

    /// A standalone local preview picture (base64 JPEG), emitted at smooth
    /// frame rates independently of the 1 Hz metrics event. Goes only to the
    /// owning document's bundled preview frames, never to the host page.
    pub fn helper_preview(&mut self, token: u64, jpeg: String) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        let Some(cleaned) = clean_jpeg(Some(jpeg)).filter(|j| j.starts_with("/9j/")) else {
            return Vec::new();
        };
        share.jpeg = Some(cleaned);
        let mut effects = Vec::new();
        if let Some(jpeg) = &share.jpeg
            && share.doc.epoch == epoch
        {
            for preview in &share.previews {
                if preview.visible {
                    effects.push(Effect::Frame {
                        doc: preview.doc,
                        message: json!({"op": "picture", "jpeg": jpeg}),
                    });
                }
            }
        }
        effects
    }

    /// Sampled encoder measurements (and optionally a local preview, which
    /// goes only to the owning document's bundled preview frames).
    pub fn helper_metrics(
        &mut self,
        token: u64,
        metrics: Metrics,
        jpeg: Option<String>,
    ) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        share.metrics = Some(metrics);
        let mut effects = Vec::new();
        if jpeg.is_some() {
            share.jpeg = clean_jpeg(jpeg).filter(|j| j.starts_with("/9j/"));
            if let Some(jpeg) = &share.jpeg
                && share.doc.epoch == epoch
            {
                for preview in &share.previews {
                    if preview.visible {
                        effects.push(Effect::Frame {
                            doc: preview.doc,
                            message: json!({"op": "picture", "jpeg": jpeg}),
                        });
                    }
                }
            }
        }
        if share.ready_sent {
            effects.push(Effect::Event(share.picture_event("metrics")));
        }
        effects
    }

    /// The share's audio ended on its own: report Off with a notice. A
    /// change that already landed owns the binding that ended: it resolves
    /// from the binding as it is when the host answers, never from the
    /// earlier landing.
    pub fn audio_lost(&mut self, token: u64) -> Vec<Effect<K>> {
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        if let Some(update) = share.update.as_mut().filter(|u| u.landed.is_some()) {
            update.landed = Some(false);
        }
        if share.audio == AudioPlan::Off {
            return Vec::new();
        }
        share.notice = Some(audio_unavailable_notice(share.audio));
        share.audio = AudioPlan::Off;
        share.custom_audio = None;
        if share.ready_sent {
            return vec![Effect::Event(share.picture_event("metrics"))];
        }
        Vec::new()
    }

    /// The helper exited.
    pub fn helper_exit(&mut self, token: u64, success: bool) -> Vec<Effect<K>> {
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        let committed = share.committed();
        if success && committed {
            self.end("ended", None, false)
        } else if committed {
            let mut effects = self.end(
                "error",
                Some("Native capture stopped. Check GPU support and the relay connection."),
                false,
            );
            // Only unexpected helper exits offer a fresh browser picker.
            // A host refusal must never turn into a capture-path retry.
            for effect in &mut effects {
                if let Effect::Event(detail) = effect {
                    detail["retryWithBrowser"] = json!(true);
                }
            }
            effects
        } else {
            self.end("error", Some("Couldn’t start screen capture. Try again."), false)
        }
    }

    /// A host write of share `token` returned (or timed out): the share's
    /// next write goes out, an ended share is released after its fence, and
    /// the outcome is applied. Identity is checked again here: a share that
    /// was stopped, replaced or retired meanwhile ignores it.
    pub fn write_done(
        &mut self,
        token: u64,
        update: Option<u64>,
        outcome: WriteOutcome,
    ) -> Vec<Effect<K>> {
        let mut effects = Vec::new();
        let mut fence = false;
        if let Some(queue) = self.writes.get_mut(&token) {
            fence = queue.in_flight.take().is_some_and(|w| w.end);
            if let Some(next) = queue.queued.pop_front() {
                queue.in_flight = Some(next.clone());
                effects.push(Effect::Write(next));
            }
            effects.extend(self.release_if_idle(token));
        }
        if !fence {
            effects.extend(self.written(token, update, outcome));
        }
        effects
    }

    /// Apply a write's outcome to the share it belongs to.
    fn written(&mut self, token: u64, update: Option<u64>, outcome: WriteOutcome) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        if let Some(seq) = update {
            return self.update_written(token, seq, outcome);
        }
        if !share.writing || share.committed() {
            return Vec::new();
        }
        share.writing = false;
        if let WriteOutcome::Refused(code) = outcome {
            let message = format!("The server refused the share ({code}).");
            return self.end("error", Some(&message), true);
        }
        // Commit: resolve the start, then deliver ready once a picture
        // exists and the audio binding settled.
        let reply = share.reply.take().expect("uncommitted share");
        let mut effects = Vec::new();
        if share.doc.epoch == epoch {
            effects.push(Effect::Reply {
                id: reply,
                ok: true,
                value: json!({"shareId": share.share_id}),
            });
        }
        effects.extend(share.maybe_ready(epoch));
        effects
    }

    // ---- Updates ----

    #[cfg(test)]
    fn update(&mut self, doc: Document, payload: &Value, reply: u64) -> Result<UpdatePlan<K>, &'static str> {
        self.update_checked(doc, payload, reply, |_| true)
    }

    /// `updateNativeShare(...)`: one change per share at a time. Identity
    /// (pin, session, member, room, tracks, generation) comes from the
    /// committed share; the codec and HDR are fixed for its publication.
    pub fn update_checked(
        &mut self,
        doc: Document,
        payload: &Value,
        reply: u64,
        window_is_current: impl FnOnce(&K) -> bool,
    ) -> Result<UpdatePlan<K>, &'static str> {
        if !self.current(doc) {
            return Err("Document retired");
        }
        if doc.class != DocumentClass::Host || doc.frame != 0 {
            return Err("Inactive server");
        }
        let request = UpdateRequest::deserialize(payload).map_err(|_| "Invalid update")?;
        let caps = self.caps.clone().ok_or("Native capture is unavailable")?;
        if !token_text(&request.request_id, 128) {
            return Err("Invalid update");
        }
        let change = match request.change.as_str() {
            "source" => Change::Source,
            "quality" => Change::Quality,
            "audio" => Change::Audio,
            _ => return Err("Invalid update"),
        };
        let share = self
            .share
            .as_ref()
            .filter(|s| s.share_id == request.share_id && s.doc == doc && s.committed())
            .ok_or("Invalid update")?;
        if let Some(update) = &share.update {
            return Err(if update.reply.is_none() {
                "Switching to the game… try again"
            } else {
                "Another change is still in progress"
            });
        }
        let requested_audio = AudioMode::parse(&request.audio_mode).ok_or("Invalid audio mode")?;
        if request.source_revision.is_some_and(|revision| revision != share.source_revision) {
            return Err("The shared source changed");
        }
        // Automatic follow and this admission are serialized. Check HWND
        // ownership again before resuming the kept picture's app audio.
        if change == Change::Audio && requested_audio == AudioMode::App
            && request.audio_source_handle.is_none()
            && let Some((key, _)) = &share.target.window
            && !window_is_current(key)
        {
            return Err("The shared window is no longer available");
        }
        let next = settings(
            &caps,
            request.resolution,
            // Auto resolves only on start. A live H.264 publication can
            // coexist with HEVC first in the helper's preference list.
            if request.codec == "auto" { &share.settings.codec } else { &request.codec },
            request.fps,
            request.kbps,
            &request.mode,
            &request.color,
            request.cursor,
            request.maintain_fps,
        )
        .map_err(|e| {
            if e == "Invalid capture settings" { e } else { "Start a new publication" }
        })?;
        if next.codec != share.settings.codec || next.hdr != share.settings.hdr {
            return Err("Start a new publication");
        }
        let share_title = share.title.clone();
        if request.audio_source_handle.is_some()
            && (requested_audio != AudioMode::App || change == Change::Quality)
        {
            return Err("Invalid update");
        }
        if let Some(handle) = request.audio_source_handle.as_deref() {
            let valid = self.handles.get(handle).is_some_and(|chosen| {
                chosen.doc == doc
                    && chosen.purpose == PickerPurpose::Audio
                    && chosen.source.kind != SourceKind::Screen
                    && chosen.source.pid.is_some_and(|p| p != 0)
            });
            if !valid {
                return Err("Source selection expired");
            }
        }
        let source = match change {
            Change::Source => Some(self.take_handle(doc, request.source_handle.as_deref())?),
            _ => None,
        };
        let audio_override = match request.audio_source_handle.as_deref() {
            Some(handle) => Some(self.take_audio_handle(doc, handle)?),
            None => None,
        };
        let share = self.share.as_mut().expect("checked share");
        // The audio choice applies to the source the change ends on: a new
        // source proves its own process (or has none); a kept source keeps
        // the process proven when it was chosen, whatever the audio was
        // meanwhile (App → Off → App). An explicit audioSourceHandle pins
        // app audio to a separate chosen app without touching video.
        let (audio, notice, follow_app_audio, custom_audio) = if let Some((pid, audio_title)) =
            audio_override
        {
            (AudioPlan::App(pid), None, false, Some(audio_title))
        } else {
            match &source {
                Some(SourcePlan::Chosen(s)) => {
                    let (audio, notice) = resolve_audio(requested_audio, Some(s));
                    (audio, notice, matches!(audio, AudioPlan::App(_)), None)
                }
                Some(SourcePlan::SystemPicker) => {
                    let (audio, notice) = resolve_audio::<K>(requested_audio, None);
                    (audio, notice, matches!(audio, AudioPlan::App(_)), None)
                }
                // Quality has no audio control. A stale page may send "off" after
                // a launcher handoff, or an old "system" choice after audio loss.
                // Also preserve any pinned custom audio source untouched.
                None if change == Change::Quality => (
                    share.audio,
                    share.notice,
                    share.follow_app_audio,
                    share.custom_audio.clone(),
                ),
                None => {
                    let (audio, notice) = match (requested_audio, &share.target.window) {
                        (AudioMode::App, Some((_, pid))) => (AudioPlan::App(*pid), None),
                        (mode, _) => resolve_audio::<K>(mode, None),
                    };
                    (audio, notice, matches!(audio, AudioPlan::App(_)), None)
                }
            }
        };
        let target = source.as_ref().map(AudioTarget::new);
        let title = match &source {
            Some(SourcePlan::Chosen(s)) => s.title.clone(),
            Some(SourcePlan::SystemPicker) => FALLBACK_TITLE.to_owned(),
            None => share_title,
        };
        self.next_seq += 1;
        let seq = self.next_seq;
        share.update = Some(PendingUpdate {
            seq,
            request_id: request.request_id,
            reply: Some(reply),
            committed: false,
            written: false,
            landed: None,
            title,
            settings: next.clone(),
            audio,
            follow_app_audio,
            custom_audio,
            notice,
            target,
        });
        let token = share.token;
        let plan = UpdatePlan {
            token,
            seq,
            change,
            source,
            settings: next,
            audio,
        };
        Ok(plan)
    }

    /// Initiate a background automatic source switch (for example following a
    /// game launched from a separate client such as League of Legends). Keeps
    /// the current video settings and audio mode (switching per-app audio to
    /// the new window's PID), never collides with an in-flight update, and
    /// requires no user gesture or IPC reply.
    pub fn auto_switch_source(
        &mut self,
        token: u64,
        mut source: NativeSource<K>,
    ) -> Option<UpdatePlan<K>> {
        let share = self.share.as_ref().filter(|s| {
            s.token == token && s.committed() && s.update.is_none()
        })?;
        source.title = clean_title(&source.title);
        source.jpeg = None;
        let settings = share.settings.clone();
        let (audio, notice, custom_audio) = if let (AudioPlan::App(pinned_pid), Some(audio_title)) =
            (share.audio, share.custom_audio.as_ref())
        {
            // Preserve a user-pinned custom audio source across automatic
            // game-follow video switches.
            (AudioPlan::App(pinned_pid), None, Some(audio_title.clone()))
        } else {
            let requested_audio = if share.follow_app_audio {
                AudioMode::App
            } else {
                share.audio.mode()
            };
            let (audio, notice) = resolve_audio(requested_audio, Some(&source));
            let (audio, notice) = match audio {
                AudioPlan::App(pid) if share.failed_follow_audio_pid == Some(pid) => {
                    (AudioPlan::Off, Some(UpdateFailure::Audio.message()))
                }
                _ => (audio, notice),
            };
            (audio, notice, None)
        };
        let source_plan = SourcePlan::Chosen(source.clone());
        let target = Some(AudioTarget::new(&source_plan));
        let title = source.title;
        self.next_seq += 1;
        let seq = self.next_seq;
        let share = self.share.as_mut().expect("checked share");
        share.failed_follow_audio_pid = None;
        share.update = Some(PendingUpdate {
            seq,
            request_id: String::new(),
            reply: None,
            committed: false,
            written: false,
            landed: None,
            title,
            settings: settings.clone(),
            audio,
            follow_app_audio: share.follow_app_audio,
            custom_audio,
            notice,
            target,
        });
        Some(UpdatePlan {
            token,
            seq,
            change: Change::Source,
            source: Some(source_plan),
            settings,
            audio,
        })
    }

    fn pending(&mut self, token: u64, seq: u64) -> Option<&mut PendingUpdate<K>> {
        self.share_mut(token)?
            .update
            .as_mut()
            .filter(|u| u.seq == seq)
    }

    /// The helper prepared update `seq` (video and audio) while the
    /// original stayed live (a system-picker source also names its title
    /// here). Recheck identity, then switch: from here a cancellation no
    /// longer wins. The title and target go to the host only once the
    /// helper reports the switch landed ([`Bridge::update_landed`]), and the
    /// update is ready when the host accepted them.
    pub fn update_prepared(&mut self, token: u64, seq: u64, title: Option<&str>) -> Vec<Effect<K>> {
        let Some(update) = self.pending(token, seq) else {
            // Stopped, cancelled or superseded: discard the preparation.
            return vec![Effect::Helper {
                token,
                command: HelperCommand::Abort { seq },
            }];
        };
        if update.committed {
            return Vec::new();
        }
        update.committed = true;
        if let Some(title) = title {
            update.title = clean_title(title);
        }
        vec![Effect::Helper {
            token,
            command: HelperCommand::Commit { seq },
        }]
    }

    /// The helper could not prepare update `seq`; the old stream goes on.
    pub fn update_failed(&mut self, token: u64, seq: u64, message: &str) -> Vec<Effect<K>> {
        self.update_ended(token, seq, false, json!(message))
    }

    /// The helper's preparation of update `seq` was cancelled by the user
    /// (the system picker dismissed): the call returns cancelled.
    pub fn update_cancelled(&mut self, token: u64, seq: u64) -> Vec<Effect<K>> {
        self.update_ended(token, seq, true, json!({"state": "cancelled"}))
    }

    /// Update `seq` ended before its commit: its call gets `ok` and `value`.
    fn update_ended(&mut self, token: u64, seq: u64, ok: bool, value: Value) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        let Some(update) = share.update.take_if(|u| u.seq == seq && !u.committed) else {
            return Vec::new();
        };
        if share.doc.epoch != epoch {
            return Vec::new();
        }
        match update.reply {
            Some(reply) => vec![Effect::Reply { id: reply, ok, value }],
            None => Vec::new(),
        }
    }

    fn update_written(&mut self, token: u64, seq: u64, outcome: WriteOutcome) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        let Some(update) = share
            .update
            .take_if(|u| u.seq == seq && u.landed.is_some() && !u.written)
        else {
            return Vec::new();
        };
        if let WriteOutcome::Refused(code) = outcome {
            // The switch is done but the host no longer accepts this
            // publication as ours: end it rather than show a wrong title.
            let message = format!("The server refused the share ({code}).");
            let mut effects = Vec::new();
            if share.doc.epoch == epoch
                && let Some(reply) = update.reply
            {
                effects.push(Effect::Reply {
                    id: reply,
                    ok: false,
                    value: json!(message.clone()),
                });
            }
            effects.extend(self.end("error", Some(&message), true));
            return effects;
        }
        share.update = Some(PendingUpdate { written: true, ..update });
        self.update_settled(token)
    }

    /// The helper switched update `seq`: the host has the new video format
    /// and the replacement audio is bound (`audio_ok` is false when it could
    /// not be: an explicit downgrade to Off). Only now do the title and
    /// target go to the host, so viewers never see the new title with the
    /// old picture.
    pub fn update_landed(&mut self, token: u64, seq: u64, audio_ok: bool) -> Vec<Effect<K>> {
        let Some(update) = self.pending(token, seq).filter(|u| u.committed && u.landed.is_none()) else {
            return Vec::new();
        };
        update.landed = Some(audio_ok);
        let (title, kbps) = (update.title.clone(), update.settings.kbps);
        let share = self.share_mut(token).expect("pending update");
        let (track, generation) = share.publication.expect("committed share");
        if !share.host_streaming {
            return self.update_written(token, seq, WriteOutcome::Unsupported);
        }
        let write = PublicationWrite {
            token,
            update: Some(seq),
            channel: share.channel,
            track,
            generation,
            title,
            requested_kbps: kbps,
            pin: share.pin.clone(),
            session: share.session.clone(),
            end: false,
        };
        self.send(write)
    }

    /// Commit the share's pending update once it is written and landed.
    fn update_settled(&mut self, token: u64) -> Vec<Effect<K>> {
        let epoch = self.epoch;
        let Some(share) = self.share_mut(token) else {
            return Vec::new();
        };
        let Some(update) = share.update.take_if(|u| u.written && u.landed.is_some()) else {
            return Vec::new();
        };
        share.title = update.title;
        share.settings = update.settings;
        share.audio = update.audio;
        share.follow_app_audio = update.follow_app_audio;
        share.custom_audio = update.custom_audio;
        share.failed_follow_audio_pid = None;
        share.notice = update.notice;
        if let Some(target) = update.target {
            share.target = target;
            share.source_revision = update.seq;
        }
        if update.landed == Some(false) && share.audio != AudioPlan::Off {
            // An explicit downgrade, never a silent success.
            share.notice = Some(audio_unavailable_notice(share.audio));
            share.audio = AudioPlan::Off;
            share.custom_audio = None;
        }
        if share.doc.epoch != epoch {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if let Some(reply) = update.reply {
            let mut value = Map::new();
            value.insert("state".into(), json!("ready"));
            value.insert("title".into(), json!(share.title));
            share.describe_audio(&mut value);
            effects.push(Effect::Reply {
                id: reply,
                ok: true,
                value: Value::Object(value),
            });
        }
        let mut event = share.picture_event("metrics");
        if update.reply.is_none() {
            event["sourceChanged"] = json!(true);
            event["appAudioAvailable"] = json!(share.target.window.is_some());
        }
        effects.push(Effect::Event(event));
        effects
    }

    /// `cancelShareUpdate({shareId, requestId})`: cancels only the named,
    /// uncommitted change. The update call then returns cancelled.
    pub fn cancel_update(&mut self, doc: Document, payload: &Value) -> Vec<Effect<K>> {
        if !self.current(doc) {
            return Vec::new();
        }
        let share_id = payload.get("shareId").and_then(Value::as_str);
        let request_id = payload.get("requestId").and_then(Value::as_str);
        let Some(share) = self
            .share
            .as_mut()
            .filter(|s| Some(s.share_id.as_str()) == share_id && s.doc == doc)
        else {
            return Vec::new();
        };
        let token = share.token;
        let Some(update) = share
            .update
            .take_if(|u| u.reply.is_some() && Some(u.request_id.as_str()) == request_id && !u.committed)
        else {
            return Vec::new();
        };
        let mut effects = vec![Effect::Helper {
            token,
            command: HelperCommand::Abort { seq: update.seq },
        }];
        if let Some(reply) = update.reply {
            effects.push(Effect::Reply {
                id: reply,
                ok: true,
                value: json!({"state": "cancelled"}),
            });
        }
        effects
    }
}

// ---- Capture helper protocol ----
//
// The shell starts `noise-probe share-native -` with two stdin lines (the
// login, then [`helper_config`]) and then sends [`helper_command`] lines;
// `stop` or end of input ends the share. The helper answers with one JSON
// object per stdout line ([`parse_helper_line`]). Raw helper diagnostics go
// to stderr and are never shown to a page.

fn audio_unavailable_notice(plan: AudioPlan) -> &'static str {
    match plan {
        AudioPlan::System => SYSTEM_AUDIO_UNAVAILABLE,
        AudioPlan::App(_) | AudioPlan::Off => UpdateFailure::Audio.message(),
    }
}

/// Why the helper could not prepare a change. Pages see fixed text only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateFailure {
    /// The live pipeline cannot apply this change to the running publication.
    Unsupported,
    /// The new source could not be captured.
    Source,
    /// The new audio could not be captured.
    Audio,
    /// The user dismissed the Windows system picker for a source change:
    /// the change ends as cancelled, not failed.
    Cancelled,
}

impl UpdateFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Source => "source",
            Self::Audio => "audio",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Unsupported => "Can’t apply this change while live. Stop sharing and go live again.",
            Self::Source => "Capture unavailable",
            Self::Audio => "Audio unavailable for this source",
            Self::Cancelled => "Cancelled",
        }
    }
}

/// One stdout line from the capture helper.
#[derive(Clone, Debug, PartialEq)]
pub enum HelperLine {
    /// The Windows system picker is open.
    Picking,
    /// The system picker's choice (title only: its process is unknown).
    Source { title: String },
    /// The system picker was dismissed.
    Cancelled,
    Published { track: u8, generation: u64 },
    /// The first usable picture reached the encoder.
    Ready,
    Metrics(Metrics, Option<String>),
    /// A standalone local self-preview picture (base64 JPEG).
    Preview(String),
    Prepared { seq: u64, title: Option<String> },
    /// Update `seq` switched: the video on the worker, then the audio
    /// binding (`audio`: the requested audio is live, Off counts).
    Committed { seq: u64, audio: bool },
    /// The share's first audio binding: bound, or it could not start.
    Audio { bound: bool },
    UpdateFailed { seq: u64, reason: UpdateFailure },
    /// The share's audio ended on its own (the process exited, the lane
    /// was refused, the device failed); the video goes on.
    AudioLost,
    /// The captured window closed while follow-grace is active.
    SourceClosed,
}

/// Read one helper line. Unknown or malformed lines are ignored.
pub fn parse_helper_line(line: &str) -> Option<HelperLine> {
    if line.len() > MAX_JPEG_CHARS + 4096 {
        return None;
    }
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    let seq = || value.get("seq").and_then(Value::as_u64);
    let text = |k: &str| value.get(k).and_then(Value::as_str).map(str::to_owned);
    Some(match value.get("event")?.as_str()? {
        "picking" => HelperLine::Picking,
        "source" => HelperLine::Source { title: text("title").unwrap_or_default() },
        "cancelled" => HelperLine::Cancelled,
        "published" => HelperLine::Published {
            track: u8::try_from(value.get("track")?.as_u64()?).ok()?,
            generation: value.get("generation")?.as_u64()?,
        },
        "ready" => HelperLine::Ready,
        "metrics" => HelperLine::Metrics(Metrics::from_json(&value), text("jpeg")),
        "preview" => HelperLine::Preview(text("jpeg")?),
        "prepared" => HelperLine::Prepared { seq: seq()?, title: text("title") },
        "committed" => HelperLine::Committed {
            seq: seq()?,
            audio: value.get("audio").and_then(Value::as_bool) == Some(true),
        },
        "audio" => HelperLine::Audio {
            bound: value.get("state").and_then(Value::as_str) == Some("bound"),
        },
        "audio-unavailable" => HelperLine::AudioLost,
        "source-closed" => HelperLine::SourceClosed,
        "update-failed" => HelperLine::UpdateFailed {
            seq: seq()?,
            reason: match value.get("reason").and_then(Value::as_str) {
                Some("source") => UpdateFailure::Source,
                Some("audio") => UpdateFailure::Audio,
                Some("cancelled") => UpdateFailure::Cancelled,
                _ => UpdateFailure::Unsupported,
            },
        },
        _ => return None,
    })
}

fn settings_json(settings: &Settings, audio: AudioPlan, noise_pid: u32) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("resolution".into(), json!(settings.resolution));
    out.insert("codec".into(), json!(settings.codec));
    out.insert("fps".into(), json!(settings.fps));
    out.insert("kbps".into(), json!(settings.kbps));
    out.insert("manual".into(), json!(settings.manual));
    out.insert("hdr".into(), json!(settings.hdr));
    out.insert("cursor".into(), json!(settings.cursor));
    out.insert("maintainFps".into(), json!(settings.maintain_fps));
    out.insert(
        "audio".into(),
        match audio {
            AudioPlan::Off => json!({"mode": "off"}),
            AudioPlan::App(pid) => json!({"mode": "app", "pid": pid}),
            // Loopback leaves out Noise's own process tree (voice playback).
            AudioPlan::System => json!({"mode": "system", "exclude": noise_pid}),
        },
    );
    out
}

fn source_json<K>(source: &SourcePlan<K>, key: &impl Fn(&K) -> Value) -> Value {
    match source {
        SourcePlan::SystemPicker => json!("picker"),
        SourcePlan::Chosen(s) => key(&s.key),
    }
}

/// The helper's second stdin line for a new share. `key` serialises the
/// platform identity; `noise_pid` is this app's process; `audio_lane`: the
/// host advertises streaming v1, so the video join reserves the audio lane
/// with its root (`audio_track`, even while audio is Off). A stock host
/// refuses that field, so the helper sends it only then.
pub fn helper_config<K>(
    plan: &StartPlan<K>,
    key: impl Fn(&K) -> Value,
    noise_pid: u32,
    audio_lane: bool,
) -> Value {
    let mut out = settings_json(&plan.settings, plan.audio, noise_pid);
    out.insert("channel".into(), json!(plan.channel));
    out.insert("track".into(), json!(plan.video_track));
    out.insert("audioTrack".into(), json!(plan.audio_track));
    out.insert("audioLane".into(), json!(audio_lane));
    out.insert("source".into(), source_json(&plan.source, &key));
    Value::Object(out)
}

/// A stdin command line for the helper.
pub fn helper_command<K>(command: &HelperCommand<K>, key: impl Fn(&K) -> Value, noise_pid: u32) -> Value {
    match command {
        HelperCommand::Prepare(plan) => {
            let mut out = settings_json(&plan.settings, plan.audio, noise_pid);
            out.insert("op".into(), json!("prepare"));
            out.insert("seq".into(), json!(plan.seq));
            out.insert("change".into(), json!(plan.change.as_str()));
            out.insert(
                "source".into(),
                plan.source.as_ref().map_or(Value::Null, |s| source_json(s, &key)),
            );
            Value::Object(out)
        }
        HelperCommand::Commit { seq } => json!({"op": "commit", "seq": seq}),
        HelperCommand::Abort { seq } => json!({"op": "abort", "seq": seq}),
        HelperCommand::Preview { enabled } => json!({"op": "preview", "enabled": enabled}),
        HelperCommand::FollowGrace { enabled } => json!({"op": "follow-grace", "enabled": enabled}),
    }
}

impl<K: Clone + Eq + Hash> Bridge<K> {
    /// Route one helper line for share `token`.
    pub fn helper_line(&mut self, token: u64, line: HelperLine) -> Vec<Effect<K>> {
        match line {
            HelperLine::Picking => Vec::new(),
            HelperLine::Source { title } => {
                self.helper_source(token, &title);
                Vec::new()
            }
            HelperLine::Cancelled => self.helper_cancelled(token),
            HelperLine::Published { track, generation } => self.helper_published(token, track, generation),
            HelperLine::Ready => self.helper_picture(token),
            HelperLine::Metrics(metrics, jpeg) => self.helper_metrics(token, metrics, jpeg),
            HelperLine::Preview(jpeg) => self.helper_preview(token, jpeg),
            HelperLine::Prepared { seq, title } => self.update_prepared(token, seq, title.as_deref()),
            HelperLine::Committed { seq, audio } => self.update_landed(token, seq, audio),
            HelperLine::Audio { bound } => self.helper_audio(token, bound),
            HelperLine::UpdateFailed { seq, reason: UpdateFailure::Cancelled } => self.update_cancelled(token, seq),
            HelperLine::UpdateFailed { seq, reason } => {
                // A failed automatic switch is retried by the follower after
                // a fresh scan. Avoid repeatedly blocking the game picture
                // on an unavailable process-loopback stream.
                if reason == UpdateFailure::Audio
                    && let Some(share) = self.share_mut(token)
                    && let Some(update) = share.update.as_ref()
                    && update.seq == seq && !update.committed && update.reply.is_none()
                    && let AudioPlan::App(pid) = update.audio
                {
                    share.failed_follow_audio_pid = Some(pid);
                }
                self.update_failed(token, seq, reason.message())
            }
            HelperLine::AudioLost => self.audio_lost(token),
            HelperLine::SourceClosed => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::review_fixes::{events, host, line};

    type B = Bridge<u32>;

    fn caps() -> Caps {
        Caps::from_json(&json!({"codecs": ["av1"], "encoder": "NVENC", "hdr": true})).unwrap()
    }

    /// A bridge with an encoder and bundled frames.
    fn bridge() -> B {
        let mut b = unframed();
        b.set_bundle(Some(BUNDLE));
        b
    }

    /// An encoder, but no bundled frames: system-picker shares only.
    fn unframed() -> B {
        let mut b = B::new();
        b.set_caps(Some(caps()));
        b
    }

    fn source(key: u32, kind: SourceKind, pid: Option<u32>) -> NativeSource<u32> {
        NativeSource {
            key,
            kind,
            title: format!("Source {key}"),
            width: 2560,
            height: 1440,
            fps: None,
            jpeg: Some("AAAA".into()),
            pid,
        }
    }

    fn start_payload(start_id: &str, handle: Option<&str>) -> Value {
        json!({"startId": start_id, "channel": 4, "track": 7, "audioTrack": 9, "pin": "p1n",
            "session": "s3ss", "sourceHandle": handle, "resolution": 1440, "codec": "auto",
            "fps": 60, "kbps": 15000, "mode": "auto", "color": "sdr", "cursor": false,
            "maintainFps": true, "audioMode": "app"})
    }

    fn update_payload(share_id: &str, request_id: &str, change: &str) -> Value {
        json!({"shareId": share_id, "requestId": request_id, "change": change,
            "sourceHandle": null, "resolution": 1440, "codec": "av1", "fps": 60, "kbps": 8000,
            "mode": "manual", "color": "sdr", "cursor": true, "maintainFps": false, "audioMode": "off"})
    }

    const BUNDLE: &str = "https://picker.noise.invalid";

    fn framed() -> B {
        bridge()
    }

    /// Open a picker, bind frame document `n` and list `found` into it.
    fn open_with_frame(b: &mut B, n: u64, found: Vec<NativeSource<u32>>) -> (String, Document) {
        let picker = b.open_picker(host(b)).unwrap();
        let frame = b.frame_document(n);
        assert!(b.attach_picker_frame(frame));
        b.list_sources(frame, found).unwrap();
        (picker, frame)
    }

    /// The user selects list ID `id` in the frame, which stays visible.
    fn choose(b: &mut B, frame: Document, id: &str) {
        b.frame_state(frame, Some(id), true, 1_000);
    }

    /// The user confirms `id` inside the frame (its Go live) at `now`.
    fn confirm(b: &mut B, frame: Document, id: &str, now: u64) -> FrameStep<u32> {
        b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": id}), now)
    }

    /// Frame → selection → confirmation in the frame → handle.
    fn pick(b: &mut B, chosen: NativeSource<u32>) -> String {
        let (picker, frame) = open_with_frame(b, 1, vec![chosen.clone()]);
        choose(b, frame, "1");
        confirm(b, frame, "1", 2_000);
        let selected = b.select_source(host(b), &picker, 2_000, Some(chosen)).unwrap();
        selected["handle"].as_str().unwrap().to_owned()
    }

    /// Picker → handle → start → publish → write → picture → audio bound:
    /// a live share with app audio on its game.
    fn live(b: &mut B) -> (u64, String) {
        let handle = pick(b, source(11, SourceKind::Game, Some(4242)));
        let plan = b.start(host(b), &start_payload("start-1", Some(&handle)), 5).unwrap();
        assert_eq!(b.helper_published(plan.token, 7, 3).len(), 1);
        b.helper_picture(plan.token);
        let effects = b.write_done(plan.token, None, WriteOutcome::Written);
        assert!(matches!(&effects[0], Effect::Reply { id: 5, ok: true, .. }));
        let ready = line(b, plan.token, r#"{"event":"audio","state":"bound"}"#);
        assert_eq!(events(&ready)[0]["state"], "ready");
        (plan.token, plan.share_id)
    }

    /// The fence the bridge sends before ending a published share.
    fn is_fence(effect: &Effect<u32>, token: u64) -> bool {
        matches!(effect, Effect::Write(w) if w.token == token
            && w.body()["request"]["command"]["op"] == "end_publication")
    }

    /// Prepare, commit and land update `seq`, then the host write returns.
    fn land(b: &mut B, token: u64, seq: u64) -> Vec<Effect<u32>> {
        b.update_prepared(token, seq, None);
        line(b, token, &format!(r#"{{"event":"committed","seq":{seq},"audio":true}}"#));
        b.write_done(token, Some(seq), WriteOutcome::Written)
    }

    /// The effects a page or the helper sees: without the shell's
    /// bookkeeping of released share identities.
    fn shown(effects: Vec<Effect<u32>>) -> Vec<Effect<u32>> {
        effects.into_iter().filter(|e| !matches!(e, Effect::Release { .. })).collect()
    }

    #[test]
    fn classifies_host_frames_and_untrusted_documents() {
        let active = "https://afterhours.example/client/";
        let bundle = Some(BUNDLE);
        // The bundle origin never runs top level.
        assert_eq!(classify("https://picker.noise.invalid/picker.html", active, bundle), None);
        assert_eq!(
            classify("https://afterhours.example/client/#x", active, bundle),
            Some(DocumentClass::Host)
        );
        assert_eq!(
            classify("https://afterhours.example/client/", active, None),
            Some(DocumentClass::Host)
        );
        assert_eq!(classify("https://evil.example/client/", active, bundle), None);
        assert_eq!(classify("https://afterhours.example:8443/client/", active, None), None);
        assert_eq!(classify("http://noise.localhost/", "http://noise.localhost/", None), None);
        assert_eq!(classify("about:blank", active, None), None);
        // Frames: the exact bundle origin and bundled paths only.
        let frame = |url: &str| classify_frame(url, bundle);
        assert_eq!(frame("https://picker.noise.invalid/picker.html"), Some(FramePage::Picker));
        assert_eq!(frame("https://picker.noise.invalid/picker.html#t=1"), Some(FramePage::Picker));
        assert_eq!(frame("https://picker.noise.invalid/preview.html"), Some(FramePage::Preview));
        assert_eq!(frame("https://picker.noise.invalid/picker.html?x=1"), None);
        assert_eq!(frame("https://picker.noise.invalid/other.html"), None);
        assert_eq!(frame("http://picker.noise.invalid/picker.html"), None);
        assert_eq!(frame("https://picker.noise.invalid:444/picker.html"), None);
        assert_eq!(frame("https://evil.noise.invalid/picker.html"), None);
        assert_eq!(frame("https://u@picker.noise.invalid/picker.html"), None);
        assert_eq!(frame("https://afterhours.example/picker.html"), None);
        assert_eq!(classify_frame("https://picker.noise.invalid/picker.html", None), None);
    }

    #[test]
    fn caps_are_bounded_and_hdr_needs_av1() {
        let c = Caps::from_json(&json!({"codecs": ["av1", "av1", "mjpeg", "h264"], "encoder": "NVENC<script>", "hdr": true})).unwrap();
        assert_eq!(c.codecs, ["av1", "h264"]);
        assert_eq!(c.encoder, "NVENCscript");
        assert_eq!(c.to_json(), json!({"version": 1, "codecs": ["av1", "h264"], "encoder": "NVENCscript", "hdr": true}));
        let h = Caps::from_json(&json!({"codecs": ["h264"], "encoder": "NVENC", "hdr": true})).unwrap();
        assert!(!h.hdr);
        assert!(Caps::from_json(&json!({"codecs": [], "encoder": "NVENC"})).is_none());
        let b = B::new();
        assert_eq!(b.streaming_state(host(&b)), None);
        // The bundled frame URLs come with the capability when served.
        let f = framed();
        let state = f.streaming_state(host(&f)).unwrap();
        assert_eq!(state["pickerFrame"], "https://picker.noise.invalid/picker.html");
        assert_eq!(state["previewFrame"], "https://picker.noise.invalid/preview.html");
        assert!(unframed().streaming_state(host(&f)).unwrap().get("pickerFrame").is_none());
    }

    #[test]
    fn the_host_opens_pickers_only_with_a_bundle_and_never_lists() {
        let mut b = unframed();
        // Without bundled frames: system-picker shares only.
        assert!(b.open_picker(host(&b)).is_err());
        assert!(b.streaming_state(host(&b)).is_some());
        let mut b = framed();
        let frame = b.frame_document(3);
        assert!(b.open_picker(frame).is_err(), "a frame cannot open pickers");
        let id = b.open_picker(host(&b)).unwrap();
        assert_eq!(id.len(), 32);
        // The host document is not a picker frame: no catalogue for it.
        assert!(!b.attach_picker_frame(host(&b)));
        assert!(b.list_sources(host(&b), vec![]).is_err());
        // An unbound frame gets nothing either.
        assert!(b.list_sources(frame, vec![]).is_err());
        assert!(b.attach_picker_frame(frame));
        assert!(b.list_sources(frame, vec![]).is_ok());
    }

    #[test]
    fn one_frame_document_holds_the_picker() {
        let mut b = framed();
        let (picker, first) = open_with_frame(&mut b, 1, vec![source(1, SourceKind::Window, Some(2))]);
        // A second frame (hidden or not) cannot take the catalogue over.
        let second = b.frame_document(2);
        assert!(!b.attach_picker_frame(second));
        assert!(b.list_sources(second, vec![]).is_err());
        b.frame_state(second, Some("1"), true, 0);
        assert!(matches!(confirm(&mut b, second, "1", 5_000), FrameStep::Effects(e) if e.is_empty()));
        assert_eq!(b.picker_choice(host(&b), &picker, 5_000).unwrap_err(), "Choose Go live in the source list");
        // The frame navigates: its document is gone and another may bind.
        b.frame_gone(first);
        assert!(b.list_sources(first, vec![]).is_err());
        assert!(b.attach_picker_frame(second));
        // A frame of a retired host document never binds.
        let old = b.frame_document(9);
        b.retire();
        let picker = b.open_picker(host(&b)).unwrap();
        assert!(!b.attach_picker_frame(old));
        assert!(b.attach_picker_frame(b.frame_document(10)));
        assert!(b.picker_open(host(&b), &picker));
    }

    #[test]
    fn frame_messages_are_routed_by_page_and_binding() {
        let mut b = framed();
        let frame = b.frame_document(4);
        let closed = FrameStep::Effects(vec![Effect::Frame { doc: frame, message: json!({"op": "closed"}) }]);
        // No picker yet.
        assert_eq!(b.frame_message(frame, FramePage::Picker, &json!({"op": "hello"}), 0), closed);
        let picker = b.open_picker(host(&b)).unwrap();
        assert_eq!(b.frame_message(frame, FramePage::Picker, &json!({"op": "list"}), 0), closed);
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "hello"}), 0),
            FrameStep::Effects(vec![
                Effect::Frame { doc: frame, message: json!({"op": "bound", "purpose": "video"}) },
                Effect::PickerAction(json!({"pickerId": picker, "action": "ready"})),
            ])
        );
        assert_eq!(b.frame_message(frame, FramePage::Picker, &json!({"op": "list"}), 0), FrameStep::Enumerate);
        // A preview page cannot list or act for the picker.
        assert_eq!(b.frame_message(frame, FramePage::Preview, &json!({"op": "list"}), 0), FrameStep::Effects(vec![]));
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "system"}), 0),
            FrameStep::Effects(vec![Effect::PickerAction(json!({"pickerId": picker, "action": "system"}))])
        );
        // Nothing listed, nothing selected: a confirmation is answered in
        // the frame only.
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm"}), 0),
            FrameStep::Effects(vec![Effect::Frame { doc: frame, message: json!({"op": "unconfirmed"}) }])
        );
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "cancel"}), 0),
            FrameStep::Effects(vec![Effect::PickerAction(json!({"pickerId": picker, "action": "cancel"}))])
        );
        let other = b.frame_document(5);
        assert_eq!(b.frame_message(other, FramePage::Picker, &json!({"op": "system"}), 0), FrameStep::Effects(vec![]));
        b.list_sources(frame, vec![source(8, SourceKind::Screen, None)]).unwrap();
        b.frame_message(frame, FramePage::Picker, &json!({"op": "state", "selected": "1", "visible": true}), 100);
        assert_eq!(
            confirm(&mut b, frame, "1", 700),
            FrameStep::Effects(vec![Effect::PickerAction(json!({"pickerId": picker, "action": "confirm"}))])
        );
        assert!(b.picker_choice(host(&b), &picker, 700).is_ok());
    }

    #[test]
    fn a_frame_confirmation_needs_the_selection_shown_fully_visible() {
        let mut b = framed();
        let (picker, frame) = open_with_frame(&mut b, 1, vec![source(11, SourceKind::Window, Some(10))]);
        let doc = host(&b);
        let unconfirmed = FrameStep::Effects(vec![Effect::Frame { doc: frame, message: json!({"op": "unconfirmed"}) }]);
        // Selected while covered or hidden (IntersectionObserver v2 says not visible).
        b.frame_state(frame, Some("1"), false, 1_000);
        assert_eq!(confirm(&mut b, frame, "1", 9_000), unconfirmed);
        b.frame_state(frame, Some("1"), true, 1_000);
        assert_eq!(confirm(&mut b, frame, "1", 1_499), unconfirmed);
        // Not the frame's selection.
        assert_eq!(confirm(&mut b, frame, "2", 1_500), unconfirmed);
        assert_eq!(b.picker_choice(doc, &picker, 1_500).unwrap_err(), "Choose Go live in the source list");
        assert!(matches!(confirm(&mut b, frame, "1", 1_500), FrameStep::Effects(e) if matches!(e[..], [Effect::PickerAction(_)])));
        assert!(b.picker_choice(doc, &picker, 1_500).is_ok());
        // Another selection withdraws it; covering resets the clock.
        b.frame_state(frame, Some("1"), false, 1_600);
        b.frame_state(frame, Some("1"), true, 1_700);
        assert!(b.picker_choice(doc, &picker, 1_800).is_ok(), "a confirmation outlives a later cover");
        b.frame_state(frame, Some("9"), true, 2_300);
        assert_eq!(b.picker_choice(doc, &picker, 2_300).unwrap_err(), "Choose Go live in the source list");
        b.frame_state(frame, Some("1"), false, 2_350);
        b.frame_state(frame, Some("1"), true, 2_400);
        assert_eq!(confirm(&mut b, frame, "1", 2_500), unconfirmed);
        assert!(matches!(confirm(&mut b, frame, "1", 2_900), FrameStep::Effects(e) if e.len() == 1));
        // A confirmation is released within its lifetime only.
        assert!(b.picker_choice(doc, &picker, 2_900 + PICKER_CONFIRM_MS).is_err());
        // A guessed picker ID or a frame document is refused.
        assert_eq!(b.picker_choice(doc, "guess", 3_000).unwrap_err(), "Invalid selection");
        assert_eq!(b.picker_choice(frame, &picker, 3_000).unwrap_err(), "Invalid selection");
    }

    #[test]
    fn catalogue_is_bounded_and_cleaned() {
        let mut b = framed();
        b.open_picker(host(&b)).unwrap();
        let frame = b.frame_document(1);
        b.attach_picker_frame(frame);
        let mut found: Vec<_> = (0..80).map(|k| source(k, SourceKind::Window, Some(1))).collect();
        found[0].title = format!("  Long\u{7}{}", "é".repeat(200));
        found[1].jpeg = Some("A".repeat(MAX_JPEG_CHARS + 1));
        found[2].jpeg = Some("<img>".into());
        found[3].width = 0;
        found[4].fps = Some(144);
        found[5].title = "\n\t".into();
        let listed = b.list_sources(frame, found).unwrap();
        assert_eq!(listed["op"], "sources");
        let sources = listed["sources"].as_array().unwrap();
        assert_eq!(sources.len(), MAX_SOURCES);
        let title = sources[0]["title"].as_str().unwrap();
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS);
        assert!(title.starts_with("Long ") && !title.contains('\u{7}'));
        assert_eq!(sources[1]["jpeg"], Value::Null);
        assert_eq!(sources[2]["jpeg"], Value::Null);
        // The zero-width source is skipped, not listed.
        assert!(sources.iter().all(|s| s["width"].as_u64() != Some(0)));
        assert_eq!(sources[3]["fps"], json!(144));
        assert_eq!(sources[4]["title"], json!("Screen"));
        assert_eq!(sources[5]["jpeg"], json!("AAAA"));
        // Platform keys and processes never reach the frame.
        assert!(sources.iter().all(|s| s.get("pid").is_none() && s.get("key").is_none()));
        let mut keys: Vec<_> = sources[0].as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["fps", "height", "id", "jpeg", "kind", "title", "width"]);
    }

    #[test]
    fn list_ids_are_stable_within_a_picker_and_do_not_leak_keys() {
        let mut b = framed();
        let (_, frame) = open_with_frame(&mut b, 1, vec![]);
        let first = b
            .list_sources(frame, vec![source(900, SourceKind::Window, None), source(5, SourceKind::Screen, None)])
            .unwrap();
        b.frame_state(frame, Some("1"), true, 0);
        let again = b
            .list_sources(frame, vec![source(5, SourceKind::Screen, None), source(77, SourceKind::Window, None), source(900, SourceKind::Window, None)])
            .unwrap();
        assert_eq!(first["sources"][0]["id"], "1");
        assert_eq!(first["sources"][1]["id"], "2");
        assert_eq!(again["sources"][0]["id"], "2");
        assert_eq!(again["sources"][1]["id"], "3");
        assert_eq!(again["sources"][2]["id"], "1");
        // A source that leaves the list loses the selection.
        b.list_sources(frame, vec![source(5, SourceKind::Screen, None)]).unwrap();
        let picker_doc = host(&b);
        let picker = b.picker.as_ref().unwrap().id.clone();
        assert!(b.picker_choice(picker_doc, &picker, 9_000).is_err());
        // A new picker starts its own numbering.
        let (_, frame) = open_with_frame(&mut b, 2, vec![]);
        let listed = b.list_sources(frame, vec![source(77, SourceKind::Window, None)]).unwrap();
        assert_eq!(listed["sources"][0]["id"], "1");
    }

    #[test]
    fn selection_revalidates_and_handles_are_single_use() {
        let mut b = framed();
        let (id, frame) = open_with_frame(&mut b, 1, vec![source(11, SourceKind::Window, Some(10))]);
        choose(&mut b, frame, "1");
        confirm(&mut b, frame, "1", 2_000);
        let doc = host(&b);
        // Gone since listing, or a different window behind the same tile.
        assert_eq!(b.select_source(doc, &id, 2_000, None), Err("Source unavailable"));
        assert_eq!(
            b.select_source(doc, &id, 2_000, Some(source(12, SourceKind::Window, Some(10)))),
            Err("Source unavailable")
        );
        let mut renamed = source(11, SourceKind::Window, Some(10));
        renamed.title = "Renamed\u{1b}".into();
        let selected = b.select_source(doc, &id, 2_000, Some(renamed)).unwrap();
        // The host page gets the handle, kind and title: no thumbnail, no key.
        let mut keys: Vec<_> = selected.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["handle", "kind", "title"]);
        assert_eq!(selected["kind"], "window");
        assert_eq!(selected["title"], "Renamed");
        let handle = selected["handle"].as_str().unwrap().to_owned();
        assert_eq!(handle.len(), 32);
        // Selecting closes the picker and unbinds its frame.
        assert!(!b.picker_open(doc, &id));
        assert!(b.list_sources(frame, vec![]).is_err());
        let plan = b.start(doc, &start_payload("a", Some(&handle)), 1).unwrap();
        assert!(matches!(plan.source, SourcePlan::Chosen(ref s) if s.key == 11 && s.jpeg.is_none()));
        // The handle is gone, even for a later share.
        b.stop(doc, &json!({"startId": "a"}));
        assert_eq!(b.start(doc, &start_payload("b", Some(&handle)), 2).unwrap_err(), "Source selection expired");
    }

    /// WP14 item 24. A picker left open while sources come and go keeps a
    /// bounded ID map (a returning source keeps its ID within the bound),
    /// and a page that selects again and again without starting holds a
    /// bounded set of handles, the newest working.
    #[test]
    fn retained_ids_and_unused_handles_are_bounded() {
        let mut b = framed();
        let (_, frame) = open_with_frame(&mut b, 1, vec![source(0, SourceKind::Screen, None)]);
        for round in 1..=40u32 {
            let found = (0..MAX_SOURCES as u32).map(|k| source(round * 1_000 + k, SourceKind::Window, Some(1))).collect();
            b.list_sources(frame, found).unwrap();
            assert!(b.picker.as_ref().unwrap().ids.len() <= MAX_RETAINED_IDS, "round {round}");
        }
        // The screen was unseen longest: it comes back with a new ID; a
        // source from the last rounds keeps its own.
        let back = b
            .list_sources(frame, vec![source(0, SourceKind::Screen, None), source(40_000, SourceKind::Window, Some(1))])
            .unwrap();
        assert_ne!(back["sources"][0]["id"], "1");
        assert_eq!(back["sources"][1]["id"], json!((39 * MAX_SOURCES + 2).to_string()));

        let doc = host(&b);
        let handles: Vec<String> = (0..10).map(|k| pick(&mut b, source(100 + k, SourceKind::Window, Some(5)))).collect();
        assert_eq!(b.handles.len(), MAX_HANDLES);
        assert_eq!(b.start(doc, &start_payload("old", Some(&handles[0])), 1).unwrap_err(), "Source selection expired");
        let plan = b.start(doc, &start_payload("new", Some(&handles[9])), 2).unwrap();
        assert!(matches!(plan.source, SourcePlan::Chosen(ref s) if s.key == 109));
    }

    #[test]
    fn closing_the_picker_releases_the_catalogue() {
        let mut b = framed();
        let (id, frame) = open_with_frame(&mut b, 1, vec![source(1, SourceKind::Screen, None)]);
        choose(&mut b, frame, "1");
        let doc = host(&b);
        b.close_picker(doc, "other");
        assert!(b.picker_open(doc, &id));
        b.close_picker(doc, &id);
        assert!(!b.picker_frame(frame));
        assert!(b.select_source(doc, &id, 9_000, Some(source(1, SourceKind::Screen, None))).is_err());
    }

    #[test]
    fn navigation_retires_pickers_handles_and_shares() {
        let mut b = framed();
        let doc = host(&b);
        let handle = pick(&mut b, source(1, SourceKind::Window, Some(3)));
        let id2 = b.open_picker(doc).unwrap();
        let frame = b.frame_document(7);
        assert!(b.attach_picker_frame(frame));
        let plan = b.start(doc, &start_payload("s", None), 3).unwrap();
        let effects = b.retire();
        // Nothing published: no fence, the identity is released at once.
        assert_eq!(effects, vec![Effect::Release { token: plan.token }, Effect::Kill { token: plan.token }]);
        assert!(!b.busy());
        let next = host(&b);
        assert_ne!(next, doc);
        // The old document's IDs mean nothing now, for it or its successor.
        assert!(!b.picker_open(doc, &id2));
        assert!(!b.picker_open(next, &id2));
        assert!(b.list_sources(frame, vec![]).is_err());
        assert_eq!(b.start(next, &start_payload("t", Some(&handle)), 4).unwrap_err(), "Source selection expired");
        assert_eq!(b.start(doc, &start_payload("u", None), 4).unwrap_err(), "Document retired");
        // Late helper and host results for the retired share do nothing.
        assert!(b.helper_published(plan.token, 7, 1).is_empty());
        assert!(b.write_done(plan.token, None, WriteOutcome::Written).is_empty());
        assert!(b.helper_exit(plan.token, false).is_empty());
    }

    #[test]
    fn start_validates_every_field() {
        let doc_payload = |change: &dyn Fn(&mut Map<String, Value>)| {
            let mut p = start_payload("x", None);
            change(p.as_object_mut().unwrap());
            p
        };
        let cases: Vec<(&str, Value)> = vec![
            ("track", doc_payload(&|p| { p.insert("audioTrack".into(), json!(7)); })),
            ("resolution", doc_payload(&|p| { p.insert("resolution".into(), json!(1000)); })),
            ("fps0", doc_payload(&|p| { p.insert("fps".into(), json!(0)); })),
            ("fps121", doc_payload(&|p| { p.insert("fps".into(), json!(121)); })),
            ("kbps", doc_payload(&|p| { p.insert("kbps".into(), json!(1_000_001)); })),
            ("kbps-float", doc_payload(&|p| { p.insert("kbps".into(), json!(1500.5)); })),
            ("codec", doc_payload(&|p| { p.insert("codec".into(), json!("h264")); })),
            ("mode", doc_payload(&|p| { p.insert("mode".into(), json!("turbo")); })),
            ("color", doc_payload(&|p| { p.insert("color".into(), json!("hlg")); })),
            ("audio", doc_payload(&|p| { p.insert("audioMode".into(), json!("source")); })),
            ("channel", doc_payload(&|p| { p.insert("channel".into(), json!(0)); })),
            ("pin", doc_payload(&|p| { p.insert("pin".into(), json!("")); })),
            ("session", doc_payload(&|p| { p.insert("session".into(), json!("a b")); })),
            ("startId", doc_payload(&|p| { p.insert("startId".into(), json!("")); })),
            ("unknown", doc_payload(&|p| { p.insert("audioPid".into(), json!(4)); })),
            ("track-range", doc_payload(&|p| { p.insert("track".into(), json!(256)); })),
        ];
        for (name, payload) in cases {
            let mut b = bridge();
            let doc = host(&b);
            assert!(b.start(doc, &payload, 1).is_err(), "{name}");
            assert!(!b.busy(), "{name}");
        }
        // Without advertised capabilities nothing starts.
        let mut b = B::new();
        let doc = host(&b);
        assert!(b.start(doc, &start_payload("x", None), 1).is_err());
    }

    #[test]
    fn hdr_requires_advertised_10bit_av1() {
        let mut b = bridge();
        let doc = host(&b);
        let mut p = start_payload("x", None);
        p["color"] = json!("hdr");
        let plan = b.start(doc, &p, 1).unwrap();
        assert!(plan.settings.hdr);
        assert_eq!(plan.settings.codec, "av1");
        let mut b = Bridge::<u32>::new();
        b.set_caps(Caps::from_json(&json!({"codecs": ["av1"], "encoder": "NVENC", "hdr": false})));
        let doc = host(&b);
        assert_eq!(b.start(doc, &p, 1).unwrap_err(), "HDR requires 10-bit PQ AV1");
    }

    #[test]
    fn audio_needs_a_proven_process_and_explicit_loopback() {
        let window = source(1, SourceKind::Window, Some(77));
        let opaque = source(2, SourceKind::Window, None);
        let screen = source(3, SourceKind::Screen, None);
        assert_eq!(resolve_audio(AudioMode::App, Some(&window)), (AudioPlan::App(77), None));
        assert_eq!(resolve_audio(AudioMode::App, Some(&opaque)), (AudioPlan::Off, Some(APP_AUDIO_UNAVAILABLE)));
        assert_eq!(resolve_audio(AudioMode::App, Some(&screen)), (AudioPlan::Off, Some(APP_AUDIO_UNAVAILABLE)));
        assert_eq!(resolve_audio::<u32>(AudioMode::App, None), (AudioPlan::Off, Some(APP_AUDIO_UNAVAILABLE)));
        assert_eq!(resolve_audio(AudioMode::System, Some(&screen)), (AudioPlan::System, None));
        assert_eq!(resolve_audio(AudioMode::Off, Some(&window)), (AudioPlan::Off, None));
        // A system-picker start asking for app audio gets Off and the notice
        // in its ready event, with both lanes still reserved.
        let mut b = bridge();
        let doc = b.document(DocumentClass::Host);
        let plan = b.start(doc, &start_payload("x", None), 1).unwrap();
        assert_eq!((plan.audio, plan.video_track, plan.audio_track), (AudioPlan::Off, 7, 9));
        assert_eq!(plan.source, SourcePlan::SystemPicker);
        b.helper_source(plan.token, "Some Game");
        b.helper_published(plan.token, 7, 1);
        b.helper_picture(plan.token);
        let effects = b.write_done(plan.token, None, WriteOutcome::Written);
        let Effect::Event(ready) = &effects[1] else { panic!("{effects:?}") };
        assert_eq!(ready["state"], "ready");
        assert_eq!(ready["audioMode"], "off");
        assert_eq!(ready["audioNotice"], APP_AUDIO_UNAVAILABLE);
        assert_eq!(ready["title"], "Some Game");
    }

    #[test]
    fn start_commits_at_the_host_write_and_ready_follows_the_picture() {
        let mut b = bridge();
        let doc = host(&b);
        let plan = b.start(doc, &start_payload("s1", None), 8).unwrap();
        assert!(b.busy());
        // A second start while one is pending is refused.
        assert_eq!(b.start(doc, &start_payload("s2", None), 9).unwrap_err(), "Native capture is already running");
        let effects = b.helper_published(plan.token, 7, 12);
        let [Effect::Write(write)] = effects.as_slice() else { panic!("{effects:?}") };
        assert_eq!(
            write.body(),
            json!({"session": "s3ss", "request": {"area": "streaming", "command": {"op": "set_publication",
                "channel": 4, "track": 7, "generation": 12, "title": "Screen", "requested_kbps": 15000}}})
        );
        // No event before the commit.
        assert!(b.helper_metrics(plan.token, Metrics::default(), None).is_empty());
        let effects = b.write_done(plan.token, None, WriteOutcome::Written);
        assert_eq!(effects, vec![Effect::Reply { id: 8, ok: true, value: json!({"shareId": plan.share_id}) }]);
        let effects = b.helper_picture(plan.token);
        let [Effect::Event(ready)] = effects.as_slice() else { panic!("{effects:?}") };
        assert_eq!((ready["startId"].as_str(), ready["shareId"].as_str()), (Some("s1"), Some(plan.share_id.as_str())));
        // Host documents never receive local pictures.
        assert!(ready.get("jpeg").is_none());
        // Ready only once.
        assert!(b.helper_picture(plan.token).is_empty());
    }

    #[test]
    fn a_stock_host_without_streaming_commits_without_writes() {
        let mut b = bridge();
        let (token, share_id) = {
            let doc = host(&b);
            let plan = b.start(doc, &start_payload("s", None), 1).unwrap();
            // Presence does not advertise streaming_version:1.
            assert!(b.host_probed(plan.token, false));
            // No write: the publication commits as it appears.
            let effects = b.helper_published(plan.token, 7, 1);
            assert!(matches!(&effects[..], [Effect::Reply { id: 1, ok: true, .. }]), "{effects:?}");
            (plan.token, plan.share_id)
        };
        // Live changes commit without a write too.
        let plan = b.update(host(&b), &update_payload(&share_id, "r", "quality"), 2).unwrap();
        let effects = b.update_prepared(token, plan.seq, None);
        assert_eq!(effects, vec![Effect::Helper { token, command: HelperCommand::Commit { seq: plan.seq } }]);
        let effects = b.update_landed(token, plan.seq, true);
        assert!(matches!(&effects[0], Effect::Reply { id: 2, ok: true, .. }));
        // Stopping sends no fence to a host without streaming v1.
        let effects = b.stop(host(&b), &json!({"startId": "s"}));
        assert_eq!(effects[..2], [Effect::Release { token }, Effect::Kill { token }]);
    }

    #[test]
    fn host_support_comes_from_presence_not_refusals() {
        assert_eq!(
            presence_body("s3ss", 4),
            json!({"session": "s3ss", "request": {"area": "presence", "command": {"channel": 4}}})
        );
        assert!(advertises_streaming(&json!({"ok": true, "result": {"streaming_version": 1, "tracks": []}})));
        assert!(!advertises_streaming(&json!({"ok": true, "result": {"tracks": []}})));
        assert!(!advertises_streaming(&json!({"ok": true, "result": {"streaming_version": 2}})));
        assert!(!advertises_streaming(&json!({"ok": false, "error": "forbidden"})));
        // On a streaming host every error refuses, invalid_request included.
        for code in ["invalid_request", "forbidden", "unknown_area"] {
            assert_eq!(
                WriteOutcome::from_reply(&json!({"ok": false, "error": code})),
                WriteOutcome::Refused(code.into())
            );
        }
        assert_eq!(WriteOutcome::from_reply(&json!({"ok": true, "result": {}})), WriteOutcome::Written);
        // A probe that returns after a stop launches nothing.
        let mut b = bridge();
        let plan = b.start(host(&b), &start_payload("s", None), 1).unwrap();
        b.stop(host(&b), &json!({"startId": "s"}));
        assert!(!b.host_probed(plan.token, true));
    }

    #[test]
    fn a_refused_publication_fails_the_start() {
        let mut b = bridge();
        let doc = host(&b);
        let plan = b.start(doc, &start_payload("s", None), 1).unwrap();
        b.helper_published(plan.token, 7, 1);
        let outcome = WriteOutcome::from_reply(&json!({"ok": false, "error": "not_publisher"}));
        let effects = b.write_done(plan.token, None, outcome);
        assert!(is_fence(&effects[0], plan.token));
        assert_eq!(effects[1], Effect::Kill { token: plan.token });
        assert!(matches!(&effects[2], Effect::Reply { id: 1, ok: false, value } if value.as_str().unwrap().contains("not_publisher")));
        assert!(!b.busy());
    }

    #[test]
    fn wrong_track_from_the_helper_ends_the_share() {
        let mut b = bridge();
        let doc = host(&b);
        let plan = b.start(doc, &start_payload("s", None), 1).unwrap();
        let effects = shown(b.helper_published(plan.token, 8, 1));
        assert_eq!(effects[0], Effect::Kill { token: plan.token });
        assert!(!b.busy());
    }

    #[test]
    fn stop_before_the_commit_wins_even_when_the_write_returns_last() {
        let mut b = bridge();
        let doc = host(&b);
        let plan = b.start(doc, &start_payload("s1", None), 3).unwrap();
        b.helper_published(plan.token, 7, 1);
        // The write is in flight: the fence waits for it, the helper ends now.
        let effects = b.stop(doc, &json!({"startId": "s1"}));
        assert_eq!(effects[0], Effect::Kill { token: plan.token });
        assert_eq!(effects[1], Effect::Reply { id: 3, ok: false, value: json!("Native capture stopped") });
        assert!(!b.busy());
        // The write and helper results arrive afterwards: nothing commits,
        // and the fence goes out; its return releases the share's identity.
        let effects = b.write_done(plan.token, None, WriteOutcome::Written);
        assert_eq!(effects.len(), 1);
        assert!(is_fence(&effects[0], plan.token));
        assert!(b.helper_picture(plan.token).is_empty());
        assert!(b.helper_exit(plan.token, true).is_empty());
        assert_eq!(
            b.write_done(plan.token, None, WriteOutcome::Written),
            vec![Effect::Release { token: plan.token }]
        );
    }

    #[test]
    fn a_stale_stop_cannot_stop_a_later_share() {
        let mut b = bridge();
        let (token, _) = live(&mut b);
        let doc = host(&b);
        assert!(b.stop(doc, &json!({"startId": "start-0"})).is_empty());
        assert!(b.stop(doc, &json!({})).is_empty());
        // A bundled frame of the same document cannot stop it either.
        assert!(b.stop(b.frame_document(1), &json!({"startId": "start-1"})).is_empty());
        assert!(b.busy());
        let effects = b.stop(doc, &json!({"startId": "start-1"}));
        assert!(is_fence(&effects[0], token));
        assert_eq!(effects[1], Effect::Kill { token });
        let Effect::Event(ended) = &effects[2] else { panic!() };
        assert_eq!(ended["state"], "ended");
        assert_eq!(ended["startId"], "start-1");
    }

    #[test]
    fn system_picker_cancel_and_helper_failures() {
        let mut b = bridge();
        let doc = host(&b);
        let plan = b.start(doc, &start_payload("s", None), 3).unwrap();
        let effects = shown(b.helper_cancelled(plan.token));
        assert_eq!(effects[1], Effect::Reply { id: 3, ok: true, value: json!({"shareId": plan.share_id}) });
        let Effect::Event(cancelled) = &effects[2] else { panic!() };
        assert_eq!(cancelled["state"], "cancelled");
        // A helper that dies before ready rejects the start (the page then
        // offers the system picker from a fresh gesture).
        let plan = b.start(doc, &start_payload("t", None), 4).unwrap();
        let effects = shown(b.helper_exit(plan.token, false));
        assert_eq!(effects, vec![Effect::Reply { id: 4, ok: false, value: json!("Couldn’t start screen capture. Try again.") }]);
        let plan = b.start(doc, &start_payload("u", None), 5).unwrap();
        let effects = shown(b.launch_failed(plan.token, "Native capture helper is missing"));
        assert_eq!(effects, vec![Effect::Reply { id: 5, ok: false, value: json!("Native capture helper is missing") }]);
        // A live share whose helper fails reports an error event (after its
        // fence, which goes out on any end of a published share).
        let (token, _) = live(&mut b);
        let effects = b.helper_exit(token, false);
        assert!(is_fence(&effects[0], token));
        let [_, Effect::Event(error)] = effects.as_slice() else { panic!("{effects:?}") };
        assert_eq!(error["state"], "error");
        assert_eq!(error["retryWithBrowser"], true);
        assert!(error["message"].is_string());
    }

    #[test]
    fn pipeline_is_numeric_and_rejects_unexpected_fields_at_the_bridge() {
        let mut line = json!({"pipeline": NativePipeline {
            span_ms: 1002, delivered: 11,
            peak: Some(EncodePeak { total_us: 90000, input_us: 89000, ..Default::default() }),
            ..Default::default()
        }});
        assert_eq!(Metrics::from_json(&line).to_json(), line);
        line["pipeline"]["peak"]["source"] = json!("private");
        assert_eq!(Metrics::from_json(&line).to_json(), json!({}));
    }

    #[test]
    fn metrics_keep_distinct_limits_and_a_zero_grant() {
        let line = json!({"requested_kbps": 50_000, "host_grant_kbps": 0,
            "captureFps": 31.2, "encodeMs": 1.234,
            "viewer_ceiling_kbps": 11_000, "uplink_ceiling_kbps": 26_000,
            "effective_kbps": 0, "mbps": 0.0});
        assert_eq!(Metrics::from_json(&line).to_json(), line);
        let invalid = json!({"viewer_ceiling_kbps": -1, "host_grant_kbps": "x",
            "captureFps": 1001, "encodeMs": -10});
        assert_eq!(Metrics::from_json(&invalid).to_json(), json!({}));
    }

    #[test]
    fn metrics_are_sanitised_and_previews_reach_only_bundled_preview_frames() {
        let mut b = bridge();
        let (token, _) = live(&mut b);
        // A preview frame of this document attaches; turns helper preview on, nothing to show yet.
        let preview = b.frame_document(40);
        assert_eq!(
            b.frame_message(preview, FramePage::Preview, &json!({"op": "hello"}), 0),
            FrameStep::Effects(vec![Effect::Helper {
                token,
                command: HelperCommand::Preview { enabled: true },
            }])
        );
        let m = Metrics::from_json(&json!({"codec": "av1", "width": 2560, "height": 99999, "fps": 59.94, "mbps": "x", "hw": true}));
        let effects = b.helper_metrics(token, m.clone(), Some("/9j/QUJD".into()));
        let picture = json!({"op": "picture", "jpeg": "/9j/QUJD"});
        let [Effect::Frame { doc, message }, Effect::Event(e)] = effects.as_slice() else { panic!("{effects:?}") };
        assert_eq!((*doc, message), (preview, &picture));
        assert_eq!(e["state"], "metrics");
        assert_eq!(e["metrics"], json!({"codec": "av1", "width": 2560, "fps": 59.9, "hw": true}));
        // The host page never gets the picture.
        assert!(e.get("jpeg").is_none());
        // A later preview frame starts with the latest picture.
        let late = b.frame_document(41);
        assert_eq!(b.attach_preview_visible(late, true), vec![Effect::Frame { doc: late, message: picture.clone() }]);
        // Not a JPEG, or too large: dropped.
        let effects = b.helper_metrics(token, m.clone(), Some("QUJD".into()));
        assert_eq!(effects.len(), 1);
        // A host document, a frame of a retired document or a gone frame gets nothing.
        assert!(b.attach_preview_visible(host(&b), true).is_empty());
        b.frame_gone(late);
        let effects = b.helper_metrics(token, m.clone(), Some("/9j/QkM=".into()));
        assert_eq!(effects.iter().filter(|e| matches!(e, Effect::Frame { .. })).count(), 1);
        for n in 50..60 {
            b.attach_preview_visible(b.frame_document(n), true);
        }
        let effects = b.helper_metrics(token, m, Some("/9j/QkM=".into()));
        assert_eq!(effects.iter().filter(|e| matches!(e, Effect::Frame { .. })).count(), MAX_PREVIEWS);
        // Standalone preview events deliver smooth pictures to bundled preview
        // frames only, never emitting an Event to the host page.
        let line = parse_helper_line(r#"{"event":"preview","jpeg":"/9j/REVGRw=="}"#).unwrap();
        assert_eq!(line, HelperLine::Preview("/9j/REVGRw==".into()));
        let preview_effects = b.helper_line(token, line);
        assert!(
            preview_effects
                .iter()
                .all(|e| matches!(e, Effect::Frame { .. })),
            "preview events must never go to the host page: {preview_effects:?}"
        );
        assert_eq!(preview_effects.len(), MAX_PREVIEWS);
        let old = b.frame_document(60);
        b.retire();
        assert!(b.attach_preview_visible(old, true).is_empty());
    }

    #[test]
    fn preview_gating_toggles_helper_on_attach_hide_show_and_detach() {
        let mut b = bridge();
        let (token, _) = live(&mut b);
        let p1 = b.frame_document(70);
        let p2 = b.frame_document(71);

        // Attaching a hidden preview frame does NOT turn helper previews on.
        assert_eq!(
            b.frame_message(p1, FramePage::Preview, &json!({"op": "hello", "visible": false}), 0),
            FrameStep::Effects(vec![])
        );
        assert!(b.helper_preview(token, "/9j/QUJD".into()).is_empty());

        // Becoming visible turns helper previews on and delivers the cached frame.
        assert_eq!(
            b.frame_message(p1, FramePage::Preview, &json!({"op": "visible", "visible": true}), 0),
            FrameStep::Effects(vec![
                Effect::Helper { token, command: HelperCommand::Preview { enabled: true } },
                Effect::Frame { doc: p1, message: json!({"op": "picture", "jpeg": "/9j/QUJD"}) },
            ])
        );

        // A second visible preview frame does NOT emit a duplicate HelperCommand::Preview.
        assert_eq!(
            b.frame_message(p2, FramePage::Preview, &json!({"op": "hello", "visible": true}), 0),
            FrameStep::Effects(vec![
                Effect::Frame { doc: p2, message: json!({"op": "picture", "jpeg": "/9j/QUJD"}) },
            ])
        );

        // Hiding p1 while p2 is still visible keeps helper previews on; only p2 receives frames.
        assert_eq!(
            b.frame_message(p1, FramePage::Preview, &json!({"op": "visible", "visible": false}), 0),
            FrameStep::Effects(vec![])
        );
        assert_eq!(
            b.helper_preview(token, "/9j/REVGRw==".into()),
            vec![Effect::Frame { doc: p2, message: json!({"op": "picture", "jpeg": "/9j/REVGRw=="}) }]
        );

        // Removing the last visible preview frame turns helper previews off.
        assert_eq!(
            b.frame_gone(p2),
            vec![Effect::Helper { token, command: HelperCommand::Preview { enabled: false } }]
        );
        assert!(b.helper_preview(token, "/9j/R0hJ".into()).is_empty());

        // Wire format of HelperCommand::Preview.
        assert_eq!(
            helper_command::<u32>(&HelperCommand::Preview { enabled: true }, |k| json!(k), 1),
            json!({"op": "preview", "enabled": true})
        );
        assert_eq!(
            helper_command::<u32>(&HelperCommand::Preview { enabled: false }, |k| json!(k), 1),
            json!({"op": "preview", "enabled": false})
        );
    }

    #[test]
    fn update_keeps_identity_and_refuses_codec_or_hdr_changes() {
        let mut b = bridge();
        let (_, share_id) = live(&mut b);
        let doc = host(&b);
        for key in ["startId", "session", "pin", "channel", "track", "audioTrack", "generation", "member"] {
            let mut p = update_payload(&share_id, "r", "quality");
            p[key] = json!(1);
            assert_eq!(b.update(doc, &p, 1).unwrap_err(), "Invalid update", "{key}");
        }
        let mut p = update_payload(&share_id, "r", "quality");
        p["color"] = json!("hdr");
        assert_eq!(b.update(doc, &p, 1).unwrap_err(), "Start a new publication");
        let mut p = update_payload(&share_id, "r", "quality");
        p["codec"] = json!("h264");
        assert_eq!(b.update(doc, &p, 1).unwrap_err(), "Start a new publication");
        assert!(b.update(doc, &update_payload("other", "r", "quality"), 1).is_err());
        assert!(b.update(b.frame_document(1), &update_payload(&share_id, "r", "quality"), 1).is_err());
        let plan = b.update(doc, &update_payload(&share_id, "r", "quality"), 1).unwrap();
        assert_eq!((plan.settings.kbps, plan.settings.manual, plan.settings.cursor), (8000, true, true));
        assert_eq!(plan.change, Change::Quality);
        assert!(plan.source.is_none());
    }

    #[test]
    fn updates_are_serialised_and_commit_through_the_host_write() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b);
        let doc = host(&b);
        let plan = b.update(doc, &update_payload(&share_id, "r1", "quality"), 20).unwrap();
        assert_eq!(b.update(doc, &update_payload(&share_id, "r2", "quality"), 21).unwrap_err(), "Another change is still in progress");
        let effects = b.update_prepared(token, plan.seq, None);
        assert_eq!(effects, vec![Effect::Helper { token, command: HelperCommand::Commit { seq: plan.seq } }]);
        // Committed: a late cancel no longer wins.
        assert!(b.cancel_update(doc, &json!({"shareId": share_id, "requestId": "r1"})).is_empty());
        // The switch landed: now the title and target go to the host.
        let effects = b.update_landed(token, plan.seq, true);
        let [Effect::Write(write)] = effects.as_slice() else { panic!("{effects:?}") };
        assert_eq!((write.generation, write.requested_kbps, write.update), (3, 8000, Some(plan.seq)));
        assert_eq!(write.title, "Source 11");
        let effects = b.write_done(token, Some(plan.seq), WriteOutcome::Written);
        let Effect::Reply { id: 20, ok: true, value } = &effects[0] else { panic!("{effects:?}") };
        assert_eq!(value, &json!({"state": "ready", "title": "Source 11", "audioMode": "app", "sourceRevision": 0, "gameAudioAvailable": true}));
        // The next update may start now.
        assert!(b.update(doc, &update_payload(&share_id, "r2", "quality"), 21).is_ok());
    }

    #[test]
    fn cancel_wins_only_before_the_commit_and_names_one_request() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b);
        let doc = host(&b);
        let plan = b.update(doc, &update_payload(&share_id, "r1", "audio"), 30).unwrap();
        assert!(b.cancel_update(doc, &json!({"shareId": share_id, "requestId": "r0"})).is_empty());
        assert!(b.cancel_update(doc, &json!({"shareId": "x", "requestId": "r1"})).is_empty());
        let effects = b.cancel_update(doc, &json!({"shareId": share_id, "requestId": "r1"}));
        assert_eq!(effects[0], Effect::Helper { token, command: HelperCommand::Abort { seq: plan.seq } });
        assert_eq!(effects[1], Effect::Reply { id: 30, ok: true, value: json!({"state": "cancelled"}) });
        // The helper's late preparation is discarded, not committed.
        let effects = b.update_prepared(token, plan.seq, None);
        assert_eq!(effects, vec![Effect::Helper { token, command: HelperCommand::Abort { seq: plan.seq } }]);
        assert!(b.update_failed(token, plan.seq, "x").is_empty());
    }

    #[test]
    fn a_failed_preparation_keeps_the_old_stream() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b);
        let doc = host(&b);
        let plan = b.update(doc, &update_payload(&share_id, "r1", "quality"), 40).unwrap();
        let effects = b.update_failed(token, plan.seq, "Capture unavailable");
        assert_eq!(effects, vec![Effect::Reply { id: 40, ok: false, value: json!("Capture unavailable") }]);
        assert!(b.busy());
        // A dismissed system picker cancels instead of failing.
        let picked = b.update(doc, &update_payload(&share_id, "r0", "quality"), 39).unwrap();
        let line = parse_helper_line(&format!(r#"{{"event":"update-failed","seq":{},"reason":"cancelled"}}"#, picked.seq)).unwrap();
        assert_eq!(b.helper_line(token, line), vec![Effect::Reply { id: 39, ok: true, value: json!({"state": "cancelled"}) }]);
        // The committed settings are unchanged.
        let next = b.update(doc, &update_payload(&share_id, "r2", "quality"), 41).unwrap();
        b.update_prepared(token, next.seq, None);
        let effects = b.update_landed(token, next.seq, true);
        let Effect::Write(write) = &effects[0] else { panic!() };
        assert_eq!(write.generation, 3);
    }

    #[test]
    fn stop_settles_a_pending_update_and_late_results_are_ignored() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b);
        let doc = host(&b);
        let plan = b.update(doc, &update_payload(&share_id, "r1", "quality"), 50).unwrap();
        b.update_prepared(token, plan.seq, None);
        b.update_landed(token, plan.seq, true);
        // The update's write is in flight: the fence follows it.
        let effects = b.stop(doc, &json!({"startId": "start-1"}));
        assert_eq!(effects[0], Effect::Kill { token });
        assert_eq!(effects[1], Effect::Reply { id: 50, ok: true, value: json!({"state": "cancelled"}) });
        // The host write's late return cannot recreate the share.
        let effects = b.write_done(token, Some(plan.seq), WriteOutcome::Written);
        assert_eq!(effects.len(), 1);
        assert!(is_fence(&effects[0], token));
        assert!(!b.busy());
    }

    #[test]
    fn source_updates_take_a_fresh_handle_and_prove_app_audio_again() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b);
        let doc = host(&b);
        let handle = pick(&mut b, source(20, SourceKind::Screen, None));
        let mut p = update_payload(&share_id, "r1", "source");
        p["sourceHandle"] = json!(handle);
        p["audioMode"] = json!("app");
        let plan = b.update(doc, &p, 60).unwrap();
        assert!(matches!(plan.source, Some(SourcePlan::Chosen(ref s)) if s.key == 20));
        assert_eq!(plan.audio, AudioPlan::Off);
        let effects = land(&mut b, token, plan.seq);
        let Effect::Reply { value, .. } = &effects[0] else { panic!() };
        assert_eq!(value["title"], "Source 20");
        assert_eq!(value["audioNotice"], APP_AUDIO_UNAVAILABLE);
        // The same handle cannot be replayed for another change.
        let mut p = update_payload(&share_id, "r2", "source");
        p["sourceHandle"] = json!(handle);
        assert_eq!(b.update(doc, &p, 61).unwrap_err(), "Source selection expired");
        // An audio change on the kept game source keeps its proven process.
        let (token, share_id) = { b.stop(doc, &json!({"startId": "start-1"})); live(&mut b) };
        let mut p = update_payload(&share_id, "r3", "audio");
        p["audioMode"] = json!("app");
        let plan = b.update(doc, &p, 62).unwrap();
        assert_eq!(plan.audio, AudioPlan::App(4242));
        b.update_failed(token, plan.seq, "x");
    }

    #[test]
    fn helper_lines_are_typed_and_bounded() {
        assert_eq!(parse_helper_line(r#"{"event":"picking"}"#), Some(HelperLine::Picking));
        assert_eq!(
            parse_helper_line(r#"{"event":"published","track":7,"generation":12}"#),
            Some(HelperLine::Published { track: 7, generation: 12 })
        );
        assert_eq!(parse_helper_line(r#"{"event":"published","track":300,"generation":1}"#), None);
        assert_eq!(
            parse_helper_line(r#"{"event":"update-failed","seq":2,"reason":"whatever"}"#),
            Some(HelperLine::UpdateFailed { seq: 2, reason: UpdateFailure::Unsupported })
        );
        assert_eq!(parse_helper_line("ready"), None);
        assert_eq!(parse_helper_line(r#"{"event":"rm -rf"}"#), None);
        assert_eq!(parse_helper_line(&"x".repeat(MAX_JPEG_CHARS + 5000)), None);
        // Failure text shown to a page is fixed, whatever the helper wrote.
        let mut b = bridge();
        let (token, share_id) = live(&mut b);
        let doc = host(&b);
        let plan = b.update(doc, &update_payload(&share_id, "r", "quality"), 9).unwrap();
        let line = parse_helper_line(&format!(r#"{{"event":"update-failed","seq":{},"reason":"source","message":"C:\\secret"}}"#, plan.seq)).unwrap();
        let effects = b.helper_line(token, line);
        assert_eq!(effects, vec![Effect::Reply { id: 9, ok: false, value: json!("Capture unavailable") }]);
    }

    #[test]
    fn lost_audio_is_reported_as_off_with_a_notice() {
        let mut b = bridge();
        let (token, _) = live(&mut b);
        let effects = b.helper_line(token, parse_helper_line(r#"{"event":"audio-unavailable"}"#).unwrap());
        let [Effect::Event(e)] = effects.as_slice() else { panic!("{effects:?}") };
        assert_eq!((e["audioMode"].as_str(), e["audioNotice"].as_str()), (Some("off"), Some("Audio unavailable for this source")));
        assert!(b.audio_lost(token).is_empty());
    }

    #[test]
    fn helper_config_and_commands_carry_only_the_plan() {
        let mut b = bridge();
        let doc = host(&b);
        let handle = pick(&mut b, source(11, SourceKind::Game, Some(4242)));
        let plan = b.start(doc, &start_payload("s", Some(&handle)), 1).unwrap();
        let config = helper_config(&plan, |k| json!({"window": k}), 99, true);
        assert_eq!(config, json!({"channel": 4, "track": 7, "audioTrack": 9, "audioLane": true, "source": {"window": 11},
            "resolution": 1440, "codec": "av1", "fps": 60, "kbps": 15000, "manual": false, "hdr": false,
            "cursor": false, "maintainFps": true, "audio": {"mode": "app", "pid": 4242}}));
        // The login is not part of the config line.
        assert!(!config.to_string().contains("s3ss"));
        b.helper_published(plan.token, 7, 1);
        b.write_done(plan.token, None, WriteOutcome::Written);
        let mut p = update_payload(&plan.share_id, "r", "audio");
        p["audioMode"] = json!("system");
        let update = b.update(doc, &p, 2).unwrap();
        let line = helper_command(&HelperCommand::Prepare(update.clone()), |k| json!(k), 99);
        assert_eq!(line["op"], "prepare");
        assert_eq!(line["source"], Value::Null);
        assert_eq!(line["audio"], json!({"mode": "system", "exclude": 99}));
        assert_eq!(helper_command::<u32>(&HelperCommand::Abort { seq: 4 }, |k| json!(k), 1), json!({"op": "abort", "seq": 4}));
    }
}

/// One test per blocker of Sol's WP8 native review (round 3). They call only
/// what the round-2 bridge already had (helper lines go through
/// [`parse_helper_line`]), so the same module also runs against the round-2
/// code, where each fails.
#[cfg(test)]
mod review_fixes {
    use super::*;
    use std::collections::{HashMap, HashSet};

    type B = Bridge<u32>;

    pub(super) fn bridge() -> B {
        let mut b = B::new();
        b.set_caps(Caps::from_json(&json!({"codecs": ["av1"], "encoder": "NVENC", "hdr": false})));
        b.set_bundle(Some("https://picker.noise.invalid"));
        b
    }

    pub(super) fn host(b: &B) -> Document {
        b.document(DocumentClass::Host)
    }

    pub(super) fn window(key: u32, pid: u32) -> NativeSource<u32> {
        NativeSource {
            key,
            kind: SourceKind::Window,
            title: format!("Window {key}"),
            width: 2560,
            height: 1440,
            fps: None,
            jpeg: None,
            pid: Some(pid),
        }
    }

    pub(super) fn start(start_id: &str, handle: Option<&str>, audio: &str) -> Value {
        json!({"startId": start_id, "channel": 4, "track": 7, "audioTrack": 9, "pin": "p1n",
            "session": "s3ss", "sourceHandle": handle, "resolution": 1440, "codec": "av1",
            "fps": 60, "kbps": 15000, "mode": "auto", "color": "sdr", "audioMode": audio})
    }

    pub(super) fn change(share_id: &str, request: &str, kind: &str, audio: &str, handle: Option<&str>) -> Value {
        json!({"shareId": share_id, "requestId": request, "change": kind, "sourceHandle": handle,
            "resolution": 1440, "codec": "av1", "fps": 60, "kbps": 15000, "mode": "auto",
            "color": "sdr", "audioMode": audio})
    }

    /// One helper stdout line, as the shell feeds it.
    pub(super) fn line(b: &mut B, token: u64, text: &str) -> Vec<Effect<u32>> {
        parse_helper_line(text).map(|l| b.helper_line(token, l)).unwrap_or_default()
    }

    pub(super) fn events(effects: &[Effect<u32>]) -> Vec<Value> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Event(v) => Some(v.clone()),
                _ => None,
            })
            .collect()
    }

    pub(super) fn replies(effects: &[Effect<u32>]) -> Vec<Value> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Reply { value, .. } => Some(value.clone()),
                _ => None,
            })
            .collect()
    }

    /// Open a picker with frame document `n` listing `chosen`, shown fully
    /// visible from time 0.
    fn framed_picker(b: &mut B, n: u64, chosen: &NativeSource<u32>) -> (String, Document) {
        let picker = b.open_picker(host(b)).unwrap();
        let frame = b.frame_document(n);
        b.frame_message(frame, FramePage::Picker, &json!({"op": "hello"}), 0);
        b.list_sources(frame, vec![chosen.clone()]).unwrap();
        b.frame_message(frame, FramePage::Picker, &json!({"op": "state", "selected": "1", "visible": true}), 0);
        (picker, frame)
    }

    /// The user confirms `chosen` inside the picker frame; the host page then
    /// takes the handle.
    pub(super) fn pick(b: &mut B, n: u64, chosen: NativeSource<u32>) -> String {
        let (picker, frame) = framed_picker(b, n, &chosen);
        b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": "1"}), 1_000);
        let selected = b.select_source(host(b), &picker, 1_000, Some(chosen)).unwrap();
        selected["handle"].as_str().unwrap().to_owned()
    }

    /// Start on `chosen` with `audio`, published as generation 3, written,
    /// first picture and (for audio) the binding reported.
    pub(super) fn live(b: &mut B, chosen: NativeSource<u32>, audio: &str) -> (u64, String) {
        let handle = pick(b, 1, chosen);
        let plan = b.start(host(b), &start("s1", Some(&handle), audio), 5).unwrap();
        b.helper_published(plan.token, 7, 3);
        b.write_done(plan.token, None, WriteOutcome::Written);
        b.helper_picture(plan.token);
        line(b, plan.token, r#"{"event":"audio","state":"bound"}"#);
        (plan.token, plan.share_id)
    }

    /// Update `plan` through prepare, the helper's commit report (`audio`
    /// live or not) and the host write; returns the update's replies.
    pub(super) fn land(b: &mut B, token: u64, seq: u64, audio: bool) -> Vec<Value> {
        let mut effects = b.update_prepared(token, seq, None);
        effects.extend(line(b, token, &format!(r#"{{"event":"committed","seq":{seq},"audio":{audio}}}"#)));
        effects.extend(b.write_done(token, Some(seq), WriteOutcome::Written));
        replies(&effects)
    }

    /// Blocker 1: a trusted confirmation inside the picker frame, never the
    /// host page alone, releases a source.
    #[test]
    fn the_host_page_alone_never_releases_a_source() {
        let mut b = bridge();
        let chosen = window(11, 40);
        let (picker, frame) = framed_picker(&mut b, 1, &chosen);
        // The frame's default selection has been fully visible for 5 s.
        assert!(b.picker_choice(host(&b), &picker, 5_000).is_err());
        assert!(b.select_source(host(&b), &picker, 5_000, Some(chosen.clone())).is_err());
        // A confirmation naming another tile is not this one.
        b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": "2"}), 5_000);
        assert!(b.select_source(host(&b), &picker, 5_000, Some(chosen.clone())).is_err());
        let step = b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": "1"}), 5_000);
        assert_eq!(
            step,
            FrameStep::Effects(vec![Effect::PickerAction(json!({"pickerId": picker, "action": "confirm"}))])
        );
        let selected = b.select_source(host(&b), &picker, 5_000, Some(chosen)).unwrap();
        assert_eq!(selected["title"], "Window 11");
    }

    /// Blocker 2: an update is ready only once the helper switched video and
    /// audio; a replacement audio that fails is reported, never silent.
    #[test]
    fn an_update_is_ready_only_after_the_switch_and_the_audio_binding() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b, window(11, 40), "app");
        let handle = pick(&mut b, 2, window(12, 50));
        let plan = b.update(host(&b), &change(&share_id, "r1", "source", "app", Some(&handle)), 20).unwrap();
        assert_eq!(plan.audio, AudioPlan::App(50));
        b.update_prepared(token, plan.seq, None);
        // The helper switched; the host has not accepted the title yet.
        let effects = line(&mut b, token, &format!(r#"{{"event":"committed","seq":{},"audio":true}}"#, plan.seq));
        assert!(replies(&effects).is_empty(), "ready before the host write: {effects:?}");
        let effects = b.write_done(token, Some(plan.seq), WriteOutcome::Written);
        assert_eq!(replies(&effects), vec![json!({"state": "ready", "title": "Window 12", "audioMode": "app", "sourceRevision": plan.seq})]);
        // The next source's audio cannot start: Off with a notice.
        let handle = pick(&mut b, 3, window(13, 60));
        let plan = b.update(host(&b), &change(&share_id, "r2", "source", "app", Some(&handle)), 21).unwrap();
        let replied = land(&mut b, token, plan.seq, false);
        assert_eq!(
            replied,
            vec![json!({"state": "ready", "title": "Window 13", "audioMode": "off", "appAudioPaused": true, "sourceRevision": plan.seq,
                "audioNotice": "Audio unavailable for this source"})]
        );
    }

    #[test]
    fn h26x_switches_pin_codec_and_report_audio_loss_without_replaying_samples() {
        for codec in ["h264", "h265"] {
            let mut b = bridge();
            b.set_caps(Caps::from_json(&json!({"codecs":["h265","h264"],"encoder":"NVENC"})));
            let handle = pick(&mut b, 1, window(11, 40));
            let mut request = start("s1", Some(&handle), "app");
            request["codec"] = json!(codec);
            let start = b.start(host(&b), &request, 5).unwrap();
            let (token, id) = (start.token, start.share_id);
            b.helper_published(token, 7, 3);
            b.write_done(token, None, WriteOutcome::Written);
            b.helper_picture(token);
            line(&mut b, token, r#"{"event":"audio","state":"bound"}"#);
            let sample = Metrics::from_json(&json!({"codec":codec,"fps":60,"requested_kbps":15000}));
            let shown = events(&b.helper_metrics(token, sample, None));
            assert_eq!(shown[0]["metrics"]["fps"], 60.0);
            let mut quality = change(&id, "q", "quality", "app", None);
            quality["codec"] = json!("auto");
            quality["fps"] = json!(30);
            quality["kbps"] = json!(6000);
            let next = b.update(host(&b), &quality, 20).unwrap();
            assert_eq!(next.settings.codec, codec);
            b.update_prepared(token, next.seq, None);
            let lost = events(&b.audio_lost(token));
            assert!(lost[0].get("metrics").is_none());
            b.update_landed(token, next.seq, false);
            let effects = b.write_done(token, Some(next.seq), WriteOutcome::Written);
            assert_eq!(replies(&effects)[0]["audioMode"], "off");
            assert!(replies(&effects)[0]["audioNotice"].is_string());
            assert!(events(&effects)[0].get("metrics").is_none());
            let handle = pick(&mut b, 2, window(12, 50));
            let mut source = change(&id, "w", "source", "app", Some(&handle));
            source["codec"] = json!("auto");
            let next = b.update(host(&b), &source, 21).unwrap();
            assert_eq!(next.settings.codec, codec);
            assert_eq!(next.audio, AudioPlan::App(50));
            assert_eq!(land(&mut b, token, next.seq, true)[0]["audioMode"], "app");
        }
    }

    /// Blocker 3: App → Off → App on the same window keeps its proven process.
    #[test]
    fn app_audio_returns_on_the_kept_window_after_off() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b, window(11, 4242), "off");
        let plan = b.update(host(&b), &change(&share_id, "r1", "audio", "app", None), 20).unwrap();
        assert_eq!(plan.audio, AudioPlan::App(4242));
        land(&mut b, token, plan.seq, true);
        let plan = b.update(host(&b), &change(&share_id, "r2", "audio", "off", None), 21).unwrap();
        assert_eq!(plan.audio, AudioPlan::Off);
        land(&mut b, token, plan.seq, true);
        let plan = b.update(host(&b), &change(&share_id, "r3", "audio", "app", None), 22).unwrap();
        assert_eq!(plan.audio, AudioPlan::App(4242));
    }

    /// A host that applies the documented check: a write for a root
    /// publication applies only while that generation is open, and
    /// `end_publication` closes it at once.
    #[derive(Default)]
    struct FakeHost {
        open: HashSet<(u64, u64)>,
        titles: HashMap<(u64, u64), String>,
    }

    impl FakeHost {
        fn request(&mut self, write: &PublicationWrite) -> bool {
            let command = write.body()["request"]["command"].clone();
            let id = (command["track"].as_u64().unwrap(), command["generation"].as_u64().unwrap());
            match command["op"].as_str() {
                Some("end_publication") => self.open.remove(&id),
                Some("set_publication") if self.open.contains(&id) => {
                    self.titles.insert(id, command["title"].as_str().unwrap().to_owned());
                    true
                }
                _ => false,
            }
        }
    }

    pub(super) fn writes(effects: &[Effect<u32>]) -> Vec<PublicationWrite> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Write(w) => Some(w.clone()),
                _ => None,
            })
            .collect()
    }

    /// Blocker 4 (as completed in round 4): Stop wins at the host, for the
    /// first write and an update's. The write already sent completes first,
    /// then the fence closes the generation; nothing applies after it.
    #[test]
    fn stop_wins_at_the_host_over_a_write_still_in_flight() {
        let mut b = bridge();
        let mut host_side = FakeHost::default();
        let handle = pick(&mut b, 1, window(11, 40));
        let plan = b.start(host(&b), &start("s1", Some(&handle), "off"), 5).unwrap();
        // The helper joined: generation 3 is open at the host.
        host_side.open.insert((7, 3));
        let held = writes(&b.helper_published(plan.token, 7, 3));
        assert_eq!(held.len(), 1);
        // Stop while the write is still on its way and the helper connected.
        assert!(writes(&b.stop(host(&b), &json!({"startId": "s1"}))).is_empty());
        host_side.request(&held[0]);
        let fence = writes(&b.write_done(plan.token, None, WriteOutcome::Written));
        assert!(fence[0].end);
        host_side.request(&fence[0]);
        assert!(!host_side.request(&held[0]), "a write after the fence must be refused");
        // The same for a live update's write.
        let (token, share_id) = live(&mut b, window(12, 50), "off");
        host_side.open.insert((7, 3));
        let update = b.update(host(&b), &change(&share_id, "r1", "quality", "off", None), 9).unwrap();
        b.update_prepared(token, update.seq, None);
        let held = writes(&line(&mut b, token, &format!(r#"{{"event":"committed","seq":{},"audio":true}}"#, update.seq)));
        assert!(writes(&b.stop(host(&b), &json!({"startId": "s1"}))).is_empty());
        host_side.request(&held[0]);
        let fence = writes(&b.write_done(token, Some(update.seq), WriteOutcome::Written));
        host_side.request(&fence[0]);
        assert!(!host_side.request(&held[0]));
    }

    /// Blocker 10: the first ready reflects the audio binding, or reports the
    /// downgrade explicitly.
    #[test]
    fn ready_waits_for_the_audio_binding_or_reports_the_downgrade() {
        let mut b = bridge();
        let handle = pick(&mut b, 1, window(11, 4242));
        let plan = b.start(host(&b), &start("s1", Some(&handle), "app"), 5).unwrap();
        assert_eq!(plan.audio, AudioPlan::App(4242));
        b.helper_published(plan.token, 7, 3);
        let mut effects = b.write_done(plan.token, None, WriteOutcome::Written);
        effects.extend(line(&mut b, plan.token, r#"{"event":"ready"}"#));
        assert!(events(&effects).is_empty(), "ready before the audio binding: {effects:?}");
        let effects = line(&mut b, plan.token, r#"{"event":"audio","state":"bound"}"#);
        let ready = events(&effects);
        assert_eq!((ready[0]["state"].as_str(), ready[0]["audioMode"].as_str()), (Some("ready"), Some("app")));
        // A binding that fails: ready says Off, with the notice.
        b.stop(host(&b), &json!({"startId": "s1"}));
        let handle = pick(&mut b, 2, window(12, 4343));
        let plan = b.start(host(&b), &start("s2", Some(&handle), "app"), 6).unwrap();
        b.helper_published(plan.token, 7, 4);
        b.write_done(plan.token, None, WriteOutcome::Written);
        line(&mut b, plan.token, r#"{"event":"ready"}"#);
        let ready = events(&line(&mut b, plan.token, r#"{"event":"audio","state":"failed"}"#));
        assert_eq!(ready[0]["state"], "ready");
        assert_eq!(ready[0]["audioMode"], "off");
        assert_eq!(ready[0]["audioNotice"], "Audio unavailable for this source");
    }

    /// Blocker 9 (bridge side): App audio with the Windows picker's null
    /// handle resolves to Off with the notice, at start and on a live change.
    #[test]
    fn app_audio_with_the_system_picker_reports_the_notice() {
        let mut b = bridge();
        let plan = b.start(host(&b), &start("s1", None, "app"), 5).unwrap();
        assert_eq!((plan.source.clone(), plan.audio), (SourcePlan::SystemPicker, AudioPlan::Off));
        b.helper_published(plan.token, 7, 3);
        let mut effects = b.write_done(plan.token, None, WriteOutcome::Written);
        effects.extend(b.helper_picture(plan.token));
        let ready = events(&effects);
        assert_eq!(ready[0]["audioNotice"], APP_AUDIO_UNAVAILABLE);
        let plan = b.update(host(&b), &change(&plan.share_id, "r1", "source", "app", None), 9).unwrap();
        assert_eq!((plan.source.clone(), plan.audio), (Some(SourcePlan::SystemPicker), AudioPlan::Off));
        let replied = land(&mut b, plan.token, plan.seq, true);
        assert_eq!(replied[0]["audioNotice"], APP_AUDIO_UNAVAILABLE);
    }
}

/// Tests for Sol's round 3 review (WP8 native round 4): each fails on the
/// round 3 code.
#[cfg(test)]
mod final_fixes {
    use super::*;
    use super::review_fixes::{bridge, change, events, host, land, line, live, pick, replies, start, window, writes};

    type B = Bridge<u32>;

    /// A transport that sends each write to a host applying the documented
    /// owner check, in the order dispatched, completing them only when told.
    #[derive(Default)]
    struct FakeTransport {
        /// Dispatched and not yet completed, oldest first.
        flight: Vec<PublicationWrite>,
        /// Every dispatch, in order.
        sent: Vec<PublicationWrite>,
        open: std::collections::HashSet<(u64, u64)>,
        titles: Vec<String>,
    }

    impl FakeTransport {
        fn dispatch(&mut self, effects: &[Effect<u32>]) {
            for write in writes(effects) {
                self.sent.push(write.clone());
                self.flight.push(write);
            }
        }

        /// The host processes the oldest write in flight and the reply
        /// reaches the bridge.
        fn complete(&mut self, b: &mut B) -> Vec<Effect<u32>> {
            let write = self.flight.remove(0);
            let command = write.body()["request"]["command"].clone();
            let id = (command["track"].as_u64().unwrap(), command["generation"].as_u64().unwrap());
            let outcome = match command["op"].as_str() {
                Some("end_publication") => {
                    self.open.remove(&id);
                    WriteOutcome::Written
                }
                Some("set_publication") if self.open.contains(&id) => {
                    self.titles.push(command["title"].as_str().unwrap().to_owned());
                    WriteOutcome::Written
                }
                _ => WriteOutcome::Refused("forbidden".into()),
            };
            let effects = b.write_done(write.token, write.update, outcome);
            self.dispatch(&effects);
            effects
        }
    }

    /// Blocker 1: one ordered queue per share. Stop sends its fence only
    /// after the write already sent completed, never beside it, so nothing
    /// can apply for the stopped generation after the fence.
    #[test]
    fn stop_fences_after_the_write_in_flight_and_never_beside_it() {
        let mut b = bridge();
        let mut t = FakeTransport::default();
        let handle = pick(&mut b, 1, window(11, 40));
        let plan = b.start(host(&b), &start("s1", Some(&handle), "off"), 5).unwrap();
        t.open.insert((7, 3));
        let effects = b.helper_published(plan.token, 7, 3);
        t.dispatch(&effects);
        assert_eq!(t.flight.len(), 1);
        // Stop while the first write is on its way, the helper connected.
        let stopped = b.stop(host(&b), &json!({"startId": "s1"}));
        t.dispatch(&stopped);
        assert_eq!(t.flight.len(), 1, "the fence went out beside a write in flight: {:?}", t.flight);
        // The write completes (sent before Stop), then the fence goes out.
        t.complete(&mut b);
        assert_eq!(t.flight.len(), 1);
        assert!(t.flight[0].end, "the fence follows the write");
        t.complete(&mut b);
        assert!(t.flight.is_empty() && !t.open.contains(&(7, 3)));
        // Nothing for the stopped generation was sent after the fence.
        let fence = t.sent.iter().position(|w| w.end).unwrap();
        assert_eq!(fence, t.sent.len() - 1);
    }

    /// Blocker 2: the title and target reach the host only after the helper
    /// reported the video switch and audio binding landed; until then the
    /// reported tuple is the original.
    #[test]
    fn the_title_is_written_only_after_the_switch_landed() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b, window(11, 40), "app");
        let handle = pick(&mut b, 2, window(12, 50));
        let plan = b.update(host(&b), &change(&share_id, "r1", "source", "app", Some(&handle)), 20).unwrap();
        let effects = b.update_prepared(token, plan.seq, None);
        assert!(writes(&effects).is_empty(), "title written before the switch: {effects:?}");
        assert!(effects.contains(&Effect::Helper { token, command: HelperCommand::Commit { seq: plan.seq } }));
        let shown = events(&b.helper_metrics(token, Metrics::default(), None));
        assert_eq!((shown[0]["title"].as_str(), shown[0]["audioMode"].as_str()), (Some("Window 11"), Some("app")));
        let effects = line(&mut b, token, &format!(r#"{{"event":"committed","seq":{},"audio":true}}"#, plan.seq));
        let written = writes(&effects);
        assert_eq!(written.len(), 1);
        assert_eq!((written[0].title.as_str(), written[0].update), ("Window 12", Some(plan.seq)));
        assert!(replies(&effects).is_empty());
        let effects = b.write_done(token, Some(plan.seq), WriteOutcome::Written);
        assert_eq!(replies(&effects), vec![json!({"state": "ready", "title": "Window 12", "audioMode": "app", "sourceRevision": plan.seq})]);
    }

    /// Blocker 4: audio lost after the landing and before the host's
    /// answer: the update resolves from the binding as it is then.
    #[test]
    fn a_late_host_answer_never_hides_an_audio_loss() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b, window(11, 4242), "off");
        let plan = b.update(host(&b), &change(&share_id, "r1", "audio", "app", None), 20).unwrap();
        assert_eq!(plan.audio, AudioPlan::App(4242));
        b.update_prepared(token, plan.seq, None);
        line(&mut b, token, &format!(r#"{{"event":"committed","seq":{},"audio":true}}"#, plan.seq));
        line(&mut b, token, r#"{"event":"audio-unavailable"}"#);
        let effects = b.write_done(token, Some(plan.seq), WriteOutcome::Written);
        assert_eq!(
            replies(&effects),
            vec![json!({"state": "ready", "title": "Window 11", "audioMode": "off", "appAudioPaused": true, "sourceRevision": 0,
                "audioNotice": "Audio unavailable for this source"})]
        );
        let shown = events(&b.helper_metrics(token, Metrics::default(), None));
        assert_eq!(shown[0]["audioMode"], "off");
    }

    /// Blocker 1: writes not yet sent are dropped at Stop, the fence goes
    /// last, and the share's identity is released only after it.
    #[test]
    fn stop_drops_unsent_writes_and_releases_after_the_fence() {
        let mut b = bridge();
        let mut t = FakeTransport::default();
        let handle = pick(&mut b, 1, window(11, 40));
        let plan = b.start(host(&b), &start("s1", Some(&handle), "off"), 5).unwrap();
        t.open.insert((7, 3));
        let first = b.helper_published(plan.token, 7, 3);
        t.dispatch(&first);
        // A second write queued behind the first is never sent after Stop.
        let mut queued = writes(&first)[0].clone();
        queued.title = "late".into();
        assert!(b.send(queued).is_empty());
        let stopped = b.stop(host(&b), &json!({"startId": "s1"}));
        assert!(!stopped.contains(&Effect::Release { token: plan.token }));
        t.dispatch(&stopped);
        let effects = t.complete(&mut b);
        assert!(!effects.contains(&Effect::Release { token: plan.token }), "released before the fence");
        assert!(t.flight[0].end);
        let effects = t.complete(&mut b);
        assert_eq!(effects, vec![Effect::Release { token: plan.token }]);
        assert_eq!(t.titles, vec!["Window 11".to_owned()]);
        assert!(t.sent.iter().all(|w| w.title != "late"));
    }

    /// Blocker 1: Stop and start again: the new start reads the host's
    /// presence (and so reserves its tracks) only after the old fence.
    #[test]
    fn a_new_start_waits_for_the_previous_fence() {
        let mut b = bridge();
        let (token, _) = live(&mut b, window(11, 40), "off");
        let stopped = b.stop(host(&b), &json!({"startId": "s1"}));
        assert!(writes(&stopped)[0].end);
        let handle = pick(&mut b, 2, window(12, 50));
        let next = b.start(host(&b), &start("s2", Some(&handle), "off"), 6).unwrap();
        assert!(!b.may_probe(next.token));
        let effects = b.write_done(token, None, WriteOutcome::Refused("unreachable".into()));
        assert_eq!(effects, vec![Effect::Release { token }, Effect::Probe { token: next.token }]);
        // Without a fence on its way, a start probes at once.
        let mut b = bridge();
        let handle = pick(&mut b, 1, window(11, 40));
        let plan = b.start(host(&b), &start("s1", Some(&handle), "off"), 5).unwrap();
        assert!(b.may_probe(plan.token));
    }

    /// Blocker 3: a lost room retires the selections; a share live in a room
    /// the page keeps goes on.
    #[test]
    fn a_lost_room_retires_selections_and_keeps_a_share_elsewhere() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b, window(11, 40), "off");
        let unused = pick(&mut b, 2, window(12, 50));
        let picker = b.open_picker(host(&b)).unwrap();
        let frame = b.frame_document(3);
        assert!(b.attach_picker_frame(frame));
        assert_eq!(b.retire_selections(host(&b), "another", ""), None);
        let effects = b.retire_selections(host(&b), &share_id, "").unwrap();
        assert_eq!(effects, vec![Effect::Frame { doc: frame, message: json!({"op": "closed"}) }]);
        assert!(!b.picker_open(host(&b), &picker));
        assert!(b.busy());
        let reuse = b.update(host(&b), &change(&share_id, "r1", "source", "off", Some(&unused)), 9);
        assert_eq!(reuse.unwrap_err(), "Source selection expired");
        // The share itself is untouched.
        assert!(!events(&b.helper_metrics(token, Metrics::default(), None)).is_empty());
    }

    #[test]
    fn losing_another_room_preserves_a_pending_start_only_for_its_document() {
        let mut b = bridge();
        let handle = pick(&mut b, 1, window(11, 40));
        let plan = b.start(host(&b), &start("waiting", Some(&handle), "off"), 5).unwrap();
        assert!(b.retire_selections(host(&b), "", "other").is_none());
        assert!(b.retire_selections(b.frame_document(1), "", "waiting").is_none());
        assert!(b.retire_selections(host(&b), "", "waiting").is_some());
        b.helper_published(plan.token, 7, 3);
        let done = b.write_done(plan.token, None, WriteOutcome::Written);
        assert_eq!(replies(&done), vec![json!({"shareId":plan.share_id})]);
    }

    #[test]
    fn muted_game_resume_rechecks_the_committed_picture_and_window() {
        let mut b = bridge();
        let (token, id) = live(&mut b, window(11, 40), "app");
        let off = b.update(host(&b), &change(&id, "mute", "audio", "off", None), 21).unwrap();
        land(&mut b, token, off.seq, true);
        let mut game = window(21, 99);
        game.kind = SourceKind::Game;
        let first = b.auto_switch_source(token, game.clone()).unwrap();
        assert_eq!(first.audio, AudioPlan::Off);
        land(&mut b, token, first.seq, true);
        let status = events(&b.helper_metrics(token, Metrics::default(), None));
        assert_eq!(status[0]["gameAudioAvailable"], true);
        assert_eq!(status[0]["sourceRevision"], first.seq);
        assert!(status[0].get("appAudioPaused").is_none());
        let mut request = change(&id, "game", "audio", "app", None);
        request["sourceRevision"] = json!(first.seq);
        assert!(b.update_checked(host(&b), &request, 22, |_| false).is_err());
        // The very same title, HWND and PID can be followed again. An old
        // action must still expire, including while the new switch lands.
        let next = b.auto_switch_source(token, game).unwrap();
        assert_eq!(next.audio, AudioPlan::Off);
        assert!(b.update(host(&b), &request, 23).is_err());
        land(&mut b, token, next.seq, true);
        assert_eq!(b.update(host(&b), &request, 24).unwrap_err(), "The shared source changed");
        request["sourceRevision"] = json!(next.seq);
        let app = b.update_checked(host(&b), &request, 25, |key| *key == 21).unwrap();
        assert_eq!(app.audio, AudioPlan::App(99));
        let result = land(&mut b, token, app.seq, false);
        assert_eq!(result[0]["audioMode"], "off");
        assert!(result[0]["audioNotice"].is_string());
    }

    #[test]
    fn game_follow_audio_failure_only_applies_to_the_same_process_and_update() {
        let mut b = bridge();
        let (token, _) = live(&mut b, window(11, 40), "app");
        let fail = |seq, reason| HelperLine::UpdateFailed { seq, reason };
        let first = b.auto_switch_source(token, window(21, 99)).unwrap();
        b.helper_line(token, fail(first.seq, UpdateFailure::Audio));
        let restart = b.auto_switch_source(token, window(22, 100)).unwrap();
        assert_eq!(restart.audio, AudioPlan::App(100));
        b.helper_line(token, fail(first.seq, UpdateFailure::Audio));
        b.helper_line(token, fail(restart.seq, UpdateFailure::Source));
        let retry = b.auto_switch_source(token, window(22, 100)).unwrap();
        assert_eq!(retry.audio, AudioPlan::App(100));
    }

    #[test]
    fn game_follow_can_retry_video_after_app_audio_preparation_fails() {
        let mut b = bridge();
        let (token, id) = live(&mut b, window(11, 40), "app");
        let mut game = window(22, 99);
        game.kind = SourceKind::Game;
        let plan = b.auto_switch_source(token, game.clone()).unwrap();
        assert_eq!(plan.audio, AudioPlan::App(99));
        let failed_audio = |seq| HelperLine::UpdateFailed { seq, reason: UpdateFailure::Audio };
        assert!(b.helper_line(token, failed_audio(plan.seq)).is_empty());
        // The normal follow scan has to revalidate the window again.
        let retry = b.auto_switch_source(token, game).unwrap();
        assert_eq!(retry.audio, AudioPlan::Off);
        b.update_prepared(token, retry.seq, None);
        b.helper_line(token, HelperLine::Committed { seq: retry.seq, audio: true });
        let settled = events(&b.write_done(token, Some(retry.seq), WriteOutcome::Written));
        assert_eq!(settled[0]["audioMode"], "off");
        assert_eq!(settled[0]["appAudioPaused"], true);
        assert!(settled[0]["audioNotice"].is_string());
        // A manual retry still needs to open the requested application.
        let explicit = b.update(host(&b), &change(&id, "retry", "audio", "app", None), 21).unwrap();
        assert_eq!(explicit.audio, AudioPlan::App(99));
        assert!(matches!(b.helper_line(token, failed_audio(explicit.seq)).as_slice(),
            [Effect::Reply { ok: false, .. }]));
        let back = b.auto_switch_source(token, window(11, 40)).unwrap();
        assert_eq!(back.audio, AudioPlan::App(40));
    }

    #[test]
    fn game_exit_preserves_app_follow_but_explicit_off_and_lost_system_stay_silent() {
        let mut b = bridge();
        let (token, id) = live(&mut b, window(11, 40), "app");
        let mut game = window(22, 99);
        game.kind = SourceKind::Game;
        let plan = b.auto_switch_source(token, game).unwrap();
        land(&mut b, token, plan.seq, true);
        let lost = events(&b.audio_lost(token));
        assert_eq!(lost[0]["audioMode"], "off");
        assert_eq!(lost[0]["appAudioPaused"], true);
        // A quality edit while waiting for the launcher is not a mute.
        let quality = b.update(host(&b), &change(&id, "q", "quality", "off", None), 21).unwrap();
        assert_eq!(quality.audio, AudioPlan::Off);
        land(&mut b, token, quality.seq, true);
        let back = b.auto_switch_source(token, window(11, 40)).unwrap();
        assert_eq!(back.audio, AudioPlan::App(40));
        land(&mut b, token, back.seq, true);
        let reconnect = b.auto_switch_source(token, window(23, 100)).unwrap();
        assert_eq!(reconnect.audio, AudioPlan::App(100));
        land(&mut b, token, reconnect.seq, true);
        b.audio_lost(token);
        let off = b.update(host(&b), &change(&id, "silence", "audio", "off", None), 22).unwrap();
        let muted = land(&mut b, token, off.seq, true);
        assert!(muted[0].get("appAudioPaused").is_none());
        let silent = b.auto_switch_source(token, window(11, 40)).unwrap();
        assert_eq!(silent.audio, AudioPlan::Off);
        land(&mut b, token, silent.seq, true);
        let system = b.update(host(&b), &change(&id, "pc", "audio", "system", None), 23).unwrap();
        land(&mut b, token, system.seq, true);
        b.audio_lost(token);
        let next = b.auto_switch_source(token, window(24, 101)).unwrap();
        assert_eq!(next.audio, AudioPlan::Off);
    }

    #[test]
    fn auto_switch_source_updates_title_and_app_audio_without_ipc_reply() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b, window(11, 40), "app");
        let game = NativeSource {
            key: 22,
            kind: SourceKind::Game,
            title: "League of Legends (TM) Client".into(),
            width: 1920,
            height: 1080,
            fps: None,
            jpeg: None,
            pid: Some(99),
        };
        let plan = b.auto_switch_source(token, game).expect("auto switch plan");
        assert_eq!(plan.audio, AudioPlan::App(99));
        assert_eq!(plan.change, Change::Source);
        // No second auto-switch while the first is in flight.
        assert!(b.auto_switch_source(token, window(33, 100)).is_none());
        // W8: a concurrent page update gets a specific message instead of a generic collision.
        assert_eq!(
            b.update(host(&b), &change(&share_id, "r-race", "quality", "app", None), 99)
                .unwrap_err(),
            "Switching to the game… try again"
        );
        let commit = b.helper_line(token, HelperLine::Prepared { seq: plan.seq, title: None });
        assert_eq!(commit, vec![Effect::Helper { token, command: HelperCommand::Commit { seq: plan.seq } }]);
        let write = b.helper_line(token, HelperLine::Committed { seq: plan.seq, audio: true });
        assert_eq!(writes(&write).len(), 1);
        assert_eq!(writes(&write)[0].title, "League of Legends (TM) Client");
        let settled = b.write_done(token, Some(plan.seq), WriteOutcome::Written);
        // No IPC reply (auto switch), only a metrics event carrying the new title and audioMode.
        assert!(replies(&settled).is_empty());
        let evs = events(&settled);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0]["title"], "League of Legends (TM) Client");
        assert_eq!(evs[0]["audioMode"], "app");
        assert_eq!(evs[0]["appAudioAvailable"], true);
        assert_eq!(b.active_share_summary(), Some((token, "League of Legends (TM) Client")));
        let quality = b.update(host(&b), &change(&share_id, "quality", "quality", "off", None), 101).unwrap();
        assert_eq!(quality.audio, AudioPlan::App(99));
        assert_eq!(land(&mut b, token, quality.seq, true)[0]["audioMode"], "app");
        let off = b.update(host(&b), &change(&share_id, "mute", "audio", "off", None), 102).unwrap();
        assert_eq!(land(&mut b, token, off.seq, true)[0]["audioMode"], "off");
        let stale = b.update(host(&b), &change(&share_id, "stale", "quality", "system", None), 103).unwrap();
        assert_eq!(stale.audio, AudioPlan::Off);
    }

    /// W3: when process-loopback exclusion fails for system audio, audio stays
    /// off and the page receives a clear notice rather than capturing Noise.
    #[test]
    fn system_audio_failure_downgrades_to_off_with_exclusion_notice() {
        let mut b = bridge();
        let handle = pick(&mut b, 1, window(11, 40));
        let plan = b.start(host(&b), &start("s-sys", Some(&handle), "system"), 5).unwrap();
        assert_eq!(plan.audio, AudioPlan::System);
        b.helper_published(plan.token, 7, 3);
        b.write_done(plan.token, None, WriteOutcome::Written);
        line(&mut b, plan.token, r#"{"event":"ready"}"#);
        let ready = events(&line(&mut b, plan.token, r#"{"event":"audio","state":"failed"}"#));
        assert_eq!(ready[0]["audioMode"], "off");
        assert_eq!(ready[0]["audioNotice"], SYSTEM_AUDIO_UNAVAILABLE);

        // Live switch to system audio that fails reports the same clear notice.
        let upd = b
            .update(host(&b), &change(&plan.share_id, "r-sys", "audio", "system", None), 12)
            .unwrap();
        b.update_prepared(plan.token, upd.seq, None);
        line(&mut b, plan.token, &format!(r#"{{"event":"committed","seq":{},"audio":false}}"#, upd.seq));
        let replied = replies(&b.write_done(plan.token, Some(upd.seq), WriteOutcome::Written));
        assert_eq!(replied[0]["audioMode"], "off");
        assert_eq!(replied[0]["audioNotice"], SYSTEM_AUDIO_UNAVAILABLE);
    }

    #[test]
    fn preview_wanted_reflects_attached_frame_before_helper_launches() {
        let mut b = bridge();
        let handle = pick(&mut b, 1, window(11, 40));
        let plan = b.start(host(&b), &start("s1", Some(&handle), "off"), 5).unwrap();
        assert!(!b.preview_wanted(plan.token));
        let frame = b.frame_document(9);
        let effects = b.attach_preview_visible(frame, true);
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Helper { token, command: HelperCommand::Preview { enabled: true } } if *token == plan.token
        )));
        assert!(b.preview_wanted(plan.token));
    }

    fn pick_audio(b: &mut B, n: u64, chosen: NativeSource<u32>) -> String {
        let picker = b.open_picker_for(host(b), PickerPurpose::Audio).unwrap();
        let frame = b.frame_document(n);
        b.frame_message(frame, FramePage::Picker, &json!({"op": "hello"}), 0);
        b.list_sources(frame, vec![chosen.clone()]).unwrap();
        b.frame_message(frame, FramePage::Picker, &json!({"op": "state", "selected": "1", "visible": true}), 0);
        b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": "1", "purpose": "audio"}), 1_000);
        let selected = b.select_source(host(b), &picker, 1_000, Some(chosen)).unwrap();
        selected["handle"].as_str().unwrap().to_owned()
    }

    #[test]
    fn audio_picker_enforces_purpose_isolation_and_advertises_capability() {
        let mut b = bridge();
        let state = b.streaming_state(host(&b)).unwrap();
        assert_eq!(state["audioSourceSwitch"], json!(true));
        let mut no_bundle = B::new();
        no_bundle.set_caps(Caps::from_json(&json!({"codecs": ["av1"], "encoder": "NVENC"})));
        assert!(no_bundle.streaming_state(host(&no_bundle)).unwrap().get("audioSourceSwitch").is_none());

        // Audio picker sends authoritative `purpose: "audio"` on hello, rejects
        // the video system-picker action, and requires matching `purpose: "audio"`
        // on confirm (rejecting missing or spoofed `video` confirm messages).
        let picker = b.open_picker_for(host(&b), PickerPurpose::Audio).unwrap();
        let frame = b.frame_document(1);
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "hello"}), 0),
            FrameStep::Effects(vec![
                Effect::Frame { doc: frame, message: json!({"op": "bound", "purpose": "audio"}) },
                Effect::PickerAction(json!({"pickerId": picker, "action": "ready"})),
            ])
        );
        assert_eq!(b.picker_purpose(frame), Some(PickerPurpose::Audio));
        let screen = NativeSource {
            key: 1,
            kind: SourceKind::Screen,
            title: "Display 1".into(),
            width: 1920,
            height: 1080,
            fps: None,
            jpeg: None,
            pid: None,
        };
        let no_pid = NativeSource { pid: None, ..window(2, 0) };
        let app = window(3, 555);
        let listed = b.list_sources(frame, vec![screen, no_pid, app.clone()]).unwrap();
        let items = listed["sources"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["title"], "Window 3");
        assert!(items[0].get("pid").is_none() && items[0].get("key").is_none());

        // Audio picker rejects the video system-picker action and accepts `#...&purpose=audio`.
        assert_eq!(
            classify_frame("https://picker.noise.invalid/picker.html#action=apply&purpose=audio", Some("https://picker.noise.invalid")),
            Some(FramePage::Picker)
        );
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "system"}), 0),
            FrameStep::Effects(Vec::new())
        );

        // An audio handle cannot start a video share, and a video handle cannot
        // be used as `audioSourceHandle`. Confirming an audio picker without
        // `"purpose": "audio"` is rejected even when visible and selected.
        b.frame_message(frame, FramePage::Picker, &json!({"op": "state", "selected": "1", "visible": true}), 0);
        let unconfirmed = FrameStep::Effects(vec![Effect::Frame {
            doc: frame,
            message: json!({"op": "unconfirmed"}),
        }]);
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": "1"}), 1_000),
            unconfirmed
        );
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": "1", "purpose": "video"}), 1_000),
            unconfirmed
        );
        assert!(b.select_source(host(&b), &picker, 1_000, Some(app.clone())).is_err());
        assert_eq!(
            b.frame_message(frame, FramePage::Picker, &json!({"op": "confirm", "selected": "1", "purpose": "audio"}), 1_000),
            FrameStep::Effects(vec![Effect::PickerAction(json!({"pickerId": picker, "action": "confirm"}))])
        );
        let audio_handle = b.select_source(host(&b), &picker, 1_000, Some(app)).unwrap()["handle"]
            .as_str()
            .unwrap()
            .to_owned();

        // Conversely, a video picker rejects a confirm claiming `"purpose": "audio"`.
        let vpicker = b.open_picker_for(host(&b), PickerPurpose::Video).unwrap();
        let vframe = b.frame_document(9);
        assert_eq!(
            b.frame_message(vframe, FramePage::Picker, &json!({"op": "hello"}), 0),
            FrameStep::Effects(vec![
                Effect::Frame { doc: vframe, message: json!({"op": "bound", "purpose": "video"}) },
                Effect::PickerAction(json!({"pickerId": vpicker, "action": "ready"})),
            ])
        );
        b.list_sources(vframe, vec![window(4, 666)]).unwrap();
        b.frame_message(vframe, FramePage::Picker, &json!({"op": "state", "selected": "1", "visible": true}), 0);
        assert_eq!(
            b.frame_message(vframe, FramePage::Picker, &json!({"op": "confirm", "selected": "1", "purpose": "audio"}), 1_000),
            FrameStep::Effects(vec![Effect::Frame {
                doc: vframe,
                message: json!({"op": "unconfirmed"}),
            }])
        );
        b.close_picker(host(&b), &vpicker);
        assert_eq!(
            b.start(host(&b), &start("s-bad", Some(&audio_handle), "app"), 1).unwrap_err(),
            "Source selection expired"
        );
        let (token, share_id) = live(&mut b, window(11, 40), "app");
        let video_handle = pick(&mut b, 2, window(12, 50));
        let mut wrong_purpose = change(&share_id, "r-bad", "audio", "app", None);
        wrong_purpose["audioSourceHandle"] = json!(video_handle);
        assert_eq!(
            b.update(host(&b), &wrong_purpose, 20).unwrap_err(),
            "Source selection expired"
        );
        let _ = token;
    }

    #[test]
    fn mid_stream_audio_source_switch_pins_preserves_and_clears_safely() {
        let mut b = bridge();
        let (token, share_id) = live(&mut b, window(11, 40), "app");

        // Pin audio mid-stream to a separate app without changing video source.
        let music = NativeSource {
            title: "Music Player".into(),
            ..window(77, 770)
        };
        let audio_handle = pick_audio(&mut b, 2, music);
        let mut req = change(&share_id, "r-pin", "audio", "app", None);
        req["audioSourceHandle"] = json!(audio_handle);
        let plan = b.update(host(&b), &req, 20).unwrap();
        assert_eq!(plan.source, None);
        assert_eq!(plan.audio, AudioPlan::App(770));
        let replied = land(&mut b, token, plan.seq, true);
        assert_eq!(
            replied,
            vec![json!({
                "state": "ready",
                "title": "Window 11",
                "audioMode": "app",
                "audioSource": "custom",
                "sourceRevision": 0,
                "audioTitle": "Music Player"
            })]
        );

        // Quality edits preserve the pinned custom audio source.
        let mut quality = change(&share_id, "r-q", "quality", "off", None);
        quality["kbps"] = json!(6000);
        let qplan = b.update(host(&b), &quality, 21).unwrap();
        assert_eq!(qplan.audio, AudioPlan::App(770));
        let qrep = land(&mut b, token, qplan.seq, true);
        assert_eq!(qrep[0]["audioSource"], "custom");
        assert_eq!(qrep[0]["audioTitle"], "Music Player");

        // Reject audioSourceHandle on quality / off / system updates.
        let bad_handle = pick_audio(&mut b, 3, window(88, 880));
        for (chg, mode) in [("quality", "app"), ("audio", "off"), ("audio", "system")] {
            let mut bad = change(&share_id, "r-invalid", chg, mode, None);
            bad["audioSourceHandle"] = json!(bad_handle);
            assert_eq!(b.update(host(&b), &bad, 22).unwrap_err(), "Invalid update");
        }

        // Game-follow video switch preserves pinned custom audio rather than clobbering it.
        let follow = b.auto_switch_source(token, window(22, 99)).unwrap();
        assert_eq!(follow.audio, AudioPlan::App(770));
        b.update_prepared(token, follow.seq, None);
        b.helper_line(token, HelperLine::Committed { seq: follow.seq, audio: true });
        let settled = events(&b.write_done(token, Some(follow.seq), WriteOutcome::Written));
        assert_eq!(settled[0]["audioMode"], "app");
        assert_eq!(settled[0]["audioSource"], "custom");
        assert_eq!(settled[0]["audioTitle"], "Music Player");

        // Returning to shared-window audio (audioSourceHandle omitted/null) clears override
        // and follows the current video source PID (99).
        let back = b
            .update(host(&b), &change(&share_id, "r-back", "audio", "app", None), 23)
            .unwrap();
        assert_eq!(back.audio, AudioPlan::App(99));
        let back_rep = land(&mut b, token, back.seq, true);
        assert_eq!(back_rep[0]["audioMode"], "app");
        assert!(back_rep[0].get("audioSource").is_none());
        assert!(back_rep[0].get("audioTitle").is_none());

        // Pin again, then simulate custom audio source process exit -> Off + notice, override cleared.
        let mut pin2 = change(&share_id, "r-pin2", "audio", "app", None);
        pin2["audioSourceHandle"] = json!(bad_handle);
        let p2 = b.update(host(&b), &pin2, 24).unwrap();
        assert_eq!(p2.audio, AudioPlan::App(880));
        land(&mut b, token, p2.seq, true);
        let lost = events(&b.audio_lost(token));
        assert_eq!(lost[0]["audioMode"], "off");
        assert!(lost[0]["audioNotice"].is_string());
        assert!(lost[0].get("audioSource").is_none());
        assert!(lost[0].get("audioTitle").is_none());
        assert!(lost[0].get("appAudioPaused").is_none());

        // Off and System also clear a custom override.
        let h3 = pick_audio(&mut b, 4, window(89, 890));
        let mut pin3 = change(&share_id, "r-pin3", "audio", "app", None);
        pin3["audioSourceHandle"] = json!(h3);
        let p3 = b.update(host(&b), &pin3, 25).unwrap();
        land(&mut b, token, p3.seq, true);
        let sys = b
            .update(host(&b), &change(&share_id, "r-sys", "audio", "system", None), 26)
            .unwrap();
        assert_eq!(sys.audio, AudioPlan::System);
        let sys_rep = land(&mut b, token, sys.seq, true);
        assert_eq!(sys_rep[0]["audioMode"], "system");
        assert!(sys_rep[0].get("audioSource").is_none());
        assert!(sys_rep[0].get("audioTitle").is_none());
    }
}
