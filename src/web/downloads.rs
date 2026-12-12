use std::{
    collections::{HashMap, HashSet},
    io::Read as _,
    time::SystemTime,
};

use tokio::io::AsyncReadExt as _;

use super::*;

/// Maximum accepted `manifest.json` size so a malformed file cannot exhaust memory.
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
/// Streaming read chunk size for both SHA-256 validation and HTTP response streaming.
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum number of deduplicated failure log keys retained in memory.
const MAX_LOGGED_FAILURES: usize = 256;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
struct Manifest {
    version: String,
    files: Vec<ManifestFile>,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
struct ManifestFile {
    name: String,
    kind: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FileStamp {
    size: u64,
    mtime: Option<SystemTime>,
}

impl FileStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            size: meta.len(),
            mtime: meta.modified().ok(),
        }
    }
}

struct CachedManifest {
    stamp: FileStamp,
    raw: Manifest,
}

struct CachedHash {
    stamp: FileStamp,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FailureLogKey {
    name: String,
    stamp: Option<FileStamp>,
    reason: &'static str,
}

#[derive(Default)]
struct DownloadsState {
    manifest: Option<CachedManifest>,
    hashes: HashMap<PathBuf, CachedHash>,
    logged_failures: HashSet<FailureLogKey>,
}

/// Validated installer download directory served publicly under `/download/`.
pub(super) struct Downloads {
    dir: PathBuf,
    state: std::sync::Mutex<DownloadsState>,
    hash_gate: tokio::sync::Mutex<()>,
    /// Downloads streaming at once. Their own pool, so slow public downloads
    /// can never take the request permits (`in_flight`) the API needs.
    streams: Arc<tokio::sync::Semaphore>,
    #[cfg(test)]
    pub(super) hash_computations: AtomicU64,
}

/// At most this many installer downloads stream at once; more get 503.
const MAX_DOWNLOAD_STREAMS: usize = 16;

struct ValidatedDownload {
    path: PathBuf,
    name: String,
    size: u64,
    stamp: FileStamp,
}

impl Downloads {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            state: std::sync::Mutex::new(DownloadsState::default()),
            hash_gate: tokio::sync::Mutex::new(()),
            streams: Arc::new(tokio::sync::Semaphore::new(MAX_DOWNLOAD_STREAMS)),
            #[cfg(test)]
            hash_computations: AtomicU64::new(0),
        }
    }

    fn log_failure_once(
        &self,
        name: &str,
        stamp: Option<FileStamp>,
        reason: &'static str,
        detail: &str,
    ) {
        let key = FailureLogKey {
            name: name.to_owned(),
            stamp,
            reason,
        };
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.logged_failures.contains(&key) {
            return;
        }
        if state.logged_failures.len() >= MAX_LOGGED_FAILURES {
            state.logged_failures.clear();
        }
        state.logged_failures.insert(key);
        drop(state);
        eprintln!("web downloads: ignoring {name:?} ({reason}): {detail}");
    }

    fn clear_failure_logs(&self, name: &str) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.logged_failures.retain(|k| k.name != name);
    }

    fn cached_hash(&self, path: &Path, stamp: FileStamp) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .hashes
            .get(path)
            .filter(|entry| entry.stamp == stamp)
            .map(|entry| entry.sha256.clone())
    }

    async fn load_raw_manifest(&self) -> Option<Manifest> {
        let manifest_path = self.dir.join("manifest.json");
        let meta = match tokio::fs::symlink_metadata(&manifest_path).await {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.manifest = None;
                return None;
            }
            Err(err) => {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.manifest = None;
                drop(state);
                self.log_failure_once("manifest.json", None, "unreadable", &err.to_string());
                return None;
            }
        };
        if !meta.file_type().is_file() {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.manifest = None;
            drop(state);
            self.log_failure_once(
                "manifest.json",
                None,
                "not_regular_file",
                "manifest.json is not a regular file",
            );
            return None;
        }
        let stamp = FileStamp::from_metadata(&meta);
        if stamp.size > MAX_MANIFEST_BYTES {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.manifest = None;
            drop(state);
            self.log_failure_once(
                "manifest.json",
                Some(stamp),
                "too_large",
                "manifest.json exceeds size limit",
            );
            return None;
        }
        {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(cached) = &state.manifest
                && cached.stamp == stamp
            {
                return Some(cached.raw.clone());
            }
        }
        let path_for_read = manifest_path.clone();
        let read_result =
            tokio::task::spawn_blocking(move || read_manifest_blocking(&path_for_read)).await;
        let (actual_stamp, raw) = match read_result {
            Ok(Ok(parsed)) => parsed,
            Ok(Err(err)) => {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.manifest = None;
                drop(state);
                self.log_failure_once("manifest.json", Some(stamp), "invalid_manifest", &err);
                return None;
            }
            Err(_) => return None,
        };
        self.clear_failure_logs("manifest.json");
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.manifest = Some(CachedManifest {
            stamp: actual_stamp,
            raw: raw.clone(),
        });
        Some(raw)
    }

    async fn validate_entry(&self, entry: &ManifestFile) -> Option<(PathBuf, FileStamp)> {
        if !is_valid_download_name(&entry.name) {
            self.log_failure_once(
                &entry.name,
                None,
                "invalid_name",
                "name must be a plain ASCII [A-Za-z0-9._-] filename without '..'",
            );
            return None;
        }
        if !is_valid_sha256_hex(&entry.sha256) {
            self.log_failure_once(
                &entry.name,
                None,
                "invalid_sha256",
                "sha256 must be 64 lowercase hex characters",
            );
            return None;
        }
        let path = self.dir.join(&entry.name);
        let meta = match tokio::fs::symlink_metadata(&path).await {
            Ok(meta) => meta,
            Err(err) => {
                self.log_failure_once(&entry.name, None, "missing", &err.to_string());
                return None;
            }
        };
        if !meta.file_type().is_file() {
            self.log_failure_once(
                &entry.name,
                None,
                "not_regular_file",
                "target is not a regular file",
            );
            return None;
        }
        let mut stamp = FileStamp::from_metadata(&meta);
        if stamp.size != entry.size {
            self.log_failure_once(
                &entry.name,
                Some(stamp),
                "size_mismatch",
                &format!(
                    "file size {} does not match manifest {}",
                    stamp.size, entry.size
                ),
            );
            return None;
        }
        let sha256 = if let Some(cached) = self.cached_hash(&path, stamp) {
            cached
        } else {
            let _gate = self.hash_gate.lock().await;
            if let Some(cached) = self.cached_hash(&path, stamp) {
                cached
            } else {
                let hash_path = path.clone();
                let hashed =
                    tokio::task::spawn_blocking(move || hash_file_blocking(&hash_path)).await;
                match hashed {
                    Ok(Ok((hashed_stamp, sha))) => {
                        #[cfg(test)]
                        self.hash_computations.fetch_add(1, Ordering::Relaxed);
                        {
                            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                            state.hashes.insert(
                                path.clone(),
                                CachedHash {
                                    stamp: hashed_stamp,
                                    sha256: sha.clone(),
                                },
                            );
                        }
                        stamp = hashed_stamp;
                        if stamp.size != entry.size {
                            self.log_failure_once(
                                &entry.name,
                                Some(stamp),
                                "size_mismatch",
                                &format!(
                                    "file size {} does not match manifest {}",
                                    stamp.size, entry.size
                                ),
                            );
                            return None;
                        }
                        sha
                    }
                    Ok(Err(err)) => {
                        self.log_failure_once(
                            &entry.name,
                            Some(stamp),
                            "hash_failed",
                            &err.to_string(),
                        );
                        return None;
                    }
                    Err(_) => return None,
                }
            }
        };
        if sha256 != entry.sha256 {
            self.log_failure_once(
                &entry.name,
                Some(stamp),
                "sha256_mismatch",
                "file sha256 does not match manifest",
            );
            return None;
        }
        self.clear_failure_logs(&entry.name);
        Some((path, stamp))
    }

    async fn served_manifest(&self) -> Option<Vec<u8>> {
        let raw = self.load_raw_manifest().await?;
        let mut seen = HashSet::with_capacity(raw.files.len());
        let mut files = Vec::with_capacity(raw.files.len());
        for entry in raw.files {
            if !seen.insert(entry.name.clone()) {
                self.log_failure_once(
                    &entry.name,
                    None,
                    "duplicate_name",
                    "duplicate file entry in manifest",
                );
                continue;
            }
            if self.validate_entry(&entry).await.is_some() {
                files.push(entry);
            }
        }
        let validated = Manifest {
            version: raw.version,
            files,
        };
        serde_json::to_vec(&validated).ok()
    }

    async fn resolve_file(&self, name: &str) -> Option<ValidatedDownload> {
        if !is_valid_download_name(name) {
            return None;
        }
        let raw = self.load_raw_manifest().await?;
        let entry = raw.files.iter().find(|entry| entry.name == name)?;
        let (path, stamp) = self.validate_entry(entry).await?;
        Some(ValidatedDownload {
            path,
            name: entry.name.clone(),
            size: entry.size,
            stamp,
        })
    }

    pub(super) async fn has_route(&self, path: &str) -> bool {
        if path == DOWNLOADS_MANIFEST_PATH {
            return self.load_raw_manifest().await.is_some();
        }
        let Some(name) = path.strip_prefix(DOWNLOADS_PREFIX) else {
            return false;
        };
        self.resolve_file(name).await.is_some()
    }
}

pub(super) fn is_valid_download_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != "manifest.json"
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn open_regular_std(path: &Path) -> io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

async fn open_regular_tokio(path: &Path) -> io::Result<tokio::fs::File> {
    let mut opts = tokio::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path).await?;
    if !file.metadata().await?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

fn read_manifest_blocking(path: &Path) -> std::result::Result<(FileStamp, Manifest), String> {
    let file = open_regular_std(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err("manifest.json exceeds size limit".to_owned());
    }
    let stamp = FileStamp::from_metadata(&meta);
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("manifest.json exceeds size limit".to_owned());
    }
    let parsed: Manifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    Ok((stamp, parsed))
}

fn hash_file_blocking(path: &Path) -> io::Result<(FileStamp, String)> {
    let mut file = open_regular_std(path)?;
    let before = FileStamp::from_metadata(&file.metadata()?);
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    let after = FileStamp::from_metadata(&file.metadata()?);
    if after != before || total != after.size {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "file changed while hashing",
        ));
    }
    Ok((after, crate::hex_lower(ctx.finish().as_ref())))
}

fn apply_download_headers(headers: &mut HeaderMap, name: &str, size: u64) {
    let disposition = format!(r#"attachment; filename="{name}""#);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox; frame-ancestors 'none'"),
    );
    headers.insert(
        header::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
}

pub(super) async fn serve_download(
    path: &str,
    method: &Method,
    policy: &Policy,
    flush_slot: Arc<FlushSlot>,
    progress: Arc<StreamProgress>,
) -> Response<GuardedBody> {
    let Some(downloads) = policy.downloads.clone() else {
        return failure(StatusCode::NOT_FOUND, "not_found");
    };
    if path == DOWNLOADS_MANIFEST_PATH {
        let Some(body) = downloads.served_manifest().await else {
            return failure(StatusCode::NOT_FOUND, "not_found");
        };
        let mut response = json(StatusCode::OK, Bytes::from(body));
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        return response;
    }
    let Some(name) = path.strip_prefix(DOWNLOADS_PREFIX) else {
        return failure(StatusCode::NOT_FOUND, "not_found");
    };
    let Some(mut validated) = downloads.resolve_file(name).await else {
        return failure(StatusCode::NOT_FOUND, "not_found");
    };
    if *method == Method::HEAD {
        let mut response = Response::new(GuardedBody::plain(Bytes::new()));
        *response.status_mut() = StatusCode::OK;
        apply_download_headers(response.headers_mut(), &validated.name, validated.size);
        return response;
    }

    let Ok(permit) = downloads.streams.clone().try_acquire_owned() else {
        let mut response = failure(StatusCode::SERVICE_UNAVAILABLE, "server_busy");
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    };
    let Some(tasks) = policy.tasks.upgrade() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "server_stopping");
    };

    // Open the validated file and verify its (mtime, size) still matches the
    // validated stamp; if the file changed in between, revalidate once.
    let mut file = match open_validated_file(&validated).await {
        OpenValidated::Ready(file) => file,
        OpenValidated::Changed => {
            let Some(revalidated) = downloads.resolve_file(name).await else {
                return failure(StatusCode::NOT_FOUND, "not_found");
            };
            validated = revalidated;
            match open_validated_file(&validated).await {
                OpenValidated::Ready(file) => file,
                OpenValidated::Changed | OpenValidated::Missing => {
                    return failure(StatusCode::NOT_FOUND, "not_found");
                }
            }
        }
        OpenValidated::Missing => return failure(StatusCode::NOT_FOUND, "not_found"),
    };

    if validated.size == 0 {
        let mut response = Response::new(GuardedBody::with_guard(
            Bytes::new(),
            Some(Box::new(permit)),
            flush_slot,
        ));
        *response.status_mut() = StatusCode::OK;
        apply_download_headers(response.headers_mut(), &validated.name, 0);
        return response;
    }

    let stream_guard = progress.begin_stream();
    let shared_permit = Arc::new(permit);
    let producer_permit = shared_permit.clone();
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(2);
    let total_size = validated.size;
    let spawned = tasks
        .spawn_handler(async move {
            let _permit = producer_permit;
            let mut remaining = total_size;
            while remaining > 0 {
                let Ok(send_permit) = tx.reserve().await else {
                    return;
                };
                let chunk_cap = DOWNLOAD_CHUNK_BYTES.min(remaining as usize);
                let mut buf = vec![0u8; chunk_cap];
                let read = file.read(&mut buf).await;
                match read {
                    Ok(0) => {
                        send_permit.send(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "download file truncated while streaming",
                        )));
                        return;
                    }
                    Ok(n) => {
                        buf.truncate(n);
                        remaining -= n as u64;
                        send_permit.send(Ok(Bytes::from(buf)));
                    }
                    Err(err) => {
                        send_permit.send(Err(err));
                        return;
                    }
                }
            }
        })
        .await;
    if !spawned {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "server_stopping");
    }

    let combined_guard: Box<dyn Send + Sync> = Box::new((shared_permit, stream_guard));
    let mut response = Response::new(GuardedBody::stream(
        rx,
        validated.size,
        Some(combined_guard),
        flush_slot,
    ));
    *response.status_mut() = StatusCode::OK;
    apply_download_headers(response.headers_mut(), &validated.name, validated.size);
    response
}

enum OpenValidated {
    Ready(tokio::fs::File),
    Changed,
    Missing,
}

async fn open_validated_file(validated: &ValidatedDownload) -> OpenValidated {
    let Ok(file) = open_regular_tokio(&validated.path).await else {
        return OpenValidated::Missing;
    };
    let Ok(meta) = file.metadata().await else {
        return OpenValidated::Missing;
    };
    if !meta.is_file() {
        return OpenValidated::Missing;
    }
    if FileStamp::from_metadata(&meta) != validated.stamp {
        return OpenValidated::Changed;
    }
    OpenValidated::Ready(file)
}
