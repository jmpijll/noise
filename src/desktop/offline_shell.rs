//! C09. Keep one complete static client per saved HTTPS origin. A WebView
//! can serve it for one disconnected navigation at that same origin. The
//! browser owns IndexedDB, session lock, outbox and reconnect. Both the
//! page and this cache enforce the saved sign-in deadline.
mod download;
#[cfg(test)]
mod tests;
mod webview;

use super::{config, session_store};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
pub(super) use webview::Page;

const PAGE: &str = "/client/";
const MAX_FILE: usize = 8 * 1024 * 1024;
const MAX_SET: usize = 24 * 1024 * 1024;
const MAX_HEADER: usize = 96 * 1024;
const MAX_SEALED: usize = MAX_SET + MAX_HEADER + 4096;

fn hash(data: &[u8]) -> String {
    crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, data).as_ref())
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

// Never request a URL from a manifest. Only the static page and this
// build's versioned code, styles, fonts and built-in artwork can be saved.
fn mime(path: &str) -> Option<&'static str> {
    Some(match path {
        PAGE => "text/html; charset=utf-8",
        "/offline.mjs" | "/client/vendor/mediabunny.min.mjs" => "text/javascript",
        "/client/manifest.webmanifest" => "application/manifest+json",
        "/client/icon.svg" | "/client/portraits.svg" | "/client/wordmark.svg" => "image/svg+xml",
        "/client/icon-192.png"
        | "/client/icon-512.png"
        | "/client/apple-touch-icon.png"
        | "/client/icon-maskable-512.png" => "image/png",
        "/client/fastenhancer-tiny-simd.wasm" | "/client/fastenhancer-tiny-scalar.wasm" => {
            "application/wasm"
        }
        "/client/fastenhancer-tiny.bin" => "application/octet-stream",
        "/client/Figtree-OFL.txt" | "/client/JetBrainsMono-OFL.txt" => "text/plain",
        "/client/sw.js" => return None,
        _ => {
            let (stem, ext) = path.strip_prefix(PAGE)?.rsplit_once('.')?;
            if stem.is_empty()
                || stem.len() > 80
                || !stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }
            match ext {
                "js" | "mjs" => "text/javascript",
                "css" => "text/css",
                "woff2" => "font/woff2",
                _ => return None,
            }
        }
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: String,
    files: Vec<String>,
    hashes: BTreeMap<String, String>,
}

impl Manifest {
    fn parse(worker: &[u8]) -> Option<Self> {
        let line = worker.split(|c| *c == b'\n').next()?;
        let data = line
            .strip_prefix(b"self.NOISE_SHELL = ")?
            .strip_suffix(b";")?;
        let manifest: Self = serde_json::from_slice(data).ok()?;
        manifest.valid().then_some(manifest)
    }

    fn valid(&self) -> bool {
        let required = [
            PAGE,
            "/client/app.mjs",
            "/client/client.css",
            "/client/shell.js",
            "/client/device-session.mjs",
            "/client/pwa.mjs",
            "/offline.mjs",
        ];
        let mut seen = HashSet::new();
        hex(&self.version, 16)
            && self.files.len() <= 192
            && self.files.len() == self.hashes.len()
            && self.files.iter().all(|path| {
                mime(path).is_some()
                    && seen.insert(path)
                    && self.hashes.get(path).is_some_and(|h| hex(h, 64))
            })
            && required.iter().all(|path| self.hashes.contains_key(*path))
    }

    fn route(&self, path: &str) -> String {
        if path == PAGE {
            PAGE.to_owned()
        } else {
            format!("/client/v/{}{path}", self.version)
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Header {
    manifest: Manifest,
    csp: String,
}

struct Shell {
    header: Header,
    files: HashMap<String, Vec<u8>>,
}

impl Shell {
    fn verified(header: Header, files: HashMap<String, Vec<u8>>) -> Option<Self> {
        let manifest = &header.manifest;
        if !manifest.valid()
            || files.len() != manifest.files.len()
            || header.csp.is_empty()
            || header.csp.len() > 8192
            || !header.csp.bytes().all(|b| (32..=126).contains(&b))
        {
            return None;
        }
        let mut remaining = MAX_SET;
        for path in &manifest.files {
            let file = files.get(path)?;
            remaining = remaining.checked_sub(file.len())?;
            if file.is_empty() || file.len() > MAX_FILE || hash(file) != manifest.hashes[path] {
                return None;
            }
        }
        let meta = format!(
            r#"<meta name="noise-build" content="{}">"#,
            manifest.version
        );
        std::str::from_utf8(files.get(PAGE)?)
            .ok()?
            .contains(&meta)
            .then_some(Self { header, files })
    }

    // One bounded, authenticated blob. Only canonical static metadata and
    // file bodies enter it. No worker source or raw response headers.
    fn encode(&self) -> Option<Vec<u8>> {
        let mut data = serde_json::to_vec(&self.header).ok()?;
        if data.len() > MAX_HEADER {
            return None;
        }
        data.push(b'\n');
        for path in &self.header.manifest.files {
            let file = self.files.get(path)?;
            data.extend_from_slice(&(file.len() as u32).to_le_bytes());
            data.extend_from_slice(file);
        }
        Some(data)
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let end = data.iter().take(MAX_HEADER + 1).position(|b| *b == b'\n')?;
        let header: Header = serde_json::from_slice(&data[..end]).ok()?;
        if !header.manifest.valid() {
            return None;
        }
        let mut rest = &data[end + 1..];
        let mut files = HashMap::new();
        for path in &header.manifest.files {
            let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            if len > MAX_FILE {
                return None;
            }
            files.insert(path.clone(), rest.get(4..4 + len)?.to_vec());
            rest = &rest[4 + len..];
        }
        if !rest.is_empty() {
            return None;
        }
        Self::verified(header, files)
    }
}

#[derive(Deserialize)]
struct Session {
    pin: String,
    token: String,
    // W120: guest and legacy sign-ins can have no deadline.
    #[serde(rename = "expiresAt")]
    expires_at: Option<i64>,
}

impl Session {
    fn load(origin: &str) -> Option<Self> {
        let saved = session_store::load(origin)?;
        Self::parse(&saved, crate::offline::now_ms().ok()?)
    }

    fn parse(saved: &str, now: i64) -> Option<Self> {
        let mut session: Self = serde_json::from_str(saved).ok()?;
        if session.expires_at.is_some_and(|deadline| now >= deadline) {
            return None;
        }
        session.pin.make_ascii_lowercase();
        (hex(&session.pin, 64) && !session.token.is_empty()).then_some(session)
    }
}

fn directory() -> PathBuf {
    config::app_data_dir().join("offline-shells")
}

fn file(dir: &Path, origin: &str) -> PathBuf {
    dir.join(hash(origin.as_bytes()))
}

fn scope(origin: &str, pin: &str) -> String {
    format!("noise/desktop/static-client/v1\n{origin}\n{pin}")
}

fn read(dir: &Path, origin: &str, pin: &str) -> Option<Shell> {
    let mut bytes = vec![];
    std::fs::File::open(file(dir, origin))
        .ok()?
        .take(MAX_SEALED as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_SEALED {
        return None;
    }
    Shell::decode(&session_store::open(&scope(origin, pin), &bytes)?)
}

fn stage(dir: &Path, origin: &str, pin: &str, shell: &Shell) -> Option<tempfile::NamedTempFile> {
    let sealed = session_store::seal(&scope(origin, pin), &shell.encode()?)?;
    if sealed.len() > MAX_SEALED {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
    tmp.write_all(&sealed).ok()?;
    tmp.as_file().sync_all().ok()?;
    Some(tmp)
}

// Serialize just publication and removal. A sign-out, removal or change of
// pin revokes even a download which has already finished writing its temp file.
static UPDATES: LazyLock<Mutex<HashMap<String, Arc<()>>>> = LazyLock::new(Mutex::default);

fn forget_in(dir: &Path, origin: &str) {
    let mut updates = UPDATES.lock().unwrap();
    updates.remove(origin);
    let _ = std::fs::remove_file(file(dir, origin));
}

pub(super) fn forget(origin: &str) {
    forget_in(&directory(), origin);
}

struct Update {
    origin: String,
    id: Arc<()>,
}

impl Update {
    fn begin(origin: &str) -> Option<Self> {
        let mut updates = UPDATES.lock().unwrap();
        if updates.contains_key(origin) {
            return None;
        }
        let id = Arc::new(());
        updates.insert(origin.to_owned(), id.clone());
        Some(Self {
            origin: origin.to_owned(),
            id,
        })
    }

    fn finish(&self, dir: &Path, result: Option<tempfile::NamedTempFile>) {
        let updates = UPDATES.lock().unwrap();
        if !updates
            .get(&self.origin)
            .is_some_and(|id| Arc::ptr_eq(id, &self.id))
        {
            return;
        }
        let target = file(dir, &self.origin);
        if let Some(tmp) = result {
            let _ = tmp.persist(target);
        } else {
            // Explicit pin or membership rejection. Transport or hash
            // failures leave the previous complete build intact.
            let _ = std::fs::remove_file(target);
        }
    }

    fn run(&self, version: &str) {
        let Some(session) = Session::load(&self.origin) else {
            return;
        };
        let dir = directory();
        if read(&dir, &self.origin, &session.pin)
            .is_some_and(|shell| shell.header.manifest.version == version)
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        let result = runtime.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(90),
                download::fetch(&self.origin, &session, version),
            )
            .await
        });
        let tmp = match result {
            Ok(Ok(shell)) => {
                let Some(tmp) = stage(&dir, &self.origin, &session.pin, &shell) else {
                    return;
                };
                Some(tmp)
            }
            Ok(Err(download::Error::Refused)) => None,
            _ => return,
        };
        if Session::load(&self.origin)
            .is_some_and(|s| s.pin == session.pin && s.token == session.token)
        {
            self.finish(&dir, tmp);
        }
    }
}

impl Drop for Update {
    fn drop(&mut self) {
        let mut updates = UPDATES.lock().unwrap();
        if updates
            .get(&self.origin)
            .is_some_and(|id| Arc::ptr_eq(id, &self.id))
        {
            updates.remove(&self.origin);
        }
    }
}

pub(super) fn prepare(origin: &str, build: &str) {
    if !origin.starts_with("https://") || !hex(build, 16) {
        return;
    }
    let Some(update) = Update::begin(origin) else {
        return;
    };
    let build = build.to_owned();
    let _ = std::thread::Builder::new()
        .name("offline-client".into())
        .spawn(move || update.run(&build));
}

// Sent back to the UI only after verifying the complete set off-thread.
pub(super) struct Saved {
    shell: Arc<Shell>,
    pin: String,
}

impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Saved client")
    }
}

pub(super) fn restore(origin: &str) -> Option<Saved> {
    let pin = Session::load(origin)?.pin;
    Some(Saved {
        shell: Arc::new(read(&directory(), origin, &pin)?),
        pin,
    })
}
