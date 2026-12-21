//! A watch belongs to exactly one server document. The parent owns the panel,
//! its position and lifetime. Only the pinned receiver gets the panel handle.
use super::{IpcMessage, UserEvent, native_share as helper};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tao::event_loop::EventLoopProxy;
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, SetWindowRgn},
        System::Threading::CREATE_NO_WINDOW,
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

static CODECS: OnceLock<Vec<String>> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);

fn supported(name: &str) -> bool {
    matches!(name, "av1" | "h264" | "h265" | "vp8" | "vp9")
}

fn probe() -> Option<Vec<String>> {
    let mut child = Command::new(helper::helper()?)
        .arg("watch-caps")
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // The entire response is a single small JSON object. A crashed, wedged
    // or older helper must never advertise playback capability.
    if helper::wait_or_kill(&mut child, Duration::from_secs(8)) != helper::CapsExit::Exited(Some(0))
    {
        return None;
    }
    let value: Value = serde_json::from_reader(child.stdout.take()?).ok()?;
    Some(
        value["codecs"]
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| supported(s))
            .map(str::to_owned)
            .collect(),
    )
}

pub(super) fn capabilities(msg: &IpcMessage, doc_gen: u64, proxy: EventLoopProxy<UserEvent>) {
    let (id, doc_token) = (msg.id, msg.doc.clone());
    thread::spawn(move || {
        // Cache only successful probes. Serialize cold launches across pages.
        static COLD: std::sync::Mutex<()> = std::sync::Mutex::new(());
        if CODECS.get().is_none() {
            let _guard = COLD.lock().unwrap_or_else(|e| e.into_inner());
            if CODECS.get().is_none()
                && let Some(caps) = probe()
            {
                let _ = CODECS.set(caps);
            }
        }
        let list = CODECS.get();
        let _ = proxy.send_event(UserEvent::IpcReply {
            id,
            doc_token,
            doc_gen,
            ok: list.is_some(),
            value: json!(list),
        });
    });
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    id: String,
    pin: String,
    session: String,
    channel: i64,
    track: u8,
    generation: u64,
    codec: String,
}

impl Start {
    fn validate(&self, caps: &[String]) -> Result<()> {
        crate::invite::parse_pin(&self.pin)?;
        ensure!(
            self.channel > 0
                && self.generation < (1u64 << 53)
                && (1..=64).contains(&self.id.len())
                && self
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                && (1..=512).contains(&self.session.len())
                && self.session.bytes().all(|c| c.is_ascii_graphic())
                && supported(&self.codec)
                && caps.contains(&self.codec),
            "invalid watch"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Update {
    Frame {
        width: u32,
        height: u32,
        frames: u64,
        presented: u64,
        occluded: bool,
        elapsed_ms: u64,
        bytes: u64,
        keys: u64,
        #[serde(default)]
        watch_id: Option<u64>,
    },
    Ended,
}

fn run(
    start: Start,
    origin: String,
    panel: usize,
    stop: mpsc::Receiver<()>,
    emit: impl Fn(Value) + Send + 'static,
) -> Result<()> {
    let body = crate::share_bridge::presence_body(&start.session, start.channel);
    let response = helper::host_request(helper::api_url(&origin).as_deref(), &start.pin, &body)
        .context("host not available")?;
    ensure!(response["result"].is_object(), "no room access");
    let endpoint = helper::NativeEndpoint::from_presence(&response);
    let address = helper::relay_address_at(&origin, &origin, &endpoint)?;
    let request = serde_json::to_vec(&json!({
        "login":{"address":address,"pin":start.pin,"session":start.session},
        "channel":start.channel,"track":start.track,"generation":start.generation,
        "codec":start.codec,"panel":panel
    }))?;
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(());
    }
    let (_process, output) = helper::Process::spawn(
        &origin,
        &["watch-native".into()],
        &[request],
        None,
        vec![start.session, start.pin],
    )?;
    // A disconnected owner drops Process here on the worker, even if a driver
    // is stuck and its stdout reader cannot finish until the process exits.
    let (tx, rx) = mpsc::sync_channel(4);
    thread::spawn(move || {
        helper::drain_lines(output, |line| {
            if let Ok(update) = serde_json::from_str::<Update>(line) {
                let _ = tx.send(update);
            }
        })
    });
    loop {
        if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Update::Frame {
                width,
                height,
                frames,
                presented,
                occluded,
                elapsed_ms,
                bytes,
                keys,
                watch_id,
            }) if width > 0 && height > 0 && width <= 16384 && height <= 16384 && frames > 0 => {
                emit(
                    json!({"event":"frame","width":width,"height":height,"frames":frames,"presented":presented,"occluded":occluded,"watchId":watch_id,
                        "elapsedMs":elapsed_ms,"bytes":bytes,"keys":keys}),
                );
            }
            Ok(Update::Ended) => {
                emit(json!({"event":"ended"}));
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            _ => anyhow::bail!("viewer exited"),
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct Layout {
    // All coordinates are physical client pixels, edges exclusive.
    rect: [i32; 4],
    clip: [i32; 4],
    holes: Vec<[i32; 4]>,
}

impl Layout {
    fn bounds(&self, window: RECT) -> Result<Option<[i32; 4]>> {
        ensure!(
            self.holes.len() <= 48
                && self
                    .holes
                    .iter()
                    .chain([&self.rect, &self.clip])
                    .flatten()
                    .all(|v| (-65536..=65536).contains(v)),
            "invalid panel bounds"
        );
        let [l, t, r, b] = self.rect;
        ensure!(r - l <= 16384 && b - t <= 16384, "oversized panel");
        let [x, y, a, z] = self.clip;
        let (x, y, a, z) = (
            x.max(l).max(0),
            y.max(t).max(0),
            a.min(r).min(window.right),
            z.min(b).min(window.bottom),
        );
        Ok((a > x && z > y).then_some([x - l, y - t, a - l, z - t]))
    }
}

// The WebView child beneath the video is on this UI thread. Let it handle
// pointer input (including context menus, wheel and double-click). The
// cross-process renderer itself is disabled for mouse hit testing.
unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    // SAFETY: installed and removed on the panel's owning thread.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(panel_proc), id);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

struct Panel(HWND);

impl Panel {
    fn new(parent: HWND) -> Result<Self> {
        // SAFETY: this runs on the parent window's UI thread. The receiver
        // verifies both our process id and the property before attaching.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                0,
                0,
                640,
                360,
                Some(parent),
                None,
                None,
                None,
            )?;
            let panel = Self(hwnd);
            ensure!(
                SetWindowSubclass(hwnd, Some(panel_proc), 1, 0).as_bool(),
                "panel input routing"
            );
            SetPropW(
                hwnd,
                w!("Noise.PlaybackHost"),
                Some(HANDLE(std::process::id() as usize as _)),
            )?;
            Ok(panel)
        }
    }
    fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.0, SW_HIDE);
        }
    }
    fn place(&self, layout: Option<&Layout>) -> Result<()> {
        let Some(layout) = layout else {
            self.hide();
            return Ok(());
        };
        let [l, t, r, b] = layout.rect;
        // SAFETY: local panel on its owner thread. The system takes ownership
        // of a successful window region. Temporary cutouts stay ours.
        unsafe {
            let mut client = RECT::default();
            GetClientRect(GetParent(self.0)?, &mut client)?;
            let Some([x, y, a, z]) = layout.bounds(client)? else {
                self.hide();
                return Ok(());
            };
            let region = CreateRectRgn(x, y, a, z);
            ensure!(!region.is_invalid(), "panel region");
            for &[u, v, w, h] in &layout.holes {
                let hole = CreateRectRgn(u - l, v - t, w - l, h - t);
                let ok = !hole.is_invalid()
                    && CombineRgn(Some(region), Some(region), Some(hole), RGN_DIFF).0 != 0;
                let _ = DeleteObject(hole.into());
                if !ok {
                    let _ = DeleteObject(region.into());
                    anyhow::bail!("panel clip");
                }
            }
            if SetWindowRgn(self.0, Some(region), true) == 0 {
                let _ = DeleteObject(region.into());
                anyhow::bail!("panel region");
            }
            SetWindowPos(
                self.0,
                Some(HWND_TOP),
                l,
                t,
                r - l,
                b - t,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
        }
        Ok(())
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            let _ = RemovePropW(self.0, w!("Noise.PlaybackHost"));
            let _ = DestroyWindow(self.0);
        }
    }
}

// A cross-process child must release its swap chain before Windows
// destroys its parent. Retain the panel on its UI thread until the worker
// has joined or terminated the helper, even if its page has navigated away.
thread_local! {
    static PANELS: RefCell<HashMap<u64, Rc<Panel>>> = RefCell::default();
}

pub(super) fn released(token: u64) {
    PANELS.with_borrow_mut(|panels| panels.remove(&token));
}

struct Watch {
    token: u64,
    id: String,
    _stop: mpsc::Sender<()>,
    panel: Rc<Panel>,
    layout: Option<Layout>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.panel.hide();
    }
}

#[derive(Default)]
pub(super) struct Watches(Vec<Watch>);

impl Watches {
    pub fn clear(&mut self) {
        self.0.clear();
    }
    pub fn show(&self, visible: bool) {
        for watch in &self.0 {
            if !visible || watch.panel.place(watch.layout.as_ref()).is_err() {
                watch.panel.hide();
            }
        }
    }
    pub fn update(&mut self, token: u64, mut value: Value) -> Option<Value> {
        let i = self.0.iter().position(|w| w.token == token)?;
        value["id"] = json!(self.0[i].id);
        if value["event"] != "frame" {
            self.0.remove(i);
        }
        Some(value)
    }
    pub fn command(
        &mut self,
        msg: &IpcMessage,
        parent: HWND,
        shown: bool,
        origin: String,
        doc_gen: u64,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Result<()> {
        let id = msg.payload["id"].as_str().context("missing watch id")?;
        match msg.cmd.as_str() {
            "stopNativeWatch" => self.0.retain(|w| w.id != id),
            "placeNativeWatch" => {
                let w = self
                    .0
                    .iter_mut()
                    .find(|w| w.id == id)
                    .context("unknown watch")?;
                w.layout = serde_json::from_value(msg.payload["layout"].clone())?;
                if shown {
                    w.panel.place(w.layout.as_ref())?;
                }
            }
            "startNativeWatch" => {
                ensure!(
                    shown && self.0.len() < 2 && !self.0.iter().any(|w| w.id == id),
                    "watch unavailable"
                );
                let start: Start = serde_json::from_value(msg.payload.clone())?;
                start.validate(CODECS.get().context("no capability probe")?)?;
                ensure!(
                    PANELS.with_borrow(|p| p.len() < 8),
                    "too many active viewers"
                );
                let panel = Rc::new(Panel::new(parent)?);
                let hwnd = panel.0.0 as usize;
                let token = NEXT.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = mpsc::channel();
                let completion = proxy.clone();
                let emit = move |value| {
                    let _ = proxy.send_event(UserEvent::WatchUpdate {
                        doc_gen,
                        token,
                        value,
                    });
                };
                thread::Builder::new()
                    .name("noise-watch".into())
                    .spawn(move || {
                        if run(start, origin, hwnd, rx, emit.clone()).is_err() {
                            emit(json!({"event":"failed"}));
                        }
                        let _ = completion.send_event(UserEvent::WatchReleased(token));
                    })?;
                PANELS.with_borrow_mut(|p| p.insert(token, panel.clone()));
                self.0.push(Watch {
                    token,
                    id: id.to_owned(),
                    _stop: tx,
                    panel,
                    layout: None,
                });
            }
            _ => anyhow::bail!("unknown command"),
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "native-nvidia", feature = "windows-capture"))]
mod fixture;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panel_is_clipped_to_both_scroller_and_client() {
        let mut layout = Layout {
            rect: [-10, 20, 400, 300],
            clip: [-5, 30, 390, 290],
            holes: vec![],
        };
        let window = RECT {
            right: 320,
            bottom: 275,
            ..Default::default()
        };
        assert_eq!(layout.bounds(window).unwrap(), Some([10, 10, 330, 255]));
        layout.clip[1] = 280;
        assert_eq!(layout.bounds(window).unwrap(), None);
        layout.rect[2] = i32::MAX;
        assert!(layout.bounds(window).is_err());
    }
    #[test]
    fn watch_cannot_choose_a_panel_endpoint_or_unprobed_codec() {
        let mut data = json!({"id":"abc","pin":"a".repeat(64),"session":"token","channel":2,"track":21,"generation":42,"codec":"h265"});
        let start = serde_json::from_value::<Start>(data.clone()).unwrap();
        assert!(start.validate(&["h265".into()]).is_ok());
        assert!(start.validate(&["h264".into()]).is_err());
        for key in ["panel", "address", "login"] {
            data[key] = json!(1);
            assert!(serde_json::from_value::<Start>(data.clone()).is_err());
            data.as_object_mut().unwrap().remove(key);
        }
    }
}
