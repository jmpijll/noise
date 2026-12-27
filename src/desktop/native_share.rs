//! Native NVENC capture helpers (`noise-probe.exe`), launched hidden.
//!
//! * [`Helper`]: the v1 streaming bridge (WP8). `share-native` shares the
//!   source chosen in the app's catalogue or the Windows system picker,
//!   reports typed JSON lines and takes live-change commands; the share
//!   transaction itself lives in `crate::share_bridge`.
//! * [`probe_caps`]: what this machine can encode, for `getState().streaming`.
//! * [`write_publication`]: `streaming.set_publication` for a native share,
//!   through the page's own authenticated `/api/v1/request` path.
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::{
        io::{AsHandle, AsRawHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Arc, Condvar, Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tao::event_loop::EventLoopProxy;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{UserEvent, config::url_origin, share_sources::SourceKey};
use crate::share_bridge::{self, Caps, PublicationWrite, StartPlan, WriteOutcome};
use crate::share_bridge::pause_ack::{PauseAck, SECOND, awake_ticks};

pub(super) fn helper() -> Option<PathBuf> {
    let path = std::env::current_exe()
        .ok()?
        .with_file_name("noise-probe.exe");
    path.is_file().then_some(path)
}

/// The native endpoint a host advertises in presence (`native_port`, and
/// `native_host` when its owner configured one). Hosts before rc.3 say
/// nothing: the app then uses the default port on the server's host name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct NativeEndpoint {
    pub host: Option<String>,
    pub port: Option<u16>,
}

/// The default native port (`NOISE_NATIVE_PUBLIC_ADDR` unset on a stock host).
const DEFAULT_NATIVE_PORT: u16 = 47990;

impl NativeEndpoint {
    /// Read from a presence reply; anything invalid is ignored.
    pub fn from_presence(reply: &Value) -> Self {
        let result = &reply["result"];
        let port = result["native_port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0);
        let host = result["native_host"]
            .as_str()
            .filter(|h| {
                h.parse::<std::net::IpAddr>().is_ok()
                    || crate::invite::valid_address(&format!("{h}:{}", port.unwrap_or(DEFAULT_NATIVE_PORT)))
            })
            .map(str::to_owned);
        Self { host, port }
    }
}

/// The native share's address: the host's advertised endpoint (rc.3 F-07),
/// else the active server's host name on the default port. Only for the
/// active server's own page.
pub(super) fn relay_address_at(active: &str, origin: &str, endpoint: &NativeEndpoint) -> Result<String> {
    let active_origin = url_origin(active).context("No active server")?;
    ensure!(
        url_origin(origin).as_ref() == Some(&active_origin)
            && !matches!(
                active_origin.as_str(),
                "http://noise.localhost" | "https://noise.localhost"
            ),
        "Choose the active Noise server first"
    );
    let uri = active_origin.parse::<wry::http::Uri>()?;
    let web_host = uri.host().context("Missing active server hostname")?;
    let port = endpoint.port.filter(|p| *p != 0).unwrap_or(DEFAULT_NATIVE_PORT);
    // An advertised host must be one the app may send to: not port 0,
    // unspecified, multicast, broadcast, or (unless the server itself is on
    // this machine) loopback or a localhost name. The same rules as the
    // reachability test's (`health::probe::unsafe_target`). Otherwise the
    // server's own host name is used.
    let server_is_local = crate::health::loopback_host(web_host);
    let host = endpoint
        .host
        .as_deref()
        .filter(|h| advertised_host_allowed(h, port, server_is_local))
        .unwrap_or(web_host);
    // An IPv6 literal takes brackets with a port.
    if host.contains(':') && !host.starts_with('[') {
        Ok(format!("[{host}]:{port}"))
    } else {
        Ok(format!("{host}:{port}"))
    }
}

fn advertised_host_allowed(host: &str, port: u16, server_is_local: bool) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<std::net::IpAddr>() {
        Ok(ip) => crate::health::probe::unsafe_target(std::net::SocketAddr::new(ip, port), server_is_local).is_none(),
        Err(_) => {
            let name = bare.trim_end_matches('.').to_ascii_lowercase();
            let localhost = name == "localhost" || name.ends_with(".localhost");
            port != 0 && (!localhost || server_is_local)
        }
    }
}

/// Called once if a write to the helper's stdin fails.
type WriteFailed = Box<dyn FnOnce() + Send + 'static>;

/// Lines a helper's stdin may have queued, at most (WP14 round 2): a helper
/// that stops reading holds this many lines and no more, and the next
/// command fails the share. The start's two lines fit with room to spare;
/// a live helper reads each command as it comes.
const HELPER_QUEUE: usize = 16;

/// Lines for a helper's stdin, written in order on their own thread (WP14
/// item 26): a helper that stops reading never blocks the caller (the UI
/// thread). The first failed write calls `failed` and ends the writer;
/// later sends then fail at once. A full queue refuses the line
/// ([`HELPER_QUEUE`]). Dropping the sender closes the input once the
/// queued lines are written.
fn spawn_writer<W: Write + Send + 'static>(
    mut output: W,
    failed: Option<WriteFailed>,
    capacity: usize,
) -> mpsc::SyncSender<Vec<u8>> {
    let (sender, lines) = mpsc::sync_channel::<Vec<u8>>(capacity);
    thread::spawn(move || {
        for line in lines {
            let written = output
                .write_all(&line)
                .and_then(|()| output.write_all(b"\n"))
                .and_then(|()| output.flush());
            if written.is_err() {
                if let Some(failed) = failed {
                    failed();
                }
                return;
            }
        }
    });
    sender
}

/// A hidden helper process. Dropping it asks it to stop, then kills it.
pub(super) struct Process {
    child: Child,
    input: Option<mpsc::SyncSender<Vec<u8>>>,
}

impl Process {
    /// Spawn `noise-probe.exe <args>` and queue `lines` for its stdin.
    /// `failed` hears of a failed write (once). Its diagnostics go to the
    /// desktop log with `secrets` (the login it was given) redacted.
    pub(super) fn spawn(
        origin: &str,
        args: &[String],
        lines: &[Vec<u8>],
        failed: Option<WriteFailed>,
        secrets: Vec<String>,
    ) -> Result<(Self, ChildStdout)> {
        // The helper must check the actual DNS answers before connecting.
        // Only the trusted page origin can grant the loopback exception.
        let uri = origin.parse::<wry::http::Uri>()?;
        let local = crate::health::loopback_host(uri.host().context("Missing active host")?);
        let mut child = Command::new(helper().context("Native capture helper is missing")?)
            .env(crate::client::HELPER_ORIGIN, if local { "local" } else { "remote" })
            .args(args)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Couldn’t start screen capture.")?;
        let stderr = child
            .stderr
            .take()
            .context("Missing native capture diagnostics")?;
        // The helper's diagnostics (which can include remote errors) go to
        // the local desktop log only, never into web content.
        let source = format!("probe {} pid {}", args.first().map_or("", String::as_str), child.id());
        log_diagnostics(stderr, source, secrets);
        let stdout = child
            .stdout
            .take()
            .context("Missing native capture output")?;
        let stdin = child.stdin.take().context("Missing native capture input")?;
        let mut process = Self {
            input: Some(spawn_writer(stdin, failed, HELPER_QUEUE)),
            child,
        };
        for line in lines {
            process.send_raw(line)?;
        }
        Ok((process, stdout))
    }

    /// Queue one line, never waiting: fails once a write failed (the
    /// writer ended) or when [`HELPER_QUEUE`] lines wait already.
    fn send_raw(&mut self, line: &[u8]) -> Result<()> {
        let input = self.input.as_ref().context("Missing native capture input")?;
        input.try_send(line.to_vec()).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => anyhow::anyhow!("Native capture is not reading its commands"),
            mpsc::TrySendError::Disconnected(_) => anyhow::anyhow!("Native capture input closed"),
        })
    }

    fn wait(&mut self) -> bool {
        let status = self.child.wait();
        if !status.as_ref().is_ok_and(|s| s.success()) {
            let detail = match &status {
                Ok(s) => s
                    .code()
                    .map(format_exit_code)
                    .unwrap_or_else(|| format!("{s:?}")),
                Err(err) => err.to_string(),
            };
            super::log::line("probe", &format!("pid {} exited: {detail}", self.child.id()));
        }
        status.is_ok_and(|status| status.success())
    }
}

/// Copy a helper's stderr to the desktop log, line by line, on its own
/// thread, with `secrets` redacted.
fn log_diagnostics(stderr: impl std::io::Read + Send + 'static, source: String, secrets: Vec<String>) {
    thread::spawn(move || {
        let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
        drain_lines(stderr, |line| super::log::line(&source, &super::log::redact(line, &secrets)));
    });
}

/// The longest stderr line logged; the rest of a longer one is dropped.
const DIAGNOSTIC_LINE: usize = 4096;

/// Read `input` to its end, calling `each` for every non-blank line (bytes
/// that are not UTF-8 replaced, at most `DIAGNOSTIC_LINE` bytes kept per
/// line). Reading never stops early on bad bytes: a helper blocked on a full
/// stderr pipe would stall.
pub(super) fn drain_lines(input: impl std::io::Read, mut each: impl FnMut(&str)) {
    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    let mut done = false;
    while !done {
        line.clear();
        loop {
            let (used, found) = match reader.fill_buf() {
                Ok([]) => {
                    done = true;
                    break;
                }
                Ok(buf) => {
                    let end = buf.iter().position(|b| *b == b'\n');
                    let take = end.unwrap_or(buf.len());
                    let room = DIAGNOSTIC_LINE.saturating_sub(line.len());
                    line.extend_from_slice(&buf[..take.min(room)]);
                    end.map_or((buf.len(), false), |at| (at + 1, true))
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    done = true;
                    break;
                }
            };
            reader.consume(used);
            if found {
                break;
            }
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches('\r');
        if !text.trim().is_empty() {
            each(text);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        if let Some(input) = self.input.take() {
            let _ = input.try_send(b"stop".to_vec());
        }
        let deadline = Instant::now() + Duration::from_millis(750);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn login_line(address: &str, pin: &str, session: &str) -> Result<Vec<u8>> {
    let login = serde_json::to_vec(&json!({"address": address, "pin": pin, "session": session}))?;
    ensure!(
        !pin.is_empty() && !session.is_empty() && login.len() < 4096,
        "Invalid native login"
    );
    Ok(login)
}

/// How the helper names a catalogue source.
pub(super) fn source_json(key: &SourceKey) -> Value {
    match key {
        SourceKey::Window { hwnd, pid } => json!({"window": hwnd, "pid": pid}),
        SourceKey::Display { device } => json!({"display": device}),
    }
}

/// Choose the root process tree to exclude from whole-system loopback.
///
/// Noise's web client plays all call voices, chimes, soundboard clips and
/// watched streams through WebView2's AudioService, which is a child of the
/// WebView2 browser process (`BrowserProcessId`). That browser process is not
/// always a descendant of `Noise.exe` (e.g. brokered or restarted hosts),
/// while `Noise.exe` itself plays no audio. Excluding the WebView2 browser
/// process tree therefore reliably strips Noise's own audio from whole-system
/// loopback; if `BrowserProcessId` is unavailable, fall back to `Noise.exe`.
pub(super) fn audio_exclude_pid(webview: &wry::WebView) -> u32 {
    use wry::WebViewExtWindows;
    let mut browser_pid = 0u32;
    // SAFETY: COM query on wry's live ICoreWebView2 on the UI thread.
    let ok = unsafe { webview.webview().BrowserProcessId(&mut browser_pid) }.is_ok();
    resolve_audio_exclude_pid(
        ok.then_some(browser_pid).filter(|&p| p != 0),
        std::process::id(),
    )
}

fn resolve_audio_exclude_pid(webview_browser_pid: Option<u32>, noise_pid: u32) -> u32 {
    webview_browser_pid.filter(|&p| p != 0).unwrap_or(noise_pid)
}

#[derive(Clone, Copy)]
struct PauseDeadline {
    seq: u64,
    due: u64,
}

/// Requests arrive in deadline order. The helper records a contiguous
/// sequence under the gate lock, so the watchdog can run arbitrarily late
/// without confusing a late read with a late closure.
fn watch_pauses(
    ack: &PauseAck,
    requests: impl IntoIterator<Item = PauseDeadline>,
    mut now: impl FnMut() -> u64,
    mut wait: impl FnMut(Duration),
    terminate: impl FnOnce(),
) {
    for PauseDeadline { seq, due } in requests {
        loop {
            let left = due.saturating_sub(now());
            if ack.confirmed(seq) {
                break;
            }
            if left == 0 {
                terminate();
                return;
            }
            // Recheck the active-time clock after a wait interrupted by sleep.
            wait(Duration::from_nanos(left * 100));
        }
    }
}

fn pause_watchdog(child: &Child, ack: PauseAck) -> Result<mpsc::Sender<PauseDeadline>> {
    let handle = child.as_handle().try_clone_to_owned()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        watch_pauses(
            &ack,
            rx,
            awake_ticks,
            thread::sleep,
            || {
                // SAFETY: this is a duplicate of the exact child process handle,
                // independent of the UI, the blocked pipe and possible PID reuse.
                let result = unsafe {
                    windows::Win32::System::Threading::TerminateProcess(
                        windows::Win32::Foundation::HANDLE(handle.as_raw_handle()), 1,
                    )
                };
                super::log::line("share", if result.is_ok() {
                    "native pause unconfirmed for 1 s, stopped capture helper"
                } else {
                    "native pause unconfirmed for 1 s, capture helper already exited or kill failed"
                });
            },
        );
    });
    Ok(tx)
}

/// A v1 share's helper.
pub(super) struct Helper {
    process: Process,
    pause_watch: mpsc::Sender<PauseDeadline>,
    pause_seq: u64,
    pause_requested: bool,
}

impl Helper {
    /// Launch the helper; `audio_lane`: the host advertises streaming v1;
    /// `endpoint`: where the host takes native media; `exclude_pid`: process
    /// tree excluded from whole-system loopback (WebView2 browser process).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        plan: &StartPlan<SourceKey>,
        active: &str,
        origin: &str,
        audio_lane: bool,
        endpoint: &NativeEndpoint,
        exclude_pid: u32,
        initially_paused: bool,
        pause_on_minimize: bool,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Result<Self> {
        let address = relay_address_at(active, origin, endpoint)?;
        let login = login_line(&address, &plan.pin, &plan.session)?;
        if plan.audio == share_bridge::AudioPlan::System {
            super::log::line(
                "share",
                &format!(
                    "system loopback excluding pid {exclude_pid} (noise pid {})",
                    std::process::id()
                ),
            );
        }
        let mut config_val = share_bridge::helper_config(
            plan,
            source_json,
            exclude_pid,
            audio_lane,
        );
        if initially_paused {
            config_val["paused"] = json!(true);
        }
        config_val["pauseOnMinimize"] = json!(pause_on_minimize);
        let (ack, id) = PauseAck::create()?;
        config_val["pauseAck"] = json!(id);
        let config = serde_json::to_vec(&config_val)?;
        let args = ["share-native".to_owned(), "-".to_owned()];
        let token = plan.token;
        let failed: WriteFailed = Box::new({
            let proxy = proxy.clone();
            move || {
                let _ = proxy.send_event(UserEvent::ShareHelperWriteFailed(token));
            }
        });
        let secrets = vec![plan.pin.clone(), plan.session.clone()];
        let (process, stdout) = Process::spawn(active, &args, &[login, config], Some(failed), secrets)?;
        let pause_watch = pause_watchdog(&process.child, ack)?;
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(raw) = serde_json::from_str::<Value>(&line)
                    && raw["event"] == "minimized"
                {
                    if let Some(minimized) = raw["minimized"].as_bool()
                        && proxy.send_event(UserEvent::ShareMinimized { token, minimized }).is_err()
                    {
                        return;
                    }
                    continue;
                }
                let Some(line) = share_bridge::parse_helper_line(&line) else {
                    continue;
                };
                if proxy
                    .send_event(UserEvent::ShareHelper { token, line })
                    .is_err()
                {
                    return;
                }
            }
            let _ = proxy.send_event(UserEvent::ShareHelperExit(token));
        });
        Ok(Self { process, pause_watch, pause_seq: 0, pause_requested: false })
    }

    pub fn pause(&mut self, paused: bool) -> Result<()> {
        if paused && self.pause_requested {
            return Ok(());
        }
        self.pause_seq += 1;
        self.pause_requested = paused;
        let seq = self.pause_seq;
        // Arm before queuing the write. A wedged stdin must spend the same
        // one-second budget as a helper that never confirms.
        let due = awake_ticks() + SECOND;
        if paused && self.pause_watch.send(PauseDeadline { seq, due }).is_err() {
            let _ = self.process.child.kill();
            anyhow::bail!("Native pause watchdog ended");
        }
        let result = self.send(&json!({"op": "pause", "seq": seq, "paused": paused, "due": due}));
        if result.is_err() {
            let _ = self.process.child.kill();
        }
        result
    }

    /// Queue a command. A full queue or a closed input is an error now; a
    /// write that fails later comes back as `UserEvent::ShareHelperWriteFailed`.
    pub fn send(&mut self, command: &Value) -> Result<()> {
        self.process.send_raw(&serde_json::to_vec(command)?)
    }

    pub fn wait(&mut self) -> bool {
        self.process.wait()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CapsExit {
    Exited(Option<i32>),
    KilledAfterTimeout,
}

fn format_exit_code(code: i32) -> String {
    let raw = code as u32;
    if raw >= 0x8000_0000 {
        format!("0x{raw:08x}")
    } else {
        code.to_string()
    }
}

pub(super) fn wait_or_kill(child: &mut Child, grace: Duration) -> CapsExit {
    if !grace.is_zero() {
        let deadline = Instant::now() + grace;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return CapsExit::Exited(status.code());
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    CapsExit::KilledAfterTimeout
}

fn interpret_caps_probe(
    line: Option<&str>,
    exit: CapsExit,
) -> std::result::Result<Caps, String> {
    let Some(line) = line else {
        return Err("timed out after 8s".to_owned());
    };
    match exit {
        CapsExit::KilledAfterTimeout => {
            return Err("did not exit cleanly after reporting capabilities".to_owned());
        }
        CapsExit::Exited(Some(0)) => {}
        CapsExit::Exited(Some(code)) => {
            return Err(format!("exited with status {}", format_exit_code(code)));
        }
        CapsExit::Exited(None) => {
            return Err("exited with unknown status".to_owned());
        }
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("produced no capability output".to_owned());
    }
    let json = serde_json::from_str::<Value>(trimmed)
        .map_err(|_| "produced invalid capability JSON".to_owned())?;
    Caps::from_json(&json).ok_or_else(|| "produced unsupported capability payload".to_owned())
}

/// Ask the helper what this machine can encode (an NVENC session test, no
/// capture). `None` when the helper is missing or the GPU cannot.
pub(super) fn probe_caps(adapter: mpsc::Sender<Option<(i32, u32)>>) -> Option<Caps> {
    let Some(path) = helper() else {
        super::log::line("probe", "share-caps skipped: noise-probe.exe is missing");
        return None;
    };
    let mut child = match Command::new(path)
        .arg("share-caps")
        .arg("--webview-adapter")
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            super::log::line("probe", &format!("share-caps failed to launch: {error}"));
            return None;
        }
    };
    if let Some(stderr) = child.stderr.take() {
        log_diagnostics(stderr, "probe share-caps".into(), Vec::new());
    }
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let line = read_probe(BufReader::new(stdout), adapter);
        let _ = tx.send(line);
    });
    let line = rx.recv_timeout(Duration::from_secs(8)).ok();
    // Let a finished helper tear down its CUDA/NVENC process state cleanly
    // instead of hard-killing it immediately after stdout flushes.
    let grace = if line.is_some() {
        Duration::from_secs(1)
    } else {
        Duration::ZERO
    };
    let exit = wait_or_kill(&mut child, grace);
    match interpret_caps_probe(line.as_deref(), exit) {
        Ok(caps) => Some(caps),
        Err(reason) => {
            super::log::line(
                "probe",
                &format!("share-caps unavailable ({reason}); using browser capture"),
            );
            None
        }
    }
}

// Keep a single-line caps response from an older helper intact. Accept
// only two integers from the extra line, never arbitrary browser flags.
pub(super) fn read_probe(
    mut reader: impl BufRead,
    adapter: mpsc::Sender<Option<(i32, u32)>>,
) -> String {
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    if let Some(value) = line.strip_prefix("webview-adapter ") {
        let _ = adapter.send(serde_json::from_str(value.trim()).ok());
        line.clear();
        let _ = reader.read_line(&mut line);
    }
    line
}

/// Write a native share's committed title and target to the active host
/// with the page's pin and session, on a worker thread; the outcome comes
/// back as `UserEvent::ShareWrite` for the bridge to check identity again.
/// One pinned `/api/v1/request` exchange with the active server, on the
/// calling (worker) thread. `None`: no server, unreachable or not JSON.
pub(super) fn host_request(url: Option<&str>, pin: &str, body: &Value) -> Option<Value> {
    let body = serde_json::to_vec(body).ok()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let (_, data) = rt
        .block_on(crate::health::exchange_with(
            url?,
            Some(body),
            "application/json",
            256 * 1024,
            Some(pin),
        ))
        .ok()?;
    serde_json::from_slice(&data).ok()
}

pub(super) fn api_url(active: &str) -> Option<String> {
    url_origin(active).map(|origin| format!("{origin}{}", crate::web::API_PATH))
}

/// Read the room's presence for share `token` and report whether the host
/// advertises streaming v1 and where it takes native media
/// (`UserEvent::ShareHost`). An unreachable host counts as stock; the
/// helper's own join then reports the failure.
pub(super) fn probe_host(
    active: &str,
    plan: &StartPlan<SourceKey>,
    proxy: EventLoopProxy<UserEvent>,
) {
    let url = api_url(active);
    let (token, pin) = (plan.token, plan.pin.clone());
    let body = share_bridge::presence_body(&plan.session, plan.channel);
    thread::spawn(move || {
        let reply = host_request(url.as_deref(), &pin, &body);
        let streaming = reply.as_ref().is_some_and(share_bridge::advertises_streaming);
        let endpoint = reply.as_ref().map(NativeEndpoint::from_presence).unwrap_or_default();
        let _ = proxy.send_event(UserEvent::ShareHost { token, streaming, endpoint });
    });
}

pub(super) fn write_publication(
    active: &str,
    write: PublicationWrite,
    proxy: EventLoopProxy<UserEvent>,
) {
    let url = api_url(active);
    thread::spawn(move || {
        let outcome = match url {
            None => WriteOutcome::Refused("no_server".into()),
            Some(url) => match host_request(Some(&url), &write.pin, &write.body()) {
                Some(reply) => WriteOutcome::from_reply(&reply),
                None => WriteOutcome::Refused("unreachable".into()),
            },
        };
        let _ = proxy.send_event(UserEvent::ShareWrite {
            token: write.token,
            update: write.update,
            outcome,
        });
    });
}

/// Request body for `streaming.set_paused` on `/api/v1/request`, matching the
/// wire protocol used by the Mac app (`src/product/streaming.rs`).
pub(super) fn set_paused_body(
    session: &str,
    channel: i64,
    track: u8,
    generation: u64,
    paused: bool,
) -> Value {
    json!({
        "session": session,
        "request": {
            "area": "streaming",
            "command": {
                "op": "set_paused",
                "channel": channel,
                "track": track,
                "generation": generation,
                "paused": paused,
            }
        }
    })
}

/// Outcome of one `streaming.set_paused` host request (N1b I4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PauseReplyOutcome {
    /// Server accepted the command and updated live paused state.
    Accepted,
    /// Older server does not understand `streaming.set_paused`; stop retrying
    /// and rely on the local B1 pause gate.
    Unsupported,
    /// Transient transport, busy or server error; retry with backoff.
    Retry,
}

pub(super) fn classify_pause_reply(reply: Option<&Value>) -> PauseReplyOutcome {
    let Some(reply) = reply else {
        return PauseReplyOutcome::Retry;
    };
    if reply.get("ok") == Some(&Value::Bool(true)) {
        return PauseReplyOutcome::Accepted;
    }
    match reply.get("error").and_then(Value::as_str) {
        Some("invalid_request" | "unknown_area" | "unsupported" | "unsupported_command") => {
            PauseReplyOutcome::Unsupported
        }
        _ => PauseReplyOutcome::Retry,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PauseTarget {
    pub track: u8,
    pub generation: u64,
    pub paused: bool,
}

#[derive(Default)]
struct PauseSlot {
    desired: Option<PauseTarget>,
    seq: u64,
    stopped: bool,
}

const PAUSE_BACKOFFS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
];

/// Confirmed, coalescing `streaming.set_paused` sender for one share (N1b I4).
///
/// Records a state as sent only after the server accepts it (`ok: true`),
/// retries transient failures with bounded backoff while always sending the
/// newest desired state (never sending an older state after a newer one), and
/// stops retrying when an older server returns a clear unsupported error.
pub(super) struct PauseWriteQueue {
    gate: Arc<(Mutex<PauseSlot>, Condvar)>,
}

impl PauseWriteQueue {
    pub fn spawn(active: &str, pin: String, session: String, channel: i64) -> Option<Self> {
        let url = api_url(active)?;
        let gate = Arc::new((Mutex::new(PauseSlot::default()), Condvar::new()));
        let worker_gate = Arc::clone(&gate);
        thread::spawn(move || {
            run_pause_worker(
                worker_gate,
                &PAUSE_BACKOFFS,
                move |target| {
                    let body = set_paused_body(
                        &session,
                        channel,
                        target.track,
                        target.generation,
                        target.paused,
                    );
                    let reply = host_request(Some(&url), &pin, &body);
                    let outcome = classify_pause_reply(reply.as_ref());
                    if outcome == PauseReplyOutcome::Unsupported {
                        super::log::line(
                            "share",
                            "host does not support streaming.set_paused; relying on local pause gate",
                        );
                    }
                    outcome
                },
            );
        });
        Some(Self { gate })
    }

    pub fn set_desired(&self, target: PauseTarget) {
        let (lock, cvar) = &*self.gate;
        let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.desired != Some(target) {
            slot.desired = Some(target);
            slot.seq = slot.seq.wrapping_add(1);
            cvar.notify_one();
        }
    }
}

impl Drop for PauseWriteQueue {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.gate;
        let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
        slot.stopped = true;
        cvar.notify_one();
    }
}

fn run_pause_worker(
    gate: Arc<(Mutex<PauseSlot>, Condvar)>,
    backoffs: &[Duration],
    mut send: impl FnMut(PauseTarget) -> PauseReplyOutcome,
) {
    let (lock, cvar) = &*gate;
    let mut confirmed: Option<PauseTarget> = None;
    let mut unsupported = false;
    let mut attempt: usize = 0;
    loop {
        let (target, sent_seq) = {
            let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if slot.stopped {
                    return;
                }
                if !unsupported
                    && let Some(target) = slot.desired
                    && confirmed != Some(target)
                {
                    break (target, slot.seq);
                }
                slot = cvar.wait(slot).unwrap_or_else(PoisonError::into_inner);
            }
        };
        match send(target) {
            PauseReplyOutcome::Accepted => {
                confirmed = Some(target);
                attempt = 0;
            }
            PauseReplyOutcome::Unsupported => {
                unsupported = true;
            }
            PauseReplyOutcome::Retry => {
                // The relay may already have applied this write. Even a return
                // to the previously confirmed value now needs a fresh ACK.
                confirmed = None;
                let wait = backoffs
                    .get(attempt)
                    .or_else(|| backoffs.last())
                    .copied()
                    .unwrap_or(Duration::from_secs(1));
                attempt = attempt.saturating_add(1);
                let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
                if !slot.stopped && slot.seq == sent_seq {
                    let (next, _) = cvar
                        .wait_timeout(slot, wait)
                        .unwrap_or_else(PoisonError::into_inner);
                    slot = next;
                }
                if slot.seq != sent_seq {
                    // A newer state arrived while backing off: reset backoff
                    // and send the newest state immediately.
                    attempt = 0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_capture_uses_only_the_active_server_host() {
        let relay_address = |active: &str, origin: &str| relay_address_at(active, origin, &NativeEndpoint::default());
        let active = "https://room.example:4433/client/#invite";
        assert_eq!(
            relay_address(active, "https://room.example:4433/client/").unwrap(),
            "room.example:47990"
        );
        assert!(relay_address(active, "https://room.example/").is_err());
        assert!(relay_address(active, "https://other.example/").is_err());
        assert!(relay_address(super::super::LAUNCHER_URL, super::super::LAUNCHER_URL).is_err());
    }

    /// rc.3 F-07. The host's advertised native endpoint, not a fixed port.
    #[test]
    fn native_share_uses_the_advertised_endpoint() {
        let active = "https://room.example/client/";
        let at = |reply: Value| relay_address_at(active, active, &NativeEndpoint::from_presence(&reply)).unwrap();
        assert_eq!(at(json!({"ok": true, "result": {"native_port": 47991}})), "room.example:47991");
        assert_eq!(
            at(json!({"ok": true, "result": {"native_port": 5000, "native_host": "media.example"}})),
            "media.example:5000"
        );
        assert_eq!(at(json!({"ok": true, "result": {"native_port": 5000, "native_host": "2001:db8::7"}})), "[2001:db8::7]:5000");
        // Review finding: never a target the app must not send to, unless
        // the server itself is on this machine (then loopback is fine).
        for bad in ["::1", "127.0.0.1", "localhost", "LOCALHOST.", "media.localhost", "0.0.0.0", "::", "224.0.0.1", "ff02::1", "255.255.255.255", "::ffff:127.0.0.1"] {
            assert_eq!(
                at(json!({"ok": true, "result": {"native_port": 5000, "native_host": bad}})),
                "room.example:5000",
                "{bad}"
            );
        }
        let local = "http://127.0.0.1:8080/client/";
        let at_local = |reply: Value| relay_address_at(local, local, &NativeEndpoint::from_presence(&reply)).unwrap();
        assert_eq!(at_local(json!({"ok": true, "result": {"native_port": 5000, "native_host": "::1"}})), "[::1]:5000");
        assert_eq!(at_local(json!({"ok": true, "result": {"native_port": 5000, "native_host": "localhost"}})), "localhost:5000");
        assert_eq!(at_local(json!({"ok": true, "result": {"native_port": 5000, "native_host": "0.0.0.0"}})), "127.0.0.1:5000");
        // A stock host, or nonsense: the default.
        assert_eq!(at(json!({"ok": true, "result": {}})), "room.example:47990");
        assert_eq!(at(json!({"ok": true, "result": {"native_port": 0, "native_host": "bad host!"}})), "room.example:47990");
        assert_eq!(at(json!({"ok": true, "result": {"native_port": 70000}})), "room.example:47990");
        // Never for another server's page.
        let endpoint = NativeEndpoint::from_presence(&json!({"ok": true, "result": {"native_port": 47991}}));
        assert!(relay_address_at(active, "https://other.example/", &endpoint).is_err());
    }

    /// Review finding (F-01): a byte that is not UTF-8 never stops the
    /// stderr drain, and a very long line is cut, not held whole.
    #[test]
    fn stderr_is_drained_past_bad_bytes_and_long_lines() {
        let mut input = b"first\r\nbad \xff\xfe byte\n\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', DIAGNOSTIC_LINE * 3));
        input.extend_from_slice(b"\nlast");
        let mut seen = Vec::new();
        drain_lines(&input[..], |line| seen.push(line.to_owned()));
        assert_eq!(seen.len(), 4, "{:?}", seen.iter().map(String::len).collect::<Vec<_>>());
        assert_eq!(seen[0], "first");
        assert_eq!(seen[1], "bad \u{fffd}\u{fffd} byte");
        assert_eq!(seen[2].len(), DIAGNOSTIC_LINE);
        assert_eq!(seen[3], "last");
    }

    /// WP14 item 26. Helper writes never block the caller, stay in order,
    /// and a failed write is reported once; later sends then fail.
    #[test]
    fn helper_writes_leave_the_caller_and_report_failures() {
        use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};
        /// A pipe whose reader stalls until released, then fails after
        /// `ok` writes.
        struct Pipe {
            gate: Arc<Mutex<()>>,
            seen: Arc<Mutex<Vec<u8>>>,
            ok: usize,
        }
        impl Write for Pipe {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                drop(self.gate.lock().unwrap());
                if self.ok == 0 {
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                }
                self.ok -= 1;
                self.seen.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (gate, seen, failures) = (Arc::new(Mutex::new(())), Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
        let held = gate.lock().unwrap();
        let failed: WriteFailed = Box::new({
            let failures = failures.clone();
            move || {
                failures.fetch_add(1, Ordering::SeqCst);
            }
        });
        // Two lines (four writes: each line and its newline) go through.
        let sender = spawn_writer(Pipe { gate: gate.clone(), seen: seen.clone(), ok: 4 }, Some(failed), HELPER_QUEUE);
        let started = Instant::now();
        for line in [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()] {
            sender.send(line).unwrap();
        }
        assert!(started.elapsed() < Duration::from_millis(100), "a stalled reader blocked the caller");
        drop(held);
        let end = Instant::now() + Duration::from_secs(5);
        while failures.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < end, "the failed write was never reported");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(seen.lock().unwrap().as_slice(), b"one\ntwo\n");
        assert!(sender.send(b"four".to_vec()).is_err(), "sends fail once the writer ended");
        assert_eq!(failures.load(Ordering::SeqCst), 1);
    }

    /// WP14 round 2 (blocker 6). A helper that stops reading holds a fixed
    /// number of lines: past it, admission is refused at once (the shell
    /// then fails the share), never by blocking or growing.
    #[test]
    fn a_wedged_helper_holds_a_bounded_queue() {
        use std::sync::{Arc, Mutex};
        struct Wedged(Arc<Mutex<()>>);
        impl Write for Wedged {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                drop(self.0.lock().unwrap());
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let sender = spawn_writer(Wedged(gate.clone()), None, HELPER_QUEUE);
        let started = Instant::now();
        let mut admitted = 0;
        let refused = loop {
            match sender.try_send(format!("{{\"op\":\"prepare\",\"seq\":{admitted}}}").into_bytes()) {
                Ok(()) => admitted += 1,
                Err(error) => break error,
            }
            assert!(admitted <= HELPER_QUEUE + 1, "the queue grew past its bound");
        };
        assert!(matches!(refused, mpsc::TrySendError::Full(_)));
        // The queue, plus at most the line the writer took and is stuck on.
        assert!((HELPER_QUEUE..=HELPER_QUEUE + 1).contains(&admitted), "{admitted}");
        assert!(started.elapsed() < Duration::from_millis(500), "admission waited");
        drop(held);
    }

    #[test]
    fn set_paused_body_matches_server_streaming_command() {
        let body = set_paused_body("sess-1", 42, 7, 3, true);
        assert_eq!(body["session"], "sess-1");
        assert_eq!(body["request"]["area"], "streaming");
        assert_eq!(body["request"]["command"]["op"], "set_paused");
        assert_eq!(body["request"]["command"]["channel"], 42);
        assert_eq!(body["request"]["command"]["track"], 7);
        assert_eq!(body["request"]["command"]["generation"], 3);
        assert_eq!(body["request"]["command"]["paused"], true);
        assert_eq!(classify_pause_reply(Some(&json!({"ok": true}))), PauseReplyOutcome::Accepted);
        assert_eq!(
            classify_pause_reply(Some(&json!({"ok": false, "error": "invalid_request"}))),
            PauseReplyOutcome::Unsupported
        );
        assert_eq!(
            classify_pause_reply(Some(&json!({"ok": false, "error": "server_busy"}))),
            PauseReplyOutcome::Retry
        );
        assert_eq!(classify_pause_reply(None), PauseReplyOutcome::Retry);
    }

    #[test]
    fn only_a_matching_timely_pause_ack_disarms_the_helper_kill() {
        let (watch, id) = PauseAck::create().unwrap();
        let reader = PauseAck::open(&id).unwrap();
        let gate = share_bridge::PauseGate::default();
        let due = awake_ticks() + SECOND;
        let first = PauseDeadline { seq: 1, due };
        assert!(reader.request(&gate, 1, true, due).unwrap());
        assert!(gate.is_paused());
        // The watchdog hasn't run and stdout hasn't been read. Even a very
        // late watchdog must accept the timely closure from the other view.
        watch_pauses(&watch, [first], || due + SECOND, |_| panic!(), || panic!());

        // Neither the old receipt nor an unrelated later request can satisfy
        // a missed pause. A late closure fails even if the watchdog wakes later.
        assert!(reader.request(&gate, 2, false, 0).unwrap());
        assert!(gate.resume(2));
        let late = PauseDeadline { seq: 3, due: awake_ticks() - 1 };
        assert!(reader.request(&gate, late.seq, true, late.due).is_err());
        assert!(gate.is_paused());
        assert!(reader.request(&gate, 4, false, 0).is_err());
        assert!(reader.request(&gate, 5, true, awake_ticks() + SECOND).is_err());
        let mut killed = false;
        watch_pauses(&watch, [late], awake_ticks, |_| panic!(), || killed = true);
        assert!(killed);
    }

    #[test]
    fn pause_watchdog_spends_only_awake_time_and_keeps_the_first_deadline() {
        let (watch, id) = PauseAck::create().unwrap();
        let reader = PauseAck::open(&id).unwrap();
        let gate = share_bridge::PauseGate::default();
        let start = awake_ticks();
        let first = PauseDeadline { seq: 1, due: start + SECOND };
        let next = PauseDeadline { seq: 3, due: start + 2 * SECOND };
        // A wall-clock wait returned after standby with only 250 ms spent
        // awake. The reader can still confirm during the remaining 750 ms.
        for confirm in [false, true] {
            let mut times = [start, start + SECOND / 4, first.due].into_iter();
            let mut waits = Vec::new();
            let mut killed = false;
            watch_pauses(
                &watch,
                if confirm { vec![first] } else { vec![first, next] },
                || times.next().unwrap(),
                |delay| {
                    waits.push(delay);
                    if confirm && waits.len() == 2 {
                        reader.request(&gate, 1, true, first.due).unwrap();
                    }
                },
                || killed = true,
            );
            assert_eq!(killed, !confirm);
            assert_eq!(waits, [Duration::from_secs(1), Duration::from_millis(750)]);
        }
    }

    #[test]
    fn lost_ack_after_apply_requires_a_correction_in_both_directions() {
        for initial in [false, true] {
            let first = PauseTarget { track: 1, generation: 2, paused: initial };
            let gate = Arc::new((Mutex::new(PauseSlot::default()), Condvar::new()));
            let queue = PauseWriteQueue { gate: gate.clone() };
            let (requests, next) = mpsc::channel();
            let (reply, replies) = mpsc::channel();
            let worker = thread::spawn(move || {
                run_pause_worker(gate, &[Duration::from_secs(60)], |target| {
                    requests.send(target).unwrap();
                    replies.recv().unwrap()
                });
            });
            let applied = || next.recv_timeout(Duration::from_secs(2)).unwrap();
            queue.set_desired(first);
            assert_eq!(applied(), first);
            let opposite = PauseTarget { paused: !initial, ..first };
            queue.set_desired(opposite);
            reply.send(PauseReplyOutcome::Accepted).unwrap();
            assert_eq!(applied(), opposite);
            // Change our mind after the relay applies it, before the lost reply.
            queue.set_desired(first);
            reply.send(PauseReplyOutcome::Retry).unwrap();
            assert_eq!(applied(), first);
            reply.send(PauseReplyOutcome::Accepted).unwrap();
            drop(queue);
            worker.join().unwrap();
        }
    }

    /// N1b I4: failed pause writes retry with backoff and coalesce to the
    /// newest state (never sending an old state after a newer one), while an
    /// older server's unsupported response stops retries cleanly.
    #[test]
    fn pause_writer_retries_newest_state_and_stops_on_unsupported() {
        let gate = Arc::new((Mutex::new(PauseSlot::default()), Condvar::new()));
        let sent = Arc::new(Mutex::new(Vec::<bool>::new()));
        let sent_bg = Arc::clone(&sent);
        let gate_bg = Arc::clone(&gate);
        let gate_cb = Arc::clone(&gate);
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut calls = 0usize;
            run_pause_worker(gate_bg, &[Duration::from_millis(50)], move |target| {
                calls += 1;
                sent_bg.lock().unwrap().push(target.paused);
                if calls == 1 {
                    // Simulate a newer state arriving while the first failed write backs off.
                    let (lock, cvar) = &*gate_cb;
                    let mut slot = lock.lock().unwrap();
                    slot.desired = Some(PauseTarget { paused: false, ..target });
                    slot.seq += 1;
                    cvar.notify_one();
                    PauseReplyOutcome::Retry
                } else {
                    let _ = done_tx.send(());
                    PauseReplyOutcome::Accepted
                }
            });
        });
        {
            let (lock, cvar) = &*gate;
            let mut slot = lock.lock().unwrap();
            slot.desired = Some(PauseTarget { track: 1, generation: 2, paused: true });
            slot.seq = 1;
            cvar.notify_one();
        }
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        {
            let (lock, cvar) = &*gate;
            lock.lock().unwrap().stopped = true;
            cvar.notify_one();
        }
        worker.join().unwrap();
        // First attempt tried true (failed), second immediately sent newer false (accepted).
        assert_eq!(*sent.lock().unwrap(), vec![true, false]);

        // Unsupported server reply stops retries after a single attempt.
        let gate2 = Arc::new((Mutex::new(PauseSlot::default()), Condvar::new()));
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_bg = Arc::clone(&count);
        let gate2_bg = Arc::clone(&gate2);
        let (u_tx, u_rx) = mpsc::channel();
        let worker2 = thread::spawn(move || {
            run_pause_worker(gate2_bg, &[Duration::from_millis(5)], move |_| {
                count_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = u_tx.send(());
                PauseReplyOutcome::Unsupported
            });
        });
        {
            let (lock, cvar) = &*gate2;
            let mut slot = lock.lock().unwrap();
            slot.desired = Some(PauseTarget { track: 1, generation: 2, paused: true });
            slot.seq = 1;
            cvar.notify_one();
        }
        u_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // A later state change must not trigger further requests to an unsupported server.
        {
            let (lock, cvar) = &*gate2;
            let mut slot = lock.lock().unwrap();
            slot.desired = Some(PauseTarget { track: 1, generation: 2, paused: false });
            slot.seq = 2;
            cvar.notify_one();
        }
        thread::sleep(Duration::from_millis(30));
        {
            let (lock, cvar) = &*gate2;
            lock.lock().unwrap().stopped = true;
            cvar.notify_one();
        }
        worker2.join().unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn audio_exclude_pid_prefers_webview_browser_process() {
        assert_eq!(resolve_audio_exclude_pid(Some(4200), 1000), 4200);
        assert_eq!(resolve_audio_exclude_pid(Some(0), 1000), 1000);
        assert_eq!(resolve_audio_exclude_pid(None, 1000), 1000);
    }

    #[test]
    fn caps_probe_accepts_clean_exit_and_discloses_gpu_crashes_or_timeouts() {
        let ok_line = r#"{"codecs":["av1"],"encoder":"NVENC","hdr":true}"#;
        let caps = interpret_caps_probe(Some(ok_line), CapsExit::Exited(Some(0))).unwrap();
        assert_eq!(caps.codecs, vec!["av1"]);
        assert_eq!(caps.encoder, "NVENC");
        assert!(caps.hdr);

        // Windows access violation 0xC0000005 (-1073741819) inside nvcuda.dll.
        let crash = interpret_caps_probe(Some(""), CapsExit::Exited(Some(-1_073_741_819)))
            .unwrap_err();
        assert_eq!(crash, "exited with status 0xc0000005");

        // Crash during teardown after printing JSON must not be masked as healthy.
        let late_crash =
            interpret_caps_probe(Some(ok_line), CapsExit::Exited(Some(-1_073_741_819)))
                .unwrap_err();
        assert_eq!(late_crash, "exited with status 0xc0000005");

        // Regular error exit, timeout, post-output hang, and malformed output.
        assert_eq!(
            interpret_caps_probe(Some(""), CapsExit::Exited(Some(1))).unwrap_err(),
            "exited with status 1"
        );
        assert_eq!(
            interpret_caps_probe(None, CapsExit::KilledAfterTimeout).unwrap_err(),
            "timed out after 8s"
        );
        assert_eq!(
            interpret_caps_probe(Some(ok_line), CapsExit::KilledAfterTimeout).unwrap_err(),
            "did not exit cleanly after reporting capabilities"
        );
        assert_eq!(
            interpret_caps_probe(Some("  "), CapsExit::Exited(Some(0))).unwrap_err(),
            "produced no capability output"
        );
        assert_eq!(
            interpret_caps_probe(Some("{bad"), CapsExit::Exited(Some(0))).unwrap_err(),
            "produced invalid capability JSON"
        );
    }
}
