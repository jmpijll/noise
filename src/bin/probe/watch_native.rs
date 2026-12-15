//! Private Windows native GPU watch helper commands (`watch-caps` and `watch-native`).
//!
//! * `watch-caps` queries `noise_relay::native_video::decoder::playback_codecs()`
//!   and writes one newline-delimited JSON object: `{"codecs":["h264",...]}`.
//! * `watch-native` reads one bounded newline-delimited JSON request from stdin
//!   (no credentials in argv, files, or logs), joins the requested publication
//!   with `NativeVideoReceiver::watch_publication`, verifies its codec and
//!   generation, opens a single-tile `PresentationSink::open_embedded_playback`
//!   on the supplied marked HWND with safe HDR fallback, and writes only
//!   newline-delimited JSON events (`frame` on the first picture, every second,
//!   and on size changes; `ended` on clean source end). Stdin EOF or a `stop`
//!   line cancels promptly, including during join.

use std::{
    ffi::OsString,
    future::Future,
    io::{BufRead, Read, Write},
    pin::Pin,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail, ensure};
use noise_relay::{
    client::{Login, playback::Publication, publish::VideoColor},
    invite,
    rtc::media::Codec,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

const MAX_REQUEST_BYTES: usize = 8 * 1024;
const MAX_CONTROL_LINE_BYTES: usize = 1024;
#[cfg(any(
    test,
    all(windows, feature = "native-nvidia", feature = "windows-capture")
))]
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
const STDIN_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
const CAPS_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
const JOIN_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
const SINK_OPEN_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(4);
#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
const SINK_FINISH_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Deserialize)]
struct WatchRequest {
    login: Login,
    channel: i64,
    track: u8,
    generation: u64,
    panel: usize,
    codec: Codec,
}

impl WatchRequest {
    fn parse_line(raw: &[u8]) -> Result<Self> {
        ensure!(
            !raw.is_empty() && raw.len() <= MAX_REQUEST_BYTES && raw.ends_with(b"\n"),
            "invalid watch-native stdin request"
        );
        let line = strip_line_framing(raw);
        ensure!(
            !line.contains(&b'\n') && !line.contains(&b'\r'),
            "invalid watch-native stdin request"
        );
        // Never include serde_json's error detail, which can quote input tokens.
        let req: Self =
            serde_json::from_slice(line).map_err(|_| anyhow!("invalid watch-native request"))?;
        req.validate()?;
        Ok(req)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            invite::valid_address(&self.login.address),
            "invalid watch-native address"
        );
        invite::parse_pin(&self.login.pin).map_err(|_| anyhow!("invalid watch-native pin"))?;
        ensure!(
            !self.login.session.trim().is_empty()
                && !self.login.session.bytes().any(|b| b.is_ascii_control()),
            "invalid watch-native session"
        );
        ensure!(self.channel > 0, "invalid watch-native channel");
        ensure!(self.panel != 0, "invalid watch-native panel");
        ensure!(
            is_video_codec(self.codec),
            "unsupported watch-native video codec"
        );
        Ok(())
    }

    fn publication(&self) -> Publication {
        Publication {
            track: self.track,
            generation: self.generation,
        }
    }
}

fn validate_no_args(command: &str, args: &[OsString]) -> Result<()> {
    ensure!(args.is_empty(), "{command} takes no arguments");
    Ok(())
}

fn is_video_codec(codec: Codec) -> bool {
    !matches!(codec, Codec::Opus)
}

fn format_watch_caps(codecs: &[Codec]) -> Value {
    let mut names = Vec::new();
    for &codec in codecs {
        if is_video_codec(codec) {
            let name = codec.name();
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    json!({ "codecs": names })
}

fn verify_codec(expected: Codec, actual: Codec) -> Result<()> {
    ensure!(
        expected == actual,
        "watch-native codec mismatch: expected {}, got {}",
        expected.name(),
        actual.name()
    );
    Ok(())
}

fn strip_line_framing(mut line: &[u8]) -> &[u8] {
    if let Some(rest) = line.strip_suffix(b"\n") {
        line = rest;
    }
    if let Some(rest) = line.strip_suffix(b"\r") {
        line = rest;
    }
    if let Some(rest) = line.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        line = rest;
    }
    line
}

fn is_stop_line(raw: &[u8]) -> bool {
    strip_line_framing(raw) == b"stop"
}

fn read_request_line(reader: &mut impl BufRead, limit: usize) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    reader
        .by_ref()
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut line)
        .map_err(|_| anyhow!("failed reading watch-native stdin request"))?;
    ensure!(
        !line.is_empty() && line.len() <= limit && line.ends_with(b"\n"),
        "invalid or oversized watch-native stdin request"
    );
    Ok(line)
}

/// Drain the remainder of an oversized control line without growing memory.
/// Returns `true` if EOF or an I/O error was encountered before a newline.
fn drain_until_newline(reader: &mut impl BufRead) -> bool {
    let mut scratch = Vec::with_capacity(256);
    loop {
        scratch.clear();
        match reader.by_ref().take(256).read_until(b'\n', &mut scratch) {
            Ok(0) | Err(_) => return true,
            Ok(_) if scratch.ends_with(b"\n") => return false,
            Ok(_) => {}
        }
    }
}

/// Read subsequent control lines from the same buffered stdin reader and invoke
/// `on_stop` as soon as a `"stop"` line, EOF, or read error occurs.
fn watch_stop_lines(reader: &mut impl BufRead, limit: usize, on_stop: impl FnOnce()) {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader
            .by_ref()
            .take((limit + 1) as u64)
            .read_until(b'\n', &mut buf)
        {
            Ok(0) | Err(_) => {
                on_stop();
                return;
            }
            Ok(_) => {
                if buf.ends_with(b"\n") {
                    if is_stop_line(&buf) {
                        on_stop();
                        return;
                    }
                } else if buf.len() <= limit {
                    // Fewer than limit+1 bytes without a newline means EOF was reached.
                    on_stop();
                    return;
                } else if drain_until_newline(reader) {
                    on_stop();
                    return;
                }
            }
        }
    }
}

fn run_stdin_protocol(
    reader: &mut impl BufRead,
    request_tx: oneshot::Sender<Result<Vec<u8>>>,
    stop_tx: watch::Sender<bool>,
) {
    let first = read_request_line(reader, MAX_REQUEST_BYTES);
    let ok = first.is_ok();
    let _ = request_tx.send(first);
    if !ok {
        return;
    }
    watch_stop_lines(reader, MAX_CONTROL_LINE_BYTES, || {
        stop_tx.send_replace(true);
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameEvent {
    width: u32,
    height: u32,
    frames: u64,
}

impl FrameEvent {
    fn to_json(self) -> Value {
        json!({
            "event": "frame",
            "width": self.width,
            "height": self.height,
            "frames": self.frames,
        })
    }
}

fn ended_json() -> Value {
    json!({ "event": "ended" })
}

struct ProgressTracker {
    frames: u64,
    last_emitted_size: Option<(u32, u32)>,
    last_emitted_at: Option<Instant>,
    interval: Duration,
}

impl ProgressTracker {
    fn new(interval: Duration) -> Self {
        Self {
            frames: 0,
            last_emitted_size: None,
            last_emitted_at: None,
            interval,
        }
    }

    fn on_picture(&mut self, size: (u32, u32), now: Instant) -> Option<FrameEvent> {
        self.frames = self.frames.saturating_add(1);
        let should_emit = match self.last_emitted_at {
            None => true,
            Some(last_at) => {
                self.last_emitted_size != Some(size)
                    || now.saturating_duration_since(last_at) >= self.interval
            }
        };
        if !should_emit {
            return None;
        }
        self.last_emitted_size = Some(size);
        self.last_emitted_at = Some(now);
        Some(FrameEvent {
            width: size.0,
            height: size.1,
            frames: self.frames,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputColorChoice {
    Sdr709,
    Pq2020,
}

fn open_with_hdr_safety<S, E, Probe, Open>(
    input_color: VideoColor,
    probe_hdr_output: Probe,
    mut open_sink: Open,
) -> std::result::Result<S, E>
where
    Probe: FnOnce() -> bool,
    Open: FnMut(OutputColorChoice) -> std::result::Result<S, E>,
{
    if input_color == VideoColor::Hdr && probe_hdr_output() {
        if let Ok(sink) = open_sink(OutputColorChoice::Pq2020) {
            return Ok(sink);
        }
        // Embedded panels on an SDR monitor (or outputs that reject PQ) safely
        // fall back to GPU tone-mapped PQ->SDR709 presentation.
        return open_sink(OutputColorChoice::Sdr709);
    }
    open_sink(OutputColorChoice::Sdr709)
}

fn emit_json_line(out: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn replace_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let lower_text = text.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(pos) = lower_text[cursor..].find(&lower_needle) {
        let start = cursor + pos;
        out.push_str(&text[cursor..start]);
        out.push_str(replacement);
        cursor = start + needle.len();
    }
    out.push_str(&text[cursor..]);
    out
}

fn bare_host(address: &str) -> Option<&str> {
    let (host, _port) = address.rsplit_once(':')?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (host.len() >= 3).then_some(host)
}

fn sanitize_message(raw: &str, login: &Login) -> String {
    let mut text = raw.to_owned();
    let host = bare_host(&login.address).unwrap_or("");
    for secret in [
        login.session.as_str(),
        login.pin.as_str(),
        login.invite_hash.as_str(),
        login.address.as_str(),
        host,
    ] {
        if !secret.is_empty() {
            text = replace_case_insensitive(&text, secret, "[redacted]");
        }
    }
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut collapsed = String::with_capacity(cleaned.len().min(240));
    let mut prev_space = false;
    for ch in cleaned.trim().chars() {
        if ch == ' ' {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
        if collapsed.len() >= 240 {
            break;
        }
    }
    collapsed.trim().to_owned()
}

fn sanitized_error(prefix: &str, err: &anyhow::Error, login: &Login) -> anyhow::Error {
    let detail = sanitize_message(&format!("{err:#}"), login);
    if detail.is_empty() {
        anyhow!("{prefix}")
    } else {
        anyhow!("{prefix}: {detail}")
    }
}

async fn run_cancellable<T, F>(
    limit: Duration,
    stop_rx: &mut watch::Receiver<bool>,
    timeout_message: &'static str,
    fut: F,
) -> Result<Option<T>>
where
    F: Future<Output = Result<T>>,
{
    if *stop_rx.borrow() {
        return Ok(None);
    }
    tokio::select! {
        biased;
        _ = stop_rx.wait_for(|v| *v) => Ok(None),
        res = tokio::time::timeout(limit, fut) => match res {
            Ok(inner) => Ok(Some(inner?)),
            Err(_) => bail!("{timeout_message}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionOutcome {
    Ended,
    Stopped { teardown_stalled: bool },
}

#[derive(Debug)]
struct SessionError {
    error: anyhow::Error,
    teardown_stalled: bool,
}

type FinishFuture = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

trait WatchSink {
    fn stopped(&self) -> Pin<Box<dyn Future<Output = ()> + '_>>;
    fn finish(self) -> FinishFuture;
}

#[allow(clippy::too_many_arguments)]
async fn drive_watch_session<S, P, E>(
    mut stop_rx: watch::Receiver<bool>,
    sink: S,
    present_fut: P,
    decode_stop: watch::Sender<bool>,
    mut frame_rx: mpsc::Receiver<FrameEvent>,
    mut emit: E,
    first_frame_timeout: Duration,
    teardown_timeout: Duration,
) -> std::result::Result<SessionOutcome, SessionError>
where
    S: WatchSink,
    P: Future<Output = Result<u64>>,
    E: FnMut(Value) -> Result<()>,
{
    tokio::pin!(present_fut);

    let mut stop_requested = *stop_rx.borrow();
    let mut sink_failed = false;
    let mut first_frame_stalled = false;
    let mut stdout_broken = false;
    let mut present_done: Option<Result<u64>> = None;

    if stop_requested {
        decode_stop.send_replace(true);
    } else {
        let sink_stopped = sink.stopped();
        tokio::pin!(sink_stopped);
        let first_frame_deadline = tokio::time::sleep(first_frame_timeout);
        tokio::pin!(first_frame_deadline);
        let mut latest = None;
        let idle = tokio::time::sleep(PROGRESS_INTERVAL * 2);
        tokio::pin!(idle);
        let mut frames_open = true;

        loop {
            tokio::select! {
                biased;
                frame = frame_rx.recv(), if frames_open => match frame {
                    Some(frame) => {
                        latest = Some(frame);
                        idle.as_mut().reset(tokio::time::Instant::now() + PROGRESS_INTERVAL * 2);
                        if emit(frame.to_json()).is_err() {
                            stdout_broken = true;
                            decode_stop.send_replace(true);
                            break;
                        }
                    }
                    None => frames_open = false,
                },
                _ = stop_rx.wait_for(|v| *v) => {
                    stop_requested = true;
                    decode_stop.send_replace(true);
                    break;
                }
                _ = &mut sink_stopped => {
                    sink_failed = true;
                    decode_stop.send_replace(true);
                    break;
                }
                _ = &mut idle, if latest.is_some() => {
                    // For a static desktop, unchanged counts are a valid reading.
                    // Keep the client informed without requesting a keyframe.
                    idle.as_mut().reset(tokio::time::Instant::now() + PROGRESS_INTERVAL);
                    if let Some(frame) = latest && emit(frame.to_json()).is_err() {
                        stdout_broken = true;
                        decode_stop.send_replace(true);
                        break;
                    }
                }
                _ = &mut first_frame_deadline, if latest.is_none() => {
                    first_frame_stalled = true;
                    decode_stop.send_replace(true);
                    break;
                }
                result = &mut present_fut => {
                    present_done = Some(result);
                    break;
                }
            }
        }
    }

    let mut teardown_stalled = false;
    if present_done.is_none() {
        match tokio::time::timeout(teardown_timeout, &mut present_fut).await {
            Ok(result) => present_done = Some(result),
            Err(_) => teardown_stalled = true,
        }
    }

    if stop_requested {
        let _ = sink.finish().await;
        return Ok(SessionOutcome::Stopped { teardown_stalled });
    }

    if stdout_broken {
        let _ = sink.finish().await;
        return Err(SessionError {
            error: anyhow!("watch-native stdout closed"),
            teardown_stalled,
        });
    }

    if first_frame_stalled {
        let _ = sink.finish().await;
        if *stop_rx.borrow() {
            return Ok(SessionOutcome::Stopped { teardown_stalled });
        }
        return Err(SessionError {
            error: anyhow!("timed out waiting for first decoded video picture"),
            teardown_stalled,
        });
    }

    if sink_failed {
        let sink_res = sink.finish().await;
        if *stop_rx.borrow() {
            return Ok(SessionOutcome::Stopped { teardown_stalled });
        }
        let error = match sink_res {
            Err(err) => err,
            Ok(()) => anyhow!("embedded playback window closed"),
        };
        return Err(SessionError {
            error,
            teardown_stalled,
        });
    }

    // Drain any progress events queued right before `present_fut` resolved.
    while let Ok(frame) = frame_rx.try_recv() {
        if emit(frame.to_json()).is_err() {
            let _ = sink.finish().await;
            return Err(SessionError {
                error: anyhow!("watch-native stdout closed"),
                teardown_stalled,
            });
        }
    }

    match present_done.expect("present_done set on normal completion") {
        Ok(_decoded_count) => {
            let sink_res = sink.finish().await;
            if *stop_rx.borrow() {
                return Ok(SessionOutcome::Stopped { teardown_stalled });
            }
            if let Err(err) = sink_res {
                return Err(SessionError {
                    error: err,
                    teardown_stalled,
                });
            }
            if emit(ended_json()).is_err() {
                return Err(SessionError {
                    error: anyhow!("watch-native stdout closed"),
                    teardown_stalled,
                });
            }
            Ok(SessionOutcome::Ended)
        }
        Err(err) => {
            let _ = sink.finish().await;
            if *stop_rx.borrow() {
                return Ok(SessionOutcome::Stopped { teardown_stalled });
            }
            Err(SessionError {
                error: err,
                teardown_stalled,
            })
        }
    }
}

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
impl WatchSink for noise_relay::native_video::decoder::PresentationSink {
    fn stopped(&self) -> Pin<Box<dyn Future<Output = ()> + '_>> {
        Box::pin(noise_relay::native_video::decoder::PresentationSink::stopped(self))
    }

    fn finish(self) -> FinishFuture {
        Box::pin(async move {
            run_bounded_blocking("watch-native-finish", SINK_FINISH_TIMEOUT, move || {
                self.finish().map(|_| ())
            })
            .await
        })
    }
}

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
async fn run_bounded_blocking<T, F>(name: &'static str, limit: Duration, op: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    use anyhow::Context;
    let (tx, rx) = oneshot::channel();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _ = tx.send(op());
        })
        .with_context(|| format!("spawning {name} worker"))?;
    match tokio::time::timeout(limit, rx).await {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => bail!("{name} worker exited unexpectedly"),
        Err(_) => bail!("{name} timed out"),
    }
}

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
pub async fn caps(args: &[OsString]) -> Result<()> {
    validate_no_args("watch-caps", args)?;
    let codecs = run_bounded_blocking("watch-caps", CAPS_TIMEOUT, || {
        noise_relay::native_video::decoder::PresentationDevice::check_available()?;
        noise_relay::native_video::decoder::playback_codecs()
    })
    .await?;
    let payload = format_watch_caps(&codecs);
    let mut stdout = std::io::stdout().lock();
    emit_json_line(&mut stdout, &payload)?;
    Ok(())
}

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
type StartRequest = oneshot::Receiver<Result<Vec<u8>>>;

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
fn spawn_stdin_reader() -> Result<(StartRequest, watch::Receiver<bool>)> {
    use anyhow::Context;
    let (request_tx, request_rx) = oneshot::channel();
    let (stop_tx, stop_rx) = watch::channel(false);
    std::thread::Builder::new()
        .name("watch-native-stdin".to_owned())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            run_stdin_protocol(&mut stdin, request_tx, stop_tx);
        })
        .context("spawning watch-native stdin reader")?;
    Ok((request_rx, stop_rx))
}

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
pub async fn run(args: &[OsString]) -> Result<()> {
    use noise_relay::{
        client::playback::NativeVideoReceiver,
        native_video::decoder::{PresentationColor, PresentationConfig, PresentationSink, Slot},
    };

    validate_no_args("watch-native", args)?;
    let (request_rx, mut stop_rx) = spawn_stdin_reader()?;

    let raw_request = tokio::time::timeout(STDIN_REQUEST_TIMEOUT, request_rx)
        .await
        .map_err(|_| anyhow!("timed out waiting for watch-native stdin request"))?
        .map_err(|_| anyhow!("watch-native stdin reader closed"))??;
    let request = WatchRequest::parse_line(&raw_request)?;
    drop(raw_request);

    if *stop_rx.borrow() {
        return Ok(());
    }

    let publication = request.publication();
    let receiver = match run_cancellable(
        JOIN_TIMEOUT,
        &mut stop_rx,
        "watch-native join timed out",
        NativeVideoReceiver::watch_publication(&request.login, request.channel, publication),
    )
    .await
    {
        Ok(Some(receiver)) => receiver,
        Ok(None) => return Ok(()),
        Err(err) => {
            return Err(sanitized_error(
                "watch-native join failed",
                &err,
                &request.login,
            ));
        }
    };

    verify_codec(request.codec, receiver.codec)?;

    if *stop_rx.borrow() {
        return Ok(());
    }

    let input_color = receiver.color();
    let track = request.track;
    let panel = request.panel;
    let mut sink = match run_cancellable(
        SINK_OPEN_TIMEOUT,
        &mut stop_rx,
        "opening embedded playback timed out",
        run_bounded_blocking("watch-native-open", SINK_OPEN_TIMEOUT, move || {
            let inputs = [input_color, VideoColor::Sdr];
            let base = PresentationConfig {
                tracks: [track, track],
                pace_buffer_ms: 6,
                ..Default::default()
            };
            open_with_hdr_safety(
                input_color,
                || PresentationSink::active_hdr_output_available().unwrap_or(false),
                |choice| {
                    let color = match choice {
                        OutputColorChoice::Pq2020 => PresentationColor::Pq2020,
                        OutputColorChoice::Sdr709 => PresentationColor::Sdr709,
                    };
                    PresentationSink::open_embedded_playback(
                        PresentationConfig { color, ..base },
                        inputs,
                        panel,
                        1,
                    )
                },
            )
        }),
    )
    .await
    {
        Ok(Some(sink)) => sink,
        Ok(None) => return Ok(()),
        Err(err) => {
            return Err(sanitized_error(
                "watch-native presentation open failed",
                &err,
                &request.login,
            ));
        }
    };

    let tap = sink
        .take_tap(Slot::Left)
        .map_err(|err| sanitized_error("watch-native tap unavailable", &err, &request.login))?;
    let (decode_stop, decode_token) = watch::channel(false);
    let (frame_tx, frame_rx) = mpsc::channel(4);
    let mut tracker = ProgressTracker::new(PROGRESS_INTERVAL);

    let watch_id = receiver.watch_id;
    let counters = receiver.receive_counters();
    let clock = Instant::now();
    let presented = sink.presentation_count(Slot::Left);
    let occluded = sink.presentation_occluded();
    let present_fut = receiver.present_with_progress(tap, decode_token, move |size| {
        if let Some(event) = tracker.on_picture(size, Instant::now()) {
            let _ = frame_tx.try_send(event);
        }
    });

    let emit = |mut value: Value| -> Result<()> {
        if value["event"] == "frame" {
            let (bytes, keys) = counters();
            value["elapsed_ms"] = json!(clock.elapsed().as_millis());
            value["bytes"] = json!(bytes);
            value["keys"] = json!(keys);
            value["presented"] = json!(presented());
            value["occluded"] = json!(occluded());
            if let Some(id) = watch_id {
                value["watch_id"] = json!(id);
            }
        }
        let mut stdout = std::io::stdout().lock();
        emit_json_line(&mut stdout, &value)
    };

    match drive_watch_session(
        stop_rx,
        sink,
        present_fut,
        decode_stop,
        frame_rx,
        emit,
        FIRST_FRAME_TIMEOUT,
        TEARDOWN_TIMEOUT,
    )
    .await
    {
        Ok(SessionOutcome::Ended)
        | Ok(SessionOutcome::Stopped {
            teardown_stalled: false,
        }) => Ok(()),
        Ok(SessionOutcome::Stopped {
            teardown_stalled: true,
        }) => {
            // A wedged Tokio blocking decode thread would otherwise block
            // `#[tokio::main]`'s runtime Drop indefinitely.
            let _ = std::io::stdout().flush();
            std::process::exit(0);
        }
        Err(SessionError {
            error,
            teardown_stalled,
        }) => {
            let clean = sanitized_error("watch-native failed", &error, &request.login);
            if teardown_stalled {
                let _ = std::io::stdout().flush();
                let _ = writeln!(std::io::stderr(), "Error: {clean}");
                let _ = std::io::stderr().flush();
                std::process::exit(1);
            }
            Err(clean)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const TEST_PIN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const TEST_SESSION: &str = "SUPER_SECRET_SESSION_CANARY_991";
    const TEST_ADDRESS: &str = "secret-relay.example.invalid:47990";

    fn sample_request_json(codec: &str) -> String {
        format!(
            "{}\n",
            json!({
                "login": {
                    "address": TEST_ADDRESS,
                    "pin": TEST_PIN,
                    "session": TEST_SESSION,
                },
                "channel": 12,
                "track": 3,
                "generation": 42,
                "panel": 987654,
                "codec": codec,
            })
        )
    }

    struct FakeSink {
        closed_rx: watch::Receiver<bool>,
        finish_result: Result<()>,
    }

    impl FakeSink {
        fn new(finish_result: Result<()>) -> (Self, watch::Sender<bool>) {
            let (tx, rx) = watch::channel(false);
            (
                Self {
                    closed_rx: rx,
                    finish_result,
                },
                tx,
            )
        }
    }

    impl WatchSink for FakeSink {
        fn stopped(&self) -> Pin<Box<dyn Future<Output = ()> + '_>> {
            let mut rx = self.closed_rx.clone();
            Box::pin(async move {
                let _ = rx.wait_for(|v| *v).await;
            })
        }

        fn finish(self) -> FinishFuture {
            let res = self.finish_result;
            Box::pin(async move { res })
        }
    }

    #[test]
    fn watch_caps_formats_one_line_json_and_filters_audio_and_duplicates() {
        let value = format_watch_caps(&[
            Codec::H264,
            Codec::H265,
            Codec::Av1,
            Codec::H264,
            Codec::Opus,
            Codec::Vp8,
            Codec::Vp9,
        ]);
        let mut out = Vec::new();
        emit_json_line(&mut out, &value).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "{\"codecs\":[\"h264\",\"h265\",\"av1\",\"vp8\",\"vp9\"]}\n"
        );
        assert_eq!(text.lines().count(), 1);

        let empty = format_watch_caps(&[]);
        assert_eq!(empty, json!({ "codecs": [] }));
    }

    #[test]
    fn cli_commands_reject_any_arguments() {
        assert!(validate_no_args("watch-caps", &[]).is_ok());
        assert!(validate_no_args("watch-native", &[]).is_ok());
        assert!(validate_no_args("watch-caps", &[OsString::from("--extra")]).is_err());
        assert!(validate_no_args("watch-native", &[OsString::from("-")]).is_err());
        assert!(validate_no_args("watch-native", &[OsString::from("member.json")]).is_err());
    }

    #[test]
    fn watch_request_parses_valid_single_line_with_optional_crlf_and_bom() {
        let req = WatchRequest::parse_line(sample_request_json("h265").as_bytes()).unwrap();
        assert_eq!(req.login.address, TEST_ADDRESS);
        assert_eq!(req.login.pin, TEST_PIN);
        assert_eq!(req.login.session, TEST_SESSION);
        assert_eq!(req.channel, 12);
        assert_eq!(req.track, 3);
        assert_eq!(req.generation, 42);
        assert_eq!(req.panel, 987654);
        assert_eq!(req.codec, Codec::H265);
        assert_eq!(
            req.publication(),
            Publication {
                track: 3,
                generation: 42
            }
        );

        let mut bom_crlf = vec![0xEF, 0xBB, 0xBF];
        bom_crlf.extend_from_slice(
            sample_request_json("hevc")
                .trim_end_matches('\n')
                .as_bytes(),
        );
        bom_crlf.extend_from_slice(b"\r\n");
        let req = WatchRequest::parse_line(&bom_crlf).unwrap();
        assert_eq!(req.codec, Codec::H265);

        for (name, expected) in [
            ("h264", Codec::H264),
            ("h265", Codec::H265),
            ("av1", Codec::Av1),
            ("vp8", Codec::Vp8),
            ("vp9", Codec::Vp9),
        ] {
            let req = WatchRequest::parse_line(sample_request_json(name).as_bytes()).unwrap();
            assert_eq!(req.codec, expected);
        }
    }

    #[test]
    fn watch_request_rejects_invalid_and_oversized_inputs_without_leaking_secrets() {
        let no_newline = sample_request_json("h265");
        let no_newline = no_newline.trim_end_matches('\n').as_bytes();
        let bad_cases: Vec<Vec<u8>> = vec![
            Vec::new(),
            no_newline.to_vec(),
            format!("not-json-{TEST_SESSION}-{TEST_PIN}\n").into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": TEST_ADDRESS, "pin": TEST_PIN, "session": TEST_SESSION },
                    "channel": 0, "track": 1, "generation": 1, "panel": 100, "codec": "h264"
                })
            )
            .into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": TEST_ADDRESS, "pin": TEST_PIN, "session": TEST_SESSION },
                    "channel": -5, "track": 1, "generation": 1, "panel": 100, "codec": "h264"
                })
            )
            .into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": TEST_ADDRESS, "pin": TEST_PIN, "session": TEST_SESSION },
                    "channel": 1, "track": 1, "generation": 1, "panel": 0, "codec": "h264"
                })
            )
            .into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": TEST_ADDRESS, "pin": TEST_PIN, "session": TEST_SESSION },
                    "channel": 1, "track": 1, "generation": 1, "panel": 100, "codec": "opus"
                })
            )
            .into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": TEST_ADDRESS, "pin": "not-a-pin", "session": TEST_SESSION },
                    "channel": 1, "track": 1, "generation": 1, "panel": 100, "codec": "h264"
                })
            )
            .into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": "bad-address", "pin": TEST_PIN, "session": TEST_SESSION },
                    "channel": 1, "track": 1, "generation": 1, "panel": 100, "codec": "h264"
                })
            )
            .into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": TEST_ADDRESS, "pin": TEST_PIN, "session": "   " },
                    "channel": 1, "track": 1, "generation": 1, "panel": 100, "codec": "h264"
                })
            )
            .into_bytes(),
            format!(
                "{}\n",
                json!({
                    "login": { "address": TEST_ADDRESS, "pin": TEST_PIN, "session": "abc\ndef" },
                    "channel": 1, "track": 1, "generation": 1, "panel": 100, "codec": "h264"
                })
            )
            .into_bytes(),
        ];

        for case in bad_cases {
            let err = WatchRequest::parse_line(&case).err().expect("must reject");
            let msg = format!("{err:?}");
            assert!(!msg.contains(TEST_SESSION), "leaked session: {msg}");
            assert!(!msg.contains(TEST_PIN), "leaked pin: {msg}");
            assert!(!msg.contains(TEST_ADDRESS), "leaked address: {msg}");
        }

        let mut oversized = vec![b'a'; MAX_REQUEST_BYTES + 16];
        oversized.push(b'\n');
        assert!(read_request_line(&mut Cursor::new(&oversized), MAX_REQUEST_BYTES).is_err());
        assert!(WatchRequest::parse_line(&oversized).is_err());
    }

    #[test]
    fn verify_codec_enforces_exact_match() {
        assert!(verify_codec(Codec::H265, Codec::H265).is_ok());
        let err = verify_codec(Codec::H265, Codec::Av1)
            .unwrap_err()
            .to_string();
        assert!(err.contains("h265") && err.contains("av1"), "{err}");
    }

    #[test]
    fn stdin_protocol_triggers_stop_on_stop_line_crlf_eof_and_oversized_noise() {
        // Immediate EOF after request line (e.g. parent closed stdin during join).
        let input = sample_request_json("h264");
        let (req_tx, req_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        run_stdin_protocol(&mut Cursor::new(input.as_bytes()), req_tx, stop_tx);
        let raw = req_rx.blocking_recv().unwrap().unwrap();
        assert!(WatchRequest::parse_line(&raw).is_ok());
        assert!(*stop_rx.borrow(), "EOF must trigger stop");

        // Explicit CRLF stop after unknown and oversized control lines.
        let mut noisy = sample_request_json("av1").into_bytes();
        noisy.extend_from_slice(b"ignore-me\n");
        noisy.extend(std::iter::repeat_n(b'x', MAX_CONTROL_LINE_BYTES + 500));
        noisy.extend_from_slice(b"\n\xEF\xBB\xBFstop\r\n");
        let (req_tx, req_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        run_stdin_protocol(&mut Cursor::new(&noisy), req_tx, stop_tx);
        let raw = req_rx.blocking_recv().unwrap().unwrap();
        assert!(WatchRequest::parse_line(&raw).is_ok());
        assert!(*stop_rx.borrow(), "stop line must trigger stop");

        // Line without trailing newline followed by EOF triggers stop.
        let mut bare_stop = sample_request_json("vp8").into_bytes();
        bare_stop.extend_from_slice(b"stop");
        let (req_tx, _req_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        run_stdin_protocol(&mut Cursor::new(&bare_stop), req_tx, stop_tx);
        assert!(*stop_rx.borrow());
    }

    #[test]
    fn progress_tracker_emits_first_picture_every_second_and_on_size_changes() {
        let t0 = Instant::now();
        let mut tracker = ProgressTracker::new(PROGRESS_INTERVAL);

        // First picture emits immediately with frames=1.
        assert_eq!(
            tracker.on_picture((1920, 1080), t0),
            Some(FrameEvent {
                width: 1920,
                height: 1080,
                frames: 1
            })
        );
        // Pictures within the first second at same size do not emit.
        assert_eq!(
            tracker.on_picture((1920, 1080), t0 + Duration::from_millis(16)),
            None
        );
        assert_eq!(
            tracker.on_picture((1920, 1080), t0 + Duration::from_millis(999)),
            None
        );
        // At 1.000s elapsed, emit with cumulative frames=4.
        assert_eq!(
            tracker.on_picture((1920, 1080), t0 + Duration::from_millis(1000)),
            Some(FrameEvent {
                width: 1920,
                height: 1080,
                frames: 4
            })
        );
        // Size change emits immediately even though only 100ms elapsed.
        assert_eq!(
            tracker.on_picture((1280, 720), t0 + Duration::from_millis(1100)),
            Some(FrameEvent {
                width: 1280,
                height: 720,
                frames: 5
            })
        );
        // Next 1s window is measured from the size-change emit.
        assert_eq!(
            tracker.on_picture((1280, 720), t0 + Duration::from_millis(2050)),
            None
        );
        assert_eq!(
            tracker.on_picture((1280, 720), t0 + Duration::from_millis(2100)),
            Some(FrameEvent {
                width: 1280,
                height: 720,
                frames: 7
            })
        );

        let line = FrameEvent {
            width: 2560,
            height: 1440,
            frames: 120,
        }
        .to_json();
        assert_eq!(
            line,
            json!({"event": "frame", "width": 2560, "height": 1440, "frames": 120})
        );
        assert_eq!(ended_json(), json!({"event": "ended"}));
    }

    #[test]
    fn hdr_safety_selects_pq_with_sdr_fallback_and_skips_probe_for_sdr() {
        for input in [VideoColor::Sdr, VideoColor::Unspecified] {
            let mut probed = false;
            let mut attempts = Vec::new();
            let chosen = open_with_hdr_safety(
                input,
                || {
                    probed = true;
                    true
                },
                |choice| -> Result<OutputColorChoice> {
                    attempts.push(choice);
                    Ok(choice)
                },
            )
            .unwrap();
            assert!(!probed, "SDR input must not probe HDR displays");
            assert_eq!(chosen, OutputColorChoice::Sdr709);
            assert_eq!(attempts, vec![OutputColorChoice::Sdr709]);
        }

        // HDR input on SDR-only machine opens directly as Sdr709 (tone-mapped PQ->SDR).
        let mut attempts = Vec::new();
        let chosen = open_with_hdr_safety(
            VideoColor::Hdr,
            || false,
            |choice| -> Result<OutputColorChoice> {
                attempts.push(choice);
                Ok(choice)
            },
        )
        .unwrap();
        assert_eq!(chosen, OutputColorChoice::Sdr709);
        assert_eq!(attempts, vec![OutputColorChoice::Sdr709]);

        // HDR input when HDR output is active and succeeds uses Pq2020.
        let mut attempts = Vec::new();
        let chosen = open_with_hdr_safety(
            VideoColor::Hdr,
            || true,
            |choice| -> Result<OutputColorChoice> {
                attempts.push(choice);
                Ok(choice)
            },
        )
        .unwrap();
        assert_eq!(chosen, OutputColorChoice::Pq2020);
        assert_eq!(attempts, vec![OutputColorChoice::Pq2020]);

        // HDR input when embedded panel is on an SDR monitor falls back cleanly to Sdr709.
        let mut attempts = Vec::new();
        let chosen = open_with_hdr_safety(
            VideoColor::Hdr,
            || true,
            |choice| -> Result<OutputColorChoice> {
                attempts.push(choice);
                if choice == OutputColorChoice::Pq2020 {
                    bail!("presentation window is outside an active 10-bit PQ output");
                }
                Ok(choice)
            },
        )
        .unwrap();
        assert_eq!(chosen, OutputColorChoice::Sdr709);
        assert_eq!(
            attempts,
            vec![OutputColorChoice::Pq2020, OutputColorChoice::Sdr709]
        );

        // If both PQ and SDR fail (e.g. invalid panel), the error surfaces.
        let err = open_with_hdr_safety(
            VideoColor::Hdr,
            || true,
            |_| -> Result<()> { bail!("the playback host panel is unavailable") },
        );
        assert!(err.is_err());
    }

    #[test]
    fn sanitize_error_scrubs_credentials_and_collapses_lines() {
        let login = Login {
            address: TEST_ADDRESS.to_owned(),
            pin: TEST_PIN.to_owned(),
            invite_hash: "INVITE_HASH_CANARY".to_owned(),
            session: TEST_SESSION.to_owned(),
            transport: Default::default(),
        };
        let raw_err = anyhow!(
            "DNS lookup failed for secret-relay.example.invalid\nconnect to {TEST_ADDRESS}\nwith pin {} and session {TEST_SESSION} ({})",
            TEST_PIN.to_ascii_uppercase(),
            "INVITE_HASH_CANARY"
        );
        let clean = sanitized_error("watch-native join failed", &raw_err, &login);
        let rendered = format!("{clean:?}");
        assert!(
            !rendered.contains("secret-relay.example.invalid"),
            "{rendered}"
        );
        assert!(!rendered.contains(TEST_ADDRESS), "{rendered}");
        assert!(!rendered.contains(TEST_PIN), "{rendered}");
        assert!(
            !rendered.contains(&TEST_PIN.to_ascii_uppercase()),
            "{rendered}"
        );
        assert!(!rendered.contains(TEST_SESSION), "{rendered}");
        assert!(!rendered.contains("INVITE_HASH_CANARY"), "{rendered}");
        assert!(!rendered.contains('\n'), "must be single line: {rendered}");
    }

    #[tokio::test]
    async fn session_emits_frames_then_ended_on_clean_source_end() {
        let (_stop_tx, stop_rx) = watch::channel(false);
        let (decode_stop, _decode_token) = watch::channel(false);
        let (frame_tx, frame_rx) = mpsc::channel(4);
        let (sink, _close_sink) = FakeSink::new(Ok(()));

        frame_tx
            .try_send(FrameEvent {
                width: 1920,
                height: 1080,
                frames: 1,
            })
            .unwrap();
        frame_tx
            .try_send(FrameEvent {
                width: 1280,
                height: 720,
                frames: 45,
            })
            .unwrap();
        drop(frame_tx);

        let mut lines = Vec::new();
        let outcome = drive_watch_session(
            stop_rx,
            sink,
            async { Ok(45) },
            decode_stop,
            frame_rx,
            |v| {
                lines.push(v);
                Ok(())
            },
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        assert_eq!(outcome, SessionOutcome::Ended);
        assert_eq!(
            lines,
            vec![
                json!({"event": "frame", "width": 1920, "height": 1080, "frames": 1}),
                json!({"event": "frame", "width": 1280, "height": 720, "frames": 45}),
                json!({"event": "ended"}),
            ]
        );
    }

    #[tokio::test]
    async fn session_stops_cleanly_on_stdin_stop_without_ended_event() {
        let (stop_tx, stop_rx) = watch::channel(false);
        let (decode_stop, mut decode_token) = watch::channel(false);
        let (frame_tx, frame_rx) = mpsc::channel(4);
        let (sink, _close_sink) = FakeSink::new(Err(anyhow!("panel already closed")));

        frame_tx
            .try_send(FrameEvent {
                width: 1920,
                height: 1080,
                frames: 1,
            })
            .unwrap();

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            stop_tx.send_replace(true);
        });

        let mut lines = Vec::new();
        let outcome = drive_watch_session(
            stop_rx,
            sink,
            async move {
                let _ = decode_token.wait_for(|v| *v).await;
                Ok(1)
            },
            decode_stop,
            frame_rx,
            |v| {
                lines.push(v);
                Ok(())
            },
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            SessionOutcome::Stopped {
                teardown_stalled: false
            }
        );
        assert_eq!(
            lines,
            vec![json!({"event": "frame", "width": 1920, "height": 1080, "frames": 1})]
        );
    }

    #[tokio::test]
    async fn join_cancels_promptly_on_stop_during_join() {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            stop_tx.send_replace(true);
        });
        let started = Instant::now();
        let result: Result<Option<()>> = run_cancellable(
            Duration::from_secs(5),
            &mut stop_rx,
            "join timed out",
            std::future::pending(),
        )
        .await;
        assert_eq!(result.unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(1));

        // Already-signalled stop cancels before even polling the join future.
        let result: Result<Option<()>> = run_cancellable(
            Duration::from_secs(5),
            &mut stop_rx,
            "join timed out",
            async { bail!("should not run") },
        )
        .await;
        assert_eq!(result.unwrap(), None);
    }

    #[tokio::test]
    async fn session_fails_promptly_on_first_frame_stall_and_never_emits_ended() {
        let (_stop_tx, stop_rx) = watch::channel(false);
        let (decode_stop, mut decode_token) = watch::channel(false);
        let (_frame_tx, frame_rx) = mpsc::channel(4);
        let (sink, _close_sink) = FakeSink::new(Ok(()));

        let mut lines = Vec::new();
        let err = drive_watch_session(
            stop_rx,
            sink,
            async move {
                let _ = decode_token.wait_for(|v| *v).await;
                Ok(0)
            },
            decode_stop,
            frame_rx,
            |v| {
                lines.push(v);
                Ok(())
            },
            Duration::from_millis(40),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();

        assert!(!err.teardown_stalled);
        assert!(err.error.to_string().contains("first decoded"));
        assert!(lines.is_empty());
    }

    #[tokio::test]
    async fn session_allows_static_stream_after_first_frame() {
        let (_stop_tx, stop_rx) = watch::channel(false);
        let (decode_stop, _decode_token) = watch::channel(false);
        let (frame_tx, frame_rx) = mpsc::channel(4);
        let (sink, _close_sink) = FakeSink::new(Ok(()));

        frame_tx
            .try_send(FrameEvent {
                width: 1920,
                height: 1080,
                frames: 1,
            })
            .unwrap();

        let mut lines = Vec::new();
        let outcome = drive_watch_session(
            stop_rx,
            sink,
            async move {
                // Stay idle past the 40ms first-frame timeout after picture #1.
                tokio::time::sleep(Duration::from_millis(80)).await;
                drop(frame_tx);
                Ok(1)
            },
            decode_stop,
            frame_rx,
            |v| {
                lines.push(v);
                Ok(())
            },
            Duration::from_millis(40),
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        assert_eq!(outcome, SessionOutcome::Ended);
        assert_eq!(
            lines,
            vec![
                json!({"event": "frame", "width": 1920, "height": 1080, "frames": 1}),
                json!({"event": "ended"}),
            ]
        );
    }

    #[tokio::test]
    async fn session_fails_on_sink_closed_or_decoder_error_without_ended() {
        // Case 1: decoder/network error.
        let (_stop_tx, stop_rx) = watch::channel(false);
        let (decode_stop, _decode_token) = watch::channel(false);
        let (_frame_tx, frame_rx) = mpsc::channel(4);
        let (sink, _close_sink) = FakeSink::new(Ok(()));
        let mut lines = Vec::new();
        let err = drive_watch_session(
            stop_rx,
            sink,
            async { bail!("decoder failed") },
            decode_stop,
            frame_rx,
            |v| {
                lines.push(v);
                Ok(())
            },
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(err.error.to_string().contains("decoder failed"));
        assert!(lines.is_empty());

        // Case 2: presentation sink died mid-playback.
        let (_stop_tx, stop_rx) = watch::channel(false);
        let (decode_stop, mut decode_token) = watch::channel(false);
        let (_frame_tx, frame_rx) = mpsc::channel(4);
        let (sink, close_sink) = FakeSink::new(Err(anyhow!("DXGI device lost")));
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            close_sink.send_replace(true);
        });
        let mut lines = Vec::new();
        let err = drive_watch_session(
            stop_rx,
            sink,
            async move {
                let _ = decode_token.wait_for(|v| *v).await;
                Ok(0)
            },
            decode_stop,
            frame_rx,
            |v| {
                lines.push(v);
                Ok(())
            },
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(err.error.to_string().contains("DXGI device lost"));
        assert!(lines.is_empty());
    }

    #[tokio::test]
    async fn session_bounds_wedged_teardown_and_marks_stalled() {
        let (stop_tx, stop_rx) = watch::channel(false);
        stop_tx.send_replace(true);
        let (decode_stop, _ignored) = watch::channel(false);
        let (_frame_tx, frame_rx) = mpsc::channel(4);
        let (sink, _close_sink) = FakeSink::new(Ok(()));

        let started = Instant::now();
        let outcome = drive_watch_session(
            stop_rx,
            sink,
            std::future::pending(),
            decode_stop,
            frame_rx,
            |_| Ok(()),
            Duration::from_secs(2),
            Duration::from_millis(40),
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            SessionOutcome::Stopped {
                teardown_stalled: true
            }
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
