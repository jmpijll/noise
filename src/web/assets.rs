use super::*;

/// The static client shell the service worker caches for a fast, offline
/// start: `(route, mime, bytes)` in the order named in the worker's shell list.
pub(super) const ASSETS: &[(&str, &str, &[u8])] = &[
    (
        "/client/",
        "text/html; charset=utf-8",
        include_bytes!("../browser/index.html"),
    ),
    ("/client/app.mjs", "text/javascript", include_bytes!("../browser/app.mjs")),
    ("/client/extras.mjs", "text/javascript", include_bytes!("../browser/extras.mjs")),
    ("/client/formatting.mjs", "text/javascript", include_bytes!("../browser/formatting.mjs")),
    ("/client/chat.css", "text/css", include_bytes!("../browser/chat.css")),
    ("/client/chat.mjs", "text/javascript", include_bytes!("../browser/chat.mjs")),
    ("/client/health.mjs", "text/javascript", include_bytes!("../browser/health.mjs")),
    ("/client/health.css", "text/css", include_bytes!("../browser/health.css")),
    ("/client/management.mjs", "text/javascript", include_bytes!("../browser/management.mjs")),
    ("/client/management.css", "text/css", include_bytes!("../browser/management.css")),
    ("/client/search.mjs", "text/javascript", include_bytes!("../browser/search.mjs")),
    ("/client/context-window.mjs", "text/javascript", include_bytes!("../browser/context-window.mjs")),
    ("/client/threads.mjs", "text/javascript", include_bytes!("../browser/threads.mjs")),
    ("/client/cross-dm.mjs", "text/javascript", include_bytes!("../browser/cross-dm.mjs")),
    ("/client/chat-video.mjs", "text/javascript", include_bytes!("../browser/chat-video.mjs")),
    ("/client/vendor/mediabunny.min.mjs", "text/javascript", include_bytes!("../browser/vendor/mediabunny.min.mjs")),
    ("/client/attachments.mjs", "text/javascript", include_bytes!("../browser/attachments.mjs")),
    ("/client/emoji-data.mjs", "text/javascript", include_bytes!("../browser/emoji-data.mjs")),
    ("/client/native-watch.mjs", "text/javascript", include_bytes!("../browser/native-watch.mjs")),
    ("/client/room-media.mjs", "text/javascript", include_bytes!("../browser/room-media.mjs")),
    ("/client/personal-mixer.mjs", "text/javascript", include_bytes!("../browser/personal-mixer.mjs")),
    ("/client/mic-audio.mjs", "text/javascript", include_bytes!("../browser/mic-audio.mjs")),
    ("/client/mic-comparison.mjs", "text/javascript", include_bytes!("../browser/mic-comparison.mjs")),
    ("/client/device-profiles.mjs", "text/javascript", include_bytes!("../browser/device-profiles.mjs")),
    ("/client/stream-replacement.mjs", "text/javascript", include_bytes!("../browser/stream-replacement.mjs")),
    ("/client/voice-ns.mjs", "text/javascript", include_bytes!("../browser/voice-ns.mjs")),
    ("/client/voice-ns-worklet.js", "text/javascript", include_bytes!("../browser/voice-ns-worklet.js")),
    (
        "/client/fastenhancer-tiny-simd.wasm",
        "application/wasm",
        include_bytes!("../../assets/voice-ns/fastenhancer-tiny-simd.wasm"),
    ),
    (
        "/client/fastenhancer-tiny-scalar.wasm",
        "application/wasm",
        include_bytes!("../../assets/voice-ns/fastenhancer-tiny-scalar.wasm"),
    ),
    (
        "/client/fastenhancer-tiny.bin",
        "application/octet-stream",
        include_bytes!("../../assets/voice-ns/fastenhancer-tiny.bin"),
    ),
    ("/client/voice-preview.mjs", "text/javascript", include_bytes!("../browser/voice-preview.mjs")),
    ("/client/screen-share.mjs", "text/javascript", include_bytes!("../browser/screen-share.mjs")),
    ("/client/streaming.mjs", "text/javascript", include_bytes!("../browser/streaming.mjs")),
    ("/client/stream-quality.mjs", "text/javascript", include_bytes!("../browser/stream-quality.mjs")),
    ("/client/invites.mjs", "text/javascript", include_bytes!("../browser/invites.mjs")),
    ("/client/device-session.mjs", "text/javascript", include_bytes!("../browser/device-session.mjs")),
    ("/client/invite-page.mjs", "text/javascript", include_bytes!("../browser/invite-page.mjs")),
    ("/client/settings.mjs", "text/javascript", include_bytes!("../browser/settings.mjs")),
    ("/client/settings-search.mjs", "text/javascript", include_bytes!("../browser/settings-search.mjs")),
    ("/client/invite-management.mjs", "text/javascript", include_bytes!("../browser/invite-management.mjs")),
    ("/client/room-media.css", "text/css", include_bytes!("../browser/room-media.css")),
    ("/client/streaming.css", "text/css", include_bytes!("../browser/streaming.css")),
    ("/client/call-sleep.mjs", "text/javascript", include_bytes!("../browser/call-sleep.mjs")),
    ("/client/mac-call.mjs", "text/javascript", include_bytes!("../browser/mac-call.mjs")),
    ("/client/mac-share.mjs", "text/javascript", include_bytes!("../browser/mac-share.mjs")),
    ("/client/mac-settings.mjs", "text/javascript", include_bytes!("../browser/mac-settings.mjs")),
    ("/client/mac-share.css", "text/css", include_bytes!("../browser/mac-share.css")),
    ("/client/mac-viewer.css", "text/css", include_bytes!("../browser/mac-viewer.css")),
    ("/client/mac-settings.css", "text/css", include_bytes!("../browser/mac-settings.css")),
    ("/client/search.css", "text/css", include_bytes!("../browser/search.css")),
    ("/client/cross-dm.css", "text/css", include_bytes!("../browser/cross-dm.css")),
    ("/client/settings.css", "text/css", include_bytes!("../browser/settings.css")),
    ("/client/themes.js", "text/javascript", include_bytes!("../browser/themes.js")),
    ("/client/shell.js", "text/javascript", include_bytes!("../browser/shell.js")),
    ("/client/client.css", "text/css", include_bytes!("../browser/client.css")),
    ("/client/live.css", "text/css", include_bytes!("../browser/live.css")),
    ("/client/tokens.css", "text/css", include_bytes!("../browser/tokens.css")),
    ("/client/palette.js", "text/javascript", include_bytes!("../browser/palette.js")),
    ("/client/icons.mjs", "text/javascript", include_bytes!("../browser/icons.mjs")),
    ("/client/dom.mjs", "text/javascript", include_bytes!("../browser/dom.mjs")),
    ("/client/shortcuts.mjs", "text/javascript", include_bytes!("../browser/shortcuts.mjs")),
    ("/client/palette.mjs", "text/javascript", include_bytes!("../browser/palette.mjs")),
    ("/client/keybinds.mjs", "text/javascript", include_bytes!("../browser/keybinds.mjs")),
    (
        "/client/Figtree-Variable.woff2",
        "font/woff2",
        include_bytes!("../../assets/fonts/figtree/Figtree-Variable.woff2"),
    ),
    (
        "/client/Figtree-OFL.txt",
        "text/plain",
        include_bytes!("../../assets/fonts/figtree/OFL.txt"),
    ),
    (
        "/client/JetBrainsMono-Regular.woff2",
        "font/woff2",
        include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Regular.woff2"),
    ),
    (
        "/client/JetBrainsMono-Medium.woff2",
        "font/woff2",
        include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Medium.woff2"),
    ),
    (
        "/client/JetBrainsMono-SemiBold.woff2",
        "font/woff2",
        include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-SemiBold.woff2"),
    ),
    (
        "/client/JetBrainsMono-OFL.txt",
        "text/plain",
        include_bytes!("../../assets/fonts/jetbrains-mono/OFL.txt"),
    ),
    ("/client/icon.svg", "image/svg+xml", include_bytes!("../../assets/icon.svg")),
    ("/client/portraits.svg", "image/svg+xml", include_bytes!("../../assets/portraits.svg")),
    ("/client/wordmark.svg", "image/svg+xml", include_bytes!("../../assets/wordmark.svg")),
    ("/client/pwa.mjs", "text/javascript", include_bytes!("../browser/pwa.mjs")),
    ("/client/push.mjs", "text/javascript", include_bytes!("../browser/push.mjs")),
    ("/client/mobile.mjs", "text/javascript", include_bytes!("../browser/mobile.mjs")),
    ("/client/mobile.css", "text/css", include_bytes!("../browser/mobile.css")),
    (
        "/client/manifest.webmanifest",
        "application/manifest+json",
        include_bytes!("../browser/manifest.webmanifest"),
    ),
    ("/client/icon-192.png", "image/png", include_bytes!("../../assets/pwa/icon-192.png")),
    ("/client/icon-512.png", "image/png", include_bytes!("../../assets/pwa/icon-512.png")),
    (
        "/client/icon-maskable-512.png",
        "image/png",
        include_bytes!("../../assets/pwa/icon-maskable-512.png"),
    ),
    (
        "/client/apple-touch-icon.png",
        "image/png",
        include_bytes!("../../assets/pwa/apple-touch-icon.png"),
    ),
    (
        "/offline.mjs",
        "text/javascript; charset=utf-8",
        include_bytes!("../browser/offline.mjs"),
    ),
];

pub(super) fn browser_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    ASSETS
        .iter()
        .find(|(route, _, _)| *route == path)
        .map(|(_, mime, data)| (*mime, *data))
}

/// The client page with [`TEST_HOOKS_MARK`] as the first element of its head.
pub(super) fn with_test_hooks(page: &[u8]) -> Vec<u8> {
    let head = b"<head>";
    let at = page
        .windows(head.len())
        .position(|w| w == head)
        .map_or(0, |i| i + head.len());
    [&page[..at], TEST_HOOKS_MARK.as_bytes(), &page[at..]].concat()
}

/// The service worker (UX work package 13). Its scope is `/client/`.
pub(super) const SERVICE_WORKER_PATH: &str = "/client/sw.js";

/// The client page: the one shell file that keeps its address.
pub(super) const CLIENT_PAGE: &str = "/client/";

/// The web app manifest: its shell asset URLs (icons, screenshots, shortcut
/// icons, …) are rewritten to this build's address while `id`, `start_url` and
/// `scope` stay stable.
pub(super) const MANIFEST_PATH: &str = "/client/manifest.webmanifest";

/// Every other shell file is addressed by its build (UX work package 13):
/// `/client/v/<version>` followed by its path, so `/client/app.mjs` of build
/// `0123456789abcdef` is `/client/v/0123456789abcdef/client/app.mjs` and
/// `/offline.mjs` is `/client/v/0123456789abcdef/offline.mjs` (relative
/// imports resolve within one build). The host serves only its own build
/// there: any other version is not found, so a page or a cache of one release
/// is never given another release's file. The unversioned paths still answer,
/// for pages of releases before this one.
pub(super) const BUILD_PREFIX: &str = "/client/v/";

/// Names the page's build; [`client_page`] fills in the version.
pub(super) const BUILD_META: &str = r#"<meta name="noise-build" content="">"#;

/// The client page's Content-Security-Policy. `{fallback}` becomes the hash
/// of the page's one inline script, the notice that offers Reload when the
/// shell's files do not load (it must work when none of them does).
/// `'wasm-unsafe-eval'` allows compiling the local WebAssembly noise-suppression
/// model without permitting JavaScript `eval`.
/// `frame-src` admits only the Windows app's bundled source picker and
/// preview frames (`src/desktop/frames.rs`), an origin no browser resolves.
pub(super) const CLIENT_CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval' {fallback}; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' blob: https:; media-src blob:; connect-src 'self'; manifest-src 'self'; frame-src https://picker.noise.invalid; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// This host's build of the client (UX work package 13).
pub(super) struct Build {
    /// A digest of every shell file as written and of the worker, so any
    /// change to the client is a new build with its own addresses and cache.
    pub(super) version: String,
    /// The client page as served: see [`client_page`].
    pub(super) page: Vec<u8>,
    /// Pre-compressed gzip copy of `page`.
    pub(super) gzip_page: Option<Vec<u8>>,
    /// The web app manifest as served: see [`client_manifest`].
    pub(super) manifest: Vec<u8>,
    /// [`CLIENT_CSP`] with the hash of the page's inline script.
    pub(super) csp: String,
    /// `/client/sw.js`: `src/browser/sw.js` after one line that names this
    /// build's shell, `self.NOISE_SHELL = {"version": …, "files": […],
    /// "hashes": {path: SHA-256 of the bytes served}}`. The worker stores a
    /// file only when its bytes have this hash.
    pub(super) worker: Vec<u8>,
    /// Pre-compressed gzip copy of `worker`.
    pub(super) gzip_worker: Option<Vec<u8>>,
    /// The page as served with test hooks on: [`with_test_hooks`] of `page`.
    pub(super) hooked_page: Vec<u8>,
    /// Pre-compressed gzip copy of `hooked_page`.
    pub(super) gzip_hooked_page: Option<Vec<u8>>,
    /// The worker as served with test hooks on: its shell names the hash of
    /// `hooked_page`, the page those hosts serve, so the worker still installs.
    pub(super) hooked_worker: Vec<u8>,
    /// Pre-compressed gzip copy of `hooked_worker`.
    pub(super) gzip_hooked_worker: Option<Vec<u8>>,
    /// Pre-compressed gzip copies of compressible shell files, keyed by their
    /// canonical unversioned path (e.g. `"/client/app.mjs"`).
    pub(super) gzip_assets: HashMap<&'static str, Vec<u8>>,
}

pub(super) fn is_compressible_mime(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime == "application/manifest+json"
        || mime == "application/wasm"
        || mime == "image/svg+xml"
}

pub(super) fn precompress_gzip(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() < 128 {
        return None;
    }
    let mut encoder =
        flate2::write::GzEncoder::new(Vec::with_capacity(raw.len() / 2), flate2::Compression::default());
    encoder.write_all(raw).ok()?;
    let compressed = encoder.finish().ok()?;
    (compressed.len() < raw.len()).then_some(compressed)
}

/// Whether the client's `Accept-Encoding` header(s) accept `gzip` (q > 0).
pub(super) fn accepts_gzip(headers: &HeaderMap) -> bool {
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(text) = value.to_str() else { continue };
        for item in text.split(',') {
            let mut parts = item.split(';');
            let Some(coding) = parts.next().map(str::trim) else {
                continue;
            };
            if !coding.eq_ignore_ascii_case("gzip") {
                continue;
            }
            let mut q = 1.0f32;
            for param in parts {
                if let Some((k, v)) = param.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                {
                    q = v.trim().parse::<f32>().unwrap_or(0.0);
                }
            }
            if q > 0.0 {
                return true;
            }
        }
    }
    false
}

/// First 8 bytes (16 lowercase hex chars) of SHA-256 over the length-prefixed
/// `(path, mime, data.len())` and bytes of every shell file in order, followed
/// by the service worker source.
pub(super) fn build_version<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str, &'a [u8])>,
    worker_source: &[u8],
) -> String {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (path, mime, data) in entries {
        for part in [
            path.as_bytes(),
            mime.as_bytes(),
            &(data.len() as u64).to_le_bytes(),
        ] {
            digest.update(&(part.len() as u64).to_le_bytes());
            digest.update(part);
        }
        digest.update(data);
    }
    digest.update(worker_source);
    crate::hex_lower(&digest.finish().as_ref()[..8])
}

pub(super) fn build() -> &'static Build {
    static BUILD: OnceLock<Build> = OnceLock::new();
    BUILD.get_or_init(|| {
        let source: &[u8] = include_bytes!("../browser/sw.js");
        let version = build_version(ASSETS.iter().copied(), source);
        let page = client_page(&version);
        let manifest = client_manifest(&version);
        let fallback = ring::digest::digest(&ring::digest::SHA256, &inline_script(&page));
        let csp = CLIENT_CSP.replace(
            "{fallback}",
            &format!("'sha256-{}'", BASE64.encode(fallback.as_ref())),
        );
        let worker = shell_worker(&version, &page, &manifest, source);
        let hooked_page = with_test_hooks(&page);
        let hooked_worker = shell_worker(&version, &hooked_page, &manifest, source);
        let gzip_page = precompress_gzip(&page);
        let gzip_hooked_page = precompress_gzip(&hooked_page);
        let gzip_worker = precompress_gzip(&worker);
        let gzip_hooked_worker = precompress_gzip(&hooked_worker);
        let mut gzip_assets = HashMap::new();
        for &(path, mime, raw) in ASSETS {
            if path == CLIENT_PAGE || !is_compressible_mime(mime) {
                continue;
            }
            let data = if path == MANIFEST_PATH {
                &manifest[..]
            } else {
                raw
            };
            if let Some(gz) = precompress_gzip(data) {
                gzip_assets.insert(path, gz);
            }
        }
        Build {
            version,
            page,
            gzip_page,
            manifest,
            csp,
            worker,
            gzip_worker,
            hooked_page,
            gzip_hooked_page,
            hooked_worker,
            gzip_hooked_worker,
            gzip_assets,
        }
    })
}

/// The worker as served: `source` after one line naming this build's shell,
/// with the hash of each file as served (`page` and `manifest` as given).
pub(super) fn shell_worker(version: &str, page: &[u8], manifest: &[u8], source: &[u8]) -> Vec<u8> {
    let mut files = Vec::with_capacity(ASSETS.len());
    let mut hashes = serde_json::Map::new();
    for &(path, _, raw) in ASSETS {
        files.push(path);
        let data = if path == CLIENT_PAGE {
            page
        } else if path == MANIFEST_PATH {
            manifest
        } else {
            raw
        };
        hashes.insert(
            path.to_owned(),
            crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, data).as_ref()).into(),
        );
    }
    let shell = serde_json::json!({ "version": version, "files": files, "hashes": hashes });
    let mut worker = format!("self.NOISE_SHELL = {shell};\n").into_bytes();
    worker.extend_from_slice(source);
    worker
}

/// `index.html` as served: every shell file it names at this build's address
/// (`"/client/app.mjs"` → `"/client/v/<version>/client/app.mjs"`), and
/// [`BUILD_META`] with the version.
pub(super) fn client_page(version: &str) -> Vec<u8> {
    let (_, source) = browser_asset(CLIENT_PAGE).expect("the client page");
    let mut page = std::str::from_utf8(source)
        .expect("the client page is UTF-8")
        .to_owned();
    for &(path, _, _) in ASSETS {
        if path != CLIENT_PAGE {
            page = page.replace(
                &format!("\"{path}\""),
                &format!("\"{BUILD_PREFIX}{version}{path}\""),
            );
        }
    }
    assert!(
        page.contains(BUILD_META),
        "client page missing {BUILD_META}"
    );
    page.replacen(
        BUILD_META,
        &format!(r#"<meta name="noise-build" content="{version}">"#),
        1,
    )
    .into_bytes()
}

/// `manifest.webmanifest` as served: every shell asset URL in it (icons,
/// screenshots, shortcut icons, …) rewritten to this build's address
/// (`"/client/icon-192.png"` → `"/client/v/<version>/client/icon-192.png"`),
/// while install identity (`id`, `start_url`, `scope`) stays unchanged.
pub(super) fn client_manifest(version: &str) -> Vec<u8> {
    let (_, source) = browser_asset(MANIFEST_PATH).expect("the client manifest");
    rewrite_manifest(source, version)
}

pub(super) fn rewrite_manifest(source: &[u8], version: &str) -> Vec<u8> {
    let mut manifest: serde_json::Value =
        serde_json::from_slice(source).expect("the client manifest is valid JSON");
    assert!(
        manifest.is_object(),
        "the client manifest must be a JSON object"
    );
    rewrite_manifest_value(&mut manifest, version);
    serde_json::to_vec(&manifest).expect("serializing rewritten manifest")
}

pub(super) fn rewrite_manifest_value(value: &mut serde_json::Value, version: &str) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, entry) in map.iter_mut() {
                if matches!(key.as_str(), "id" | "start_url" | "scope") {
                    continue;
                }
                rewrite_manifest_value(entry, version);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                rewrite_manifest_value(item, version);
            }
        }
        serde_json::Value::String(text) => {
            if text != CLIENT_PAGE && browser_asset(text).is_some() {
                *text = format!("{BUILD_PREFIX}{version}{text}");
            }
        }
        _ => {}
    }
}

/// The page's one inline script (its first `<script>` without attributes),
/// as the browser hashes it: the parser reads every line break as LF.
pub(super) fn inline_script(page: &[u8]) -> Vec<u8> {
    let page = std::str::from_utf8(page).expect("HTML page is UTF-8");
    let start = page
        .find("<script>")
        .expect("client page missing inline <script>")
        + "<script>".len();
    let end = start
        + page[start..]
            .find("</script>")
            .expect("client page missing closing </script>");
    page[start..end]
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .into_bytes()
}

/// A client file: `(mime, raw_bytes, optional_gzip_bytes, immutable_versioned)`.
pub(super) type ClientFile = (&'static str, &'static [u8], Option<&'static [u8]>, bool);

pub(super) fn client_file(path: &str, test_hooks: bool) -> Option<ClientFile> {
    let b = build();
    if path == CLIENT_PAGE {
        let (mime, _) = browser_asset(path)?;
        let (raw, gz) = if test_hooks {
            (&b.hooked_page[..], b.gzip_hooked_page.as_deref())
        } else {
            (&b.page[..], b.gzip_page.as_deref())
        };
        return Some((mime, raw, gz, false));
    }
    // A small, unversioned network check. Never include it in the offline shell.
    if path == "/client/version.json" {
        static INFO: OnceLock<Vec<u8>> = OnceLock::new();
        let data = INFO.get_or_init(|| {
            serde_json::to_vec(&serde_json::json!({
                "build": b.version,
                "windows": env!("NOISE_DESKTOP_VERSION"),
            }))
            .expect("client version JSON")
        });
        return Some(("application/json; charset=utf-8", data, None, false));
    }
    if path == SERVICE_WORKER_PATH {
        let (raw, gz) = if test_hooks {
            (&b.hooked_worker[..], b.gzip_hooked_worker.as_deref())
        } else {
            (&b.worker[..], b.gzip_worker.as_deref())
        };
        return Some(("text/javascript; charset=utf-8", raw, gz, false));
    }
    let (file, versioned) = if let Some(rest) = path.strip_prefix(BUILD_PREFIX) {
        // This build's files only: another version is not found.
        let file = rest.strip_prefix(b.version.as_str())?;
        if file == CLIENT_PAGE {
            return None;
        }
        (file, true)
    } else {
        (path, false)
    };
    let (mime, raw) = browser_asset(file)?;
    let data = if file == MANIFEST_PATH {
        &b.manifest[..]
    } else {
        raw
    };
    let gz = b.gzip_assets.get(file).map(Vec::as_slice);
    Some((mime, data, gz, versioned))
}
