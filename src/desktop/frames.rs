//! Bundled frames of the v1 streaming bridge (WP8): the source picker and the
//! local preview. The app serves them from this binary on its own origin
//! ([`ORIGIN`]) and talks to each through its own WebView2 frame channel, so
//! the host page never sees source titles, thumbnails or preview pictures.
//!
//! * Serving: a `WebResourceRequested` filter for the bundle origin with every
//!   request source kind (wry's custom protocols only see the main frame and
//!   same-origin frames). Documents carry a CSP with `frame-ancestors` set to
//!   the active server's origin, so only the current host page can embed them.
//! * Frames: `FrameCreated` (direct children of the top-level page only)
//!   registers each frame with a key; every frame navigation and commit gives
//!   it a new document number, and the frame is stamped with the host epoch
//!   when the event loop sees it. A message is accepted only from the
//!   frame's current document, at a bundled URL, while the top-level page is
//!   the active host (`streaming.rs` checks the rest through the bridge).
use std::{cell::RefCell, collections::HashMap, rc::Rc};

use tao::event_loop::EventLoopProxy;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    ICoreWebView2_4, ICoreWebView2_22, ICoreWebView2Frame, ICoreWebView2Frame2,
};
use webview2_com::{
    FrameContentLoadingEventHandler, FrameCreatedEventHandler, FrameDestroyedEventHandler,
    FrameNavigationStartingEventHandler, FrameWebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{HSTRING, Interface, PWSTR};

use super::UserEvent;

/// The app-owned origin of the bundled frames. `.invalid` never resolves, so
/// only this app's handler can answer it; HTTPS keeps it a secure context.
pub(super) const ORIGIN: &str = "https://picker.noise.invalid";

/// Largest frame message accepted (the frames send small commands only).
pub(super) const MAX_MESSAGE: usize = 1024;

/// (path, content type, body)
const FILES: [(&str, &str, &[u8]); 7] = [
    ("/picker.html", "text/html; charset=utf-8", include_bytes!("picker/picker.html")),
    ("/preview.html", "text/html; charset=utf-8", include_bytes!("picker/preview.html")),
    ("/picker.js", "text/javascript; charset=utf-8", include_bytes!("picker/picker.js")),
    ("/preview.js", "text/javascript; charset=utf-8", include_bytes!("picker/preview.js")),
    ("/picker.css", "text/css; charset=utf-8", include_bytes!("picker/picker.css")),
    (
        "/figtree.woff2",
        "font/woff2",
        include_bytes!("../../assets/fonts/figtree/Figtree-Variable.woff2"),
    ),
    (
        "/mono.woff2",
        "font/woff2",
        include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Medium.woff2"),
    ),
];

/// A bundled response: status, header block, body.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Served {
    pub status: u16,
    pub headers: String,
    pub body: &'static [u8],
}

/// The bundle's answer to `method uri`. `ancestor` is the active server's
/// origin, the only page allowed to embed the bundled documents (`None`:
/// nobody, e.g. on the launcher).
pub(super) fn serve(method: &str, uri: &str, ancestor: Option<&str>) -> Served {
    let not_found = Served {
        status: 404,
        headers: "Content-Type: text/plain\r\nCache-Control: no-store".into(),
        body: b"",
    };
    let Some(rest) = uri.strip_prefix(ORIGIN).filter(|r| r.starts_with('/')) else {
        return not_found;
    };
    let path = rest.split('#').next().unwrap_or("");
    if method != "GET" || path.contains('?') {
        return not_found;
    }
    let Some((_, kind, body)) = FILES.iter().find(|(p, _, _)| *p == path) else {
        return not_found;
    };
    let ancestor = ancestor.unwrap_or("'none'");
    let headers = format!(
        "Content-Type: {kind}\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
         img-src blob:; font-src 'self'; base-uri 'none'; form-action 'none'; \
         frame-ancestors {ancestor}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cache-Control: no-store"
    );
    Served {
        status: 200,
        headers,
        body,
    }
}

/// The origin allowed to embed bundled documents for `active_url`: the
/// active server, never the launcher.
pub(super) fn ancestor_for(active_url: &str) -> Option<String> {
    let url = url::Url::parse(active_url).ok()?;
    let origin = url.origin().ascii_serialization();
    let launcher = matches!(origin.as_str(), "http://noise.localhost" | "https://noise.localhost");
    (matches!(url.scheme(), "http" | "https") && !launcher).then_some(origin)
}

struct Entry {
    frame: ICoreWebView2Frame2,
    /// The page whose top-level document holds it.
    page: u64,
    /// The host epoch, set when the event loop sees the frame created.
    epoch: Option<u64>,
    /// The frame's current document number.
    doc: u64,
}

/// The direct child frames of the top-level page, on the UI thread.
#[derive(Default)]
pub(super) struct Frames {
    entries: HashMap<u64, Entry>,
    next_key: u64,
    next_doc: u64,
}

impl Frames {
    fn next_doc(&mut self) -> u64 {
        self.next_doc += 1;
        self.next_doc
    }

    /// The event loop saw frame `key` created during host epoch `epoch`.
    pub fn stamp(&mut self, key: u64, epoch: u64) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.epoch.get_or_insert(epoch);
        }
    }

    /// The (epoch, document) of frame `key` if `doc` is still its document.
    pub fn current(&self, key: u64, doc: u64) -> Option<(u64, u64)> {
        let entry = self.entries.get(&key)?;
        (entry.doc == doc).then_some((entry.epoch?, doc))
    }

    /// The epoch of frame `key`, if stamped.
    pub fn epoch(&self, key: u64) -> Option<u64> {
        self.entries.get(&key)?.epoch
    }

    pub fn remove(&mut self, key: u64) {
        self.entries.remove(&key);
    }

    /// Page `page` closed: its frames went with its WebView, whether or not
    /// their destroyed events came.
    pub fn forget_page(&mut self, page: u64) {
        self.entries.retain(|_, e| e.page != page);
    }

    /// Post `message` to the frame whose current document is `doc` of host
    /// epoch `epoch`; nothing if that document is gone.
    pub fn post(&self, epoch: u64, doc: u64, message: &serde_json::Value) {
        if let Some(entry) = self
            .entries
            .values()
            .find(|e| e.doc == doc && e.epoch == Some(epoch))
        {
            let json = HSTRING::from(message.to_string());
            // SAFETY: a COM call on a live frame, on the UI thread.
            let _ = unsafe { entry.frame.PostWebMessageAsJson(&json) };
        }
    }
}

pub(super) type SharedFrames = Rc<RefCell<Frames>>;

/// Serve the bundle in page `page`'s WebView and watch its top-level page's
/// child frames into `frames`, the registry every page shares (so frame keys
/// are unique across pages). `ancestor` is read at each request (the event
/// loop sets it to the server native sharing is bound to, so only that
/// page can embed the bundle). Returns whether this runtime serves the
/// bundled frames at all: an older WebView2 runtime cannot answer
/// cross-origin frame requests or watch frames, and the app then advertises
/// no frame URL.
pub(super) fn install(
    webview: &wry::WebView,
    page: u64,
    proxy: EventLoopProxy<UserEvent>,
    ancestor: Rc<RefCell<Option<String>>>,
    frames: &SharedFrames,
) -> bool {
    use wry::WebViewExtWindows;
    let core = webview.webview();
    let env = webview.environment();
    let filter = HSTRING::from(format!("{ORIGIN}/*"));
    let resources = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        // SAFETY: COM calls on the event's own arguments, on the UI thread.
        unsafe {
            let request = args.Request()?;
            let (mut uri, mut method) = (PWSTR::null(), PWSTR::null());
            request.Uri(&mut uri)?;
            request.Method(&mut method)?;
            let (uri, method) = (take_pwstr(uri), take_pwstr(method));
            if !uri.starts_with(&format!("{ORIGIN}/")) {
                return Ok(()); // Another handler's request (wry's protocol).
            }
            let served = serve(&method, &uri, ancestor.borrow().as_deref());
            let stream = (!served.body.is_empty()).then(|| SHCreateMemStream(Some(served.body))).flatten();
            let reason = HSTRING::from(if served.status == 200 { "OK" } else { "Not Found" });
            let response = env.CreateWebResourceResponse(
                stream.as_ref(),
                i32::from(served.status),
                &reason,
                &HSTRING::from(served.headers),
            )?;
            args.SetResponse(&response)?;
        }
        Ok(())
    }));
    let registry = frames.clone();
    let created = FrameCreatedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        // SAFETY: COM calls on the new frame, on the UI thread.
        unsafe {
            let frame: ICoreWebView2Frame = args.Frame()?;
            let Ok(frame2) = frame.cast::<ICoreWebView2Frame2>() else {
                return Ok(());
            };
            let key = {
                let mut frames = registry.borrow_mut();
                frames.next_key += 1;
                let key = frames.next_key;
                let doc = frames.next_doc();
                frames.entries.insert(
                    key,
                    Entry {
                        frame: frame2.clone(),
                        page,
                        epoch: None,
                        doc,
                    },
                );
                key
            };
            let _ = proxy.send_event(UserEvent::FrameCreated { key });
            watch_frame(&frame, &frame2, key, &registry, &proxy);
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: registering handlers on wry's live core webview, on the UI
    // thread; they live as long as the webview.
    unsafe {
        let added = match core.cast::<ICoreWebView2_22>() {
            Ok(core22) => core22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                &filter,
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            ),
            // An older runtime cannot serve cross-origin frames.
            Err(error) => Err(error),
        };
        let served = added.is_ok() && core.add_WebResourceRequested(&resources, &mut token).is_ok();
        let watched = core
            .cast::<ICoreWebView2_4>()
            .is_ok_and(|core4| core4.add_FrameCreated(&created, &mut token).is_ok());
        served && watched
    }
}

/// Messages, navigations and the end of one frame.
///
/// # Safety
/// COM calls on a live frame, on the UI thread.
unsafe fn watch_frame(
    frame: &ICoreWebView2Frame,
    frame2: &ICoreWebView2Frame2,
    key: u64,
    registry: &SharedFrames,
    proxy: &EventLoopProxy<UserEvent>,
) {
    let (frames, sender) = (registry.clone(), proxy.clone());
    let messages = FrameWebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let Some(doc) = frames.borrow().entries.get(&key).map(|e| e.doc) else {
            return Ok(());
        };
        let (mut source, mut body) = (PWSTR::null(), PWSTR::null());
        // SAFETY: COM calls on the event's own arguments, on the UI thread.
        unsafe {
            args.Source(&mut source)?;
            args.WebMessageAsJson(&mut body)?;
        }
        let (source, body) = (take_pwstr(source), take_pwstr(body));
        if body.len() <= MAX_MESSAGE {
            let _ = sender.send_event(UserEvent::FrameMessage { key, doc, source, body });
        }
        Ok(())
    }));
    // A navigation retires the frame's document at once (and again when the
    // next one commits): late messages of the old document are dropped.
    let renew = |frames: SharedFrames, sender: EventLoopProxy<UserEvent>| {
        move || {
            let mut registry = frames.borrow_mut();
            let next = registry.next_doc();
            if let Some(entry) = registry.entries.get_mut(&key) {
                let old = std::mem::replace(&mut entry.doc, next);
                let _ = sender.send_event(UserEvent::FrameGone { key, doc: old, destroyed: false });
            }
        }
    };
    let starting = {
        let renew = renew(registry.clone(), proxy.clone());
        FrameNavigationStartingEventHandler::create(Box::new(move |_, _| {
            renew();
            Ok(())
        }))
    };
    let loading = {
        let renew = renew(registry.clone(), proxy.clone());
        FrameContentLoadingEventHandler::create(Box::new(move |_, _| {
            renew();
            Ok(())
        }))
    };
    let (frames, sender) = (registry.clone(), proxy.clone());
    let destroyed = FrameDestroyedEventHandler::create(Box::new(move |_, _| {
        if let Some(entry) = frames.borrow().entries.get(&key) {
            let _ = sender.send_event(UserEvent::FrameGone { key, doc: entry.doc, destroyed: true });
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: see the function's contract.
    unsafe {
        let _ = frame2.add_WebMessageReceived(&messages, &mut token);
        let _ = frame2.add_NavigationStarting(&starting, &mut token);
        let _ = frame2.add_ContentLoading(&loading, &mut token);
        let _ = frame.add_Destroyed(&destroyed, &mut token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share_bridge::{FramePage, classify_frame};

    #[test]
    fn serves_only_the_bundle_with_a_strict_policy() {
        let ok = serve("GET", "https://picker.noise.invalid/picker.html", Some("https://room.example"));
        assert_eq!(ok.status, 200);
        assert!(ok.headers.starts_with("Content-Type: text/html; charset=utf-8\r\n"));
        assert!(ok.headers.contains("frame-ancestors https://room.example\r\n"));
        assert!(ok.headers.contains("script-src 'self';"));
        assert!(!ok.headers.contains("unsafe"));
        assert!(std::str::from_utf8(ok.body).unwrap().contains("picker.js"));
        // Nobody may embed it on the launcher.
        let launcher = serve("GET", "https://picker.noise.invalid/preview.html", None);
        assert!(launcher.headers.contains("frame-ancestors 'none'"));
        for (method, uri) in [
            ("POST", "https://picker.noise.invalid/picker.html"),
            ("GET", "https://picker.noise.invalid/picker.html?x"),
            ("GET", "https://picker.noise.invalid/../Cargo.toml"),
            ("GET", "https://picker.noise.invalid/"),
            ("GET", "https://room.example/picker.html"),
            ("GET", "https://picker.noise.invalid.evil/picker.html"),
        ] {
            assert_eq!(serve(method, uri, None).status, 404, "{method} {uri}");
        }
        assert_eq!(serve("GET", "https://picker.noise.invalid/mono.woff2", None).headers.lines().next(), Some("Content-Type: font/woff2"));
    }

    #[test]
    fn the_bundle_origin_and_pages_agree_with_the_bridge() {
        assert_eq!(classify_frame(&format!("{ORIGIN}/picker.html"), Some(ORIGIN)), Some(FramePage::Picker));
        assert_eq!(
            classify_frame(&format!("{ORIGIN}/picker.html#action=apply&purpose=audio"), Some(ORIGIN)),
            Some(FramePage::Picker)
        );
        assert_eq!(serve("GET", &format!("{ORIGIN}/picker.html#action=apply&purpose=audio"), Some("https://room.example")).status, 200);
        assert_eq!(classify_frame(&format!("{ORIGIN}/preview.html"), Some(ORIGIN)), Some(FramePage::Preview));
        for page in [FramePage::Picker, FramePage::Preview] {
            assert_eq!(serve("GET", &format!("{ORIGIN}{}", page.path()), None).status, 200);
        }
        assert_eq!(ancestor_for("https://room.example:8443/client/"), Some("https://room.example:8443".into()));
        assert_eq!(ancestor_for("http://noise.localhost/"), None);
        assert_eq!(ancestor_for("about:blank"), None);
    }
}
