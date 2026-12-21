//! Windows trusted native Noise ID signer (Ed25519 + DPAPI sealed key).
//!
//! Security boundaries enforced here:
//! - One user-owned Ed25519 keypair per Windows user profile, generated lazily
//!   on first use via `ring::signature::Ed25519KeyPair::generate_pkcs8` and
//!   sealed at rest with Windows DPAPI (`CryptProtectData`,
//!   `CRYPTPROTECT_UI_FORBIDDEN`) using dedicated domain entropy.
//! - Private key bytes are never exposed over IPC, never logged, and zeroized
//!   on drop (`SecretBytes`).
//! - No arbitrary signing API exists: this module signs ONLY typed payloads
//!   produced by `crate::cross_dm::binding_signing_bytes` and
//!   `crate::cross_dm::route_signing_bytes`.
//! - No silent sharing: unbound server origins never learn `publicKey`,
//!   `fingerprint`, or whether a local key exists. Per-origin opt-in state and
//!   anti-replay history are isolated per normalized origin and DPAPI-sealed
//!   with the origin as extra entropy.
//! - Server-page commands require an actual focused foreground Noise window,
//!   the currently shown non-launcher trusted server page, matching WebView
//!   origins (`ipc_origin == page_origin == live_webview_origin`), a valid
//!   stored SPKI session pin for that origin, and explicit native Win32 Yes/No
//!   (default **No**) confirmation before signing.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering, compiler_fence},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use windows::Win32::{
    Foundation::{HLOCAL, HWND, LocalFree},
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
    UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
    },
};
use windows::core::PCWSTR;

use crate::{cross_dm, identity::Fingerprint};

use super::{config, session_store, watchdog};

/// Dedicated DPAPI entropy for the local Ed25519 identity key (distinct from
/// `session_store` and per-origin records).
const KEY_ENTROPY: &[u8] = b"noise/desktop/identity-key/v1";
/// Prefix for per-origin DPAPI entropy (`PREFIX || normalized_origin`).
const ORIGIN_ENTROPY_PREFIX: &[u8] = b"noise/desktop/identity-origin/v1\0";
/// Dedicated DPAPI entropy for key-wide DM route epoch anti-equivocation log.
const ROUTE_EPOCHS_ENTROPY: &[u8] = b"noise/desktop/identity-routes/v1";
/// Dedicated DPAPI entropy for the key-wide server pin -> origin owner log.
const PIN_OWNERS_ENTROPY: &[u8] = b"noise/desktop/identity-pin-owners/v1";

const MAX_LABEL_CHARS: usize = 80;
const MAX_CHALLENGE_FUTURE_SECS: i64 = 3600;
const CHALLENGE_REPLAY_RETENTION_SECS: i64 = cross_dm::CHALLENGE_TTL_SECS * 2;
const MAX_USED_CHALLENGES_PER_ORIGIN: usize = 64;
const MAX_SIGNED_ROUTES_GLOBAL: usize = 512;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const PENDING_BIND_TTL_SECS: i64 = cross_dm::CHALLENGE_TTL_SECS;

/// Non-reentrant guard so only one native Noise ID confirmation dialog can be
/// open at a time.
static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

/// Staged in-memory binds when callers opt into `deferCommit: true` so local
/// `OriginBinding` is only persisted after the server confirms `bind_identity`.
#[derive(Clone, Debug)]
struct PendingBind {
    doc_gen: u64,
    origin: String,
    server_pin: String,
    member_id: i64,
    public_key: String,
    fingerprint: String,
    challenge: String,
    issued_at: i64,
    signature: String,
    staged_at: i64,
}

fn pending_binds() -> &'static Mutex<HashMap<(PathBuf, String), PendingBind>> {
    static STORE: OnceLock<Mutex<HashMap<(PathBuf, String), PendingBind>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop staged uncommitted bind handshakes (on navigation, close, key replace,
/// or exit).
pub fn clear_pending_binds(doc_gen: Option<u64>) {
    let mut store = pending_binds().lock().unwrap_or_else(|e| e.into_inner());
    match doc_gen {
        Some(doc) => store.retain(|_, v| v.doc_gen != doc),
        None => store.clear(),
    }
}

fn clear_pending_binds_in(dir: &Path) {
    let mut store = pending_binds().lock().unwrap_or_else(|e| e.into_inner());
    store.retain(|(d, _), _| d != dir);
}

fn clear_pending_bind_for_origin(dir: &Path, normalized_origin: &str) {
    let mut store = pending_binds().lock().unwrap_or_else(|e| e.into_inner());
    store.remove(&(dir.to_path_buf(), normalized_origin.to_owned()));
}

// ------------------------------------------------------------------ types --

/// Zeroized-on-drop wrapper for private key bytes. Intentionally does not
/// implement `Debug`, `Display`, `Clone`, or `Serialize`.
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

fn zeroize_slice(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable pointer inside `buf`.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Public identity metadata (safe for launcher display or opted-in origins).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalIdentityInfo {
    /// 32-byte Ed25519 public key (43-char unpadded base64url).
    pub public_key: String,
    /// Domain-separated SHA-256 fingerprint (64 lowercase hex).
    pub fingerprint: String,
}

/// Unsealed local Ed25519 key material returned ONLY to trusted local Rust
/// code (such as `identity_backup`), never serialized over IPC.
pub struct LocalKeyExport {
    /// Standard RFC 8410 Ed25519 PKCS#8 v2 document bytes (`ring`).
    pub pkcs8: SecretBytes,
    pub public_key: [u8; 32],
    pub fingerprint: String,
}

/// Policy for importing a restored Noise ID key into local DPAPI storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportMode {
    /// Safe default: fail with [`IdentityError::AlreadyExists`] if a local key
    /// is already present (never clobber an existing identity).
    OnlyIfMissing,
    /// Explicitly overwrite an existing local key. Clears stale per-origin
    /// opt-in bindings if the key fingerprint changed.
    ReplaceExisting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityError {
    NotFound,
    AlreadyExists { existing_fingerprint: String },
    InvalidKey(&'static str),
    Storage(String),
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("No Noise ID exists on this PC yet."),
            Self::AlreadyExists { .. } => {
                f.write_str("A Noise ID already exists on this PC.")
            }
            Self::InvalidKey(why) => write!(f, "Invalid Noise ID key ({why})."),
            Self::Storage(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for IdentityError {}

/// Request context derived strictly from the desktop shell & WebView2 — never
/// from the untrusted JS payload.
#[derive(Clone, Copy, Debug)]
pub struct ServerPageContext<'a> {
    pub is_launcher: bool,
    pub is_shown: bool,
    pub window_focused: bool,
    pub doc_token_present: bool,
    pub ipc_origin_url: &'a str,
    pub page_url: &'a str,
    pub live_webview_url: Option<&'a str>,
    pub server_name: Option<&'a str>,
    pub is_trusted_origin: bool,
}

impl ServerPageContext<'_> {
    /// Validate that the caller is the actual focused, currently shown,
    /// non-launcher, trusted Windows server page, and return the WebView-derived
    /// normalized origin (`scheme://host[:port]`).
    pub fn validate_origin(&self) -> Result<String, &'static str> {
        if self.is_launcher
            || config::is_launcher_origin(self.ipc_origin_url)
            || config::is_launcher_origin(self.page_url)
        {
            return Err("Inactive server");
        }
        if !self.is_shown {
            return Err("Inactive server");
        }
        if !self.window_focused {
            return Err("Focus Noise to use your Noise ID.");
        }
        if !self.doc_token_present {
            return Err("Inactive server");
        }
        if !self.is_trusted_origin {
            return Err("Untrusted origin");
        }
        let ipc_origin = config::url_origin(self.ipc_origin_url).ok_or("Untrusted origin")?;
        let page_origin = config::url_origin(self.page_url).ok_or("Inactive server")?;
        let live_origin = self
            .live_webview_url
            .and_then(config::url_origin)
            .ok_or("Inactive server")?;
        if ipc_origin != page_origin || ipc_origin != live_origin {
            return Err("Inactive server");
        }
        Ok(ipc_origin)
    }
}

/// Per-origin opt-in binding + anti-replay state (sealed per origin with DPAPI).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct OriginState {
    #[serde(default)]
    binding: Option<OriginBinding>,
    #[serde(default)]
    used_challenges: Vec<UsedChallenge>,
    #[serde(default)]
    signed_routes: Vec<SignedRouteRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct OriginBinding {
    server_pin: String,
    member_id: i64,
    public_key: String,
    fingerprint: String,
    bound_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct UsedChallenge {
    challenge: String,
    seen_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SignedRouteRecord {
    pair_id: String,
    canonical_server_pin: String,
    #[serde(default)]
    canonical_channel_id: i64,
    max_epoch: i64,
}

/// Key-wide DPAPI-sealed DM route high-water mark log (never exposed to pages).
/// Prevents equivocating across channels or servers for a used `(pair_id, epoch)`
/// while allowing re-signing an identical uncommitted `(pair_id, server_pin,
/// channel_id, epoch)` after fresh user confirmation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RouteEpochLog {
    #[serde(default)]
    routes: Vec<SignedRouteRecord>,
}

/// Key-wide DPAPI-sealed record of which normalized origin holds the local
/// link for each server pin. A pin is a host's identity; a second origin that
/// presents the same pin (from its own page's session) must not borrow the
/// link, the home identity or DM routes of the origin that holds it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PinOwnerLog {
    #[serde(default)]
    owners: Vec<PinOwner>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PinOwner {
    server_pin: String,
    origin: String,
}

/// Structured confirmation prompt rendered into the native Win32 dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmationPrompt {
    pub title: String,
    pub body: String,
}

// ------------------------------------------------------------------ paths & DPAPI --

pub fn default_identity_dir() -> PathBuf {
    config::app_data_dir().join("identity")
}

fn key_file(dir: &Path) -> PathBuf {
    dir.join("default.bin")
}

#[cfg(test)]
fn route_epochs_file(dir: &Path) -> PathBuf {
    dir.join(ROUTE_RECORD.file)
}

#[cfg(test)]
fn pin_owners_file(dir: &Path) -> PathBuf {
    dir.join(PIN_RECORD.file)
}

fn origins_dir(dir: &Path) -> PathBuf {
    dir.join("origins")
}

fn origin_file(dir: &Path, normalized_origin: &str) -> PathBuf {
    let hash = digest(&SHA256, normalized_origin.as_bytes());
    let hex = crate::hex_lower(hash.as_ref());
    origins_dir(dir).join(format!("{hex}.bin"))
}

fn origin_entropy(normalized_origin: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(ORIGIN_ENTROPY_PREFIX.len() + normalized_origin.len());
    out.extend_from_slice(ORIGIN_ENTROPY_PREFIX);
    out.extend_from_slice(normalized_origin.as_bytes());
    out
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    }
}

fn dpapi_seal(entropy: &[u8], plain: &[u8]) -> Result<Vec<u8>, IdentityError> {
    if plain.len() > u32::MAX as usize || entropy.len() > u32::MAX as usize {
        return Err(IdentityError::Storage("Payload too large to seal.".to_owned()));
    }
    let mut out = CRYPT_INTEGER_BLOB::default();
    let ent = blob(entropy);
    // SAFETY: input blobs borrow live slices; DPAPI allocates `out.pbData` via
    // LocalAlloc which we copy out and free immediately.
    unsafe {
        CryptProtectData(
            &blob(plain),
            None,
            Some(&ent),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(|_| IdentityError::Storage("Could not seal Noise ID with Windows DPAPI.".to_owned()))?;
        let sealed = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(sealed)
    }
}

fn dpapi_open(entropy: &[u8], sealed: &[u8]) -> Result<SecretBytes, IdentityError> {
    if sealed.len() > u32::MAX as usize || entropy.len() > u32::MAX as usize {
        return Err(IdentityError::Storage("Sealed payload too large.".to_owned()));
    }
    let mut out = CRYPT_INTEGER_BLOB::default();
    let ent = blob(entropy);
    // SAFETY: input blobs borrow live slices; DPAPI allocates `out.pbData` via
    // LocalAlloc which we copy into `SecretBytes`, zeroize in place, then free.
    unsafe {
        CryptUnprotectData(
            &blob(sealed),
            None,
            Some(&ent),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(|_| IdentityError::Storage("Could not unseal Noise ID with Windows DPAPI.".to_owned()))?;
        let slice = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let plain = SecretBytes::new(slice.to_vec());
        zeroize_slice(slice);
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(plain)
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// ------------------------------------------------------------------ formatting & sanitization --

/// Formats the full 64-hex Noise ID fingerprint into two lines of four 8-char
/// uppercase hex groups so every bit is legible without truncation.
pub fn format_fingerprint_grouped(hex64: &str) -> String {
    let upper = hex64.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    if bytes.len() != 64 {
        return upper;
    }
    let mut out = String::with_capacity(64 + 7);
    for (idx, chunk) in bytes.chunks(8).enumerate() {
        if idx == 4 {
            out.push('\n');
        } else if idx > 0 {
            out.push(' ');
        }
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
    }
    out
}

/// Compact 12-hex display preview (e.g. `0123 4567 89AB`) for launcher status.
/// Native confirmation dialogs ALWAYS show the full 64-hex fingerprint via
/// [`format_fingerprint_grouped`].
pub fn short_fingerprint(hex64: &str) -> String {
    let upper: String = hex64
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(12)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if upper.len() < 12 {
        return upper;
    }
    format!("{} {} {}", &upper[0..4], &upper[4..8], &upper[8..12])
}

/// Reject control characters, newlines, tabs, and Unicode bidirectional
/// override characters so untrusted page labels cannot spoof native dialog text.
fn sanitize_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch.is_control() || is_bidi_control(ch) {
            return None;
        }
        count += 1;
        if count > MAX_LABEL_CHARS {
            return None;
        }
    }
    Some(trimmed.to_owned())
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn sanitize_server_name(name: Option<&str>) -> Option<String> {
    name.and_then(sanitize_label)
}

// ------------------------------------------------------------------ local key management --

fn parse_keypair_and_meta(pkcs8: SecretBytes) -> Result<(Ed25519KeyPair, LocalKeyExport), IdentityError> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_slice())
        .map_err(|_| IdentityError::InvalidKey("not a valid Ed25519 PKCS#8 v2 key"))?;
    let pubkey: [u8; 32] = pair
        .public_key()
        .as_ref()
        .try_into()
        .map_err(|_| IdentityError::InvalidKey("unexpected Ed25519 public key length"))?;
    let fingerprint = cross_dm::identity_fingerprint_hex(&pubkey);
    let export = LocalKeyExport {
        pkcs8,
        public_key: pubkey,
        fingerprint,
    };
    Ok((pair, export))
}

fn load_existing_key_in(
    dir: &Path,
) -> Result<Option<(Ed25519KeyPair, LocalKeyExport)>, IdentityError> {
    let path = key_file(dir);
    let sealed = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(IdentityError::Storage(
                "Could not read the local Noise ID file.".to_owned(),
            ));
        }
    };
    let plain = dpapi_open(KEY_ENTROPY, &sealed)?;
    parse_keypair_and_meta(plain).map(Some)
}

fn write_key_noclobber(dir: &Path, sealed: &[u8]) -> Result<bool, IdentityError> {
    fs::create_dir_all(dir)
        .map_err(|_| IdentityError::Storage("Could not create Noise ID storage directory.".to_owned()))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|_| IdentityError::Storage("Could not stage Noise ID file.".to_owned()))?;
    temp.write_all(sealed)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| IdentityError::Storage("Could not write Noise ID file.".to_owned()))?;
    match temp.persist_noclobber(key_file(dir)) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => Err(IdentityError::Storage(
            "Could not persist Noise ID file.".to_owned(),
        )),
    }
}

fn write_key_atomic_replace(dir: &Path, sealed: &[u8]) -> Result<(), IdentityError> {
    fs::create_dir_all(dir)
        .map_err(|_| IdentityError::Storage("Could not create Noise ID storage directory.".to_owned()))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|_| IdentityError::Storage("Could not stage Noise ID replacement.".to_owned()))?;
    temp.write_all(sealed)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| IdentityError::Storage("Could not write Noise ID replacement.".to_owned()))?;
    temp.persist(key_file(dir))
        .map_err(|_| IdentityError::Storage("Could not replace Noise ID file.".to_owned()))?;
    Ok(())
}

fn generate_ephemeral_key() -> Result<(Ed25519KeyPair, LocalKeyExport), IdentityError> {
    let rng = SystemRandom::new();
    let doc = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| IdentityError::Storage("OS random generator unavailable.".to_owned()))?;
    let pkcs8 = SecretBytes::new(doc.as_ref().to_vec());
    parse_keypair_and_meta(pkcs8)
}

fn ensure_key_in(dir: &Path) -> Result<(Ed25519KeyPair, LocalKeyExport), IdentityError> {
    if let Some(existing) = load_existing_key_in(dir)? {
        return Ok(existing);
    }
    let (pair, export) = generate_ephemeral_key()?;
    let sealed = dpapi_seal(KEY_ENTROPY, export.pkcs8.as_slice())?;
    if write_key_noclobber(dir, &sealed)? {
        Ok((pair, export))
    } else {
        // Another caller created the key concurrently; load theirs without clobbering.
        load_existing_key_in(dir)?
            .ok_or_else(|| IdentityError::Storage("Noise ID disappeared during creation.".to_owned()))
    }
}

fn info_from_export(export: &LocalKeyExport) -> LocalIdentityInfo {
    LocalIdentityInfo {
        public_key: cross_dm::encode_b64(&export.public_key),
        fingerprint: export.fingerprint.clone(),
    }
}

/// Read public metadata of the local Noise ID if it already exists, without
/// creating one.
pub fn local_identity_info() -> Result<Option<LocalIdentityInfo>, IdentityError> {
    local_identity_info_in(&default_identity_dir())
}

pub fn local_identity_info_in(dir: &Path) -> Result<Option<LocalIdentityInfo>, IdentityError> {
    Ok(load_existing_key_in(dir)?.map(|(_, exp)| info_from_export(&exp)))
}

/// Ensure the one default local Noise ID exists and return its public metadata.
pub fn ensure_local_identity_info() -> Result<LocalIdentityInfo, IdentityError> {
    ensure_local_identity_info_in(&default_identity_dir())
}

pub fn ensure_local_identity_info_in(dir: &Path) -> Result<LocalIdentityInfo, IdentityError> {
    let (_, exp) = ensure_key_in(dir)?;
    Ok(info_from_export(&exp))
}

/// Load the existing local Ed25519 key for passphrase-encrypted backup.
/// Returns [`IdentityError::NotFound`] if no key has been created yet.
pub fn load_local_key_for_backup() -> Result<LocalKeyExport, IdentityError> {
    load_local_key_for_backup_in(&default_identity_dir())
}

pub fn load_local_key_for_backup_in(dir: &Path) -> Result<LocalKeyExport, IdentityError> {
    match load_existing_key_in(dir)? {
        Some((_, exp)) => Ok(exp),
        None => Err(IdentityError::NotFound),
    }
}

/// Ensure the local Ed25519 key exists (creating on first use if absent, never
/// clobbering existing) and return it for encrypted backup.
pub fn ensure_local_key_for_backup() -> Result<LocalKeyExport, IdentityError> {
    ensure_local_key_for_backup_in(&default_identity_dir())
}

pub fn ensure_local_key_for_backup_in(dir: &Path) -> Result<LocalKeyExport, IdentityError> {
    let (_, exp) = ensure_key_in(dir)?;
    Ok(exp)
}

/// Inspection result for the local Noise ID file (`default.bin`).
///
/// Distinguishes a missing file (`Absent`), a valid DPAPI-sealed Ed25519 key
/// (`Present`), and a readable regular file whose DPAPI envelope or PKCS#8
/// payload is damaged (`Damaged`), while keeping unrelated filesystem I/O
/// errors as `Err`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalIdentityState {
    Absent,
    Present(LocalIdentityInfo),
    Damaged { digest: [u8; 32] },
}

enum LoadedKeyState {
    Absent,
    Present(LocalKeyExport),
    Damaged(Vec<u8>),
}

fn load_key_state_in(dir: &Path) -> Result<LoadedKeyState, IdentityError> {
    let path = key_file(dir);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LoadedKeyState::Absent),
        Err(_) => {
            return Err(IdentityError::Storage(
                "Could not read the local Noise ID file.".to_owned(),
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(IdentityError::Storage(
            "Could not read the local Noise ID file.".to_owned(),
        ));
    }
    let sealed = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LoadedKeyState::Absent),
        Err(_) => {
            return Err(IdentityError::Storage(
                "Could not read the local Noise ID file.".to_owned(),
            ));
        }
    };
    match dpapi_open(KEY_ENTROPY, &sealed).and_then(parse_keypair_and_meta) {
        Ok((_, export)) => Ok(LoadedKeyState::Present(export)),
        Err(_) => Ok(LoadedKeyState::Damaged(sealed)),
    }
}

/// Inspect the local Noise ID file without creating or modifying it.
pub fn inspect_local_identity() -> Result<LocalIdentityState, IdentityError> {
    inspect_local_identity_in(&default_identity_dir())
}

pub fn inspect_local_identity_in(dir: &Path) -> Result<LocalIdentityState, IdentityError> {
    match load_key_state_in(dir)? {
        LoadedKeyState::Absent => Ok(LocalIdentityState::Absent),
        LoadedKeyState::Present(exp) => Ok(LocalIdentityState::Present(info_from_export(&exp))),
        LoadedKeyState::Damaged(bytes) => {
            let h = digest(&SHA256, &bytes);
            let mut out = [0u8; 32];
            out.copy_from_slice(h.as_ref());
            Ok(LocalIdentityState::Damaged { digest: out })
        }
    }
}

fn preserve_damaged_key_noclobber(dir: &Path, bytes: &[u8]) -> Result<(), IdentityError> {
    persist_damaged_copy(dir, "default.bin", bytes).map_err(IdentityError::Storage)
}

/// Keep unreadable bytes as `<name>.damaged-<time>[-n]` beside the original,
/// never overwriting an earlier copy, and check what was written.
fn persist_damaged_copy(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let fail = |what: &str| format!("Could not {what} damaged Noise ID file.");
    fs::create_dir_all(dir)
        .map_err(|_| "Could not create Noise ID storage directory.".to_owned())?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|_| fail("preserve"))?;
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| "Could not write damaged Noise ID copy.".to_owned())?;
    let stamp = now_secs().max(0);
    for n in 0..100u32 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let dest = dir.join(format!("{name}.damaged-{stamp}{suffix}"));
        match temp.persist_noclobber(&dest) {
            Ok(_) => {
                if fs::read(&dest).is_ok_and(|b| b == bytes) {
                    return Ok(());
                }
                return Err("Could not verify damaged Noise ID copy.".to_owned());
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                temp = e.file;
            }
            Err(_) => return Err(fail("preserve")),
        }
    }
    Err(fail("preserve"))
}

/// Import a validated Ed25519 PKCS#8 v2 key from a decrypted launcher backup.
///
/// Never clobbers an existing or damaged local key when `mode` is
/// [`ImportMode::OnlyIfMissing`]. When [`ImportMode::ReplaceExisting`] replaces
/// a different fingerprint or a damaged `default.bin` (after preserving the
/// damaged bytes via a nonclobbering copy), clears stale per-origin opt-in
/// records and server links so servers ask for fresh confirmation. Route
/// history is kept: it is keyed by key pair, and restoring the same key from
/// a backup must never allow a used revision to be signed again.
pub fn import_local_key(pkcs8: &[u8], mode: ImportMode) -> Result<LocalIdentityInfo, IdentityError> {
    import_local_key_in(&default_identity_dir(), pkcs8, mode)
}

pub fn import_local_key_in(
    dir: &Path,
    pkcs8: &[u8],
    mode: ImportMode,
) -> Result<LocalIdentityInfo, IdentityError> {
    let incoming_secret = SecretBytes::new(pkcs8.to_vec());
    let (_, incoming) = parse_keypair_and_meta(incoming_secret)?;
    let incoming_info = info_from_export(&incoming);
    let sealed = dpapi_seal(KEY_ENTROPY, incoming.pkcs8.as_slice())?;

    match load_key_state_in(dir)? {
        LoadedKeyState::Present(existing) => {
            if existing.fingerprint == incoming.fingerprint {
                return Ok(incoming_info);
            }
            match mode {
                ImportMode::OnlyIfMissing => {
                    return Err(IdentityError::AlreadyExists {
                        existing_fingerprint: existing.fingerprint,
                    });
                }
                ImportMode::ReplaceExisting => {
                    write_key_atomic_replace(dir, &sealed)?;
                    clear_all_origin_bindings_in(dir);
                    return Ok(incoming_info);
                }
            }
        }
        LoadedKeyState::Damaged(damaged_bytes) => match mode {
            ImportMode::OnlyIfMissing => {
                return Err(IdentityError::Storage(
                    "The local Noise ID file is damaged and could not be read.".to_owned(),
                ));
            }
            ImportMode::ReplaceExisting => {
                preserve_damaged_key_noclobber(dir, &damaged_bytes)?;
                write_key_atomic_replace(dir, &sealed)?;
                clear_all_origin_bindings_in(dir);
                return Ok(incoming_info);
            }
        },
        LoadedKeyState::Absent => {}
    }

    if write_key_noclobber(dir, &sealed)? {
        Ok(incoming_info)
    } else {
        // Race with concurrent creation: re-evaluate against what won.
        match load_key_state_in(dir)? {
            LoadedKeyState::Present(existing) => {
                if existing.fingerprint == incoming.fingerprint {
                    return Ok(incoming_info);
                }
                match mode {
                    ImportMode::OnlyIfMissing => Err(IdentityError::AlreadyExists {
                        existing_fingerprint: existing.fingerprint,
                    }),
                    ImportMode::ReplaceExisting => {
                        write_key_atomic_replace(dir, &sealed)?;
                        clear_all_origin_bindings_in(dir);
                        Ok(incoming_info)
                    }
                }
            }
            LoadedKeyState::Damaged(damaged_bytes) => match mode {
                ImportMode::OnlyIfMissing => Err(IdentityError::Storage(
                    "The local Noise ID file is damaged and could not be read.".to_owned(),
                )),
                ImportMode::ReplaceExisting => {
                    preserve_damaged_key_noclobber(dir, &damaged_bytes)?;
                    write_key_atomic_replace(dir, &sealed)?;
                    clear_all_origin_bindings_in(dir);
                    Ok(incoming_info)
                }
            },
            LoadedKeyState::Absent => Err(IdentityError::Storage(
                "Noise ID could not be verified after import.".to_owned(),
            )),
        }
    }
}

// ------------------------------------------------------------------ per-origin sealed state --

fn load_origin_state_in(dir: &Path, normalized_origin: &str) -> OriginState {
    let path = origin_file(dir, normalized_origin);
    let Ok(sealed) = fs::read(&path) else {
        return OriginState::default();
    };
    let entropy = origin_entropy(normalized_origin);
    let Ok(plain) = dpapi_open(&entropy, &sealed) else {
        return OriginState::default();
    };
    serde_json::from_slice(plain.as_slice()).unwrap_or_default()
}

fn save_origin_state_in(
    dir: &Path,
    normalized_origin: &str,
    state: &OriginState,
) -> Result<(), IdentityError> {
    let odir = origins_dir(dir);
    fs::create_dir_all(&odir)
        .map_err(|_| IdentityError::Storage("Could not create origin state directory.".to_owned()))?;
    let json_bytes = SecretBytes::new(
        serde_json::to_vec(state)
            .map_err(|_| IdentityError::Storage("Could not serialize origin state.".to_owned()))?,
    );
    let entropy = origin_entropy(normalized_origin);
    let sealed = dpapi_seal(&entropy, json_bytes.as_slice())?;
    let mut temp = tempfile::NamedTempFile::new_in(&odir)
        .map_err(|_| IdentityError::Storage("Could not stage origin state file.".to_owned()))?;
    temp.write_all(&sealed)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| IdentityError::Storage("Could not write origin state file.".to_owned()))?;
    temp.persist(origin_file(dir, normalized_origin))
        .map_err(|_| IdentityError::Storage("Could not persist origin state file.".to_owned()))?;
    Ok(())
}

/// Clear the local opt-in binding for `normalized_origin` while preserving
/// anti-replay challenge/route history so unbinding cannot reset replay checks.
pub fn clear_origin_binding(normalized_origin: &str) {
    clear_origin_binding_in(&default_identity_dir(), normalized_origin);
}

pub fn clear_origin_binding_in(dir: &Path, normalized_origin: &str) {
    clear_pending_bind_for_origin(dir, normalized_origin);
    let mut state = load_origin_state_in(dir, normalized_origin);
    if state.binding.take().is_some() {
        let _ = save_origin_state_in(dir, normalized_origin, &state);
    }
    release_pin_owner_in(dir, normalized_origin);
}

/// The page stored a session whose pin differs from the one it had: drop any
/// staged (uncommitted) link for that origin. A committed link stays on disk
/// but is inert until the person approves a relink in the native dialog.
pub fn session_pin_changed(normalized_origin: &str) {
    clear_pending_bind_for_origin(&default_identity_dir(), normalized_origin);
}

/// Clear all per-origin opt-in bindings and the server links they back after
/// a key replacement (e.g. launcher restore with `ReplaceExisting`). Route
/// history stays: its records name the key pair they belong to, so they
/// cannot affect another key and still protect this one if it returns. A
/// damaged server-link record is kept as a `.damaged-` copy, never deleted.
fn clear_all_origin_bindings_in(dir: &Path) {
    clear_pending_binds_in(dir);
    for name in [PIN_RECORD.copy, PIN_RECORD.file] {
        let path = dir.join(name);
        if let RecordRead::Damaged(bytes) =
            read_sealed_record::<PinOwnerLog>(&path, PIN_RECORD.entropy)
            && persist_damaged_copy(dir, name, &bytes).is_err()
        {
            continue;
        }
        let _ = fs::remove_file(path);
    }
    let odir = origins_dir(dir);
    let Ok(entries) = fs::read_dir(&odir) else {
        return;
    };
    for entry in entries.flatten() {
        let _ = fs::remove_file(entry.path());
    }
}

// ------------------------------------------------------------------ protected records --

/// A key-wide DPAPI-sealed record. Every save writes a protected copy first
/// and the record itself second, so a readable copy is never older than the
/// record. Restoring from it therefore never lowers a route high-water mark
/// or forgets a server link. A damaged record is kept beside the restored
/// one; nothing here deletes or resets history to get signing going again.
#[derive(Clone, Copy)]
struct ProtectedRecord {
    file: &'static str,
    copy: &'static str,
    entropy: &'static [u8],
    label: &'static str,
}

const ROUTE_RECORD: ProtectedRecord = ProtectedRecord {
    file: "route_epochs.bin",
    copy: "route_epochs.copy.bin",
    entropy: ROUTE_EPOCHS_ENTROPY,
    label: "route history",
};

const PIN_RECORD: ProtectedRecord = ProtectedRecord {
    file: "pin_owners.bin",
    copy: "pin_owners.copy.bin",
    entropy: PIN_OWNERS_ENTROPY,
    label: "server links",
};

/// Why a protected record cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordProblem {
    /// Windows refused to open it (a lock, permissions or security software).
    /// Nothing is changed: it may be readable after a restart.
    Inaccessible,
    /// It was read, but DPAPI or the parser rejects it and no protected copy
    /// is usable.
    Damaged,
}

enum RecordRead<T> {
    Missing,
    Good(T, Vec<u8>),
    Damaged(Vec<u8>),
    Inaccessible,
}

fn read_sealed_record<T: serde::de::DeserializeOwned>(
    path: &Path,
    entropy: &[u8],
) -> RecordRead<T> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return RecordRead::Inaccessible;
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return RecordRead::Missing,
        Err(_) => return RecordRead::Inaccessible,
    }
    let sealed = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return RecordRead::Missing,
        Err(_) => return RecordRead::Inaccessible,
    };
    let parsed = dpapi_open(entropy, &sealed)
        .ok()
        .and_then(|plain| serde_json::from_slice::<T>(plain.as_slice()).ok());
    match parsed {
        Some(value) => RecordRead::Good(value, sealed),
        None => RecordRead::Damaged(sealed),
    }
}

/// A line in the local desktop log (never shown to a page). Tests stay out
/// of the real log.
fn log_line(text: &str) {
    #[cfg(not(test))]
    super::log::line("identity", text);
    #[cfg(test)]
    let _ = text;
}

fn write_file_atomic(dir: &Path, dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}

fn missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Recoveries made since the launcher last asked, per identity directory.
fn recovered_records() -> &'static Mutex<HashMap<PathBuf, Vec<&'static str>>> {
    static RECOVERED: OnceLock<Mutex<HashMap<PathBuf, Vec<&'static str>>>> = OnceLock::new();
    RECOVERED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn note_recovered(dir: &Path, what: &'static str) {
    let mut map = recovered_records()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let list = map.entry(dir.to_path_buf()).or_default();
    if !list.contains(&what) {
        list.push(what);
    }
}

fn take_recovered(dir: &Path) -> Vec<&'static str> {
    recovered_records()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(dir)
        .unwrap_or_default()
}

fn record_key(rec: ProtectedRecord) -> &'static str {
    if rec.file == PIN_RECORD.file {
        "serverLinks"
    } else {
        "routeHistory"
    }
}

/// Load a protected record. A missing record (with no copy) is empty; a
/// damaged or missing record with a readable copy is restored from the copy
/// after the damaged bytes are kept. Anything else fails closed.
fn load_protected<T: serde::de::DeserializeOwned + Default>(
    dir: &Path,
    rec: ProtectedRecord,
) -> Result<T, RecordProblem> {
    let main = dir.join(rec.file);
    let copy = dir.join(rec.copy);
    let damaged = match read_sealed_record::<T>(&main, rec.entropy) {
        RecordRead::Good(value, sealed) => {
            // Records written before the copy existed get one now.
            if missing(&copy) {
                let _ = write_file_atomic(dir, &copy, &sealed);
            }
            return Ok(value);
        }
        RecordRead::Inaccessible => return Err(RecordProblem::Inaccessible),
        RecordRead::Missing => None,
        RecordRead::Damaged(bytes) => Some(bytes),
    };
    match read_sealed_record::<T>(&copy, rec.entropy) {
        RecordRead::Good(value, sealed) => {
            if let Some(bytes) = &damaged
                && persist_damaged_copy(dir, rec.file, bytes).is_err()
            {
                return Err(RecordProblem::Damaged);
            }
            write_file_atomic(dir, &main, &sealed).map_err(|_| RecordProblem::Inaccessible)?;
            note_recovered(dir, record_key(rec));
            log_line(&format!(
                "Noise ID {} could not be read; restored it from its protected copy",
                rec.label
            ));
            Ok(value)
        }
        RecordRead::Missing if damaged.is_none() => Ok(T::default()),
        RecordRead::Inaccessible => Err(RecordProblem::Inaccessible),
        RecordRead::Missing | RecordRead::Damaged(_) => Err(RecordProblem::Damaged),
    }
}

fn save_protected<T: Serialize>(
    dir: &Path,
    rec: ProtectedRecord,
    value: &T,
) -> Result<(), IdentityError> {
    let fail =
        |what: &str| IdentityError::Storage(format!("Could not {what} Noise ID {}.", rec.label));
    fs::create_dir_all(dir).map_err(|_| fail("create the folder for"))?;
    let json_bytes = SecretBytes::new(serde_json::to_vec(value).map_err(|_| fail("serialize"))?);
    let sealed = dpapi_seal(rec.entropy, json_bytes.as_slice())?;
    // Copy first: a crash between the two writes leaves the copy ahead.
    write_file_atomic(dir, &dir.join(rec.copy), &sealed)
        .map_err(|_| fail("save the protected copy of"))?;
    write_file_atomic(dir, &dir.join(rec.file), &sealed).map_err(|_| fail("save"))?;
    Ok(())
}

// Shown on a server page: say what is wrong and where the fix is. The
// launcher ("Switch server…") explains the repair.
const ROUTES_INACCESSIBLE: &str = "Windows blocked your Noise ID home conversation history on this PC. Choose Switch server… in the server menu for help.";
const ROUTES_DAMAGED: &str = "Your Noise ID home conversation history on this PC is damaged. Choose Switch server… in the server menu for help.";
const LINKS_INACCESSIBLE: &str = "Windows blocked your Noise ID server links on this PC. Choose Switch server… in the server menu for help.";
const LINKS_DAMAGED: &str = "Your Noise ID server links on this PC are damaged. Choose Switch server… in the server menu for help.";

fn load_route_epochs_in(dir: &Path) -> Result<RouteEpochLog, &'static str> {
    // A missing log is normal at first use. Never treat an unreadable record
    // as an empty history and sign a previously used revision.
    load_protected(dir, ROUTE_RECORD).map_err(|problem| match problem {
        RecordProblem::Inaccessible => ROUTES_INACCESSIBLE,
        RecordProblem::Damaged => ROUTES_DAMAGED,
    })
}

fn save_route_epochs_in(dir: &Path, log: &RouteEpochLog) -> Result<(), IdentityError> {
    save_protected(dir, ROUTE_RECORD, log)
}

// ------------------------------------------------------------------ pin owners --

/// Refusal when a page's session names a pin another origin holds the link for.
const PIN_HELD_ELSEWHERE: &str =
    "This server's pin is linked to another server address on this PC. Remove that server first.";

fn load_pin_owners_in(dir: &Path) -> Result<PinOwnerLog, &'static str> {
    load_protected(dir, PIN_RECORD).map_err(|problem| match problem {
        RecordProblem::Inaccessible => LINKS_INACCESSIBLE,
        RecordProblem::Damaged => LINKS_DAMAGED,
    })
}

fn save_pin_owners_in(dir: &Path, log: &PinOwnerLog) -> Result<(), IdentityError> {
    save_protected(dir, PIN_RECORD, log)
}

/// The committed link `origin` holds, read strictly: `Err` when its record
/// exists but cannot be read, so callers fail closed.
fn strict_origin_binding(dir: &Path, origin: &str) -> Result<Option<OriginBinding>, ()> {
    match read_sealed_record::<OriginState>(&origin_file(dir, origin), &origin_entropy(origin)) {
        RecordRead::Missing => Ok(None),
        RecordRead::Good(state, _) => Ok(state.binding),
        RecordRead::Damaged(_) | RecordRead::Inaccessible => Err(()),
    }
}

/// Whether an origin other than `origin` holds `pin_hex`. An entry whose
/// origin provably has no committed link to that pin with the local key
/// protects nothing (e.g. it was restored from a protected copy after that
/// server was removed) and is dropped from `log`; any doubt keeps it.
fn pin_held_elsewhere(dir: &Path, log: &mut PinOwnerLog, pin_hex: &str, origin: &str) -> bool {
    let local_fp = match local_identity_info_in(dir) {
        Ok(Some(info)) => Some(info.fingerprint),
        _ => None,
    };
    let mut held = false;
    log.owners.retain(|o| {
        if o.server_pin != pin_hex || o.origin == origin {
            return true;
        }
        let still = match (&local_fp, strict_origin_binding(dir, &o.origin)) {
            (Some(fp), Ok(binding)) => {
                binding.is_some_and(|b| b.server_pin == pin_hex && &b.fingerprint == fp)
            }
            _ => true,
        };
        if !still {
            log_line("released a Noise ID server link whose address no longer holds that link");
        }
        held |= still;
        still
    });
    held
}

/// `Err` when `pin_hex` (canonical) is held by an origin other than `origin`.
fn check_pin_owner_in(dir: &Path, pin_hex: &str, origin: &str) -> Result<(), &'static str> {
    let mut log = load_pin_owners_in(dir)?;
    let before = log.owners.len();
    if pin_held_elsewhere(dir, &mut log, pin_hex, origin) {
        return Err(PIN_HELD_ELSEWHERE);
    }
    if log.owners.len() != before {
        let _ = save_pin_owners_in(dir, &log);
    }
    Ok(())
}

/// Record `origin` as the holder of `pin_hex`, replacing any pin it held
/// before. Refused (nothing written) when another origin holds `pin_hex`.
fn claim_pin_owner_in(dir: &Path, pin_hex: &str, origin: &str) -> Result<(), &'static str> {
    let mut log = load_pin_owners_in(dir)?;
    let before = log.owners.len();
    if pin_held_elsewhere(dir, &mut log, pin_hex, origin) {
        return Err(PIN_HELD_ELSEWHERE);
    }
    if log.owners.len() == before
        && log
            .owners
            .iter()
            .any(|o| o.server_pin == pin_hex && o.origin == origin)
        && log.owners.iter().filter(|o| o.origin == origin).count() == 1
    {
        return Ok(());
    }
    log.owners.retain(|o| o.origin != origin);
    log.owners.push(PinOwner {
        server_pin: pin_hex.to_owned(),
        origin: origin.to_owned(),
    });
    save_pin_owners_in(dir, &log).map_err(|_| "Could not save Noise ID server link.")
}

fn release_pin_owner_in(dir: &Path, origin: &str) {
    let Ok(mut log) = load_pin_owners_in(dir) else { return };
    let before = log.owners.len();
    log.owners.retain(|o| o.origin != origin);
    if log.owners.len() != before {
        let _ = save_pin_owners_in(dir, &log);
    }
}

// ------------------------------------------------------------------ launcher record check --

/// Saved server addresses with a committed link to the same server pin.
/// `holder` is the one this PC uses (`None` until one is first used).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkConflict {
    pub holder: Option<String>,
    pub origins: Vec<String>,
}

/// What the launcher shows about the key-wide records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordsReport {
    pub server_links: Result<(), RecordProblem>,
    pub route_history: Result<(), RecordProblem>,
    /// Records restored from a protected copy or rebuilt since the last check
    /// (`"serverLinks"`, `"routeHistory"`, `"serverLinksRebuilt"`).
    pub recovered: Vec<&'static str>,
    pub conflicts: Vec<LinkConflict>,
}

/// Launcher only: check the key-wide records and repair what can be repaired
/// safely. `saved_origins` is `None` when the saved server list could not be
/// read.
///
/// Server links that are damaged with no usable copy are rebuilt from the
/// committed per-server links of saved servers, but only when every input is
/// trustworthy: the server list and every saved server's record were read,
/// the local key is readable or absent, and no two saved addresses hold a
/// link to the same pin. Otherwise signing stays paused and the report says
/// why. Route history is never rebuilt: a partial history could let a used
/// revision be signed again.
pub fn check_protected_records_in(dir: &Path, saved_origins: Option<&[String]>) -> RecordsReport {
    let route_history = load_protected::<RouteEpochLog>(dir, ROUTE_RECORD).map(|_| ());

    let key = inspect_local_identity_in(dir);
    let local_fp = match &key {
        Ok(LocalIdentityState::Present(info)) => Some(info.fingerprint.clone()),
        _ => None,
    };
    let key_trusted = matches!(
        key,
        Ok(LocalIdentityState::Present(_) | LocalIdentityState::Absent)
    );

    let mut origins: Vec<String> = saved_origins.map(<[String]>::to_vec).unwrap_or_default();
    origins.sort();
    origins.dedup();
    let mut every_origin_read = saved_origins.is_some();
    let mut by_pin: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for origin in &origins {
        match strict_origin_binding(dir, origin) {
            Ok(Some(binding)) if local_fp.as_deref() == Some(binding.fingerprint.as_str()) => {
                by_pin
                    .entry(binding.server_pin)
                    .or_default()
                    .push(origin.clone());
            }
            Ok(_) => {}
            Err(()) => {
                // A damaged per-server record is inert for good; one Windows
                // would not open may hold a link once it can be read.
                if matches!(
                    read_sealed_record::<OriginState>(
                        &origin_file(dir, origin),
                        &origin_entropy(origin)
                    ),
                    RecordRead::Inaccessible
                ) {
                    every_origin_read = false;
                }
            }
        }
    }

    let owners = load_protected::<PinOwnerLog>(dir, PIN_RECORD);
    let holder_of = |pin: &str| -> Option<String> {
        let log = owners.as_ref().ok()?;
        log.owners
            .iter()
            .find(|o| o.server_pin == pin)
            .map(|o| o.origin.clone())
    };
    let conflicts: Vec<LinkConflict> = by_pin
        .iter()
        .filter(|(_, list)| list.len() > 1)
        .map(|(pin, list)| LinkConflict {
            holder: holder_of(pin.as_str()).filter(|h| list.contains(h)),
            origins: list.clone(),
        })
        .collect();

    let server_links = match owners {
        Ok(_) => Ok(()),
        Err(RecordProblem::Inaccessible) => Err(RecordProblem::Inaccessible),
        Err(RecordProblem::Damaged) => {
            if every_origin_read
                && key_trusted
                && conflicts.is_empty()
                && rebuild_pin_owners(dir, &by_pin)
            {
                note_recovered(dir, "serverLinksRebuilt");
                log_line(
                    "Noise ID server links could not be read; rebuilt them from the saved servers' links",
                );
                Ok(())
            } else {
                Err(RecordProblem::Damaged)
            }
        }
    };

    RecordsReport {
        server_links,
        route_history,
        recovered: take_recovered(dir),
        conflicts,
    }
}

/// Keep the damaged record (and a damaged copy), then write owners derived
/// from unambiguous committed links.
fn rebuild_pin_owners(
    dir: &Path,
    by_pin: &std::collections::BTreeMap<String, Vec<String>>,
) -> bool {
    for name in [PIN_RECORD.file, PIN_RECORD.copy] {
        match read_sealed_record::<PinOwnerLog>(&dir.join(name), PIN_RECORD.entropy) {
            RecordRead::Damaged(bytes) => {
                if persist_damaged_copy(dir, name, &bytes).is_err() {
                    return false;
                }
            }
            RecordRead::Inaccessible => return false,
            RecordRead::Missing | RecordRead::Good(..) => {}
        }
    }
    let log = PinOwnerLog {
        owners: by_pin
            .iter()
            .filter_map(|(pin, list)| match list.as_slice() {
                [only] => Some(PinOwner {
                    server_pin: pin.clone(),
                    origin: only.clone(),
                }),
                _ => None,
            })
            .collect(),
    };
    save_pin_owners_in(dir, &log).is_ok()
}

// ------------------------------------------------------------------ stored session pin --

/// Extract and validate the stored 32-byte SPKI server pin from the DPAPI
/// `session_store` JSON for `normalized_origin`.
pub fn load_stored_pin(normalized_origin: &str) -> Option<Fingerprint> {
    let raw = session_store::load(normalized_origin)?;
    parse_session_pin_json(&raw)
}

fn parse_session_pin_json(raw: &str) -> Option<Fingerprint> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let pin_str = val.get("pin")?.as_str()?;
    crate::invite::parse_pin(pin_str).ok()
}

// ------------------------------------------------------------------ native confirmation --

struct DialogGuard;

impl DialogGuard {
    fn acquire() -> Result<Self, &'static str> {
        if DIALOG_OPEN.swap(true, Ordering::SeqCst) {
            return Err("A Noise ID confirmation is already open.");
        }
        watchdog::modal_loop(true);
        Ok(Self)
    }
}

impl Drop for DialogGuard {
    fn drop(&mut self) {
        watchdog::modal_loop(false);
        DIALOG_OPEN.store(false, Ordering::SeqCst);
    }
}

/// Explicit native Win32 Yes/No dialog with **No** as the default button
/// (`MB_DEFBUTTON2`).
pub fn confirm_native_dialog(hwnd: HWND, prompt: &ConfirmationPrompt) -> bool {
    let title_w: Vec<u16> = prompt
        .title
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let body_w: Vec<u16> = prompt
        .body
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: owner HWND and NUL-terminated UTF-16 buffers stay alive for the
    // duration of the modal `MessageBoxW` call.
    unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(body_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
        ) == IDYES
    }
}

fn build_bind_prompt(
    normalized_origin: &str,
    server_name: Option<&str>,
    server_pin_hex: &str,
    account_label: &str,
    member_id: i64,
    own_fingerprint: &str,
    replacing_member_id: Option<i64>,
) -> ConfirmationPrompt {
    let site_line = match sanitize_server_name(server_name) {
        Some(name) if name != normalized_origin => format!("{name} ({normalized_origin})"),
        _ => normalized_origin.to_owned(),
    };
    let replace_note = match replacing_member_id {
        Some(prev) => format!(
            "\nNote: This replaces your previous local link on this server (Member #{prev}).\n"
        ),
        None => String::new(),
    };
    let body = format!(
        "Share your Noise ID with this server?\n\n\
         Server: {site_line}\n\
         Server pin:\n{}\n\n\
         Account on this server: {account_label} (Member #{member_id})\n{replace_note}\n\
         Your Noise ID:\n{}\n\n\
         Servers you link can tell these accounts belong to the same Noise ID.\n\
         Only this server and your DM contacts on it will see this Noise ID. \
         Your local nicknames and sessions are never shared across servers.",
        format_fingerprint_grouped(server_pin_hex),
        format_fingerprint_grouped(own_fingerprint),
    );
    ConfirmationPrompt {
        title: "Link Noise ID to this server?".to_owned(),
        body,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_route_prompt(
    action: RouteAction,
    normalized_origin: &str,
    server_name: Option<&str>,
    canonical_pin_hex: &str,
    canonical_channel_id: i64,
    member_id: i64,
    peer_fingerprint: &str,
    peer_label: Option<&str>,
    epoch: i64,
) -> ConfirmationPrompt {
    let site_line = match sanitize_server_name(server_name) {
        Some(name) if name != normalized_origin => format!("{name} ({normalized_origin})"),
        _ => normalized_origin.to_owned(),
    };
    let headline = match action {
        RouteAction::Propose => "Propose this server as your shared DM home?",
        RouteAction::Accept => "Accept this server as your shared DM home?",
    };
    let peer_line = match peer_label {
        Some(label) => format!("Peer local name on this server: {label}\n"),
        None => String::new(),
    };
    let body = format!(
        "{headline}\n\n\
         DM home server: {site_line}\n\
         DM home pin:\n{}\n\
         DM home channel: #{canonical_channel_id}\n\n\
         Your account: Member #{member_id}\n\
         {peer_line}Peer full Noise ID:\n{}\n\n\
         Route version (epoch): {epoch}\n\n\
         Once both of you sign, active DMs between these two Noise IDs will use \
         this home server. Other servers stay read-only until cleared.",
        format_fingerprint_grouped(canonical_pin_hex),
        format_fingerprint_grouped(peer_fingerprint),
    );
    ConfirmationPrompt {
        title: "Confirm DM home server?".to_owned(),
        body,
    }
}

// ------------------------------------------------------------------ IPC command logic --

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteAction {
    Propose,
    Accept,
}

impl RouteAction {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "propose" => Some(Self::Propose),
            "accept" => Some(Self::Accept),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Propose => "propose",
            Self::Accept => "accept",
        }
    }
}

fn parse_positive_i64(payload: &Value, key: &str) -> Option<i64> {
    let v = payload.get(key)?.as_i64()?;
    (1..=MAX_SAFE_INTEGER).contains(&v).then_some(v)
}

/// Production entry point for `"getIdentityStatus"` on a server page.
pub fn handle_get_identity_status(
    ctx: &ServerPageContext<'_>,
    payload: &Value,
) -> Result<Value, &'static str> {
    handle_get_identity_status_with(ctx, payload, &default_identity_dir(), load_stored_pin)
}

/// Production entry point for `"clearIdentityBinding"` on a server page.
pub fn handle_clear_identity_binding(ctx: &ServerPageContext<'_>) -> Result<Value, &'static str> {
    handle_clear_identity_binding_with(ctx, &default_identity_dir())
}

/// Production entry point for `"signIdentityBind"` on a server page.
pub fn handle_sign_identity_bind<FReverify>(
    ctx: &ServerPageContext<'_>,
    doc_gen: u64,
    payload: &Value,
    hwnd: HWND,
    reverify: FReverify,
) -> Result<Value, &'static str>
where
    FReverify: FnOnce(&str) -> bool,
{
    let _guard = DialogGuard::acquire()?;
    handle_sign_identity_bind_with(
        ctx,
        doc_gen,
        payload,
        &default_identity_dir(),
        now_secs(),
        load_stored_pin,
        |prompt| confirm_native_dialog(hwnd, prompt),
        reverify,
    )
}

/// Production entry point for `"commitIdentityBinding"` on a server page
/// (completes a `signIdentityBind` called with `deferCommit: true` once the
/// host accepts `bind_identity` and returns the verified `IdentityProof`).
pub fn handle_commit_identity_binding(
    ctx: &ServerPageContext<'_>,
    doc_gen: u64,
    payload: &Value,
) -> Result<Value, &'static str> {
    handle_commit_identity_binding_with(
        ctx,
        doc_gen,
        payload,
        &default_identity_dir(),
        now_secs(),
        load_stored_pin,
    )
}

/// Production entry point for `"signDmRoute"` on a server page.
pub fn handle_sign_dm_route<FReverify>(
    ctx: &ServerPageContext<'_>,
    payload: &Value,
    hwnd: HWND,
    reverify: FReverify,
) -> Result<Value, &'static str>
where
    FReverify: FnOnce(&str) -> bool,
{
    let _guard = DialogGuard::acquire()?;
    handle_sign_dm_route_with(
        ctx,
        payload,
        &default_identity_dir(),
        load_stored_pin,
        |prompt| confirm_native_dialog(hwnd, prompt),
        reverify,
    )
}

pub fn handle_get_identity_status_with<FPin>(
    ctx: &ServerPageContext<'_>,
    payload: &Value,
    dir: &Path,
    mut load_pin: FPin,
) -> Result<Value, &'static str>
where
    FPin: FnMut(&str) -> Option<Fingerprint>,
{
    let origin = ctx.validate_origin()?;
    let requested_member_id = match payload.get("memberId") {
        None | Some(Value::Null) => None,
        Some(_) => Some(parse_positive_i64(payload, "memberId").ok_or("Invalid memberId")?),
    };

    let unbound = || {
        json!({
            "available": true,
            "bound": false,
            "origin": origin,
        })
    };

    let Some(stored_pin) = load_pin(&origin) else {
        return Ok(unbound());
    };
    let state = load_origin_state_in(dir, &origin);
    let Some(binding) = state.binding else {
        return Ok(unbound());
    };
    let Ok(bound_pin) = crate::invite::parse_pin(&binding.server_pin) else {
        return Ok(unbound());
    };
    if !bool::from(bound_pin.ct_eq(&stored_pin)) {
        return Ok(unbound());
    }
    if let Some(req_member) = requested_member_id
        && binding.member_id != req_member
    {
        return Ok(unbound());
    }
    // Verify the local key still exists and matches the bound fingerprint.
    let Ok(Some(local)) = local_identity_info_in(dir) else {
        return Ok(unbound());
    };
    if local.fingerprint != binding.fingerprint || local.public_key != binding.public_key {
        return Ok(unbound());
    }
    // A pin held by another origin is not this origin's (fail closed); a
    // link made before the owner log existed is recorded on first use.
    let bound_pin_hex = crate::invite::format_pin(&bound_pin);
    if let Err(err) = claim_pin_owner_in(dir, &bound_pin_hex, &origin) {
        log_line(if err == PIN_HELD_ELSEWHERE {
            "a saved server address shares its server pin with another address that holds the Noise ID link; the launcher lists both"
        } else {
            "Noise ID server links could not be read; the launcher explains how to recover"
        });
        return Ok(unbound());
    }

    Ok(json!({
        "available": true,
        "bound": true,
        "origin": origin,
        "serverPin": binding.server_pin,
        "memberId": binding.member_id,
        "publicKey": local.public_key,
        "fingerprint": local.fingerprint,
    }))
}

pub fn handle_clear_identity_binding_with(
    ctx: &ServerPageContext<'_>,
    dir: &Path,
) -> Result<Value, &'static str> {
    let origin = ctx.validate_origin()?;
    clear_origin_binding_in(dir, &origin);
    Ok(json!(true))
}

#[allow(clippy::too_many_arguments)]
pub fn handle_sign_identity_bind_with<FPin, FConfirm, FReverify>(
    ctx: &ServerPageContext<'_>,
    doc_gen: u64,
    payload: &Value,
    dir: &Path,
    now: i64,
    mut load_pin: FPin,
    mut confirm: FConfirm,
    reverify: FReverify,
) -> Result<Value, &'static str>
where
    FPin: FnMut(&str) -> Option<Fingerprint>,
    FConfirm: FnMut(&ConfirmationPrompt) -> bool,
    FReverify: FnOnce(&str) -> bool,
{
    let origin = ctx.validate_origin()?;

    // Never trust payload.origin as authority; reject if supplied and mismatched.
    if let Some(claimed_origin) = payload.get("origin").and_then(Value::as_str) {
        let normalized_claimed = config::url_origin(claimed_origin).ok_or("Origin mismatch")?;
        if normalized_claimed != origin || claimed_origin != origin {
            return Err("Origin mismatch");
        }
    }

    let stored_pin = load_pin(&origin).ok_or("Sign in to this server before using your Noise ID.")?;

    let server_pin_str = payload
        .get("serverPin")
        .and_then(Value::as_str)
        .ok_or("Server pin mismatch")?;
    let req_pin = crate::invite::parse_pin(server_pin_str).map_err(|_| "Server pin mismatch")?;
    if !bool::from(req_pin.ct_eq(&stored_pin)) {
        return Err("Server pin mismatch");
    }
    let canonical_pin_hex = crate::invite::format_pin(&stored_pin);

    let member_id = parse_positive_i64(payload, "memberId").ok_or("Invalid memberId")?;

    let account_label = payload
        .get("accountLabel")
        .and_then(Value::as_str)
        .and_then(sanitize_label)
        .ok_or("Invalid account label")?;

    let challenge_str = payload
        .get("challenge")
        .and_then(Value::as_str)
        .ok_or("Invalid challenge")?;
    let challenge = cross_dm::decode_b64_32(challenge_str, "challenge")
        .map_err(|_| "Invalid challenge")?;
    let challenge_b64 = cross_dm::encode_b64(&challenge);

    if let Some(expires_val) = payload.get("expiresAt").filter(|v| !v.is_null()) {
        let expires_at = expires_val.as_i64().ok_or("Invalid challenge")?;
        if expires_at <= now {
            return Err("Challenge expired");
        }
        if expires_at > now.saturating_add(MAX_CHALLENGE_FUTURE_SECS) {
            return Err("Invalid challenge");
        }
    }

    let replace = payload
        .get("replace")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let defer_commit = payload
        .get("deferCommit")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut state = load_origin_state_in(dir, &origin);
    state
        .used_challenges
        .retain(|c| now.saturating_sub(c.seen_at) <= CHALLENGE_REPLAY_RETENTION_SECS);
    if state
        .used_challenges
        .iter()
        .any(|c| c.challenge == challenge_b64)
    {
        return Err("Challenge already used");
    }

    // Check existing binding on this origin before creating or revealing any key.
    let mut replacing_member = None;
    if let Some(existing) = &state.binding
        && let Ok(existing_pin) = crate::invite::parse_pin(&existing.server_pin)
        && bool::from(existing_pin.ct_eq(&stored_pin))
        && existing.member_id != member_id
    {
        if !replace {
            return Err("Wrong account for this server's Noise ID binding.");
        }
        replacing_member = Some(existing.member_id);
    }
    // The session pin is the page's claim, not proof: a committed link made
    // under another pin is never moved silently. Relinking it is allowed only
    // through the native dialog below, which names both pins (default No).
    let previous_pin_hex = state
        .binding
        .as_ref()
        .filter(|existing| {
            !crate::invite::parse_pin(&existing.server_pin)
                .is_ok_and(|p| bool::from(p.ct_eq(&stored_pin)))
        })
        .map(|existing| existing.server_pin.clone());
    // Another origin may not borrow a pin (and with it the home identity)
    // that a different server address holds the link for on this PC.
    check_pin_owner_in(dir, &canonical_pin_hex, &origin)?;

    // Load an existing key or generate a candidate key IN MEMORY ONLY so
    // cancelling (or navigating away during) the first link dialog never leaves
    // an unwanted `default.bin` on disk before a backup restore.
    let (keypair, export, is_new_key) = match load_existing_key_in(dir)
        .map_err(|_| "Could not load local Noise ID.")?
    {
        Some((pair, exp)) => (pair, exp, false),
        None => {
            let (pair, exp) = generate_ephemeral_key()
                .map_err(|_| "Could not generate local Noise ID.")?;
            (pair, exp, true)
        }
    };

    let mut prompt = build_bind_prompt(
        &origin,
        ctx.server_name,
        &canonical_pin_hex,
        &account_label,
        member_id,
        &export.fingerprint,
        replacing_member,
    );
    if let Some(previous) = &previous_pin_hex {
        prompt.title = "Server pin changed. Relink Noise ID?".to_owned();
        prompt.body = format!(
            "WARNING: this server's pin is not the one your Noise ID was linked to.\n\n\
             Linked pin:\n{}\n\n\
             Continue only if the server's owner told you its identity changed. \
             Otherwise choose No: the old link stays inactive.\n\n{}",
            format_fingerprint_grouped(previous),
            prompt.body,
        );
    }
    if !confirm(&prompt) {
        return Err("Cancelled");
    }

    // Close TOCTOU window: confirm the same document, foreground focus,
    // navigation epoch, and origin are still active after the modal dialog.
    if !reverify(&origin) {
        return Err("Inactive server");
    }

    // Persist the newly generated default key ONLY after explicit consent and
    // post-dialog re-verification. Never clobber if a key appeared concurrently.
    if is_new_key {
        let sealed = dpapi_seal(KEY_ENTROPY, export.pkcs8.as_slice())
            .map_err(|_| "Could not seal local Noise ID.")?;
        let created = write_key_noclobber(dir, &sealed)
            .map_err(|_| "Could not save local Noise ID.")?;
        if !created {
            return Err("Noise ID changed while confirming. Try again.");
        }
    }

    // Sign ONLY using the typed `cross_dm::binding_signing_bytes` builder,
    // binding the WebView-derived normalized `origin` (never from payload).
    let signing_bytes = cross_dm::binding_signing_bytes(
        &stored_pin,
        &origin,
        member_id,
        &export.public_key,
        &challenge,
        now,
    );
    let sig = keypair.sign(&signing_bytes);
    let signature_b64 = cross_dm::encode_b64(sig.as_ref());
    let public_key_b64 = cross_dm::encode_b64(&export.public_key);

    // Always record the consumed challenge on disk (anti-replay).
    state.used_challenges.push(UsedChallenge {
        challenge: challenge_b64.clone(),
        seen_at: now,
    });
    if state.used_challenges.len() > MAX_USED_CHALLENGES_PER_ORIGIN {
        let drop_n = state.used_challenges.len() - MAX_USED_CHALLENGES_PER_ORIGIN;
        state.used_challenges.drain(0..drop_n);
    }

    if defer_commit {
        // Persist consumed challenge only; leave `state.binding` untouched
        // until the host confirms `bind_identity` via `commitIdentityBinding`.
        save_origin_state_in(dir, &origin, &state)
            .map_err(|_| "Could not save Noise ID challenge state.")?;
        let mut store = pending_binds().lock().unwrap_or_else(|e| e.into_inner());
        store.retain(|_, v| now.saturating_sub(v.staged_at) <= PENDING_BIND_TTL_SECS);
        store.insert(
            (dir.to_path_buf(), origin.clone()),
            PendingBind {
                doc_gen,
                origin: origin.clone(),
                server_pin: canonical_pin_hex.clone(),
                member_id,
                public_key: public_key_b64.clone(),
                fingerprint: export.fingerprint.clone(),
                challenge: challenge_b64.clone(),
                issued_at: now,
                signature: signature_b64.clone(),
                staged_at: now,
            },
        );
    } else {
        clear_pending_bind_for_origin(dir, &origin);
        claim_pin_owner_in(dir, &canonical_pin_hex, &origin)?;
        state.binding = Some(OriginBinding {
            server_pin: canonical_pin_hex.clone(),
            member_id,
            public_key: public_key_b64.clone(),
            fingerprint: export.fingerprint.clone(),
            bound_at: now,
        });
        save_origin_state_in(dir, &origin, &state)
            .map_err(|_| "Could not save Noise ID server link.")?;
    }

    Ok(json!({
        "publicKey": public_key_b64,
        "fingerprint": export.fingerprint,
        "serverPin": canonical_pin_hex,
        "origin": origin,
        "memberId": member_id,
        "challenge": challenge_b64,
        "issuedAt": now,
        "signature": signature_b64,
        "pendingCommit": defer_commit,
    }))
}

fn payload_str<'a>(payload: &'a Value, camel: &str, snake: &str) -> Option<&'a str> {
    payload
        .get(camel)
        .or_else(|| payload.get(snake))
        .and_then(Value::as_str)
}

fn payload_i64(payload: &Value, camel: &str, snake: &str) -> Option<i64> {
    payload
        .get(camel)
        .or_else(|| payload.get(snake))
        .and_then(Value::as_i64)
}

/// Complete a `deferCommit: true` bind handshake once the host accepts
/// `bind_identity` and returns the verified `IdentityProof`.
pub fn handle_commit_identity_binding_with<FPin>(
    ctx: &ServerPageContext<'_>,
    doc_gen: u64,
    payload: &Value,
    dir: &Path,
    now: i64,
    mut load_pin: FPin,
) -> Result<Value, &'static str>
where
    FPin: FnMut(&str) -> Option<Fingerprint>,
{
    let origin = ctx.validate_origin()?;
    let stored_pin = load_pin(&origin).ok_or("Sign in to this server before using your Noise ID.")?;
    let canonical_pin_hex = crate::invite::format_pin(&stored_pin);

    let pending = {
        let mut store = pending_binds().lock().unwrap_or_else(|e| e.into_inner());
        store.retain(|_, v| now.saturating_sub(v.staged_at) <= PENDING_BIND_TTL_SECS);
        store.remove(&(dir.to_path_buf(), origin.clone()))
    }
    .ok_or("No pending Noise ID link to confirm.")?;

    if pending.doc_gen != doc_gen
        || pending.origin != origin
        || pending.server_pin != canonical_pin_hex
    {
        return Err("Pending Noise ID link no longer matches this page.");
    }

    let proof = cross_dm::IdentityProof {
        public_key: payload_str(payload, "publicKey", "public_key")
            .ok_or("Invalid identity proof")?
            .to_owned(),
        fingerprint: payload_str(payload, "fingerprint", "fingerprint")
            .ok_or("Invalid identity proof")?
            .to_owned(),
        server_pin: payload_str(payload, "serverPin", "server_pin")
            .ok_or("Invalid identity proof")?
            .to_owned(),
        origin: payload_str(payload, "origin", "origin")
            .ok_or("Invalid identity proof")?
            .to_owned(),
        member_id: payload_i64(payload, "memberId", "member_id")
            .ok_or("Invalid identity proof")?,
        challenge: payload_str(payload, "challenge", "challenge")
            .ok_or("Invalid identity proof")?
            .to_owned(),
        issued_at: payload_i64(payload, "issuedAt", "issued_at")
            .ok_or("Invalid identity proof")?,
        signature: payload_str(payload, "signature", "signature")
            .ok_or("Invalid identity proof")?
            .to_owned(),
    };

    if proof.public_key != pending.public_key
        || proof.fingerprint != pending.fingerprint
        || proof.server_pin != pending.server_pin
        || proof.origin != pending.origin
        || proof.member_id != pending.member_id
        || proof.challenge != pending.challenge
        || proof.issued_at != pending.issued_at
        || proof.signature != pending.signature
    {
        return Err("Identity proof does not match the confirmed link.");
    }

    cross_dm::verify_binding_proof(&proof, &stored_pin, Some(&origin), pending.member_id)
        .map_err(|_| "Invalid identity proof")?;

    let local = local_identity_info_in(dir)
        .map_err(|_| "Could not load local Noise ID.")?
        .ok_or("Could not load local Noise ID.")?;
    if local.fingerprint != pending.fingerprint || local.public_key != pending.public_key {
        return Err("Local Noise ID changed before link completed.");
    }

    // Re-checked at commit: another origin may have linked this pin while the
    // host was answering.
    claim_pin_owner_in(dir, &canonical_pin_hex, &origin)?;
    let mut state = load_origin_state_in(dir, &origin);
    state.binding = Some(OriginBinding {
        server_pin: canonical_pin_hex.clone(),
        member_id: pending.member_id,
        public_key: pending.public_key.clone(),
        fingerprint: pending.fingerprint.clone(),
        bound_at: now,
    });
    save_origin_state_in(dir, &origin, &state)
        .map_err(|_| "Could not save Noise ID server link.")?;

    Ok(json!({
        "committed": true,
        "bound": true,
        "origin": origin,
        "serverPin": canonical_pin_hex,
        "memberId": pending.member_id,
        "publicKey": pending.public_key,
        "fingerprint": pending.fingerprint,
    }))
}

#[allow(clippy::too_many_arguments)]
pub fn handle_sign_dm_route_with<FPin, FConfirm, FReverify>(
    ctx: &ServerPageContext<'_>,
    payload: &Value,
    dir: &Path,
    mut load_pin: FPin,
    mut confirm: FConfirm,
    reverify: FReverify,
) -> Result<Value, &'static str>
where
    FPin: FnMut(&str) -> Option<Fingerprint>,
    FConfirm: FnMut(&ConfirmationPrompt) -> bool,
    FReverify: FnOnce(&str) -> bool,
{
    let origin = ctx.validate_origin()?;

    // Never trust payload.origin as authority; reject if supplied and mismatched.
    if let Some(claimed_origin) = payload.get("origin").and_then(Value::as_str) {
        let normalized_claimed = config::url_origin(claimed_origin).ok_or("Origin mismatch")?;
        if normalized_claimed != origin || claimed_origin != origin {
            return Err("Origin mismatch");
        }
    }

    let action = payload
        .get("action")
        .and_then(Value::as_str)
        .and_then(RouteAction::parse)
        .ok_or("Invalid route action")?;

    let stored_pin = load_pin(&origin).ok_or("Sign in to this server before using your Noise ID.")?;

    let member_id = parse_positive_i64(payload, "memberId").ok_or("Invalid memberId")?;

    // Require existing local key & matching per-origin opt-in binding.
    let (keypair, export) = load_existing_key_in(dir)
        .map_err(|_| "Could not load local Noise ID.")?
        .ok_or("Noise ID is not linked to this server.")?;
    let own_pubkey_b64 = cross_dm::encode_b64(&export.public_key);

    let state = load_origin_state_in(dir, &origin);
    let binding = state
        .binding
        .as_ref()
        .ok_or("Noise ID is not linked to this server.")?;
    let bound_pin = crate::invite::parse_pin(&binding.server_pin)
        .map_err(|_| "Noise ID is not linked to this server.")?;
    if !bool::from(bound_pin.ct_eq(&stored_pin))
        || binding.fingerprint != export.fingerprint
        || binding.public_key != own_pubkey_b64
    {
        return Err("Noise ID is not linked to this server.");
    }
    if binding.member_id != member_id {
        return Err("Wrong account for this server's Noise ID binding.");
    }
    // Never sign a DM home for a pin whose link another origin holds (fail
    // closed); a link made before the owner log existed is recorded here.
    match claim_pin_owner_in(dir, &crate::invite::format_pin(&bound_pin), &origin) {
        Ok(()) => {}
        Err(PIN_HELD_ELSEWHERE) => return Err("Noise ID is not linked to this server."),
        Err(err) => return Err(err),
    }

    // Own server only: canonicalServerPin MUST equal this origin's stored pin.
    let canonical_pin_str = payload
        .get("canonicalServerPin")
        .and_then(Value::as_str)
        .ok_or("DM home must be this server.")?;
    let canonical_pin =
        crate::invite::parse_pin(canonical_pin_str).map_err(|_| "DM home must be this server.")?;
    if !bool::from(canonical_pin.ct_eq(&stored_pin)) {
        return Err("DM home must be this server.");
    }
    let canonical_pin_hex = crate::invite::format_pin(&stored_pin);

    // Validate peer public key, peer fingerprint, and derived pair ID.
    let peer_pk_str = payload
        .get("peerPublicKey")
        .and_then(Value::as_str)
        .ok_or("Invalid peer public key")?;
    let peer_pubkey = cross_dm::decode_b64_32(peer_pk_str, "peerPublicKey")
        .map_err(|_| "Invalid peer public key")?;
    if bool::from(peer_pubkey.ct_eq(&export.public_key)) {
        return Err("Invalid peer public key");
    }

    let expected_peer_fp = cross_dm::identity_fingerprint_hex(&peer_pubkey);
    let claimed_peer_fp = payload
        .get("peerFingerprint")
        .and_then(Value::as_str)
        .ok_or("Peer fingerprint mismatch")?;
    if claimed_peer_fp != expected_peer_fp {
        return Err("Peer fingerprint mismatch");
    }

    let (derived_pair_id, _, _) = cross_dm::derive_pair_id(&export.public_key, &peer_pubkey)
        .map_err(|_| "Pair ID mismatch")?;
    let claimed_pair_str = payload
        .get("pairId")
        .and_then(Value::as_str)
        .ok_or("Pair ID mismatch")?;
    let claimed_pair_id =
        crate::invite::parse_pin(claimed_pair_str).map_err(|_| "Pair ID mismatch")?;
    if !bool::from(claimed_pair_id.ct_eq(&derived_pair_id)) {
        return Err("Pair ID mismatch");
    }
    let pair_id_hex = crate::hex_lower(&derived_pair_id);

    let canonical_channel_id =
        parse_positive_i64(payload, "canonicalChannelId").ok_or("Invalid canonical channel ID")?;

    let requested_epoch = parse_positive_i64(payload, "epoch").ok_or("Invalid epoch")?;

    // Check key-wide route epoch anti-equivocation log (plus any legacy
    // per-origin record):
    // - `accept` stays strictly pinned to the peer's exact proposal epoch:
    //   lower epochs and conflicting targets at `max_epoch` are rejected.
    // - `propose` keeps `requested_epoch` when strictly higher than `max_epoch`
    //   or when retrying the exact identical `(pair_id, server_pin, channel_id,
    //   max_epoch)` target (Ed25519 over identical bytes cannot equivocate).
    // - `propose` targeting a different `(server_pin, channel_id)` at a used
    //   epoch (e.g. declined on Server A -> propose on Server B, or recreated
    //   channel) or a lower epoch advances cleanly to `max_epoch + 1` (guarded
    //   against `MAX_SAFE_INTEGER` overflow) so cross-server switches never
    //   deadlock while never equivocating on any used epoch.
    let mut route_log = load_route_epochs_in(dir)?;
    let prev_record = route_log
        .routes
        .iter()
        .chain(state.signed_routes.iter())
        .filter(|r| r.pair_id == pair_id_hex)
        .max_by_key(|r| r.max_epoch)
        .cloned();
    let last_epoch = prev_record.as_ref().map_or(0, |prev| prev.max_epoch);
    if !cross_dm::plausible_route_epoch(last_epoch, requested_epoch) {
        return Err("Route epoch too far ahead");
    }
    let effective_epoch = match prev_record {
        None => requested_epoch,
        Some(prev) => {
            let same_pin = crate::invite::parse_pin(&prev.canonical_server_pin)
                .is_ok_and(|p| bool::from(p.ct_eq(&stored_pin)));
            let same_channel = prev.canonical_channel_id == canonical_channel_id;
            let same_target = same_pin && same_channel;
            match action {
                RouteAction::Accept => {
                    if requested_epoch < prev.max_epoch
                        || (requested_epoch == prev.max_epoch && !same_target)
                    {
                        return Err("Route epoch already signed");
                    }
                    requested_epoch
                }
                RouteAction::Propose => {
                    if requested_epoch > prev.max_epoch
                        || (requested_epoch == prev.max_epoch && same_target)
                    {
                        requested_epoch
                    } else {
                        if prev.max_epoch >= MAX_SAFE_INTEGER {
                            return Err("Route epoch overflow");
                        }
                        let next_epoch = prev
                            .max_epoch
                            .checked_add(1)
                            .filter(|&e| (1..=MAX_SAFE_INTEGER).contains(&e))
                            .ok_or("Route epoch overflow")?;
                        requested_epoch.max(next_epoch)
                    }
                }
            }
        }
    };

    let peer_label = match payload.get("peerLabel") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(sanitize_label(s).ok_or("Invalid peer label")?),
        Some(_) => return Err("Invalid peer label"),
    };

    // For `accept`, cryptographically verify the peer's proposerSignature before
    // showing the native confirmation dialog.
    match action {
        RouteAction::Accept => {
            let prop_sig_str = payload
                .get("proposerSignature")
                .and_then(Value::as_str)
                .ok_or("Invalid proposer signature")?;
            let prop_sig = cross_dm::decode_b64_64(prop_sig_str, "proposerSignature")
                .map_err(|_| "Invalid proposer signature")?;
            cross_dm::verify_route_signature(
                &peer_pubkey,
                &derived_pair_id,
                &stored_pin,
                canonical_channel_id,
                effective_epoch,
                &prop_sig,
            )
            .map_err(|_| "Invalid proposer signature")?;
        }
        RouteAction::Propose => {
            if let Some(v) = payload.get("proposerSignature")
                && !v.is_null()
            {
                return Err("Invalid proposer signature");
            }
        }
    }

    let prompt = build_route_prompt(
        action,
        &origin,
        ctx.server_name,
        &canonical_pin_hex,
        canonical_channel_id,
        member_id,
        &expected_peer_fp,
        peer_label.as_deref(),
        effective_epoch,
    );
    if !confirm(&prompt) {
        return Err("Cancelled");
    }

    if !reverify(&origin) {
        return Err("Inactive server");
    }

    // Sign ONLY using the typed `cross_dm::route_signing_bytes` builder.
    let signing_bytes = cross_dm::route_signing_bytes(
        &derived_pair_id,
        &stored_pin,
        canonical_channel_id,
        effective_epoch,
    );
    let sig = keypair.sign(&signing_bytes);
    let signature_b64 = cross_dm::encode_b64(sig.as_ref());

    if let Some(rec) = route_log
        .routes
        .iter_mut()
        .find(|r| r.pair_id == pair_id_hex)
    {
        rec.canonical_server_pin = canonical_pin_hex.clone();
        rec.canonical_channel_id = canonical_channel_id;
        rec.max_epoch = effective_epoch;
    } else {
        route_log.routes.push(SignedRouteRecord {
            pair_id: pair_id_hex.clone(),
            canonical_server_pin: canonical_pin_hex.clone(),
            canonical_channel_id,
            max_epoch: effective_epoch,
        });
        if route_log.routes.len() > MAX_SIGNED_ROUTES_GLOBAL {
            let drop_n = route_log.routes.len() - MAX_SIGNED_ROUTES_GLOBAL;
            route_log.routes.drain(0..drop_n);
        }
    }
    save_route_epochs_in(dir, &route_log)
        .map_err(|_| "Could not save Noise ID route history.")?;

    Ok(json!({
        "action": action.as_str(),
        "pairId": pair_id_hex,
        "publicKey": own_pubkey_b64,
        "fingerprint": export.fingerprint,
        "canonicalServerPin": canonical_pin_hex,
        "canonicalChannelId": canonical_channel_id,
        "epoch": effective_epoch,
        "signature": signature_b64,
    }))
}

// ------------------------------------------------------------------ tests --

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN_A: &str = "https://alpha.example";
    const PAGE_A: &str = "https://alpha.example/client/";
    const ORIGIN_B: &str = "https://beta.example";
    const PAGE_B: &str = "https://beta.example/client/";
    const NOW: i64 = 1_766_276_700;

    fn pin(byte: u8) -> Fingerprint {
        [byte; 32]
    }

    fn pin_hex(byte: u8) -> String {
        crate::invite::format_pin(&pin(byte))
    }

    fn ctx_a() -> ServerPageContext<'static> {
        ServerPageContext {
            is_launcher: false,
            is_shown: true,
            window_focused: true,
            doc_token_present: true,
            ipc_origin_url: "https://ALPHA.example:443/client/?x=1",
            page_url: PAGE_A,
            live_webview_url: Some(PAGE_A),
            server_name: Some("Alpha Guild"),
            is_trusted_origin: true,
        }
    }

    fn ctx_b() -> ServerPageContext<'static> {
        ServerPageContext {
            is_launcher: false,
            is_shown: true,
            window_focused: true,
            doc_token_present: true,
            ipc_origin_url: PAGE_B,
            page_url: PAGE_B,
            live_webview_url: Some(PAGE_B),
            server_name: Some("Beta Guild"),
            is_trusted_origin: true,
        }
    }

    fn make_peer_key() -> (Ed25519KeyPair, [u8; 32], String, String) {
        let rng = SystemRandom::new();
        let doc = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap();
        let pubkey: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();
        let b64 = cross_dm::encode_b64(&pubkey);
        let fp = cross_dm::identity_fingerprint_hex(&pubkey);
        (pair, pubkey, b64, fp)
    }

    fn bind_req(challenge: u8, pin_byte: u8, member_id: i64) -> Value {
        json!({
            "challenge": cross_dm::encode_b64(&[challenge; 32]),
            "serverPin": pin_hex(pin_byte),
            "memberId": member_id,
            "accountLabel": "alice",
            "expiresAt": NOW + 300,
        })
    }

    #[test]
    fn a_page_saved_pin_change_never_moves_the_link_without_a_native_relink() {
        let dir = tempfile::tempdir().unwrap();
        // The page's session pin, as `saveSession` would change it.
        let session_pin = std::cell::Cell::new(0xAA_u8);
        let loader = |_: &str| Some(pin(session_pin.get()));

        handle_sign_identity_bind_with(&ctx_a(), 1, &bind_req(0x51, 0xAA, 7), dir.path(), NOW, loader, |_| true, |_| true)
            .unwrap();
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap()["bound"],
            true
        );

        // The page now claims another pin: the link is inert, not moved.
        session_pin.set(0xBB);
        let st = handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap();
        assert_eq!(st["bound"], false);
        assert!(st.get("publicKey").is_none());
        let route = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({ "action": "propose", "memberId": 7 }),
            dir.path(),
            loader,
            |_| panic!("no dialog for an inert link"),
            |_| true,
        );
        assert_eq!(route.unwrap_err(), "Noise ID is not linked to this server.");

        // Relinking shows both pins in the native dialog; No keeps the old link.
        let mut seen = None;
        let declined = handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &bind_req(0x52, 0xBB, 7),
            dir.path(),
            NOW,
            loader,
            |p| {
                seen = Some(p.clone());
                false
            },
            |_| true,
        );
        assert_eq!(declined.unwrap_err(), "Cancelled");
        let seen = seen.expect("a pin change always asks natively");
        assert!(seen.title.contains("Server pin changed"));
        assert!(seen.body.contains(&format_fingerprint_grouped(&pin_hex(0xAA))), "names the linked pin");
        assert!(seen.body.contains(&format_fingerprint_grouped(&pin_hex(0xBB))), "names the new pin");
        assert_eq!(load_origin_state_in(dir.path(), ORIGIN_A).binding.unwrap().server_pin, pin_hex(0xAA));
        session_pin.set(0xAA);
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap()["bound"],
            true,
            "the old link still works with its own pin"
        );

        // An approved relink moves the link and its pin ownership.
        session_pin.set(0xBB);
        handle_sign_identity_bind_with(&ctx_a(), 1, &bind_req(0x53, 0xBB, 7), dir.path(), NOW, loader, |_| true, |_| true)
            .unwrap();
        let st = handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap();
        assert_eq!(st["bound"], true);
        assert_eq!(st["serverPin"], pin_hex(0xBB));
        assert_eq!(
            load_pin_owners_in(dir.path()).unwrap().owners,
            vec![PinOwner { server_pin: pin_hex(0xBB), origin: ORIGIN_A.to_owned() }]
        );
    }

    #[test]
    fn another_origin_cannot_borrow_a_pin_linked_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        // Beta's page claims Alpha's (public) pin.
        let loader = |_: &str| Some(pin(0xAA));
        handle_sign_identity_bind_with(&ctx_a(), 1, &bind_req(0x61, 0xAA, 7), dir.path(), NOW, loader, |_| true, |_| true)
            .unwrap();

        let borrowed = handle_sign_identity_bind_with(
            &ctx_b(),
            1,
            &bind_req(0x62, 0xAA, 9),
            dir.path(),
            NOW,
            loader,
            |_| panic!("refused before any dialog"),
            |_| true,
        );
        assert_eq!(borrowed.unwrap_err(), PIN_HELD_ELSEWHERE);
        let mut deferred_req = bind_req(0x63, 0xAA, 9);
        deferred_req["deferCommit"] = json!(true);
        let deferred = handle_sign_identity_bind_with(
            &ctx_b(),
            1,
            &deferred_req,
            dir.path(),
            NOW,
            loader,
            |_| panic!("refused before any dialog"),
            |_| true,
        );
        assert_eq!(deferred.unwrap_err(), PIN_HELD_ELSEWHERE);
        assert!(load_origin_state_in(dir.path(), ORIGIN_B).binding.is_none());

        // A Beta link that predates the owner log (or was copied in) is inert:
        // no status, no DM home signature.
        let mut legacy = load_origin_state_in(dir.path(), ORIGIN_A);
        legacy.used_challenges.clear();
        save_origin_state_in(dir.path(), ORIGIN_B, &legacy).unwrap();
        let st_b = handle_get_identity_status_with(&ctx_b(), &json!({}), dir.path(), loader).unwrap();
        assert_eq!(st_b["bound"], false);
        assert!(st_b.get("publicKey").is_none());
        let route = handle_sign_dm_route_with(
            &ctx_b(),
            &json!({ "action": "propose", "memberId": 7 }),
            dir.path(),
            loader,
            |_| panic!("refused before any dialog"),
            |_| true,
        );
        assert_eq!(route.unwrap_err(), "Noise ID is not linked to this server.");
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap()["bound"],
            true,
            "Alpha keeps its link"
        );

        // Removing Alpha (its server, or its link) releases the pin: Beta may
        // then link it after the usual native confirmation.
        clear_origin_binding_in(dir.path(), ORIGIN_A);
        clear_origin_binding_in(dir.path(), ORIGIN_B);
        handle_sign_identity_bind_with(&ctx_b(), 1, &bind_req(0x64, 0xAA, 9), dir.path(), NOW, loader, |_| true, |_| true)
            .unwrap();
        assert_eq!(
            handle_get_identity_status_with(&ctx_b(), &json!({}), dir.path(), loader).unwrap()["bound"],
            true
        );
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap()["bound"],
            false
        );
    }

    #[test]
    fn a_link_made_before_the_pin_owner_log_is_claimed_on_first_use() {
        let dir = tempfile::tempdir().unwrap();
        let loader = |_: &str| Some(pin(0xAA));
        handle_sign_identity_bind_with(&ctx_a(), 1, &bind_req(0x71, 0xAA, 7), dir.path(), NOW, loader, |_| true, |_| true)
            .unwrap();
        // As if upgraded from a build without the owner log (or its copy).
        remove_pin_owner_files(dir.path());
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap()["bound"],
            true
        );
        let borrowed = handle_sign_identity_bind_with(
            &ctx_b(),
            1,
            &bind_req(0x72, 0xAA, 9),
            dir.path(),
            NOW,
            loader,
            |_| panic!("refused before any dialog"),
            |_| true,
        );
        assert_eq!(borrowed.unwrap_err(), PIN_HELD_ELSEWHERE);
    }

    #[test]
    fn key_created_lazily_dpapi_sealed_and_never_clobbered_by_import() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(local_identity_info_in(dir.path()).unwrap(), None);
        assert_eq!(
            load_local_key_for_backup_in(dir.path()).err(),
            Some(IdentityError::NotFound)
        );

        let info1 = ensure_local_identity_info_in(dir.path()).unwrap();
        let info2 = ensure_local_identity_info_in(dir.path()).unwrap();
        assert_eq!(info1, info2, "single stable local default Noise ID");

        let export = load_local_key_for_backup_in(dir.path()).unwrap();
        assert_eq!(export.fingerprint, info1.fingerprint);
        // On-disk file must be DPAPI-sealed, never containing raw PKCS#8 or public key bytes.
        let on_disk = fs::read(key_file(dir.path())).unwrap();
        assert!(
            !on_disk.windows(32).any(|w| w == export.public_key),
            "key file must be sealed with DPAPI"
        );

        // Generating a second key and importing with OnlyIfMissing MUST refuse to clobber.
        let rng = SystemRandom::new();
        let other_doc = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let err = import_local_key_in(dir.path(), other_doc.as_ref(), ImportMode::OnlyIfMissing)
            .unwrap_err();
        assert_eq!(
            err,
            IdentityError::AlreadyExists {
                existing_fingerprint: info1.fingerprint.clone()
            }
        );
        assert_eq!(local_identity_info_in(dir.path()).unwrap(), Some(info1.clone()));

        // Re-importing the exact same key is idempotent even in OnlyIfMissing mode.
        let same = import_local_key_in(
            dir.path(),
            export.pkcs8.as_slice(),
            ImportMode::OnlyIfMissing,
        )
        .unwrap();
        assert_eq!(same, info1);

        // Corrupt bytes are rejected without touching existing key.
        assert!(matches!(
            import_local_key_in(dir.path(), b"not-a-pkcs8-key", ImportMode::ReplaceExisting),
            Err(IdentityError::InvalidKey(_))
        ));
        assert_eq!(local_identity_info_in(dir.path()).unwrap(), Some(info1));

        // Explicit ReplaceExisting switches the local key.
        let replaced =
            import_local_key_in(dir.path(), other_doc.as_ref(), ImportMode::ReplaceExisting)
                .unwrap();
        assert_ne!(replaced.fingerprint, export.fingerprint);
        assert_eq!(local_identity_info_in(dir.path()).unwrap(), Some(replaced));
    }

    #[test]
    fn no_silent_sharing_before_opt_in_and_isolated_per_origin() {
        let dir = tempfile::tempdir().unwrap();
        let pin_loader = |origin: &str| match origin {
            ORIGIN_A => Some(pin(0xAA)),
            ORIGIN_B => Some(pin(0xBB)),
            _ => None,
        };

        // Before opting in on Alpha, status reveals no key or fingerprint.
        let st_before =
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), pin_loader).unwrap();
        assert_eq!(st_before["available"], true);
        assert_eq!(st_before["bound"], false);
        assert!(st_before.get("publicKey").is_none());
        assert!(st_before.get("fingerprint").is_none());

        // Declining native confirmation leaks nothing, stays unbound, and
        // MUST NOT create `default.bin` on disk (Finding #4c).
        let chal1 = cross_dm::encode_b64(&[0x11; 32]);
        let declined = handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &json!({
                "challenge": chal1,
                "serverPin": pin_hex(0xAA),
                "memberId": 7,
                "accountLabel": "alice",
                "expiresAt": NOW + 300,
            }),
            dir.path(),
            NOW,
            pin_loader,
            |prompt| {
                assert!(prompt.body.contains("https://alpha.example"));
                assert!(prompt.body.contains("Alpha Guild"));
                assert!(prompt.body.contains("alice (Member #7)"));
                assert!(prompt
                    .body
                    .contains("Servers you link can tell these accounts belong to the same Noise ID."));
                false
            },
            |_| true,
        );
        assert_eq!(declined.unwrap_err(), "Cancelled");
        assert_eq!(
            local_identity_info_in(dir.path()).unwrap(),
            None,
            "cancelling first bind must not persist default.bin on disk"
        );
        assert!(!key_file(dir.path()).exists());
        let st_still_unbound =
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), pin_loader).unwrap();
        assert_eq!(st_still_unbound["bound"], false);
        assert!(st_still_unbound.get("publicKey").is_none());

        // Accepting on Alpha signs a valid cross_dm proof and binds ONLY Alpha.
        let mut seen_prompt = None;
        let bound = handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &json!({
                "challenge": chal1,
                "serverPin": pin_hex(0xAA),
                "memberId": 7,
                "accountLabel": "alice",
                "expiresAt": NOW + 300,
            }),
            dir.path(),
            NOW,
            pin_loader,
            |prompt| {
                seen_prompt = Some(prompt.clone());
                true
            },
            |o| o == ORIGIN_A,
        )
        .unwrap();
        assert_eq!(bound["origin"], ORIGIN_A);
        assert_eq!(bound["serverPin"], pin_hex(0xAA));
        assert_eq!(bound["memberId"], 7);
        assert_eq!(bound["issuedAt"], NOW);

        // Verify cryptographic proof with cross_dm::verify_binding_proof (origin-bound!).
        let proof = cross_dm::IdentityProof {
            public_key: bound["publicKey"].as_str().unwrap().to_owned(),
            fingerprint: bound["fingerprint"].as_str().unwrap().to_owned(),
            server_pin: bound["serverPin"].as_str().unwrap().to_owned(),
            origin: bound["origin"].as_str().unwrap().to_owned(),
            member_id: 7,
            challenge: bound["challenge"].as_str().unwrap().to_owned(),
            issued_at: bound["issuedAt"].as_i64().unwrap(),
            signature: bound["signature"].as_str().unwrap().to_owned(),
        };
        cross_dm::verify_binding_proof(&proof, &pin(0xAA), Some(ORIGIN_A), 7).unwrap();
        assert!(
            cross_dm::verify_binding_proof(&proof, &pin(0xAA), Some(ORIGIN_B), 7).is_err(),
            "proof must fail against a different origin"
        );

        // Alpha now reports bound for member 7, NOT for member 8 (wrong account).
        let st_a = handle_get_identity_status_with(
            &ctx_a(),
            &json!({ "memberId": 7 }),
            dir.path(),
            pin_loader,
        )
        .unwrap();
        assert_eq!(st_a["bound"], true);
        assert_eq!(st_a["fingerprint"], bound["fingerprint"]);

        let st_a_wrong_member = handle_get_identity_status_with(
            &ctx_a(),
            &json!({ "memberId": 8 }),
            dir.path(),
            pin_loader,
        )
        .unwrap();
        assert_eq!(st_a_wrong_member["bound"], false);
        assert!(st_a_wrong_member.get("publicKey").is_none());

        // Beta MUST STILL see unbound (zero cross-origin leakage!).
        let st_b =
            handle_get_identity_status_with(&ctx_b(), &json!({}), dir.path(), pin_loader).unwrap();
        assert_eq!(st_b["bound"], false);
        assert!(st_b.get("publicKey").is_none());
        assert!(st_b.get("fingerprint").is_none());

        // Replaying the exact same challenge on Alpha MUST be rejected even after clearIdentityBinding!
        handle_clear_identity_binding_with(&ctx_a(), dir.path()).unwrap();
        let st_cleared =
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), pin_loader).unwrap();
        assert_eq!(st_cleared["bound"], false);
        let replay = handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &json!({
                "challenge": chal1,
                "serverPin": pin_hex(0xAA),
                "memberId": 7,
                "accountLabel": "alice",
                "expiresAt": NOW + 300,
            }),
            dir.path(),
            NOW + 5,
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(replay.unwrap_err(), "Challenge already used");

        // Finding #4a: after sign-out / clear_origin_binding_in, a recreated or
        // switched account (member 99) can link cleanly with replace=false.
        let chal2 = cross_dm::encode_b64(&[0x12; 32]);
        let rebound_new_acct = handle_sign_identity_bind_with(
            &ctx_a(),
            2,
            &json!({
                "challenge": chal2,
                "serverPin": pin_hex(0xAA),
                "memberId": 99,
                "accountLabel": "alice-new",
                "expiresAt": NOW + 300,
                "replace": false,
            }),
            dir.path(),
            NOW + 10,
            pin_loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        assert_eq!(rebound_new_acct["memberId"], 99);
    }

    #[test]
    fn rejects_hidden_unfocused_launcher_spoofed_origin_wrong_pin_and_toctou() {
        let dir = tempfile::tempdir().unwrap();
        let pin_loader = |_: &str| Some(pin(0xAA));
        let req = json!({
            "challenge": cross_dm::encode_b64(&[0x22; 32]),
            "serverPin": pin_hex(0xAA),
            "memberId": 7,
            "accountLabel": "alice",
        });

        // Hidden background server tab
        let mut hidden = ctx_a();
        hidden.is_shown = false;
        assert_eq!(
            handle_sign_identity_bind_with(&hidden, 1, &req, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Inactive server"
        );

        // Unfocused window
        let mut unfocused = ctx_a();
        unfocused.window_focused = false;
        assert_eq!(
            handle_sign_identity_bind_with(&unfocused, 1, &req, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Focus Noise to use your Noise ID."
        );

        // Launcher origin
        let mut launcher = ctx_a();
        launcher.is_launcher = true;
        assert_eq!(
            handle_sign_identity_bind_with(&launcher, 1, &req, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Inactive server"
        );

        // Live WebView URL navigated elsewhere
        let mut navigated = ctx_a();
        navigated.live_webview_url = Some(PAGE_B);
        assert_eq!(
            handle_sign_identity_bind_with(&navigated, 1, &req, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Inactive server"
        );

        // Payload claims a different origin than WebView
        let mut spoofed = req.clone();
        spoofed["origin"] = json!(ORIGIN_B);
        assert_eq!(
            handle_sign_identity_bind_with(&ctx_a(), 1, &spoofed, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Origin mismatch"
        );

        // Wrong pin (e.g. relayed challenge for Beta on Alpha page)
        let mut wrong_pin = req.clone();
        wrong_pin["serverPin"] = json!(pin_hex(0xBB));
        assert_eq!(
            handle_sign_identity_bind_with(&ctx_a(), 1, &wrong_pin, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Server pin mismatch"
        );

        // Control / bidi characters in accountLabel rejected
        let mut bidi_label = req.clone();
        bidi_label["accountLabel"] = json!("alice\nFake Server: evil.com");
        assert_eq!(
            handle_sign_identity_bind_with(&ctx_a(), 1, &bidi_label, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Invalid account label"
        );

        // Expired challenge rejected
        let mut expired = req.clone();
        expired["expiresAt"] = json!(NOW - 1);
        assert_eq!(
            handle_sign_identity_bind_with(&ctx_a(), 1, &expired, dir.path(), NOW, pin_loader, |_| true, |_| true)
                .unwrap_err(),
            "Challenge expired"
        );

        // Post-dialog TOCTOU navigation aborts before persisting key OR binding
        let toctou = handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &req,
            dir.path(),
            NOW,
            pin_loader,
            |_| true,
            |_| false,
        );
        assert_eq!(toctou.unwrap_err(), "Inactive server");
        assert!(
            !key_file(dir.path()).exists(),
            "TOCTOU abort must not persist default.bin"
        );
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), pin_loader).unwrap()
                ["bound"],
            false
        );

        // Concurrent key creation while confirmation dialog is open must abort
        // without clobbering the concurrent key or signing with mismatched ID.
        let concurrent = handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &req,
            dir.path(),
            NOW,
            pin_loader,
            |_| {
                ensure_local_identity_info_in(dir.path()).unwrap();
                true
            },
            |_| true,
        );
        assert_eq!(
            concurrent.unwrap_err(),
            "Noise ID changed while confirming. Try again."
        );
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), pin_loader).unwrap()
                ["bound"],
            false
        );
    }

    #[test]
    fn deferred_bind_commit_delays_binding_persistence_until_verified_server_proof() {
        const ORIGIN_DEFER: &str = "https://defer.example";
        const PAGE_DEFER: &str = "https://defer.example/client/";
        let ctx_defer = ServerPageContext {
            is_launcher: false,
            is_shown: true,
            window_focused: true,
            doc_token_present: true,
            ipc_origin_url: PAGE_DEFER,
            page_url: PAGE_DEFER,
            live_webview_url: Some(PAGE_DEFER),
            server_name: Some("Defer Guild"),
            is_trusted_origin: true,
        };
        let dir = tempfile::tempdir().unwrap();
        let pin_loader = |origin: &str| (origin == ORIGIN_DEFER).then_some(pin(0xAA));
        let chal = cross_dm::encode_b64(&[0x44; 32]);

        let signed = handle_sign_identity_bind_with(
            &ctx_defer,
            55,
            &json!({
                "challenge": chal,
                "serverPin": pin_hex(0xAA),
                "memberId": 21,
                "accountLabel": "alice",
                "deferCommit": true,
            }),
            dir.path(),
            NOW,
            pin_loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        assert_eq!(signed["pendingCommit"], true);
        // Key exists now (user consented), but origin binding is NOT persisted yet.
        assert!(key_file(dir.path()).exists());
        let st_mid =
            handle_get_identity_status_with(&ctx_defer, &json!({}), dir.path(), pin_loader)
                .unwrap();
        assert_eq!(st_mid["bound"], false);

        // Challenge replay is already blocked even before commit.
        let replay = handle_sign_identity_bind_with(
            &ctx_defer,
            55,
            &json!({
                "challenge": chal,
                "serverPin": pin_hex(0xAA),
                "memberId": 21,
                "accountLabel": "alice",
                "deferCommit": true,
            }),
            dir.path(),
            NOW + 1,
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(replay.unwrap_err(), "Challenge already used");

        // Wrong doc_gen rejects commit and drops staged bind.
        let wrong_doc = handle_commit_identity_binding_with(
            &ctx_defer,
            56,
            &signed,
            dir.path(),
            NOW + 2,
            pin_loader,
        );
        assert_eq!(
            wrong_doc.unwrap_err(),
            "Pending Noise ID link no longer matches this page."
        );
        assert_eq!(
            handle_get_identity_status_with(&ctx_defer, &json!({}), dir.path(), pin_loader)
                .unwrap()["bound"],
            false
        );

        // Fresh deferred bind + server-style snake_case IdentityProof commits cleanly.
        let chal2 = cross_dm::encode_b64(&[0x45; 32]);
        let signed2 = handle_sign_identity_bind_with(
            &ctx_defer,
            57,
            &json!({
                "challenge": chal2,
                "serverPin": pin_hex(0xAA),
                "memberId": 21,
                "accountLabel": "alice",
                "deferCommit": true,
            }),
            dir.path(),
            NOW + 3,
            pin_loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        let host_proof_json = json!({
            "public_key": signed2["publicKey"],
            "fingerprint": signed2["fingerprint"],
            "server_pin": signed2["serverPin"],
            "origin": signed2["origin"],
            "member_id": signed2["memberId"],
            "challenge": signed2["challenge"],
            "issued_at": signed2["issuedAt"],
            "signature": signed2["signature"],
        });
        let committed = handle_commit_identity_binding_with(
            &ctx_defer,
            57,
            &host_proof_json,
            dir.path(),
            NOW + 4,
            pin_loader,
        )
        .unwrap();
        assert_eq!(committed["committed"], true);
        assert_eq!(committed["bound"], true);

        let st_done = handle_get_identity_status_with(
            &ctx_defer,
            &json!({ "memberId": 21 }),
            dir.path(),
            pin_loader,
        )
        .unwrap();
        assert_eq!(st_done["bound"], true);
        assert_eq!(st_done["fingerprint"], signed2["fingerprint"]);
    }

    #[test]
    fn unreadable_server_links_cannot_be_reassigned() {
        let dir = tempfile::tempdir().unwrap();
        let path = pin_owners_file(dir.path());
        fs::write(&path, b"damaged").unwrap();
        assert!(check_pin_owner_in(dir.path(), &pin_hex(0xAA), ORIGIN_B).is_err());
        assert!(claim_pin_owner_in(dir.path(), &pin_hex(0xAA), ORIGIN_B).is_err());
        release_pin_owner_in(dir.path(), ORIGIN_A);
        assert_eq!(fs::read(path).unwrap(), b"damaged");
    }

    #[test]
    fn unreadable_route_history_is_not_an_empty_history() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_route_epochs_in(dir.path()).unwrap().routes.is_empty());
        let path = route_epochs_file(dir.path());
        fs::write(&path, b"damaged").unwrap();
        assert!(load_route_epochs_in(dir.path()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"damaged");
        fs::write(&path, dpapi_seal(ROUTE_EPOCHS_ENTROPY, b"{").unwrap()).unwrap();
        assert!(load_route_epochs_in(dir.path()).is_err());
    }

    fn remove_pin_owner_files(dir: &Path) {
        let _ = fs::remove_file(dir.join(PIN_RECORD.file));
        let _ = fs::remove_file(dir.join(PIN_RECORD.copy));
    }

    fn damaged_copies(dir: &Path, name: &str) -> usize {
        let prefix = format!("{name}.damaged-");
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .count()
    }

    fn route_record(epoch: i64) -> SignedRouteRecord {
        SignedRouteRecord {
            pair_id: "ab".repeat(32),
            canonical_server_pin: pin_hex(0xAA),
            canonical_channel_id: 3,
            max_epoch: epoch,
        }
    }

    #[test]
    fn locked_route_log_does_not_report_recovery_until_restored() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        save_route_epochs_in(
            dir.path(),
            &RouteEpochLog {
                routes: vec![route_record(5)],
            },
        )
        .unwrap();
        let main = route_epochs_file(dir.path());
        fs::write(&main, b"damaged").unwrap();
        // Allow reads but deny replacement of the original while it is open.
        let guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&main)
            .unwrap();
        assert!(matches!(
            load_protected::<RouteEpochLog>(dir.path(), ROUTE_RECORD),
            Err(RecordProblem::Inaccessible)
        ));
        assert!(!recovered_records().lock().unwrap().contains_key(dir.path()));
        drop(guard);
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap().routes,
            vec![route_record(5)]
        );
    }

    #[test]
    fn route_history_is_restored_from_its_protected_copy_and_never_reset() {
        let dir = tempfile::tempdir().unwrap();
        let none: &[String] = &[];
        save_route_epochs_in(
            dir.path(),
            &RouteEpochLog {
                routes: vec![route_record(5)],
            },
        )
        .unwrap();
        let main = route_epochs_file(dir.path());
        let copy = dir.path().join(ROUTE_RECORD.copy);
        assert_eq!(fs::read(&main).unwrap(), fs::read(&copy).unwrap());

        // A damaged record comes back from the copy with the same high-water
        // mark; the damaged bytes are kept beside it and reported once.
        fs::write(&main, b"damaged").unwrap();
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap().routes,
            vec![route_record(5)]
        );
        assert_eq!(damaged_copies(dir.path(), ROUTE_RECORD.file), 1);
        assert_eq!(fs::read(&main).unwrap(), fs::read(&copy).unwrap());
        let report = check_protected_records_in(dir.path(), Some(none));
        assert_eq!(report.route_history, Ok(()));
        assert_eq!(report.recovered, vec!["routeHistory"]);
        assert!(
            check_protected_records_in(dir.path(), Some(none))
                .recovered
                .is_empty()
        );

        // A deleted record is not a fresh start.
        fs::remove_file(&main).unwrap();
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap().routes,
            vec![route_record(5)]
        );

        // Nothing usable: fail closed and keep every byte.
        fs::write(&main, b"damaged-main").unwrap();
        fs::write(&copy, b"damaged-copy").unwrap();
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap_err(),
            ROUTES_DAMAGED
        );
        assert_eq!(
            check_protected_records_in(dir.path(), Some(none)).route_history,
            Err(RecordProblem::Damaged)
        );
        assert_eq!(fs::read(&main).unwrap(), b"damaged-main");
        assert_eq!(fs::read(&copy).unwrap(), b"damaged-copy");
        fs::remove_file(&copy).unwrap();
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap_err(),
            ROUTES_DAMAGED
        );
        fs::remove_file(&main).unwrap();
        fs::write(&copy, b"damaged-copy").unwrap();
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap_err(),
            ROUTES_DAMAGED
        );
        assert_eq!(fs::read(&copy).unwrap(), b"damaged-copy");

        // A record Windows will not open is reported as blocked, not damaged,
        // and nothing is changed.
        fs::remove_file(&copy).unwrap();
        fs::create_dir(&main).unwrap();
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap_err(),
            ROUTES_INACCESSIBLE
        );
        assert_eq!(
            check_protected_records_in(dir.path(), Some(none)).route_history,
            Err(RecordProblem::Inaccessible)
        );
        assert!(main.is_dir());
        assert!(!copy.exists());
    }

    #[test]
    fn a_record_from_before_the_protected_copy_gets_one_when_read() {
        let dir = tempfile::tempdir().unwrap();
        let log = RouteEpochLog {
            routes: vec![route_record(2)],
        };
        let sealed = dpapi_seal(ROUTE_EPOCHS_ENTROPY, &serde_json::to_vec(&log).unwrap()).unwrap();
        fs::write(route_epochs_file(dir.path()), &sealed).unwrap();
        let copy = dir.path().join(ROUTE_RECORD.copy);
        assert!(!copy.exists());
        assert_eq!(
            load_route_epochs_in(dir.path()).unwrap().routes,
            vec![route_record(2)]
        );
        assert_eq!(fs::read(&copy).unwrap(), sealed);
    }

    #[test]
    fn same_server_under_two_addresses_is_reported_and_damaged_links_rebuild_only_when_unambiguous()
    {
        let dir = tempfile::tempdir().unwrap();
        let loader = |_: &str| Some(pin(0xAA));
        handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &bind_req(0x81, 0xAA, 7),
            dir.path(),
            NOW,
            loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        // Beta is the same server saved under another address and linked by
        // an older build.
        let mut legacy = load_origin_state_in(dir.path(), ORIGIN_A);
        legacy.used_challenges.clear();
        save_origin_state_in(dir.path(), ORIGIN_B, &legacy).unwrap();
        let saved = vec![ORIGIN_B.to_owned(), ORIGIN_A.to_owned()];

        // Readable links: the launcher learns both addresses and the holder.
        let report = check_protected_records_in(dir.path(), Some(saved.as_slice()));
        assert_eq!(report.server_links, Ok(()));
        assert_eq!(
            report.conflicts,
            vec![LinkConflict {
                holder: Some(ORIGIN_A.to_owned()),
                origins: vec![ORIGIN_A.to_owned(), ORIGIN_B.to_owned()],
            }]
        );

        // Damaged record and copy with two candidate holders: nothing is
        // rebuilt, deleted or signed.
        let main = pin_owners_file(dir.path());
        let copy = dir.path().join(PIN_RECORD.copy);
        fs::write(&main, b"damaged-main").unwrap();
        fs::write(&copy, b"damaged-copy").unwrap();
        let report = check_protected_records_in(dir.path(), Some(saved.as_slice()));
        assert_eq!(report.server_links, Err(RecordProblem::Damaged));
        assert_eq!(
            report.conflicts,
            vec![LinkConflict {
                holder: None,
                origins: vec![ORIGIN_A.to_owned(), ORIGIN_B.to_owned()]
            }]
        );
        assert_eq!(fs::read(&main).unwrap(), b"damaged-main");
        assert_eq!(
            handle_sign_identity_bind_with(
                &ctx_b(),
                1,
                &bind_req(0x82, 0xAA, 7),
                dir.path(),
                NOW,
                loader,
                |_| panic!("refused before any dialog"),
                |_| true
            )
            .unwrap_err(),
            LINKS_DAMAGED
        );
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap()["bound"],
            false
        );

        // Removing Beta in the launcher clears its link. A server list that
        // could not be read still rebuilds nothing.
        clear_origin_binding_in(dir.path(), ORIGIN_B);
        assert_eq!(
            check_protected_records_in(dir.path(), None).server_links,
            Err(RecordProblem::Damaged)
        );
        assert_eq!(fs::read(&main).unwrap(), b"damaged-main");

        // One address per server: rebuilt from Alpha's link, both damaged
        // files kept, reported once.
        let report = check_protected_records_in(dir.path(), Some(saved.as_slice()));
        assert_eq!(report.server_links, Ok(()));
        assert!(report.conflicts.is_empty());
        assert_eq!(report.recovered, vec!["serverLinksRebuilt"]);
        assert_eq!(damaged_copies(dir.path(), PIN_RECORD.file), 1);
        assert_eq!(damaged_copies(dir.path(), PIN_RECORD.copy), 1);
        assert_eq!(
            load_pin_owners_in(dir.path()).unwrap().owners,
            vec![PinOwner {
                server_pin: pin_hex(0xAA),
                origin: ORIGIN_A.to_owned()
            }]
        );
        assert_eq!(
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), loader).unwrap()["bound"],
            true
        );
        assert_eq!(
            handle_sign_identity_bind_with(
                &ctx_b(),
                1,
                &bind_req(0x83, 0xAA, 9),
                dir.path(),
                NOW,
                loader,
                |_| panic!("refused before any dialog"),
                |_| true
            )
            .unwrap_err(),
            PIN_HELD_ELSEWHERE
        );
    }

    #[test]
    fn server_links_are_not_rebuilt_while_a_saved_server_record_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let loader = |_: &str| Some(pin(0xAA));
        handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &bind_req(0x91, 0xAA, 7),
            dir.path(),
            NOW,
            loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        fs::write(pin_owners_file(dir.path()), b"damaged").unwrap();
        fs::write(dir.path().join(PIN_RECORD.copy), b"damaged").unwrap();
        // Beta's record exists but Windows will not open it: it may hold a
        // link to the same pin.
        let blocked = origin_file(dir.path(), ORIGIN_B);
        fs::create_dir_all(&blocked).unwrap();
        let saved = vec![ORIGIN_A.to_owned(), ORIGIN_B.to_owned()];
        assert_eq!(
            check_protected_records_in(dir.path(), Some(saved.as_slice())).server_links,
            Err(RecordProblem::Damaged)
        );
        assert_eq!(fs::read(pin_owners_file(dir.path())).unwrap(), b"damaged");
        // Once it opens (here: it is gone), the rebuild goes ahead.
        fs::remove_dir(&blocked).unwrap();
        assert_eq!(
            check_protected_records_in(dir.path(), Some(saved.as_slice())).server_links,
            Ok(())
        );
        // A blocked links record is never rebuilt over.
        fs::remove_file(pin_owners_file(dir.path())).unwrap();
        fs::remove_file(dir.path().join(PIN_RECORD.copy)).unwrap();
        fs::create_dir(pin_owners_file(dir.path())).unwrap();
        assert_eq!(
            check_protected_records_in(dir.path(), Some(saved.as_slice())).server_links,
            Err(RecordProblem::Inaccessible)
        );
        assert_eq!(
            check_pin_owner_in(dir.path(), &pin_hex(0xAA), ORIGIN_B).unwrap_err(),
            LINKS_INACCESSIBLE
        );
        assert!(pin_owners_file(dir.path()).is_dir());
    }

    #[test]
    fn an_owner_entry_without_a_link_does_not_block_the_server_forever() {
        let dir = tempfile::tempdir().unwrap();
        let loader = |_: &str| Some(pin(0xAA));
        handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &bind_req(0xA1, 0xAA, 7),
            dir.path(),
            NOW,
            loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        // Alpha's link went while the owner record could not be read; the
        // protected copy later brought Alpha's entry back.
        let mut state = load_origin_state_in(dir.path(), ORIGIN_A);
        state.binding = None;
        save_origin_state_in(dir.path(), ORIGIN_A, &state).unwrap();

        // While Alpha's record cannot be opened the entry still counts.
        let alpha = origin_file(dir.path(), ORIGIN_A);
        let sealed = fs::read(&alpha).unwrap();
        fs::remove_file(&alpha).unwrap();
        fs::create_dir(&alpha).unwrap();
        assert_eq!(
            check_pin_owner_in(dir.path(), &pin_hex(0xAA), ORIGIN_B).unwrap_err(),
            PIN_HELD_ELSEWHERE
        );
        fs::remove_dir(&alpha).unwrap();
        fs::write(&alpha, sealed).unwrap();

        // Provably unlinked: Beta may link after the usual native confirmation.
        handle_sign_identity_bind_with(
            &ctx_b(),
            1,
            &bind_req(0xA2, 0xAA, 9),
            dir.path(),
            NOW,
            loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        assert_eq!(
            load_pin_owners_in(dir.path()).unwrap().owners,
            vec![PinOwner {
                server_pin: pin_hex(0xAA),
                origin: ORIGIN_B.to_owned()
            }]
        );
    }

    #[test]
    fn a_dm_route_names_unreadable_links_instead_of_saying_unlinked() {
        let dir = tempfile::tempdir().unwrap();
        let loader = |_: &str| Some(pin(0xAA));
        handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &bind_req(0xB1, 0xAA, 7),
            dir.path(),
            NOW,
            loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        fs::write(pin_owners_file(dir.path()), b"damaged").unwrap();
        fs::write(dir.path().join(PIN_RECORD.copy), b"damaged").unwrap();
        let route = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({ "action": "propose", "memberId": 7 }),
            dir.path(),
            loader,
            |_| panic!("refused before any dialog"),
            |_| true,
        );
        assert_eq!(route.unwrap_err(), LINKS_DAMAGED);
    }

    #[test]
    fn dm_route_signing_enforces_own_server_account_peer_pair_proposer_sig_and_replay() {
        let dir = tempfile::tempdir().unwrap();
        let pin_loader = |origin: &str| match origin {
            ORIGIN_A => Some(pin(0xAA)),
            ORIGIN_B => Some(pin(0xBB)),
            _ => None,
        };

        // Bind Alpha and Beta for member 10 / 20 so we can also verify cross-server
        // anti-equivocation on the same epoch.
        let bind_res = handle_sign_identity_bind_with(
            &ctx_a(),
            1,
            &json!({
                "challenge": cross_dm::encode_b64(&[0x33; 32]),
                "serverPin": pin_hex(0xAA),
                "memberId": 10,
                "accountLabel": "alice",
            }),
            dir.path(),
            NOW,
            pin_loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        handle_sign_identity_bind_with(
            &ctx_b(),
            2,
            &json!({
                "challenge": cross_dm::encode_b64(&[0x34; 32]),
                "serverPin": pin_hex(0xBB),
                "memberId": 20,
                "accountLabel": "alice-b",
            }),
            dir.path(),
            NOW,
            pin_loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        let own_pk = cross_dm::decode_b64_32(bind_res["publicKey"].as_str().unwrap(), "pk").unwrap();
        let (peer_pair, peer_pk, peer_pk_b64, peer_fp) = make_peer_key();
        let (pair_id, _, _) = cross_dm::derive_pair_id(&own_pk, &peer_pk).unwrap();
        let pair_id_hex = crate::hex_lower(&pair_id);

        const CANONICAL_CH: i64 = 42;

        // 1. Wrong account rejected
        let wrong_acct = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 11,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(
            wrong_acct.unwrap_err(),
            "Wrong account for this server's Noise ID binding."
        );

        // 2. Different server pin rejected ("own server only")
        let other_pin = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xBB),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(other_pin.unwrap_err(), "DM home must be this server.");

        // 3. Missing or invalid canonicalChannelId rejected
        let missing_ch = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(missing_ch.unwrap_err(), "Invalid canonical channel ID");

        // 4. Mismatched peer fingerprint rejected
        let bad_fp = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": pin_hex(0xFF),
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(bad_fp.unwrap_err(), "Peer fingerprint mismatch");

        // 5. Mismatched pair ID rejected
        let bad_pair = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pin_hex(0xEE),
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(bad_pair.unwrap_err(), "Pair ID mismatch");

        // 6. Valid propose verifies with cross_dm::verify_route_signature and shows full peer ID.
        let mut shown_full_peer = false;
        let proposed = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "peerLabel": "bob",
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |prompt| {
                shown_full_peer = prompt.body.contains(&format_fingerprint_grouped(&peer_fp))
                    && prompt.body.contains("https://alpha.example")
                    && prompt.body.contains("#42")
                    && prompt.body.contains("bob");
                true
            },
            |_| true,
        )
        .unwrap();
        assert!(shown_full_peer, "dialog must show exact full peer ID + home + channel");
        assert_eq!(proposed["canonicalChannelId"], CANONICAL_CH);
        let sig1 =
            cross_dm::decode_b64_64(proposed["signature"].as_str().unwrap(), "sig").unwrap();
        cross_dm::verify_route_signature(&own_pk, &pair_id, &pin(0xAA), CANONICAL_CH, 1, &sig1)
            .unwrap();

        // 7a. Finding #2: Re-signing the EXACT IDENTICAL uncommitted proposal at epoch 1
        // succeeds after fresh confirmation (prevents deadlock after decline/withdraw/expiry/failure).
        let mut confirm_calls = 0usize;
        let retried = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |_| {
                confirm_calls += 1;
                true
            },
            |_| true,
        )
        .unwrap();
        assert_eq!(confirm_calls, 1, "re-signing identical target still requires fresh confirmation");
        assert_eq!(retried["signature"], proposed["signature"]);

        // Accepting peer's identical proposal at epoch 1 on the same target also succeeds.
        let peer_msg1 = cross_dm::route_signing_bytes(&pair_id, &pin(0xAA), CANONICAL_CH, 1);
        let peer_sig1 = cross_dm::encode_b64(peer_pair.sign(&peer_msg1).as_ref());
        let accept_same_epoch1 = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "accept",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
                "proposerSignature": peer_sig1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        assert_eq!(accept_same_epoch1["signature"], proposed["signature"]);

        // 7b. `accept` stays strictly pinned: equivocation at epoch 1 to a DIFFERENT
        // channel on Alpha or a DIFFERENT server (Beta) is REJECTED before prompting.
        let peer_msg_ch99 = cross_dm::route_signing_bytes(&pair_id, &pin(0xAA), 99, 1);
        let peer_sig_ch99 = cross_dm::encode_b64(peer_pair.sign(&peer_msg_ch99).as_ref());
        let mut prompted_equiv_ch = false;
        let accept_diff_ch = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "accept",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": 99,
                "epoch": 1,
                "proposerSignature": peer_sig_ch99,
            }),
            dir.path(),
            pin_loader,
            |_| {
                prompted_equiv_ch = true;
                true
            },
            |_| true,
        );
        assert_eq!(accept_diff_ch.unwrap_err(), "Route epoch already signed");
        assert!(!prompted_equiv_ch);

        let peer_msg_beta1 = cross_dm::route_signing_bytes(&pair_id, &pin(0xBB), 77, 1);
        let peer_sig_beta1 = cross_dm::encode_b64(peer_pair.sign(&peer_msg_beta1).as_ref());
        let accept_diff_server = handle_sign_dm_route_with(
            &ctx_b(),
            &json!({
                "action": "accept",
                "memberId": 20,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xBB),
                "canonicalChannelId": 77,
                "epoch": 1,
                "proposerSignature": peer_sig_beta1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(accept_diff_server.unwrap_err(), "Route epoch already signed");

        // 7c. Cross-server target switch (`propose` on Beta after decline on Alpha):
        // requesting epoch 1 for a different server cleanly advances `effective_epoch`
        // to 2, shows epoch 2 in the confirmation dialog, signs epoch 2, and never
        // equivocates on epoch 1!
        let mut saw_epoch2_in_prompt = false;
        let switched_to_beta = handle_sign_dm_route_with(
            &ctx_b(),
            &json!({
                "action": "propose",
                "memberId": 20,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xBB),
                "canonicalChannelId": 77,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |prompt| {
                saw_epoch2_in_prompt = prompt.body.contains("Route version (epoch): 2")
                    && prompt.body.contains("https://beta.example")
                    && prompt.body.contains("#77");
                true
            },
            |_| true,
        )
        .unwrap();
        assert!(saw_epoch2_in_prompt, "confirmation dialog must show advanced epoch 2");
        assert_eq!(switched_to_beta["epoch"], 2);
        let sig_beta2 =
            cross_dm::decode_b64_64(switched_to_beta["signature"].as_str().unwrap(), "sig").unwrap();
        cross_dm::verify_route_signature(&own_pk, &pair_id, &pin(0xBB), 77, 2, &sig_beta2).unwrap();

        // 7d. Account recreation / different channel on Alpha (`ch 99`, requested epoch 1)
        // cleanly advances to epoch 3 without deadlocking or equivocating on epoch 1 or 2.
        let recreated_ch = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": 99,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |prompt| prompt.body.contains("Route version (epoch): 3"),
            |_| true,
        )
        .unwrap();
        assert_eq!(recreated_ch["epoch"], 3);

        // 8. Accept at epoch 4 requires a valid peer proposerSignature BEFORE prompting.
        let mut prompted_for_bad_sig = false;
        let bad_accept = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "accept",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 4,
                "proposerSignature": cross_dm::encode_b64(&[0x99; 64]),
            }),
            dir.path(),
            pin_loader,
            |_| {
                prompted_for_bad_sig = true;
                true
            },
            |_| true,
        );
        assert_eq!(bad_accept.unwrap_err(), "Invalid proposer signature");
        assert!(!prompted_for_bad_sig);

        // 9. Valid accept at epoch 4 produces a full co-signed SignedDmRoute verified by cross_dm.
        let peer_msg4 = cross_dm::route_signing_bytes(&pair_id, &pin(0xAA), CANONICAL_CH, 4);
        let peer_sig4 = cross_dm::encode_b64(peer_pair.sign(&peer_msg4).as_ref());
        let accepted = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "accept",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 4,
                "proposerSignature": peer_sig4,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        )
        .unwrap();
        let own_sig4 = accepted["signature"].as_str().unwrap().to_owned();
        let (key_lo, key_hi, sig_lo, sig_hi) = if own_pk < peer_pk {
            (
                cross_dm::encode_b64(&own_pk),
                peer_pk_b64.clone(),
                own_sig4,
                peer_sig4,
            )
        } else {
            (
                peer_pk_b64.clone(),
                cross_dm::encode_b64(&own_pk),
                peer_sig4,
                own_sig4,
            )
        };
        let signed_route = cross_dm::SignedDmRoute {
            pair_id: pair_id_hex.clone(),
            key_lo,
            key_hi,
            canonical_server_pin: pin_hex(0xAA),
            canonical_channel_id: CANONICAL_CH,
            epoch: 4,
            sig_lo,
            sig_hi,
        };
        cross_dm::verify_signed_route(&signed_route).unwrap();

        // 10a. Lower epoch `accept` (epoch 1 after epoch 4) is ALWAYS rejected, even for identical target.
        let stale_accept = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "accept",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
                "proposerSignature": peer_sig1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(stale_accept.unwrap_err(), "Route epoch already signed");

        // A remote request cannot spend every remaining revision. The next
        // legitimate proposal below must still advance from four to five.
        let jump = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": MAX_SAFE_INTEGER,
            }),
            dir.path(),
            pin_loader,
            |_| panic!("unexpected confirmation for invalid revision"),
            |_| true,
        );
        assert_eq!(jump.unwrap_err(), "Route epoch too far ahead");

        // 10b. Lower epoch `propose` (epoch 1 after epoch 4) advances to epoch 5 (never re-signs stale epoch 1).
        let advanced_from_stale = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |prompt| prompt.body.contains("Route version (epoch): 5"),
            |_| true,
        )
        .unwrap();
        assert_eq!(advanced_from_stale["epoch"], 5);

        // 10c. Safe integer overflow guard: if max_epoch is already MAX_SAFE_INTEGER,
        // proposing a different target or lower epoch fails cleanly without overflowing.
        save_route_epochs_in(
            dir.path(),
            &RouteEpochLog {
                routes: vec![SignedRouteRecord {
                    pair_id: pair_id_hex.clone(),
                    canonical_server_pin: pin_hex(0xAA),
                    canonical_channel_id: CANONICAL_CH,
                    max_epoch: MAX_SAFE_INTEGER,
                }],
            },
        )
        .unwrap();
        let overflow_propose = handle_sign_dm_route_with(
            &ctx_b(),
            &json!({
                "action": "propose",
                "memberId": 20,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xBB),
                "canonicalChannelId": 77,
                "epoch": 1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(overflow_propose.unwrap_err(), "Route epoch overflow");

        let too_big_epoch = handle_sign_dm_route_with(
            &ctx_a(),
            &json!({
                "action": "propose",
                "memberId": 10,
                "peerPublicKey": peer_pk_b64,
                "peerFingerprint": peer_fp,
                "pairId": pair_id_hex,
                "canonicalServerPin": pin_hex(0xAA),
                "canonicalChannelId": CANONICAL_CH,
                "epoch": MAX_SAFE_INTEGER + 1,
            }),
            dir.path(),
            pin_loader,
            |_| true,
            |_| true,
        );
        assert_eq!(too_big_epoch.unwrap_err(), "Invalid epoch");

        // 11. Replacing the local key clears per-origin bindings and server
        // links so the old origin must re-confirm. Route history (keyed by
        // key pair) stays, so the old key can never reuse a revision if it
        // is restored later.
        let rng = SystemRandom::new();
        let new_doc = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        import_local_key_in(dir.path(), new_doc.as_ref(), ImportMode::ReplaceExisting).unwrap();
        let st_after_replace =
            handle_get_identity_status_with(&ctx_a(), &json!({}), dir.path(), pin_loader).unwrap();
        assert_eq!(st_after_replace["bound"], false);
        assert!(route_epochs_file(dir.path()).exists());
        assert!(dir.path().join(ROUTE_RECORD.copy).exists());
        assert!(!pin_owners_file(dir.path()).exists());
        assert!(!dir.path().join(PIN_RECORD.copy).exists());
    }
}
