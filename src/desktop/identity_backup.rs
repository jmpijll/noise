//! User-selected, strictly local encrypted Noise ID backup and restore.
//!
//! Security model:
//! - Strictly local: no server involvement, no network I/O, no cloud sync.
//! - Uses established cryptography only via existing `argon2` and `ring` crates:
//!   - Key derivation: Argon2id (`Version::V0x13`), 32-byte key, fresh random 16-byte salt.
//!   - Authenticated encryption: `AES-256-GCM`, fresh random 12-byte nonce, full
//!     56-byte binary header bound as AAD.
//! - Fixed, bounded, versioned binary format (`v1`, `.noiseid`), hard-capped at
//!   [`MAX_BACKUP_FILE_BYTES`] before reading from disk.
//! - Public key and Noise ID fingerprint are stored *inside* the encrypted payload
//!   so stolen backup files do not leak which Noise ID they belong to.
//! - Key material is validated both before encryption and after decryption by
//!   loading [`ring::signature::Ed25519KeyPair`] from PKCS#8 DER and verifying
//!   both the derived 32-byte public key and the derived Noise ID fingerprint
//!   (`crate::cross_dm::identity_fingerprint`).
//! - Native Windows Common Item Dialog (`IFileSaveDialog` / `IFileOpenDialog`)
//!   with local-drive enforcement (rejects UNC, device paths, mapped remote
//!   network drives, symlinks, and directories) and atomic temp-file writes so
//!   sibling files are never clobbered.
//! - Interactive entrypoints are designed to run off the UI thread (spawned
//!   worker thread from `src/desktop/mod.rs` launcher-only IPC) so Argon2id KDF
//!   never blocks the UI thread, and wrap native modal dialogs in
//!   [`super::watchdog::modal_loop`].

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString, c_void},
    fmt,
    fs::{self, File},
    io::{Read, Write},
    os::windows::ffi::OsStringExt,
    path::{Component, Path, PathBuf, Prefix},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering, compiler_fence},
    },
    time::{Duration, Instant},
};

use argon2::{Algorithm, Argon2, Params, Version};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND, RPC_E_CHANGED_MODE, S_FALSE, S_OK},
        Storage::FileSystem::GetDriveTypeW,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
        },
        UI::{
            Shell::{
                FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR,
                FOS_NOREADONLYRETURN, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FileOpenDialog,
                FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog, SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{
                IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
            },
        },
    },
    core::{HRESULT, Interface, PCWSTR, PWSTR, w},
};

use crate::cross_dm::{encode_b64, identity_fingerprint, identity_fingerprint_hex};
use crate::desktop::identity_signer::{
    self, IdentityError, ImportMode, LocalIdentityState, SecretBytes,
};

/// Fixed 8-byte file magic identifying an encrypted Noise ID backup.
pub const BACKUP_MAGIC: [u8; 8] = *b"NOISEID\0";
/// Current binary container format version.
pub const FORMAT_VERSION: u16 = 1;
/// Current authenticated inner payload version.
const PAYLOAD_VERSION: u8 = 1;
/// KDF algorithm identifier: Argon2id v0x13.
const KDF_ARGON2ID_V13: u8 = 1;
/// AEAD algorithm identifier: AES-256-GCM.
const AEAD_AES_256_GCM: u8 = 1;
/// Private key encoding identifier: RFC 8410 Ed25519 PKCS#8 v2 DER.
const KEY_KIND_ED25519_PKCS8: u8 = 1;

/// Default file extension for local Noise ID backups (without leading dot).
pub const BACKUP_EXTENSION: &str = "noiseid";
/// Default suggested filename for Windows Save dialog.
pub const DEFAULT_BACKUP_FILE_NAME: &str = "Noise ID backup.noiseid";

/// Salt length in bytes for Argon2id.
pub const SALT_LEN: usize = 16;
/// Nonce length in bytes for AES-256-GCM.
pub const NONCE_LEN: usize = 12;
/// Derived AEAD key length in bytes (256 bits).
const AEAD_KEY_LEN: usize = 32;
/// AES-256-GCM authentication tag length in bytes.
const TAG_LEN: usize = 16;

/// Fixed binary header length:
/// magic(8) + version(2) + kdf(1) + aead(1) + m(4) + t(4) + p(4) + salt(16) + nonce(12) + ct_len(4) = 56.
pub const HEADER_LEN: usize = 8 + 2 + 1 + 1 + 4 + 4 + 4 + SALT_LEN + NONCE_LEN + 4;
/// Fixed inner plaintext header length:
/// payload_ver(1) + key_kind(1) + pkcs8_len(2) + pubkey(32) + fingerprint(32) = 68.
const PLAINTEXT_HEADER_LEN: usize = 1 + 1 + 2 + 32 + 32;

/// Minimum accepted Ed25519 PKCS#8 DER length (v1 is 48 bytes; ring v2 is 83 bytes).
const MIN_PKCS8_LEN: usize = 48;
/// Maximum accepted Ed25519 PKCS#8 DER length.
const MAX_PKCS8_LEN: usize = 128;

const MIN_PLAINTEXT_LEN: usize = PLAINTEXT_HEADER_LEN + MIN_PKCS8_LEN;
const MAX_PLAINTEXT_LEN: usize = PLAINTEXT_HEADER_LEN + MAX_PKCS8_LEN;
const MIN_CIPHERTEXT_LEN: usize = MIN_PLAINTEXT_LEN + TAG_LEN;
const MAX_CIPHERTEXT_LEN: usize = MAX_PLAINTEXT_LEN + TAG_LEN;

/// Hard upper bound on any backup file read from disk or serialized.
pub const MAX_BACKUP_FILE_BYTES: usize = 4096;

/// Minimum passphrase length in Unicode scalar values when creating a new backup.
/// Aligned with the launcher UI (`dm-launcher.md`).
pub const MIN_PASSPHRASE_CHARS: usize = 12;
/// Maximum passphrase length in UTF-8 bytes accepted for export or import.
pub const MAX_PASSPHRASE_BYTES: usize = 1024;

/// Minimum Argon2id memory cost accepted on decrypt (19 MiB, OWASP floor).
pub const MIN_M_COST_KIB: u32 = 19_456;
/// Maximum Argon2id memory cost accepted on decrypt (256 MiB, anti-DoS cap).
pub const MAX_M_COST_KIB: u32 = 262_144;
/// Minimum Argon2id iteration count accepted on decrypt.
pub const MIN_T_COST: u32 = 2;
/// Maximum Argon2id iteration count accepted on decrypt (anti-DoS cap).
pub const MAX_T_COST: u32 = 16;
/// Minimum Argon2id parallelism lanes accepted on decrypt.
pub const MIN_P_COST: u32 = 1;
/// Maximum Argon2id parallelism lanes accepted on decrypt.
pub const MAX_P_COST: u32 = 4;

/// Default Argon2id parameters for new backups (64 MiB, 3 iterations, 1 lane).
pub const DEFAULT_KDF_PARAMS: KdfParams = KdfParams {
    m_cost_kib: 65_536,
    t_cost: 3,
    p_cost: 1,
};

/// Lifetime of a staged restore token chosen via `chooseNoiseIdBackup`.
pub const PENDING_RESTORE_TTL: Duration = Duration::from_secs(600);
/// Maximum concurrent staged restore tokens retained in memory.
const MAX_PENDING_RESTORES: usize = 4;
/// Maximum consecutive wrong passphrase attempts allowed per staged token.
const MAX_WRONG_PASSPHRASE_ATTEMPTS: u32 = 10;

// Windows `GetDriveTypeW` return constants.
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// Serializes interactive backup/restore flows so two dialogs or KDF runs
/// cannot overlap.
static BACKUP_OP_RUNNING: AtomicBool = AtomicBool::new(false);

struct BackupOpGuard;

impl BackupOpGuard {
    fn try_acquire() -> Option<Self> {
        (!BACKUP_OP_RUNNING.swap(true, Ordering::SeqCst)).then_some(Self)
    }
}

impl Drop for BackupOpGuard {
    fn drop(&mut self) {
        BACKUP_OP_RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Marks the watchdog modal loop active for the lifetime of a native dialog.
struct ModalGuard;

impl ModalGuard {
    fn enter() -> Self {
        super::watchdog::modal_loop(true);
        Self
    }
}

impl Drop for ModalGuard {
    fn drop(&mut self) {
        super::watchdog::modal_loop(false);
    }
}

/// Best-effort volatile zeroing so the compiler cannot elide wiping secrets.
fn wipe_bytes(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable reference to a live byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Fixed-size zeroize-on-drop secret array.
struct SecretArray<const N: usize>([u8; N]);

impl<const N: usize> SecretArray<N> {
    fn zeroed() -> Self {
        Self([0u8; N])
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl<const N: usize> Drop for SecretArray<N> {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
    }
}

impl<const N: usize> fmt::Debug for SecretArray<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Zeroize-on-drop byte vector for transient plaintext or held backup buffers.
struct ZeroizingVec(Vec<u8>);

impl ZeroizingVec {
    fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }

    fn as_mut_vec(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}

impl Drop for ZeroizingVec {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
        self.0.clear();
    }
}

impl fmt::Debug for ZeroizingVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Zeroize-on-drop UTF-8 string wrapper for passphrases.
struct SecretString(String);

impl SecretString {
    fn new(s: String) -> Self {
        Self(s)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: writing ASCII NUL bytes (`0x00`) preserves valid UTF-8.
        let bytes = unsafe { self.0.as_bytes_mut() };
        wipe_bytes(bytes);
        self.0.clear();
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Argon2id parameters stored in the authenticated backup header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl KdfParams {
    /// Enforce safe lower and upper bounds against downgrade and OOM/CPU DoS.
    pub fn validate(self) -> Result<(), BackupError> {
        let m_ok = (MIN_M_COST_KIB..=MAX_M_COST_KIB).contains(&self.m_cost_kib);
        let t_ok = (MIN_T_COST..=MAX_T_COST).contains(&self.t_cost);
        let p_ok = (MIN_P_COST..=MAX_P_COST).contains(&self.p_cost);
        let lanes_ok = self.m_cost_kib >= self.p_cost.saturating_mul(8);
        if m_ok && t_ok && p_ok && lanes_ok {
            Ok(())
        } else {
            Err(BackupError::InvalidKdfParams)
        }
    }
}

/// Parsed, validated container header (public metadata only; no decryption yet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedBackupHeader {
    pub version: u16,
    pub kdf: KdfParams,
    pub salt: [u8; SALT_LEN],
    pub nonce: [u8; NONCE_LEN],
    pub ciphertext_len: usize,
}

/// Errors returned by local encrypted Noise ID backup and restore operations.
/// Never carries key material, passphrases, or raw ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    OperationInProgress,
    InvalidPassphrase(&'static str),
    NoLocalIdentity,
    IdentityAlreadyExists { existing_fingerprint: String },
    InvalidPath(&'static str),
    FileTooLarge,
    InvalidFormat(&'static str),
    UnsupportedVersion(u16),
    UnsupportedAlgorithm,
    InvalidKdfParams,
    DecryptionFailed,
    InvalidKeyMaterial(&'static str),
    Io(String),
    Dialog(String),
    Storage(String),
}

impl BackupError {
    /// Safe user-facing error message suitable for returning to the launcher UI.
    pub fn user_message(&self) -> String {
        match self {
            Self::OperationInProgress => {
                "A Noise ID backup or restore is already in progress.".to_owned()
            }
            Self::InvalidPassphrase("too_short") | Self::InvalidPassphrase("blank") => {
                format!("Use at least {MIN_PASSPHRASE_CHARS} characters.")
            }
            Self::InvalidPassphrase("too_long") => "Backup passphrase is too long.".to_owned(),
            Self::InvalidPassphrase(_) => "Enter the backup passphrase.".to_owned(),
            Self::NoLocalIdentity => "No Noise ID exists on this device yet.".to_owned(),
            Self::IdentityAlreadyExists { .. } => {
                "A Noise ID already exists on this device. Choose Replace to overwrite it."
                    .to_owned()
            }
            Self::InvalidPath("already_exists") => {
                "A file already exists at the selected backup location.".to_owned()
            }
            Self::InvalidPath(_) => {
                "Choose a local folder on this PC or removable drive.".to_owned()
            }
            Self::FileTooLarge
            | Self::InvalidFormat(_)
            | Self::UnsupportedVersion(_)
            | Self::UnsupportedAlgorithm
            | Self::InvalidKdfParams => {
                "Backup file is too large or not a valid Noise ID backup.".to_owned()
            }
            Self::DecryptionFailed => "Wrong passphrase or damaged backup file.".to_owned(),
            Self::InvalidKeyMaterial(_) => {
                "Backup file does not contain a valid Noise ID key.".to_owned()
            }
            Self::Io(_) => "Could not access the selected backup file.".to_owned(),
            Self::Dialog(_) => "Could not open the Windows file chooser.".to_owned(),
            Self::Storage(msg) if !msg.is_empty() => msg.clone(),
            Self::Storage(_) => "Could not access the local Noise ID.".to_owned(),
        }
    }
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.user_message())
    }
}

impl std::error::Error for BackupError {}

/// Decrypted and cryptographically verified Noise ID backup.
///
/// The private PKCS#8 material is held in zeroize-on-drop [`SecretBytes`] and is
/// never exposed in `Debug` output or serialized to JSON.
pub struct RestoredBackup {
    pkcs8: SecretBytes,
    public_key: [u8; 32],
    public_key_b64: String,
    fingerprint: [u8; 32],
    fingerprint_hex: String,
}

impl RestoredBackup {
    /// Raw PKCS#8 v2 DER private key bytes (trusted Rust callers only).
    pub fn pkcs8_bytes(&self) -> &[u8] {
        self.pkcs8.as_slice()
    }

    pub fn public_key(&self) -> &[u8; 32] {
        &self.public_key
    }

    pub fn public_key_b64(&self) -> &str {
        &self.public_key_b64
    }

    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

    pub fn fingerprint_hex(&self) -> &str {
        &self.fingerprint_hex
    }

    /// Re-load the validated Ed25519 keypair directly from the restored PKCS#8 bytes.
    pub fn load_key_pair(&self) -> Result<Ed25519KeyPair, BackupError> {
        Ed25519KeyPair::from_pkcs8(self.pkcs8.as_slice())
            .map_err(|_| BackupError::InvalidKeyMaterial("pkcs8"))
    }
}

impl fmt::Debug for RestoredBackup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestoredBackup")
            .field("pkcs8", &"[REDACTED]")
            .field("public_key_b64", &self.public_key_b64)
            .field("fingerprint_hex", &self.fingerprint_hex)
            .finish()
    }
}

/// Safe public summary returned after exporting an encrypted backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedBackupInfo {
    pub fingerprint: String,
    pub file_name: String,
}

/// Safe public summary returned after importing an encrypted backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedBackupInfo {
    pub fingerprint: String,
    pub public_key: String,
    pub replaced: bool,
}

// ------------------------------------------------------------------ crypto --

/// Validate a passphrase for creating a new encrypted backup.
pub fn validate_passphrase_for_export(passphrase: &str) -> Result<(), BackupError> {
    if passphrase.len() > MAX_PASSPHRASE_BYTES {
        return Err(BackupError::InvalidPassphrase("too_long"));
    }
    if passphrase.trim().is_empty() {
        return Err(BackupError::InvalidPassphrase("blank"));
    }
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(BackupError::InvalidPassphrase("too_short"));
    }
    Ok(())
}

/// Validate a passphrase provided when restoring an encrypted backup.
pub fn validate_passphrase_for_import(passphrase: &str) -> Result<(), BackupError> {
    if passphrase.is_empty() {
        return Err(BackupError::InvalidPassphrase("empty"));
    }
    if passphrase.len() > MAX_PASSPHRASE_BYTES {
        return Err(BackupError::InvalidPassphrase("too_long"));
    }
    Ok(())
}

/// Parse and strictly validate the binary header and total length of a `.noiseid`
/// backup without running the KDF or decrypting yet.
pub fn validate_backup_header(bytes: &[u8]) -> Result<ParsedBackupHeader, BackupError> {
    if bytes.len() > MAX_BACKUP_FILE_BYTES {
        return Err(BackupError::FileTooLarge);
    }
    if bytes.len() < HEADER_LEN + MIN_CIPHERTEXT_LEN {
        return Err(BackupError::InvalidFormat("truncated"));
    }
    if bytes[0..8] != BACKUP_MAGIC {
        return Err(BackupError::InvalidFormat("magic"));
    }

    let version = u16::from_be_bytes([bytes[8], bytes[9]]);
    if version != FORMAT_VERSION {
        return Err(BackupError::UnsupportedVersion(version));
    }

    let kdf_id = bytes[10];
    let aead_id = bytes[11];
    if kdf_id != KDF_ARGON2ID_V13 || aead_id != AEAD_AES_256_GCM {
        return Err(BackupError::UnsupportedAlgorithm);
    }

    let kdf = KdfParams {
        m_cost_kib: u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        t_cost: u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        p_cost: u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
    };
    kdf.validate()?;

    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&bytes[24..40]);
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&bytes[40..52]);
    let ciphertext_len = u32::from_be_bytes([bytes[52], bytes[53], bytes[54], bytes[55]]) as usize;

    let remaining = bytes.len() - HEADER_LEN;
    if ciphertext_len != remaining
        || !(MIN_CIPHERTEXT_LEN..=MAX_CIPHERTEXT_LEN).contains(&ciphertext_len)
    {
        return Err(BackupError::InvalidFormat("ciphertext_len"));
    }

    Ok(ParsedBackupHeader {
        version,
        kdf,
        salt,
        nonce,
        ciphertext_len,
    })
}

/// Load `pkcs8` via `ring::signature::Ed25519KeyPair::from_pkcs8` and derive
/// its 32-byte public key and 32-byte Noise ID fingerprint.
fn validate_pkcs8_and_derive(pkcs8: &[u8]) -> Result<([u8; 32], [u8; 32]), BackupError> {
    if !(MIN_PKCS8_LEN..=MAX_PKCS8_LEN).contains(&pkcs8.len()) {
        return Err(BackupError::InvalidKeyMaterial("pkcs8_len"));
    }
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8)
        .map_err(|_| BackupError::InvalidKeyMaterial("pkcs8"))?;
    let public_key: [u8; 32] = pair
        .public_key()
        .as_ref()
        .try_into()
        .map_err(|_| BackupError::InvalidKeyMaterial("public_key_len"))?;
    let fingerprint = identity_fingerprint(&public_key);
    Ok((public_key, fingerprint))
}

fn derive_aead_key(
    passphrase: &str,
    salt: &[u8; SALT_LEN],
    kdf: KdfParams,
) -> Result<SecretArray<AEAD_KEY_LEN>, BackupError> {
    kdf.validate()?;
    let params = Params::new(kdf.m_cost_kib, kdf.t_cost, kdf.p_cost, Some(AEAD_KEY_LEN))
        .map_err(|_| BackupError::InvalidKdfParams)?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = SecretArray::<AEAD_KEY_LEN>::zeroed();
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut_slice())
        .map_err(|_| BackupError::InvalidKdfParams)?;
    Ok(key)
}

fn encode_header(
    kdf: KdfParams,
    salt: &[u8; SALT_LEN],
    nonce: &[u8; NONCE_LEN],
    ciphertext_len: u32,
) -> [u8; HEADER_LEN] {
    let mut header = [0u8; HEADER_LEN];
    header[0..8].copy_from_slice(&BACKUP_MAGIC);
    header[8..10].copy_from_slice(&FORMAT_VERSION.to_be_bytes());
    header[10] = KDF_ARGON2ID_V13;
    header[11] = AEAD_AES_256_GCM;
    header[12..16].copy_from_slice(&kdf.m_cost_kib.to_be_bytes());
    header[16..20].copy_from_slice(&kdf.t_cost.to_be_bytes());
    header[20..24].copy_from_slice(&kdf.p_cost.to_be_bytes());
    header[24..40].copy_from_slice(salt);
    header[40..52].copy_from_slice(nonce);
    header[52..56].copy_from_slice(&ciphertext_len.to_be_bytes());
    header
}

fn build_plaintext(
    pkcs8: &[u8],
    public_key: &[u8; 32],
    fingerprint: &[u8; 32],
) -> Result<ZeroizingVec, BackupError> {
    let pkcs8_len =
        u16::try_from(pkcs8.len()).map_err(|_| BackupError::InvalidKeyMaterial("pkcs8_len"))?;
    let mut plain = Vec::with_capacity(PLAINTEXT_HEADER_LEN + pkcs8.len() + TAG_LEN);
    plain.push(PAYLOAD_VERSION);
    plain.push(KEY_KIND_ED25519_PKCS8);
    plain.extend_from_slice(&pkcs8_len.to_be_bytes());
    plain.extend_from_slice(public_key);
    plain.extend_from_slice(fingerprint);
    plain.extend_from_slice(pkcs8);
    Ok(ZeroizingVec::new(plain))
}

/// Encrypt an Ed25519 PKCS#8 v2 DER key into the versioned `.noiseid` format
/// using [`DEFAULT_KDF_PARAMS`], fresh OS randomness for salt and nonce, and
/// `AES-256-GCM` with the full header bound as AAD.
pub fn encrypt_backup(pkcs8: &[u8], passphrase: &str) -> Result<Vec<u8>, BackupError> {
    encrypt_backup_with_params(pkcs8, passphrase, DEFAULT_KDF_PARAMS)
}

/// Encrypt using explicit bounded [`KdfParams`]. Always validates `params`
/// against [`KdfParams::validate`], validates `passphrase`, and validates
/// `pkcs8` by loading `Ed25519KeyPair`.
pub fn encrypt_backup_with_params(
    pkcs8: &[u8],
    passphrase: &str,
    kdf: KdfParams,
) -> Result<Vec<u8>, BackupError> {
    validate_passphrase_for_export(passphrase)?;
    kdf.validate()?;
    let (public_key, fingerprint) = validate_pkcs8_and_derive(pkcs8)?;

    let rng = SystemRandom::new();
    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut salt)
        .map_err(|_| BackupError::Io("OS RNG unavailable".to_owned()))?;
    rng.fill(&mut nonce_bytes)
        .map_err(|_| BackupError::Io("OS RNG unavailable".to_owned()))?;

    let mut plain = build_plaintext(pkcs8, &public_key, &fingerprint)?;
    let expected_ct_len = plain.as_slice().len() + TAG_LEN;
    let expected_ct_len_u32 =
        u32::try_from(expected_ct_len).map_err(|_| BackupError::InvalidFormat("ciphertext_len"))?;
    let header = encode_header(kdf, &salt, &nonce_bytes, expected_ct_len_u32);

    let key = derive_aead_key(passphrase, &salt, kdf)?;
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_slice())
        .map_err(|_| BackupError::UnsupportedAlgorithm)?;
    let aead_key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    aead_key
        .seal_in_place_append_tag(nonce, Aad::from(&header[..]), plain.as_mut_vec())
        .map_err(|_| BackupError::Io("encryption failed".to_owned()))?;

    if plain.as_slice().len() != expected_ct_len {
        return Err(BackupError::InvalidFormat("ciphertext_len"));
    }

    let total_len = HEADER_LEN + expected_ct_len;
    if total_len > MAX_BACKUP_FILE_BYTES {
        return Err(BackupError::FileTooLarge);
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&header);
    out.extend_from_slice(plain.as_slice());
    Ok(out)
}

/// Decrypt, authenticate, and cryptographically validate a `.noiseid` backup.
///
/// Rejects oversized/truncated/trailing inputs, unknown versions or algorithms,
/// out-of-bounds KDF parameters, wrong passphrases, any single-bit tamper in
/// header/ciphertext/tag, invalid PKCS#8 key material, and any mismatch between
/// the embedded public key / Noise ID fingerprint and the loaded `Ed25519KeyPair`.
pub fn decrypt_backup(bytes: &[u8], passphrase: &str) -> Result<RestoredBackup, BackupError> {
    validate_passphrase_for_import(passphrase)?;
    let header = validate_backup_header(bytes)?;

    let key = derive_aead_key(passphrase, &header.salt, header.kdf)?;
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_slice())
        .map_err(|_| BackupError::UnsupportedAlgorithm)?;
    let aead_key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(header.nonce);

    let mut buffer = ZeroizingVec::new(bytes[HEADER_LEN..].to_vec());
    let plaintext = aead_key
        .open_in_place(nonce, Aad::from(&bytes[..HEADER_LEN]), buffer.as_mut_vec())
        .map_err(|_| BackupError::DecryptionFailed)?;

    if plaintext.len() < PLAINTEXT_HEADER_LEN {
        return Err(BackupError::InvalidKeyMaterial("payload_truncated"));
    }
    let payload_ver = plaintext[0];
    if payload_ver != PAYLOAD_VERSION {
        return Err(BackupError::InvalidKeyMaterial("payload_version"));
    }
    let key_kind = plaintext[1];
    if key_kind != KEY_KIND_ED25519_PKCS8 {
        return Err(BackupError::InvalidKeyMaterial("key_kind"));
    }
    let pkcs8_len = u16::from_be_bytes([plaintext[2], plaintext[3]]) as usize;
    if !(MIN_PKCS8_LEN..=MAX_PKCS8_LEN).contains(&pkcs8_len)
        || PLAINTEXT_HEADER_LEN + pkcs8_len != plaintext.len()
    {
        return Err(BackupError::InvalidKeyMaterial("pkcs8_len"));
    }

    let mut stored_public_key = [0u8; 32];
    stored_public_key.copy_from_slice(&plaintext[4..36]);
    let mut stored_fingerprint = [0u8; 32];
    stored_fingerprint.copy_from_slice(&plaintext[36..68]);
    let pkcs8_slice = &plaintext[68..68 + pkcs8_len];

    let (derived_public_key, derived_fingerprint) = validate_pkcs8_and_derive(pkcs8_slice)?;
    if !bool::from(derived_public_key.ct_eq(&stored_public_key)) {
        return Err(BackupError::InvalidKeyMaterial("public_key_mismatch"));
    }
    if !bool::from(derived_fingerprint.ct_eq(&stored_fingerprint)) {
        return Err(BackupError::InvalidKeyMaterial("identity_id_mismatch"));
    }

    let public_key_b64 = encode_b64(&derived_public_key);
    let fingerprint_hex = identity_fingerprint_hex(&derived_public_key);
    let pkcs8 = SecretBytes::new(pkcs8_slice.to_vec());

    Ok(RestoredBackup {
        pkcs8,
        public_key: derived_public_key,
        public_key_b64,
        fingerprint: derived_fingerprint,
        fingerprint_hex,
    })
}

// ---------------------------------------------------------- local file I/O --

fn is_reserved_windows_device_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn validate_local_file_path_inner(path: &Path, allow_cdrom: bool) -> Result<(), BackupError> {
    if path.as_os_str().is_empty() {
        return Err(BackupError::InvalidPath("empty"));
    }
    let raw = path.to_string_lossy();
    if raw.contains('\0') {
        return Err(BackupError::InvalidPath("nul"));
    }

    let mut comps = path.components();
    let drive_letter = match comps.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) if letter.is_ascii_alphabetic() => {
                letter as char
            }
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {
                return Err(BackupError::InvalidPath("unc_not_allowed"));
            }
            Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                return Err(BackupError::InvalidPath("device_not_allowed"));
            }
            _ => return Err(BackupError::InvalidPath("invalid_prefix")),
        },
        _ => return Err(BackupError::InvalidPath("must_be_absolute_drive")),
    };

    if !matches!(comps.next(), Some(Component::RootDir)) {
        return Err(BackupError::InvalidPath("must_be_rooted"));
    }
    for c in comps {
        if matches!(c, Component::ParentDir | Component::Prefix(_)) {
            return Err(BackupError::InvalidPath("parent_traversal"));
        }
    }

    let Some(file_name) = path.file_name().and_then(OsStr::to_str) else {
        return Err(BackupError::InvalidPath("missing_file_name"));
    };
    if file_name.is_empty()
        || file_name.contains(':')
        || file_name.ends_with([' ', '.'])
        || is_reserved_windows_device_name(file_name)
    {
        return Err(BackupError::InvalidPath("invalid_file_name"));
    }
    if path.parent().is_none() {
        return Err(BackupError::InvalidPath("missing_parent"));
    }

    let drive_root: Vec<u16> = format!("{drive_letter}:\\\0").encode_utf16().collect();
    // SAFETY: `drive_root` is a NUL-terminated UTF-16 drive root string.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(drive_root.as_ptr())) };
    let local_ok = matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK)
        || (allow_cdrom && drive_type == DRIVE_CDROM);
    if !local_ok {
        return Err(BackupError::InvalidPath("non_local_drive"));
    }

    Ok(())
}

/// Validate that `path` refers to a strictly local writable drive path
/// (fixed disk, removable drive, or RAM disk; never UNC, remote network share,
/// device namespace, relative path, or reserved Windows device name).
pub fn validate_local_file_path(path: &Path) -> Result<(), BackupError> {
    validate_local_file_path_inner(path, false)
}

fn validate_local_read_path(path: &Path) -> Result<(), BackupError> {
    validate_local_file_path_inner(path, true)
}

/// Atomically write encrypted backup bytes to a strictly local file path using
/// a fresh unique temporary file in the same directory so sibling files are
/// never clobbered and partial backups are never left behind.
pub fn write_backup_file_atomic(
    path: &Path,
    bytes: &[u8],
    allow_overwrite: bool,
) -> Result<(), BackupError> {
    validate_local_file_path(path)?;
    if bytes.len() > MAX_BACKUP_FILE_BYTES {
        return Err(BackupError::FileTooLarge);
    }

    let parent = path.parent().ok_or(BackupError::InvalidPath("missing_parent"))?;
    let parent_meta = fs::metadata(parent).map_err(|e| BackupError::Io(e.kind().to_string()))?;
    if !parent_meta.is_dir() {
        return Err(BackupError::InvalidPath("parent_not_dir"));
    }

    check_write_target_safety(path, allow_overwrite)?;

    let mut temp = tempfile::Builder::new()
        .prefix(".noise-id-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|e| BackupError::Io(e.kind().to_string()))?;

    temp.write_all(bytes)
        .and_then(|()| temp.flush())
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|e| BackupError::Io(e.kind().to_string()))?;

    if allow_overwrite {
        // Re-check target right before replace to narrow symlink/dir TOCTOU.
        check_write_target_safety(path, true)?;
        temp.persist(path)
            .map_err(|e| BackupError::Io(e.error.kind().to_string()))?;
    } else {
        temp.persist_noclobber(path).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                BackupError::InvalidPath("already_exists")
            } else {
                BackupError::Io(e.error.kind().to_string())
            }
        })?;
    }

    Ok(())
}

fn check_write_target_safety(path: &Path, allow_overwrite: bool) -> Result<(), BackupError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(BackupError::InvalidPath("symlink_not_allowed"));
            }
            if meta.is_dir() {
                return Err(BackupError::InvalidPath("is_directory"));
            }
            if !meta.is_file() {
                return Err(BackupError::InvalidPath("not_regular_file"));
            }
            if !allow_overwrite {
                return Err(BackupError::InvalidPath("already_exists"));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BackupError::Io(e.kind().to_string())),
    }
}

/// Safely read a strictly local encrypted backup file with a hard cap of
/// [`MAX_BACKUP_FILE_BYTES`]. Rejects symlinks, directories, remote paths, and
/// oversized files before loading unbounded data into memory.
pub fn read_backup_file(path: &Path) -> Result<Vec<u8>, BackupError> {
    validate_local_read_path(path)?;

    let link_meta = fs::symlink_metadata(path).map_err(|e| BackupError::Io(e.kind().to_string()))?;
    if link_meta.file_type().is_symlink() {
        return Err(BackupError::InvalidPath("symlink_not_allowed"));
    }
    if link_meta.is_dir() || !link_meta.is_file() {
        return Err(BackupError::InvalidPath("not_regular_file"));
    }
    if link_meta.len() > MAX_BACKUP_FILE_BYTES as u64 {
        return Err(BackupError::FileTooLarge);
    }

    let file = File::open(path).map_err(|e| BackupError::Io(e.kind().to_string()))?;
    let meta = file.metadata().map_err(|e| BackupError::Io(e.kind().to_string()))?;
    if !meta.is_file() {
        return Err(BackupError::InvalidPath("not_regular_file"));
    }
    if meta.len() > MAX_BACKUP_FILE_BYTES as u64 {
        return Err(BackupError::FileTooLarge);
    }

    let mut buf =
        Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0).min(MAX_BACKUP_FILE_BYTES));
    file.take((MAX_BACKUP_FILE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| BackupError::Io(e.kind().to_string()))?;
    if buf.len() > MAX_BACKUP_FILE_BYTES {
        return Err(BackupError::FileTooLarge);
    }
    Ok(buf)
}

fn safe_basename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| DEFAULT_BACKUP_FILE_NAME.to_owned())
}

// --------------------------------------------------- Win32 native dialogs --

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_sta() -> Result<Self, BackupError> {
        // SAFETY: standard per-thread COM STA initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(BackupError::Dialog(format!("COM init failed: {hr:?}")))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: balances the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct CoTaskMemGuard(PWSTR);

impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer was allocated by Shell COM via `CoTaskMemAlloc`.
            unsafe { CoTaskMemFree(Some(self.0.0.cast())) };
        }
    }
}

#[repr(C)]
struct ComDlgFilterSpec {
    psz_name: PCWSTR,
    psz_spec: PCWSTR,
}

/// Call `IFileDialog::SetFileTypes` (documented frozen COM vtable slot 4 on
/// `IID_IFileDialog` `{42f85136-db7e-439c-85f1-e4075d135fc8}`) without needing
/// the extra `Win32_UI_Shell_Common` Cargo feature.
unsafe fn set_file_dialog_filter(dialog: &IFileDialog) -> windows::core::Result<()> {
    type SetFileTypesFn =
        unsafe extern "system" fn(*mut c_void, u32, *const ComDlgFilterSpec) -> HRESULT;
    let filters = [ComDlgFilterSpec {
        psz_name: w!("Noise ID Backup (*.noiseid)"),
        psz_spec: w!("*.noiseid"),
    }];
    let raw = dialog.as_raw();
    // SAFETY: `raw` is a valid `IFileDialog` COM pointer; slot 0..2 are
    // `IUnknown`, slot 3 is `IModalWindow::Show`, slot 4 is `IFileDialog::SetFileTypes`.
    let vtbl = unsafe { *(raw as *const *const usize) };
    let func: SetFileTypesFn = unsafe { std::mem::transmute(*vtbl.add(4)) };
    unsafe { func(raw, filters.len() as u32, filters.as_ptr()).ok() }
}

fn owner_hwnd(hwnd: isize) -> Option<HWND> {
    (hwnd != 0).then_some(HWND(hwnd as *mut c_void))
}

fn is_cancelled(err: &windows::core::Error) -> bool {
    err.code() == HRESULT::from_win32(ERROR_CANCELLED.0)
}

fn pick_backup_save_path(
    hwnd: isize,
    suggested_file_name: &str,
) -> Result<Option<PathBuf>, BackupError> {
    let _com = ComGuard::init_sta()?;
    let dialog: IFileSaveDialog = unsafe {
        CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?
    };
    let base: &IFileDialog = &dialog;

    let file_name_wide: Vec<u16> = suggested_file_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: COM object is live on this STA thread and wide strings are NUL-terminated.
    unsafe {
        let mut opts = base
            .GetOptions()
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        opts |= FOS_FORCEFILESYSTEM
            | FOS_OVERWRITEPROMPT
            | FOS_PATHMUSTEXIST
            | FOS_NOREADONLYRETURN
            | FOS_NOCHANGEDIR
            | FOS_DONTADDTORECENT;
        base.SetOptions(opts)
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        let _ = set_file_dialog_filter(base);
        let _ = base.SetFileTypeIndex(1);
        base.SetDefaultExtension(w!("noiseid"))
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        base.SetFileName(PCWSTR(file_name_wide.as_ptr()))
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        base.SetTitle(w!("Save Noise ID Backup"))
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
    }

    let show_res = {
        let _modal = ModalGuard::enter();
        // SAFETY: modal dialog owned by `hwnd` (if non-zero) on an STA thread.
        unsafe { base.Show(owner_hwnd(hwnd)) }
    };
    if let Err(err) = show_res {
        if is_cancelled(&err) {
            return Ok(None);
        }
        return Err(BackupError::Dialog(err.code().0.to_string()));
    }

    // SAFETY: `Show` succeeded so `GetResult` yields the chosen `IShellItem`.
    let path = unsafe {
        let item = base
            .GetResult()
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        let pwstr = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        let _free = CoTaskMemGuard(pwstr);
        PathBuf::from(OsString::from_wide(pwstr.as_wide()))
    };
    Ok(Some(path))
}

fn pick_backup_open_path(hwnd: isize) -> Result<Option<PathBuf>, BackupError> {
    let _com = ComGuard::init_sta()?;
    let dialog: IFileOpenDialog = unsafe {
        CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?
    };
    let base: &IFileDialog = &dialog;

    // SAFETY: COM object is live on this STA thread and wide strings are NUL-terminated.
    unsafe {
        let mut opts = base
            .GetOptions()
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        opts |= FOS_FORCEFILESYSTEM
            | FOS_FILEMUSTEXIST
            | FOS_PATHMUSTEXIST
            | FOS_NOCHANGEDIR
            | FOS_DONTADDTORECENT;
        base.SetOptions(opts)
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        let _ = set_file_dialog_filter(base);
        let _ = base.SetFileTypeIndex(1);
        base.SetDefaultExtension(w!("noiseid"))
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        base.SetTitle(w!("Restore Noise ID Backup"))
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
    }

    let show_res = {
        let _modal = ModalGuard::enter();
        // SAFETY: modal dialog owned by `hwnd` (if non-zero) on an STA thread.
        unsafe { base.Show(owner_hwnd(hwnd)) }
    };
    if let Err(err) = show_res {
        if is_cancelled(&err) {
            return Ok(None);
        }
        return Err(BackupError::Dialog(err.code().0.to_string()));
    }

    // SAFETY: `Show` succeeded so `GetResult` yields the chosen `IShellItem`.
    let path = unsafe {
        let item = base
            .GetResult()
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        let pwstr = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| BackupError::Dialog(e.code().0.to_string()))?;
        let _free = CoTaskMemGuard(pwstr);
        PathBuf::from(OsString::from_wide(pwstr.as_wide()))
    };
    Ok(Some(path))
}

fn confirm_replace_identity(hwnd: isize, existing_fp: &str, backup_fp: &str) -> bool {
    let existing_grouped = identity_signer::format_fingerprint_grouped(existing_fp);
    let backup_grouped = identity_signer::format_fingerprint_grouped(backup_fp);
    let body = if existing_fp == backup_fp {
        format!(
            "Replace this PC's Noise ID with the selected backup?\n\n\
             Current Noise ID:\n{existing_grouped}\n\n\
             Backup Noise ID (same ID):\n{backup_grouped}\0"
        )
    } else {
        format!(
            "Replace this PC's existing Noise ID with the selected backup?\n\n\
             Current Noise ID:\n{existing_grouped}\n\n\
             Backup Noise ID:\n{backup_grouped}\n\n\
             This overwrites your current local Noise ID on this PC and clears per-server links on this device. Make sure your current Noise ID is backed up first.\0"
        )
    };
    let wide: Vec<u16> = body.encode_utf16().collect();
    let _modal = ModalGuard::enter();
    // SAFETY: `wide` is NUL-terminated UTF-16 and lives across the modal call.
    unsafe {
        MessageBoxW(
            owner_hwnd(hwnd),
            PCWSTR(wide.as_ptr()),
            w!("Replace Noise ID"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}

fn confirm_replace_damaged_identity(hwnd: isize, backup_fp: &str) -> bool {
    let backup_grouped = identity_signer::format_fingerprint_grouped(backup_fp);
    let body = format!(
        "The Noise ID file on this PC is damaged and cannot be read. Replace it with the selected backup?\n\n\
         Backup Noise ID:\n{backup_grouped}\n\n\
         Noise will keep a copy of the damaged file before installing this backup and will clear per-server links on this device.\0"
    );
    let wide: Vec<u16> = body.encode_utf16().collect();
    let _modal = ModalGuard::enter();
    // SAFETY: `wide` is NUL-terminated UTF-16 and lives across the modal call.
    unsafe {
        MessageBoxW(
            owner_hwnd(hwnd),
            PCWSTR(wide.as_ptr()),
            w!("Replace Damaged Noise ID"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}

// -------------------------------------------------- pending restore store --

const DAMAGED_CURRENT_LABEL: &str = "Damaged file";

/// Target on-disk state bound to a `replace-required` prompt so `replace: true`
/// only commits if the live on-disk Noise ID still matches what the user saw.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ReplaceTarget {
    Existing(String),
    Damaged([u8; 32]),
}

struct StagedRestore {
    doc_gen: u64,
    bytes: ZeroizingVec,
    created_at: Instant,
    wrong_attempts: u32,
    /// Exact `(target, incoming_full_fp)` pair for which this token already
    /// returned `{ status: "replace-required" }` to the launcher.
    /// Enforces explicit user consent without a redundant double prompt and
    /// prevents clobbering if another key or file state races in before
    /// `replace: true`.
    replace_offered_for: Option<(ReplaceTarget, String)>,
}

#[derive(Default)]
struct PendingRestoreStore {
    entries: HashMap<String, StagedRestore>,
}

impl PendingRestoreStore {
    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.created_at) < PENDING_RESTORE_TTL);
    }

    fn insert(&mut self, doc_gen: u64, encrypted_bytes: Vec<u8>, now: Instant) -> Result<String, BackupError> {
        self.prune(now);
        while self.entries.len() >= MAX_PENDING_RESTORES {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.created_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest_key);
        }

        let mut raw = [0u8; 24];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| BackupError::Io("OS RNG unavailable".to_owned()))?;
        let token = encode_b64(&raw);
        self.entries.insert(
            token.clone(),
            StagedRestore {
                doc_gen,
                bytes: ZeroizingVec::new(encrypted_bytes),
                created_at: now,
                wrong_attempts: 0,
                replace_offered_for: None,
            },
        );
        Ok(token)
    }

    fn snapshot_bytes(
        &mut self,
        doc_gen: u64,
        token: &str,
        now: Instant,
    ) -> Option<ZeroizingVec> {
        self.prune(now);
        let entry = self.entries.get(token)?;
        if entry.doc_gen != doc_gen {
            return None;
        }
        Some(ZeroizingVec::new(entry.bytes.as_slice().to_vec()))
    }

    fn verify_and_offered(
        &mut self,
        doc_gen: u64,
        token: &str,
        now: Instant,
    ) -> Option<Option<(ReplaceTarget, String)>> {
        self.prune(now);
        let entry = self.entries.get(token)?;
        if entry.doc_gen != doc_gen {
            return None;
        }
        Some(entry.replace_offered_for.clone())
    }

    fn record_replace_offered(
        &mut self,
        doc_gen: u64,
        token: &str,
        target: ReplaceTarget,
        incoming_fp: String,
    ) {
        if let Some(entry) = self.entries.get_mut(token)
            && entry.doc_gen == doc_gen
        {
            entry.replace_offered_for = Some((target, incoming_fp));
        }
    }

    /// Record a failed passphrase attempt; returns `false` if the token has now
    /// been expired and removed after exceeding `MAX_WRONG_PASSPHRASE_ATTEMPTS`.
    fn note_wrong_passphrase(&mut self, doc_gen: u64, token: &str, now: Instant) -> bool {
        self.prune(now);
        let remove = match self.entries.get_mut(token) {
            Some(entry) if entry.doc_gen == doc_gen => {
                entry.replace_offered_for = None;
                entry.wrong_attempts = entry.wrong_attempts.saturating_add(1);
                entry.wrong_attempts >= MAX_WRONG_PASSPHRASE_ATTEMPTS
            }
            _ => return false,
        };
        if remove {
            self.entries.remove(token);
            false
        } else {
            true
        }
    }

    fn remove(&mut self, doc_gen: u64, token: &str) {
        if self.entries.get(token).is_some_and(|e| e.doc_gen == doc_gen) {
            self.entries.remove(token);
        }
    }

    fn clear(&mut self, doc_gen: Option<u64>) {
        match doc_gen {
            Some(dg) => self.entries.retain(|_, entry| entry.doc_gen != dg),
            None => self.entries.clear(),
        }
    }
}

fn pending_restores() -> &'static Mutex<PendingRestoreStore> {
    static STORE: OnceLock<Mutex<PendingRestoreStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(PendingRestoreStore::default()))
}

// -------------------------------------------------- directory-scoped flows --

fn map_identity_error(err: IdentityError) -> BackupError {
    match err {
        IdentityError::NotFound => BackupError::NoLocalIdentity,
        IdentityError::AlreadyExists { existing_fingerprint } => {
            BackupError::IdentityAlreadyExists { existing_fingerprint }
        }
        IdentityError::InvalidKey(reason) => BackupError::InvalidKeyMaterial(reason),
        IdentityError::Storage(msg) => BackupError::Storage(msg),
    }
}

/// Export the Noise ID stored in `identity_dir` to `target_path` encrypted with
/// `passphrase`. Used by tests and shared by the interactive Windows flows.
pub fn export_backup_to_path_in(
    identity_dir: &Path,
    target_path: &Path,
    passphrase: &str,
    create_if_missing: bool,
    allow_overwrite: bool,
) -> Result<ExportedBackupInfo, BackupError> {
    validate_passphrase_for_export(passphrase)?;
    validate_local_file_path(target_path)?;

    let export = if create_if_missing {
        identity_signer::ensure_local_key_for_backup_in(identity_dir)
    } else {
        identity_signer::load_local_key_for_backup_in(identity_dir)
    }
    .map_err(map_identity_error)?;

    let (derived_pub, _) = validate_pkcs8_and_derive(export.pkcs8.as_slice())?;
    if !bool::from(derived_pub.ct_eq(&export.public_key))
        || identity_fingerprint_hex(&derived_pub) != export.fingerprint
    {
        return Err(BackupError::InvalidKeyMaterial("signer_export_mismatch"));
    }

    let encrypted = encrypt_backup(export.pkcs8.as_slice(), passphrase)?;
    write_backup_file_atomic(target_path, &encrypted, allow_overwrite)?;

    Ok(ExportedBackupInfo {
        fingerprint: export.fingerprint,
        file_name: safe_basename(target_path),
    })
}

/// Restore a Noise ID from `source_path` into `identity_dir` using `passphrase`.
/// Used by tests and shared by the interactive Windows flows.
pub fn import_backup_from_path_in(
    identity_dir: &Path,
    source_path: &Path,
    passphrase: &str,
    mode: ImportMode,
) -> Result<ImportedBackupInfo, BackupError> {
    validate_passphrase_for_import(passphrase)?;
    validate_local_read_path(source_path)?;

    let existing = identity_signer::inspect_local_identity_in(identity_dir)
        .map_err(map_identity_error)?;
    if mode == ImportMode::OnlyIfMissing {
        match &existing {
            LocalIdentityState::Present(info) => {
                return Err(BackupError::IdentityAlreadyExists {
                    existing_fingerprint: info.fingerprint.clone(),
                });
            }
            LocalIdentityState::Damaged { .. } => {
                return Err(BackupError::Storage(
                    "The local Noise ID file is damaged and could not be read.".to_owned(),
                ));
            }
            LocalIdentityState::Absent => {}
        }
    }

    let encrypted = read_backup_file(source_path)?;
    let restored = decrypt_backup(&encrypted, passphrase)?;

    let had_existing = !matches!(existing, LocalIdentityState::Absent);
    let effective_mode = if had_existing {
        mode
    } else {
        ImportMode::OnlyIfMissing
    };
    let info = identity_signer::import_local_key_in(
        identity_dir,
        restored.pkcs8_bytes(),
        effective_mode,
    )
    .map_err(map_identity_error)?;

    if info.fingerprint != restored.fingerprint_hex()
        || info.public_key != restored.public_key_b64()
    {
        return Err(BackupError::InvalidKeyMaterial("imported_id_mismatch"));
    }

    Ok(ImportedBackupInfo {
        fingerprint: info.fingerprint,
        public_key: info.public_key,
        replaced: had_existing,
    })
}

#[cfg(test)]
fn restore_staged(
    store: &Mutex<PendingRestoreStore>,
    identity_dir: &Path,
    doc_gen: u64,
    token: &str,
    passphrase: &str,
    replace: bool,
    now: Instant,
) -> Result<Value, String> {
    restore_staged_with(
        store,
        identity_dir,
        doc_gen,
        token,
        passphrase,
        replace,
        || now,
        || {},
    )
}

#[allow(clippy::too_many_arguments)]
fn restore_staged_with<FNow, FAfterDecrypt>(
    store: &Mutex<PendingRestoreStore>,
    identity_dir: &Path,
    doc_gen: u64,
    token: &str,
    passphrase: &str,
    replace: bool,
    now_fn: FNow,
    after_decrypt: FAfterDecrypt,
) -> Result<Value, String>
where
    FNow: Fn() -> Instant,
    FAfterDecrypt: FnOnce(),
{
    let encrypted = {
        let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
        match guard.snapshot_bytes(doc_gen, token, now_fn()) {
            Some(bytes) => bytes,
            None => return Ok(json!({ "status": "expired" })),
        }
    };

    if let Err(err) = validate_passphrase_for_import(passphrase) {
        return match err {
            BackupError::InvalidPassphrase("empty") => Ok(json!({ "status": "wrong-passphrase" })),
            other => Err(other.user_message()),
        };
    }

    // Run Argon2id + AES-256-GCM outside the store mutex so cancel/clear never
    // block on the KDF.
    let decrypted = decrypt_backup(encrypted.as_slice(), passphrase);
    after_decrypt();

    let restored = match decrypted {
        Ok(r) => r,
        Err(BackupError::DecryptionFailed) => {
            let still_valid = store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .note_wrong_passphrase(doc_gen, token, now_fn());
            return Ok(if still_valid {
                json!({ "status": "wrong-passphrase" })
            } else {
                json!({ "status": "expired" })
            });
        }
        Err(
            BackupError::InvalidKeyMaterial(_)
            | BackupError::InvalidFormat(_)
            | BackupError::UnsupportedVersion(_)
            | BackupError::UnsupportedAlgorithm
            | BackupError::InvalidKdfParams
            | BackupError::FileTooLarge,
        ) => {
            let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
            let still_valid = guard.verify_and_offered(doc_gen, token, now_fn()).is_some();
            guard.remove(doc_gen, token);
            return Ok(if still_valid {
                json!({ "status": "invalid-file" })
            } else {
                json!({ "status": "expired" })
            });
        }
        Err(other) => return Err(other.user_message()),
    };

    // Recheck staged token, doc_gen, expiry, and the live offered replace
    // target under lock after asynchronous decrypt and keep the lock held
    // across import + token consumption so canceled/expired operations never
    // commit to disk.
    let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
    let Some(offered_target) = guard.verify_and_offered(doc_gen, token, now_fn()) else {
        return Ok(json!({ "status": "expired" }));
    };

    let incoming_fp = restored.fingerprint_hex();
    let incoming_short = identity_signer::short_fingerprint(incoming_fp);
    let existing = identity_signer::inspect_local_identity_in(identity_dir)
        .map_err(|e| map_identity_error(e).user_message())?;

    match existing {
        LocalIdentityState::Absent => match identity_signer::import_local_key_in(
            identity_dir,
            restored.pkcs8_bytes(),
            ImportMode::OnlyIfMissing,
        ) {
            Ok(info) => {
                if info.fingerprint != incoming_fp || info.public_key != restored.public_key_b64() {
                    return Err(
                        BackupError::InvalidKeyMaterial("imported_id_mismatch").user_message(),
                    );
                }
                guard.remove(doc_gen, token);
                Ok(json!({
                    "status": "restored",
                    "fingerprint": identity_signer::short_fingerprint(&info.fingerprint),
                }))
            }
            Err(IdentityError::AlreadyExists { existing_fingerprint }) => {
                // Another operation created a key in a race between inspect and write:
                // never clobber it silently.
                if existing_fingerprint == incoming_fp {
                    guard.remove(doc_gen, token);
                    return Ok(json!({
                        "status": "restored",
                        "fingerprint": identity_signer::short_fingerprint(&existing_fingerprint),
                    }));
                }
                guard.record_replace_offered(
                    doc_gen,
                    token,
                    ReplaceTarget::Existing(existing_fingerprint.clone()),
                    incoming_fp.to_owned(),
                );
                Ok(json!({
                    "status": "replace-required",
                    "current": identity_signer::short_fingerprint(&existing_fingerprint),
                    "incoming": incoming_short,
                }))
            }
            Err(e) => {
                if let Ok(LocalIdentityState::Damaged { digest }) =
                    identity_signer::inspect_local_identity_in(identity_dir)
                {
                    guard.record_replace_offered(
                        doc_gen,
                        token,
                        ReplaceTarget::Damaged(digest),
                        incoming_fp.to_owned(),
                    );
                    return Ok(json!({
                        "status": "replace-required",
                        "current": DAMAGED_CURRENT_LABEL,
                        "currentDamaged": true,
                        "incoming": incoming_short,
                    }));
                }
                Err(map_identity_error(e).user_message())
            }
        },
        LocalIdentityState::Present(curr) if curr.fingerprint == incoming_fp => {
            // Same Noise ID is already present on this PC: treat as restored cleanly.
            guard.remove(doc_gen, token);
            Ok(json!({
                "status": "restored",
                "fingerprint": identity_signer::short_fingerprint(&curr.fingerprint),
            }))
        }
        LocalIdentityState::Present(curr) => {
            let expected_target = ReplaceTarget::Existing(curr.fingerprint.clone());
            let consented_exact_pair = replace
                && offered_target
                    .as_ref()
                    .is_some_and(|(o_target, o_inc)| o_target == &expected_target && o_inc == incoming_fp);
            if !consented_exact_pair {
                guard.record_replace_offered(
                    doc_gen,
                    token,
                    expected_target,
                    incoming_fp.to_owned(),
                );
                return Ok(json!({
                    "status": "replace-required",
                    "current": identity_signer::short_fingerprint(&curr.fingerprint),
                    "incoming": incoming_short,
                }));
            }

            let info = identity_signer::import_local_key_in(
                identity_dir,
                restored.pkcs8_bytes(),
                ImportMode::ReplaceExisting,
            )
            .map_err(|e| map_identity_error(e).user_message())?;
            if info.fingerprint != incoming_fp || info.public_key != restored.public_key_b64() {
                return Err(BackupError::InvalidKeyMaterial("imported_id_mismatch").user_message());
            }
            guard.remove(doc_gen, token);
            Ok(json!({
                "status": "restored",
                "fingerprint": identity_signer::short_fingerprint(&info.fingerprint),
            }))
        }
        LocalIdentityState::Damaged { digest } => {
            let expected_target = ReplaceTarget::Damaged(digest);
            let consented_exact_pair = replace
                && offered_target
                    .as_ref()
                    .is_some_and(|(o_target, o_inc)| o_target == &expected_target && o_inc == incoming_fp);
            if !consented_exact_pair {
                guard.record_replace_offered(
                    doc_gen,
                    token,
                    expected_target,
                    incoming_fp.to_owned(),
                );
                return Ok(json!({
                    "status": "replace-required",
                    "current": DAMAGED_CURRENT_LABEL,
                    "currentDamaged": true,
                    "incoming": incoming_short,
                }));
            }

            let info = identity_signer::import_local_key_in(
                identity_dir,
                restored.pkcs8_bytes(),
                ImportMode::ReplaceExisting,
            )
            .map_err(|e| map_identity_error(e).user_message())?;
            if info.fingerprint != incoming_fp || info.public_key != restored.public_key_b64() {
                return Err(BackupError::InvalidKeyMaterial("imported_id_mismatch").user_message());
            }
            guard.remove(doc_gen, token);
            Ok(json!({
                "status": "restored",
                "fingerprint": identity_signer::short_fingerprint(&info.fingerprint),
                "preservedDamaged": true,
            }))
        }
    }
}

// ----------------------------------------- launcher-only interactive flows --

/// Launcher `getState().noiseId` summary.
/// Never exposes private key material; returns only the shortened display
/// fingerprint, absent state, or explicit damaged/unreadable status without
/// silently claiming a damaged or unreadable file is absent.
pub fn launcher_noise_id_state() -> Value {
    let dir = identity_signer::default_identity_dir();
    // Read-only: a saved server list that cannot be read is `None`, so
    // nothing is rebuilt from a list that may be incomplete.
    let saved = match super::config::DesktopConfig::read_from(&super::config::config_path()) {
        Ok(cfg) => Some(
            cfg.servers
                .iter()
                .filter_map(|s| super::config::url_origin(&s.url))
                .collect::<Vec<_>>(),
        ),
        Err(super::config::ReadError::Missing) => Some(Vec::new()),
        Err(_) => None,
    };
    let mut state = launcher_noise_id_state_in(&dir);
    state["records"] = launcher_records_json(&identity_signer::check_protected_records_in(
        &dir,
        saved.as_deref(),
    ));
    state
}

/// `noiseId.records` for the launcher: problems with the key-wide server
/// links and route history, what was recovered since the last look, and
/// saved addresses that hold links to the same server. Origins only; never
/// pins, keys or route contents.
fn launcher_records_json(report: &identity_signer::RecordsReport) -> Value {
    let status = |r: &Result<(), identity_signer::RecordProblem>| match r {
        Ok(()) => "ok",
        Err(identity_signer::RecordProblem::Inaccessible) => "inaccessible",
        Err(identity_signer::RecordProblem::Damaged) => "damaged",
    };
    json!({
        "serverLinks": status(&report.server_links),
        "routeHistory": status(&report.route_history),
        "recovered": report.recovered,
        "conflicts": report.conflicts.iter().map(|c| json!({
            "holder": c.holder,
            "origins": c.origins,
        })).collect::<Vec<_>>(),
    })
}

fn launcher_noise_id_state_in(dir: &Path) -> Value {
    match identity_signer::inspect_local_identity_in(dir) {
        Ok(LocalIdentityState::Present(info)) => json!({
            "present": true,
            "fingerprint": identity_signer::short_fingerprint(&info.fingerprint),
        }),
        Ok(LocalIdentityState::Absent) => json!({ "present": false }),
        Ok(LocalIdentityState::Damaged { .. }) => json!({
            "present": true,
            "damaged": true,
        }),
        Err(_) => json!({
            "present": true,
            "unreadable": true,
        }),
    }
}

/// Launcher IPC `backupNoiseId({ passphrase })` (call off the UI thread).
///
/// Returns `{ status: 'saved', fileName }`, `{ status: 'cancelled' }`,
/// `{ status: 'no-id' }`, or `{ status: 'weak-passphrase', minLength: 12 }`.
pub fn backup_noise_id(hwnd: isize, passphrase: String) -> Result<Value, String> {
    let passphrase = SecretString::new(passphrase);
    let _op = BackupOpGuard::try_acquire()
        .ok_or_else(|| BackupError::OperationInProgress.user_message())?;

    match validate_passphrase_for_export(passphrase.as_str()) {
        Ok(()) => {}
        Err(BackupError::InvalidPassphrase("too_short" | "blank")) => {
            return Ok(json!({
                "status": "weak-passphrase",
                "minLength": MIN_PASSPHRASE_CHARS,
            }));
        }
        Err(err) => return Err(err.user_message()),
    }

    match identity_signer::inspect_local_identity()
        .map_err(|e| map_identity_error(e).user_message())?
    {
        LocalIdentityState::Absent => return Ok(json!({ "status": "no-id" })),
        LocalIdentityState::Damaged { .. } => {
            return Err(
                "The Noise ID on this PC is damaged and cannot be backed up. Restore from a backup file to replace it."
                    .to_owned(),
            );
        }
        LocalIdentityState::Present(_) => {}
    }

    let Some(target_path) =
        pick_backup_save_path(hwnd, DEFAULT_BACKUP_FILE_NAME).map_err(|e| e.user_message())?
    else {
        return Ok(json!({ "status": "cancelled" }));
    };

    validate_local_file_path(&target_path).map_err(|e| e.user_message())?;

    let export = match identity_signer::load_local_key_for_backup() {
        Ok(e) => e,
        Err(IdentityError::NotFound) => return Ok(json!({ "status": "no-id" })),
        Err(e) => return Err(map_identity_error(e).user_message()),
    };

    let (derived_pub, _) =
        validate_pkcs8_and_derive(export.pkcs8.as_slice()).map_err(|e| e.user_message())?;
    if !bool::from(derived_pub.ct_eq(&export.public_key))
        || identity_fingerprint_hex(&derived_pub) != export.fingerprint
    {
        return Err(BackupError::InvalidKeyMaterial("signer_export_mismatch").user_message());
    }

    let encrypted = encrypt_backup(export.pkcs8.as_slice(), passphrase.as_str())
        .map_err(|e| e.user_message())?;
    write_backup_file_atomic(&target_path, &encrypted, true).map_err(|e| e.user_message())?;

    Ok(json!({
        "status": "saved",
        "fileName": safe_basename(&target_path),
    }))
}

/// Launcher IPC `chooseNoiseIdBackup()` (call off the UI thread).
///
/// Opens the native local-only Windows Open dialog, reads capped bytes, validates
/// the container header only (no KDF/decrypt yet), and holds the encrypted bytes
/// under a short-lived opaque token bound to `doc_gen`.
///
/// Returns `{ status: 'chosen', token, fileName }`, `{ status: 'cancelled' }`,
/// or `{ status: 'invalid-file' }`.
pub fn choose_noise_id_backup(hwnd: isize, doc_gen: u64) -> Result<Value, String> {
    let _op = BackupOpGuard::try_acquire()
        .ok_or_else(|| BackupError::OperationInProgress.user_message())?;

    let Some(source_path) = pick_backup_open_path(hwnd).map_err(|e| e.user_message())? else {
        return Ok(json!({ "status": "cancelled" }));
    };

    let bytes = match read_backup_file(&source_path) {
        Ok(b) => b,
        Err(BackupError::FileTooLarge) => return Ok(json!({ "status": "invalid-file" })),
        Err(err) => return Err(err.user_message()),
    };

    if validate_backup_header(&bytes).is_err() {
        return Ok(json!({ "status": "invalid-file" }));
    }

    let token = pending_restores()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(doc_gen, bytes, Instant::now())
        .map_err(|e| e.user_message())?;

    Ok(json!({
        "status": "chosen",
        "token": token,
        "fileName": safe_basename(&source_path),
    }))
}

/// Launcher IPC `restoreNoiseId({ token, passphrase, replace })` (call off the UI thread).
///
/// Decrypts and verifies the staged backup using Argon2id + AES-256-GCM and
/// `Ed25519KeyPair::from_pkcs8`. If a *different* or *damaged* Noise ID file
/// already exists on this PC:
/// - first returns `{ status: 'replace-required', current, incoming }` without
///   writing, binding the token to that exact `(target, incoming)` pair;
/// - only once the user explicitly confirms in the trusted bundled launcher and
///   calls again with `replace == true` for the exact same on-disk state (with
///   token, `doc_gen`, expiry, and offered target rechecked under lock after
///   decrypt) does it replace (preserving damaged bytes via nonclobbering copy
///   and clearing stale per-origin bindings).
pub fn restore_noise_id(
    _hwnd: isize,
    doc_gen: u64,
    token: String,
    passphrase: String,
    replace: bool,
) -> Result<Value, String> {
    let passphrase = SecretString::new(passphrase);
    let _op = BackupOpGuard::try_acquire()
        .ok_or_else(|| BackupError::OperationInProgress.user_message())?;

    let identity_dir = identity_signer::default_identity_dir();
    restore_staged_with(
        pending_restores(),
        &identity_dir,
        doc_gen,
        &token,
        passphrase.as_str(),
        replace,
        Instant::now,
        || {},
    )
}

/// Launcher IPC `cancelNoiseIdRestore({ token })`: drop and zeroize the held
/// encrypted backup bytes for `token` (if owned by `doc_gen`).
pub fn cancel_noise_id_restore(doc_gen: u64, token: Option<&str>) {
    let mut store = pending_restores().lock().unwrap_or_else(|e| e.into_inner());
    match token {
        Some(t) if !t.is_empty() => store.remove(doc_gen, t),
        _ => store.clear(Some(doc_gen)),
    }
}

/// Drop and zeroize pending restore buffers when the launcher navigates,
/// reloads, or closes (`doc_gen = Some(old_doc_gen)` or `None` for all).
pub fn clear_pending_restores(doc_gen: Option<u64>) {
    pending_restores()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear(doc_gen);
}

/// Single-step interactive backup helper (kept aligned with `dm-signer.md` §4.2).
pub fn export_backup_interactive(
    hwnd: isize,
    passphrase: String,
    create_if_missing: bool,
) -> Result<Value, String> {
    let passphrase = SecretString::new(passphrase);
    let _op = BackupOpGuard::try_acquire()
        .ok_or_else(|| BackupError::OperationInProgress.user_message())?;

    validate_passphrase_for_export(passphrase.as_str()).map_err(|e| e.user_message())?;

    match identity_signer::inspect_local_identity()
        .map_err(|e| map_identity_error(e).user_message())?
    {
        LocalIdentityState::Absent if !create_if_missing => {
            return Err(BackupError::NoLocalIdentity.user_message());
        }
        LocalIdentityState::Damaged { .. } => {
            return Err(
                "The Noise ID on this PC is damaged and cannot be backed up. Restore from a backup file to replace it."
                    .to_owned(),
            );
        }
        _ => {}
    }

    let Some(target_path) =
        pick_backup_save_path(hwnd, DEFAULT_BACKUP_FILE_NAME).map_err(|e| e.user_message())?
    else {
        return Ok(json!({ "exported": false, "cancelled": true }));
    };

    validate_local_file_path(&target_path).map_err(|e| e.user_message())?;

    let export = if create_if_missing {
        identity_signer::ensure_local_key_for_backup()
    } else {
        identity_signer::load_local_key_for_backup()
    }
    .map_err(|e| map_identity_error(e).user_message())?;

    let (derived_pub, _) =
        validate_pkcs8_and_derive(export.pkcs8.as_slice()).map_err(|e| e.user_message())?;
    if !bool::from(derived_pub.ct_eq(&export.public_key))
        || identity_fingerprint_hex(&derived_pub) != export.fingerprint
    {
        return Err(BackupError::InvalidKeyMaterial("signer_export_mismatch").user_message());
    }

    let encrypted = encrypt_backup(export.pkcs8.as_slice(), passphrase.as_str())
        .map_err(|e| e.user_message())?;
    write_backup_file_atomic(&target_path, &encrypted, true).map_err(|e| e.user_message())?;

    Ok(json!({
        "exported": true,
        "fingerprint": export.fingerprint,
        "fileName": safe_basename(&target_path),
    }))
}

/// Single-step interactive restore helper (kept aligned with `dm-signer.md` §4.2).
pub fn import_backup_interactive(
    hwnd: isize,
    passphrase: String,
    mode: ImportMode,
) -> Result<Value, String> {
    let passphrase = SecretString::new(passphrase);
    let _op = BackupOpGuard::try_acquire()
        .ok_or_else(|| BackupError::OperationInProgress.user_message())?;

    validate_passphrase_for_import(passphrase.as_str()).map_err(|e| e.user_message())?;

    let pre_existing = identity_signer::inspect_local_identity()
        .map_err(|e| map_identity_error(e).user_message())?;
    if mode == ImportMode::OnlyIfMissing {
        match pre_existing {
            LocalIdentityState::Present(existing) => {
                return Err(BackupError::IdentityAlreadyExists {
                    existing_fingerprint: existing.fingerprint,
                }
                .user_message());
            }
            LocalIdentityState::Damaged { .. } => {
                return Err(
                    "The local Noise ID file is damaged and could not be read.".to_owned(),
                );
            }
            LocalIdentityState::Absent => {}
        }
    }

    let Some(source_path) = pick_backup_open_path(hwnd).map_err(|e| e.user_message())? else {
        return Ok(json!({ "imported": false, "cancelled": true }));
    };

    let encrypted = read_backup_file(&source_path).map_err(|e| e.user_message())?;
    let restored = decrypt_backup(&encrypted, passphrase.as_str()).map_err(|e| e.user_message())?;

    let current = identity_signer::inspect_local_identity()
        .map_err(|e| map_identity_error(e).user_message())?;

    let (effective_mode, replaced) = match current {
        LocalIdentityState::Present(existing) => {
            if mode == ImportMode::OnlyIfMissing {
                return Err(BackupError::IdentityAlreadyExists {
                    existing_fingerprint: existing.fingerprint,
                }
                .user_message());
            }
            if !confirm_replace_identity(hwnd, &existing.fingerprint, restored.fingerprint_hex()) {
                return Ok(json!({ "imported": false, "cancelled": true }));
            }
            (ImportMode::ReplaceExisting, true)
        }
        LocalIdentityState::Damaged { .. } => {
            if mode == ImportMode::OnlyIfMissing {
                return Err(
                    "The local Noise ID file is damaged and could not be read.".to_owned(),
                );
            }
            if !confirm_replace_damaged_identity(hwnd, restored.fingerprint_hex()) {
                return Ok(json!({ "imported": false, "cancelled": true }));
            }
            (ImportMode::ReplaceExisting, true)
        }
        LocalIdentityState::Absent => (ImportMode::OnlyIfMissing, false),
    };

    let info = identity_signer::import_local_key(restored.pkcs8_bytes(), effective_mode)
        .map_err(|e| map_identity_error(e).user_message())?;

    if info.fingerprint != restored.fingerprint_hex()
        || info.public_key != restored.public_key_b64()
    {
        return Err(BackupError::InvalidKeyMaterial("imported_id_mismatch").user_message());
    }

    Ok(json!({
        "imported": true,
        "fingerprint": info.fingerprint,
        "publicKey": info.public_key,
        "replaced": replaced,
    }))
}

// ------------------------------------------------------------------- tests --

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ED25519, UnparsedPublicKey};

    /// Minimum valid bounded KDF params for fast synthetic tests (still inside
    /// production bounds `>= 19 MiB, t >= 2`, while default-params roundtrip is
    /// also explicitly tested).
    const TEST_KDF: KdfParams = KdfParams {
        m_cost_kib: MIN_M_COST_KIB,
        t_cost: MIN_T_COST,
        p_cost: 1,
    };

    fn synthetic_pkcs8() -> Vec<u8> {
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .expect("generate synthetic Ed25519 PKCS#8")
            .as_ref()
            .to_vec()
    }

    /// Build a validly encrypted backup with custom inner plaintext (for
    /// testing post-decryption key/ID validation on tampered payloads).
    fn seal_custom_plaintext(plaintext: &[u8], passphrase: &str) -> Vec<u8> {
        let salt = [0x11u8; SALT_LEN];
        let nonce_bytes = [0x22u8; NONCE_LEN];
        let mut buf = plaintext.to_vec();
        let ct_len = (buf.len() + TAG_LEN) as u32;
        let header = encode_header(TEST_KDF, &salt, &nonce_bytes, ct_len);
        let key = derive_aead_key(passphrase, &salt, TEST_KDF).unwrap();
        let aead = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key.as_slice()).unwrap());
        aead.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(&header[..]),
            &mut buf,
        )
        .unwrap();
        let mut out = Vec::with_capacity(HEADER_LEN + buf.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&buf);
        out
    }

    #[test]
    fn roundtrip_default_params_preserves_key_signs_and_derives_same_id() {
        let pkcs8 = synthetic_pkcs8();
        let orig_pair = Ed25519KeyPair::from_pkcs8(&pkcs8).unwrap();
        let orig_pub: [u8; 32] = orig_pair.public_key().as_ref().try_into().unwrap();
        let orig_fp = identity_fingerprint(&orig_pub);
        let orig_fp_hex = identity_fingerprint_hex(&orig_pub);
        let passphrase = "correct-horse-battery-staple-🔐";

        let encrypted = encrypt_backup(&pkcs8, passphrase).unwrap();
        assert!(encrypted.len() <= MAX_BACKUP_FILE_BYTES);
        assert_eq!(&encrypted[0..8], &BACKUP_MAGIC);
        assert_eq!(u16::from_be_bytes([encrypted[8], encrypted[9]]), FORMAT_VERSION);

        // Neither passphrase, PKCS#8 key bytes, public key, nor fingerprint may appear in cleartext.
        assert!(!encrypted.windows(pkcs8.len()).any(|w| w == pkcs8.as_slice()));
        assert!(!encrypted.windows(32).any(|w| w == orig_pub));
        assert!(!encrypted.windows(32).any(|w| w == orig_fp));
        assert!(!encrypted.windows(orig_fp_hex.len()).any(|w| w == orig_fp_hex.as_bytes()));
        assert!(!encrypted.windows(passphrase.len()).any(|w| w == passphrase.as_bytes()));

        let restored = decrypt_backup(&encrypted, passphrase).unwrap();
        assert_eq!(restored.pkcs8_bytes(), pkcs8.as_slice());
        assert_eq!(restored.public_key(), &orig_pub);
        assert_eq!(restored.fingerprint(), &orig_fp);
        assert_eq!(restored.fingerprint_hex(), orig_fp_hex);
        assert_eq!(restored.public_key_b64(), encode_b64(&orig_pub));

        // Restored keypair must sign and verify identically under the original public key.
        let restored_pair = restored.load_key_pair().unwrap();
        let sig = restored_pair.sign(b"noise-id-backup-verify");
        UnparsedPublicKey::new(&ED25519, &orig_pub)
            .verify(b"noise-id-backup-verify", sig.as_ref())
            .unwrap();
    }

    #[test]
    fn fresh_random_salt_and_nonce_on_every_export() {
        let pkcs8 = synthetic_pkcs8();
        let pass = "fresh-random-passphrase-1";
        let a = encrypt_backup_with_params(&pkcs8, pass, TEST_KDF).unwrap();
        let b = encrypt_backup_with_params(&pkcs8, pass, TEST_KDF).unwrap();

        assert_ne!(&a[24..40], &b[24..40], "salt must be freshly random");
        assert_ne!(&a[40..52], &b[40..52], "nonce must be freshly random");
        assert_ne!(&a[HEADER_LEN..], &b[HEADER_LEN..], "ciphertext must differ");

        assert_eq!(
            decrypt_backup(&a, pass).unwrap().fingerprint_hex(),
            decrypt_backup(&b, pass).unwrap().fingerprint_hex()
        );
    }

    #[test]
    fn wrong_passphrase_and_tampering_anywhere_are_rejected() {
        let pkcs8 = synthetic_pkcs8();
        let pass = "strong-test-passphrase";
        let encrypted = encrypt_backup_with_params(&pkcs8, pass, TEST_KDF).unwrap();

        assert_eq!(
            decrypt_backup(&encrypted, "strong-test-passphrasE").unwrap_err(),
            BackupError::DecryptionFailed
        );
        assert_eq!(
            decrypt_backup(&encrypted, "completely-different").unwrap_err(),
            BackupError::DecryptionFailed
        );

        for &offset in &[
            24usize,                   // salt start
            39,                        // salt end
            40,                        // nonce start
            51,                        // nonce end
            HEADER_LEN,                // first ciphertext byte
            HEADER_LEN + 10,           // middle ciphertext byte
            encrypted.len() - TAG_LEN, // GCM tag start
            encrypted.len() - 1,       // GCM tag end
        ] {
            let mut tampered = encrypted.clone();
            tampered[offset] ^= 0x01;
            assert_eq!(
                decrypt_backup(&tampered, pass).unwrap_err(),
                BackupError::DecryptionFailed,
                "tamper at byte {offset} must fail AEAD authentication"
            );
        }

        // Flipping header KDF param within valid bounds still fails AEAD (header is AAD).
        let mut tampered_t = encrypted.clone();
        tampered_t[16..20].copy_from_slice(&(TEST_KDF.t_cost + 1).to_be_bytes());
        assert_eq!(
            decrypt_backup(&tampered_t, pass).unwrap_err(),
            BackupError::DecryptionFailed
        );
    }

    #[test]
    fn header_bounds_versions_lengths_and_trailing_bytes_are_rejected() {
        let pkcs8 = synthetic_pkcs8();
        let pass = "bounds-check-passphrase";
        let encrypted = encrypt_backup_with_params(&pkcs8, pass, TEST_KDF).unwrap();

        assert_eq!(decrypt_backup(&[], pass).unwrap_err(), BackupError::InvalidFormat("truncated"));
        assert_eq!(
            decrypt_backup(&encrypted[..HEADER_LEN], pass).unwrap_err(),
            BackupError::InvalidFormat("truncated")
        );
        assert_eq!(
            decrypt_backup(&encrypted[..encrypted.len() - 1], pass).unwrap_err(),
            BackupError::InvalidFormat("ciphertext_len")
        );

        let mut trailing = encrypted.clone();
        trailing.push(0x00);
        assert_eq!(
            decrypt_backup(&trailing, pass).unwrap_err(),
            BackupError::InvalidFormat("ciphertext_len")
        );

        let oversized = vec![0u8; MAX_BACKUP_FILE_BYTES + 1];
        assert_eq!(decrypt_backup(&oversized, pass).unwrap_err(), BackupError::FileTooLarge);

        let mut bad_magic = encrypted.clone();
        bad_magic[0] = b'X';
        assert_eq!(decrypt_backup(&bad_magic, pass).unwrap_err(), BackupError::InvalidFormat("magic"));

        let mut bad_ver = encrypted.clone();
        bad_ver[8..10].copy_from_slice(&2u16.to_be_bytes());
        assert_eq!(decrypt_backup(&bad_ver, pass).unwrap_err(), BackupError::UnsupportedVersion(2));

        let mut bad_kdf = encrypted.clone();
        bad_kdf[10] = 99;
        assert_eq!(decrypt_backup(&bad_kdf, pass).unwrap_err(), BackupError::UnsupportedAlgorithm);

        let mut bad_aead = encrypted.clone();
        bad_aead[11] = 99;
        assert_eq!(decrypt_backup(&bad_aead, pass).unwrap_err(), BackupError::UnsupportedAlgorithm);

        for (m, t, p) in [
            (MIN_M_COST_KIB - 1, TEST_KDF.t_cost, 1),
            (MAX_M_COST_KIB + 1, TEST_KDF.t_cost, 1),
            (TEST_KDF.m_cost_kib, MIN_T_COST - 1, 1),
            (TEST_KDF.m_cost_kib, MAX_T_COST + 1, 1),
            (TEST_KDF.m_cost_kib, TEST_KDF.t_cost, 0),
            (TEST_KDF.m_cost_kib, TEST_KDF.t_cost, MAX_P_COST + 1),
        ] {
            let mut bad_params = encrypted.clone();
            bad_params[12..16].copy_from_slice(&m.to_be_bytes());
            bad_params[16..20].copy_from_slice(&t.to_be_bytes());
            bad_params[20..24].copy_from_slice(&p.to_be_bytes());
            assert_eq!(
                decrypt_backup(&bad_params, pass).unwrap_err(),
                BackupError::InvalidKdfParams,
                "params ({m}, {t}, {p}) must be rejected"
            );
        }
    }

    #[test]
    fn invalid_key_material_and_id_mismatch_inside_valid_aead_are_rejected() {
        let pkcs8 = synthetic_pkcs8();
        let (pubkey, fp) = validate_pkcs8_and_derive(&pkcs8).unwrap();
        let pass = "key-validation-passphrase";

        let garbage_pkcs8 = vec![0xAAu8; pkcs8.len()];
        let plain_bad_key = build_plaintext(&garbage_pkcs8, &pubkey, &fp).unwrap();
        let sealed = seal_custom_plaintext(plain_bad_key.as_slice(), pass);
        assert_eq!(
            decrypt_backup(&sealed, pass).unwrap_err(),
            BackupError::InvalidKeyMaterial("pkcs8")
        );

        let mut wrong_pub = pubkey;
        wrong_pub[0] ^= 0xFF;
        let plain_wrong_pub = build_plaintext(&pkcs8, &wrong_pub, &fp).unwrap();
        let sealed = seal_custom_plaintext(plain_wrong_pub.as_slice(), pass);
        assert_eq!(
            decrypt_backup(&sealed, pass).unwrap_err(),
            BackupError::InvalidKeyMaterial("public_key_mismatch")
        );

        let mut wrong_fp = fp;
        wrong_fp[31] ^= 0x01;
        let plain_wrong_fp = build_plaintext(&pkcs8, &pubkey, &wrong_fp).unwrap();
        let sealed = seal_custom_plaintext(plain_wrong_fp.as_slice(), pass);
        assert_eq!(
            decrypt_backup(&sealed, pass).unwrap_err(),
            BackupError::InvalidKeyMaterial("identity_id_mismatch")
        );

        let mut plain_trailing = build_plaintext(&pkcs8, &pubkey, &fp).unwrap().0.clone();
        plain_trailing.push(0x42);
        let sealed = seal_custom_plaintext(&plain_trailing, pass);
        assert_eq!(
            decrypt_backup(&sealed, pass).unwrap_err(),
            BackupError::InvalidKeyMaterial("pkcs8_len")
        );

        assert_eq!(
            encrypt_backup_with_params(&garbage_pkcs8, pass, TEST_KDF).unwrap_err(),
            BackupError::InvalidKeyMaterial("pkcs8")
        );
    }

    #[test]
    fn passphrase_validation_enforces_min_12_chars_and_bounds() {
        let pkcs8 = synthetic_pkcs8();
        assert_eq!(
            validate_passphrase_for_export("11-char-pwd"),
            Err(BackupError::InvalidPassphrase("too_short"))
        );
        assert_eq!(
            validate_passphrase_for_export("            "),
            Err(BackupError::InvalidPassphrase("blank"))
        );
        assert_eq!(
            validate_passphrase_for_export(&"a".repeat(MAX_PASSPHRASE_BYTES + 1)),
            Err(BackupError::InvalidPassphrase("too_long"))
        );
        assert!(validate_passphrase_for_export("12-char-pass").is_ok());

        assert_eq!(
            decrypt_backup(&[0u8; 200], "").unwrap_err(),
            BackupError::InvalidPassphrase("empty")
        );
        assert_eq!(
            encrypt_backup_with_params(&pkcs8, "short-pass", TEST_KDF).unwrap_err(),
            BackupError::InvalidPassphrase("too_short")
        );
    }

    #[test]
    fn local_path_validator_rejects_unc_relative_device_ads_and_reserved_names() {
        let tmp = tempfile::tempdir().unwrap();
        let good = tmp.path().join("noise-id-backup.noiseid");
        assert!(validate_local_file_path(&good).is_ok());

        for bad in [
            "",
            "relative.noiseid",
            "sub\\relative.noiseid",
            "C:drive-relative.noiseid",
            r"\\server\share\backup.noiseid",
            r"\\?\UNC\server\share\backup.noiseid",
            r"\\.\PhysicalDrive0",
            r"\\.\pipe\noise",
            r"C:\Temp\..\backup.noiseid",
            r"C:\Temp\CON.noiseid",
            r"C:\Temp\NUL",
            r"C:\Temp\COM1.noiseid",
            r"C:\Temp\backup.noiseid:ads",
            r"C:\Temp\trailing-dot.",
            r"C:\Temp\trailing-space ",
        ] {
            assert!(
                validate_local_file_path(Path::new(bad)).is_err(),
                "path `{bad}` must be rejected"
            );
        }
    }

    #[test]
    fn safe_atomic_write_and_capped_read_never_clobber_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("my-id.noiseid");
        let sibling_tmp = dir.path().join("my-id.tmp");
        let sibling_other = dir.path().join("important.txt");
        fs::write(&sibling_tmp, b"pre-existing-tmp-content").unwrap();
        fs::write(&sibling_other, b"do-not-touch").unwrap();

        let payload_v1 = b"synthetic-backup-bytes-v1";
        write_backup_file_atomic(&target, payload_v1, false).unwrap();
        assert_eq!(read_backup_file(&target).unwrap(), payload_v1);
        assert_eq!(fs::read(&sibling_tmp).unwrap(), b"pre-existing-tmp-content");
        assert_eq!(fs::read(&sibling_other).unwrap(), b"do-not-touch");

        assert_eq!(
            write_backup_file_atomic(&target, b"clobber-attempt", false).unwrap_err(),
            BackupError::InvalidPath("already_exists")
        );
        assert_eq!(read_backup_file(&target).unwrap(), payload_v1);

        let payload_v2 = b"synthetic-backup-bytes-v2";
        write_backup_file_atomic(&target, payload_v2, true).unwrap();
        assert_eq!(read_backup_file(&target).unwrap(), payload_v2);
        assert_eq!(fs::read(&sibling_tmp).unwrap(), b"pre-existing-tmp-content");
        assert_eq!(fs::read(&sibling_other).unwrap(), b"do-not-touch");
        let entries: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 3, "no leftover temp files: {entries:?}");

        let subdir = dir.path().join("folder");
        fs::create_dir(&subdir).unwrap();
        assert_eq!(
            write_backup_file_atomic(&subdir, payload_v1, true).unwrap_err(),
            BackupError::InvalidPath("is_directory")
        );
        assert!(read_backup_file(&subdir).is_err());

        let huge = dir.path().join("huge.noiseid");
        fs::write(&huge, vec![0u8; MAX_BACKUP_FILE_BYTES + 1]).unwrap();
        assert_eq!(read_backup_file(&huge).unwrap_err(), BackupError::FileTooLarge);
    }

    #[test]
    fn synthetic_end_to_end_export_and_import_across_isolated_identity_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("device-a");
        let dir_b = tmp.path().join("device-b");
        let backup_file = tmp.path().join("device-a.noiseid");
        let pass = "end-to-end-synthetic-passphrase";

        assert_eq!(
            export_backup_to_path_in(&dir_a, &backup_file, pass, false, false).unwrap_err(),
            BackupError::NoLocalIdentity
        );
        assert!(!backup_file.exists());

        let exported = export_backup_to_path_in(&dir_a, &backup_file, pass, true, false).unwrap();
        assert_eq!(exported.file_name, "device-a.noiseid");
        assert_eq!(exported.fingerprint.len(), 64);

        assert_eq!(
            import_backup_from_path_in(&dir_b, &backup_file, "wrong-pass", ImportMode::OnlyIfMissing)
                .unwrap_err(),
            BackupError::DecryptionFailed
        );
        assert!(identity_signer::local_identity_info_in(&dir_b).unwrap().is_none());

        let imported =
            import_backup_from_path_in(&dir_b, &backup_file, pass, ImportMode::OnlyIfMissing)
                .unwrap();
        assert_eq!(imported.fingerprint, exported.fingerprint);
        assert!(!imported.replaced);

        let info_a = identity_signer::local_identity_info_in(&dir_a).unwrap().unwrap();
        let info_b = identity_signer::local_identity_info_in(&dir_b).unwrap().unwrap();
        assert_eq!(info_a, info_b);

        let dir_c = tmp.path().join("device-c");
        let backup_c = tmp.path().join("device-c.noiseid");
        let exported_c =
            export_backup_to_path_in(&dir_c, &backup_c, pass, true, false).unwrap();
        assert_ne!(exported_c.fingerprint, exported.fingerprint);

        assert_eq!(
            import_backup_from_path_in(&dir_b, &backup_c, pass, ImportMode::OnlyIfMissing)
                .unwrap_err(),
            BackupError::IdentityAlreadyExists {
                existing_fingerprint: exported.fingerprint.clone(),
            }
        );
        assert_eq!(
            identity_signer::local_identity_info_in(&dir_b).unwrap().unwrap().fingerprint,
            exported.fingerprint
        );

        let replaced =
            import_backup_from_path_in(&dir_b, &backup_c, pass, ImportMode::ReplaceExisting)
                .unwrap();
        assert!(replaced.replaced);
        assert_eq!(replaced.fingerprint, exported_c.fingerprint);
        assert_eq!(
            identity_signer::local_identity_info_in(&dir_b).unwrap().unwrap().fingerprint,
            exported_c.fingerprint
        );
    }

    #[test]
    fn launcher_staged_restore_flow_handles_wrong_pass_consent_race_same_id_and_expiry() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("id-a");
        let dir_b = tmp.path().join("id-b");
        let dir_c = tmp.path().join("id-c");
        let pass = "staged-restore-passphrase-123";

        let key_a = identity_signer::ensure_local_key_for_backup_in(&dir_a).unwrap();
        let key_b = identity_signer::ensure_local_key_for_backup_in(&dir_b).unwrap();
        let key_c = identity_signer::ensure_local_key_for_backup_in(&dir_c).unwrap();
        let enc_a = encrypt_backup_with_params(key_a.pkcs8.as_slice(), pass, TEST_KDF).unwrap();
        let enc_b = encrypt_backup_with_params(key_b.pkcs8.as_slice(), pass, TEST_KDF).unwrap();

        let store = Mutex::new(PendingRestoreStore::default());
        let t0 = Instant::now();

        // 1. Fresh device restores key A cleanly.
        let target_dir = tmp.path().join("target");
        let tok_a = store.lock().unwrap().insert(1, enc_a.clone(), t0).unwrap();

        // Wrong doc_gen cannot use token.
        assert_eq!(
            restore_staged(&store, &target_dir, 999, &tok_a, pass, false, t0).unwrap()["status"],
            "expired"
        );

        // Wrong passphrase keeps token alive.
        assert_eq!(
            restore_staged(&store, &target_dir, 1, &tok_a, "wrong-password-xx", false, t0)
                .unwrap()["status"],
            "wrong-passphrase"
        );

        // Correct passphrase restores and consumes token.
        let res = restore_staged(&store, &target_dir, 1, &tok_a, pass, false, t0).unwrap();
        assert_eq!(res["status"], "restored");
        assert_eq!(res["fingerprint"], identity_signer::short_fingerprint(&key_a.fingerprint));
        assert_eq!(
            restore_staged(&store, &target_dir, 1, &tok_a, pass, false, t0).unwrap()["status"],
            "expired"
        );

        // 2. Restoring the SAME ID again resolves directly to `restored`.
        let tok_same = store.lock().unwrap().insert(1, enc_a, t0).unwrap();
        let res_same =
            restore_staged(&store, &target_dir, 1, &tok_same, pass, false, t0).unwrap();
        assert_eq!(res_same["status"], "restored");

        // 3. Jumping straight to `replace: true` WITHOUT first receiving `replace-required`
        // must NOT overwrite — it forces `replace-required` consent first.
        let tok_b = store.lock().unwrap().insert(1, enc_b, t0).unwrap();
        let skipped = restore_staged(&store, &target_dir, 1, &tok_b, pass, true, t0).unwrap();
        assert_eq!(skipped["status"], "replace-required");
        assert_eq!(skipped["current"], identity_signer::short_fingerprint(&key_a.fingerprint));
        assert_eq!(skipped["incoming"], identity_signer::short_fingerprint(&key_b.fingerprint));
        assert_eq!(
            identity_signer::local_identity_info_in(&target_dir).unwrap().unwrap().fingerprint,
            key_a.fingerprint
        );

        // 4. Race protection: if the on-disk key changed from A to C before the user
        // clicked Replace, `replace: true` refuses to clobber C and re-prompts for C -> B.
        identity_signer::import_local_key_in(&target_dir, key_c.pkcs8.as_slice(), ImportMode::ReplaceExisting).unwrap();
        let raced = restore_staged(&store, &target_dir, 1, &tok_b, pass, true, t0).unwrap();
        assert_eq!(raced["status"], "replace-required");
        assert_eq!(raced["current"], identity_signer::short_fingerprint(&key_c.fingerprint));
        assert_eq!(raced["incoming"], identity_signer::short_fingerprint(&key_b.fingerprint));
        assert_eq!(
            identity_signer::local_identity_info_in(&target_dir).unwrap().unwrap().fingerprint,
            key_c.fingerprint
        );

        // 5. Explicit `replace: true` after consent for the exact live (C -> B) pair succeeds
        // without a double prompt and consumes the token.
        let confirmed = restore_staged(&store, &target_dir, 1, &tok_b, pass, true, t0).unwrap();
        assert_eq!(confirmed["status"], "restored");
        assert_eq!(confirmed["fingerprint"], identity_signer::short_fingerprint(&key_b.fingerprint));
        assert_eq!(
            identity_signer::local_identity_info_in(&target_dir).unwrap().unwrap().fingerprint,
            key_b.fingerprint
        );
        assert_eq!(
            restore_staged(&store, &target_dir, 1, &tok_b, pass, true, t0).unwrap()["status"],
            "expired"
        );

        // 6. Token expires after PENDING_RESTORE_TTL and cancel/clear drops held bytes.
        let tok_exp = store
            .lock()
            .unwrap()
            .insert(1, encrypt_backup_with_params(key_a.pkcs8.as_slice(), pass, TEST_KDF).unwrap(), t0)
            .unwrap();
        assert_eq!(
            restore_staged(&store, &target_dir, 1, &tok_exp, pass, false, t0 + PENDING_RESTORE_TTL)
                .unwrap()["status"],
            "expired"
        );

        let tok_cancel = store
            .lock()
            .unwrap()
            .insert(2, encrypt_backup_with_params(key_a.pkcs8.as_slice(), pass, TEST_KDF).unwrap(), t0)
            .unwrap();
        store.lock().unwrap().clear(Some(2));
        assert_eq!(
            restore_staged(&store, &target_dir, 2, &tok_cancel, pass, false, t0).unwrap()["status"],
            "expired"
        );
    }

    #[test]
    fn secret_wrappers_redact_debug_and_kdf_runs_off_caller_thread() {
        let pkcs8 = synthetic_pkcs8();
        let pass = "secret-debug-redaction-pass";
        let secret_str = SecretString::new(pass.to_owned());
        assert_eq!(format!("{secret_str:?}"), "[REDACTED]");
        assert!(!format!("{secret_str:?}").contains(pass));

        let encrypted = std::thread::Builder::new()
            .name("test-id-backup-kdf".into())
            .spawn(move || encrypt_backup_with_params(&pkcs8, pass, TEST_KDF))
            .unwrap()
            .join()
            .unwrap()
            .unwrap();

        let restored = std::thread::Builder::new()
            .name("test-id-restore-kdf".into())
            .spawn(move || decrypt_backup(&encrypted, pass))
            .unwrap()
            .join()
            .unwrap()
            .unwrap();

        let dbg = format!("{restored:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains(pass));
    }

    fn damaged_copies_in(dir: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|n| n.starts_with("default.bin.damaged-"))
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn corrupt_default_bin_state_fail_closed_and_confirmed_recovery_preserves_bytes_and_clears_bindings() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("source");
        let target_dir = tmp.path().join("target");
        let backup_file = tmp.path().join("valid.noiseid");
        let pass = "corrupt-recovery-passphrase-42";

        let src_key = identity_signer::ensure_local_key_for_backup_in(&src_dir).unwrap();
        let enc_src = encrypt_backup_with_params(src_key.pkcs8.as_slice(), pass, TEST_KDF).unwrap();
        write_backup_file_atomic(&backup_file, &enc_src, false).unwrap();

        // Seed target with a valid key + stale binding/route state, then corrupt default.bin.
        let _old_key = identity_signer::ensure_local_key_for_backup_in(&target_dir).unwrap();
        let origins_dir = target_dir.join("origins");
        fs::create_dir_all(&origins_dir).unwrap();
        let stale_origin = origins_dir.join("stale-origin.bin");
        let stale_routes = target_dir.join("route_epochs.bin");
        fs::write(&stale_origin, b"stale-origin-binding").unwrap();
        fs::write(&stale_routes, b"stale-route-epochs").unwrap();

        let damaged_bytes_1 = b"corrupted-dpapi-envelope-bytes-v1".to_vec();
        let key_path = target_dir.join("default.bin");
        fs::write(&key_path, &damaged_bytes_1).unwrap();

        // 1. Launcher state reports damaged (NOT absent!).
        let state = launcher_noise_id_state_in(&target_dir);
        assert_eq!(state["present"], true);
        assert_eq!(state["damaged"], true);
        assert!(state.get("fingerprint").is_none());

        // 2. OnlyIfMissing fails closed on both direct signer import and path import;
        //    damaged bytes, preserved copies, and bindings stay untouched.
        assert!(matches!(
            identity_signer::import_local_key_in(
                &target_dir,
                src_key.pkcs8.as_slice(),
                ImportMode::OnlyIfMissing,
            ),
            Err(IdentityError::Storage(_))
        ));
        assert!(matches!(
            import_backup_from_path_in(&target_dir, &backup_file, pass, ImportMode::OnlyIfMissing),
            Err(BackupError::Storage(_))
        ));
        assert_eq!(fs::read(&key_path).unwrap(), damaged_bytes_1);
        assert!(damaged_copies_in(&target_dir).is_empty());
        assert!(stale_origin.exists());
        assert!(stale_routes.exists());

        // 3. Invalid incoming key or wrong passphrase in ReplaceExisting never touches damaged default.bin.
        assert!(matches!(
            identity_signer::import_local_key_in(
                &target_dir,
                b"not-a-valid-pkcs8",
                ImportMode::ReplaceExisting,
            ),
            Err(IdentityError::InvalidKey(_))
        ));
        assert_eq!(
            import_backup_from_path_in(
                &target_dir,
                &backup_file,
                "wrong-passphrase-xxx",
                ImportMode::ReplaceExisting,
            )
            .unwrap_err(),
            BackupError::DecryptionFailed
        );
        assert_eq!(fs::read(&key_path).unwrap(), damaged_bytes_1);
        assert!(damaged_copies_in(&target_dir).is_empty());
        assert!(stale_origin.exists());
        assert!(stale_routes.exists());

        // 4. Staged launcher restore over corrupt default.bin:
        //    - wrong passphrase keeps corrupt file untouched
        //    - jumping straight to replace: true still requires explicit replace-required first
        //    - explicit confirmation preserves damaged bytes via nonclobbering copy, installs
        //      restored key atomically, clears stale bindings + route epochs, and consumes token.
        let store = Mutex::new(PendingRestoreStore::default());
        let t0 = Instant::now();
        let tok = store.lock().unwrap().insert(7, enc_src.clone(), t0).unwrap();

        assert_eq!(
            restore_staged(&store, &target_dir, 7, &tok, "wrong-pass", false, t0).unwrap()["status"],
            "wrong-passphrase"
        );
        assert_eq!(fs::read(&key_path).unwrap(), damaged_bytes_1);
        assert!(damaged_copies_in(&target_dir).is_empty());

        let unconfirmed = restore_staged(&store, &target_dir, 7, &tok, pass, true, t0).unwrap();
        assert_eq!(unconfirmed["status"], "replace-required");
        assert_eq!(unconfirmed["current"], DAMAGED_CURRENT_LABEL);
        assert_eq!(unconfirmed["currentDamaged"], true);
        assert_eq!(
            unconfirmed["incoming"],
            identity_signer::short_fingerprint(&src_key.fingerprint)
        );
        assert_eq!(fs::read(&key_path).unwrap(), damaged_bytes_1);
        assert!(damaged_copies_in(&target_dir).is_empty());
        assert!(stale_origin.exists());
        assert!(stale_routes.exists());

        let confirmed = restore_staged(&store, &target_dir, 7, &tok, pass, true, t0).unwrap();
        assert_eq!(confirmed["status"], "restored");
        assert_eq!(confirmed["preservedDamaged"], true);
        assert_eq!(
            confirmed["fingerprint"],
            identity_signer::short_fingerprint(&src_key.fingerprint)
        );
        assert_eq!(
            identity_signer::local_identity_info_in(&target_dir).unwrap().unwrap().fingerprint,
            src_key.fingerprint
        );
        let copies1 = damaged_copies_in(&target_dir);
        assert_eq!(copies1.len(), 1);
        assert_eq!(fs::read(&copies1[0]).unwrap(), damaged_bytes_1);
        assert!(!stale_origin.exists(), "stale per-origin bindings must be cleared");
        // Route history names the key pair it belongs to: a restore keeps it
        // so a revision used before the damage can never be signed again.
        assert!(
            stale_routes.exists(),
            "route history must survive a key restore"
        );
        assert_eq!(
            restore_staged(&store, &target_dir, 7, &tok, pass, true, t0).unwrap()["status"],
            "expired"
        );

        // 5. Preserving a second damaged file within the same second must NOT clobber the first copy.
        let damaged_bytes_2 = b"corrupted-dpapi-envelope-bytes-v2".to_vec();
        fs::write(&key_path, &damaged_bytes_2).unwrap();
        let imported2 = import_backup_from_path_in(
            &target_dir,
            &backup_file,
            pass,
            ImportMode::ReplaceExisting,
        )
        .unwrap();
        assert!(imported2.replaced);
        assert_eq!(imported2.fingerprint, src_key.fingerprint);
        let copies2 = damaged_copies_in(&target_dir);
        assert_eq!(copies2.len(), 2, "nonclobbering copy must keep both damaged files");
        let preserved_contents: Vec<Vec<u8>> = copies2.iter().map(|p| fs::read(p).unwrap()).collect();
        assert!(preserved_contents.contains(&damaged_bytes_1));
        assert!(preserved_contents.contains(&damaged_bytes_2));
    }

    #[test]
    fn unrelated_io_error_on_default_bin_is_never_overridden_or_treated_as_damaged() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("source");
        let target_dir = tmp.path().join("target");
        let backup_file = tmp.path().join("valid.noiseid");
        let pass = "unrelated-io-error-passphrase";

        let src_key = identity_signer::ensure_local_key_for_backup_in(&src_dir).unwrap();
        let enc_src = encrypt_backup_with_params(src_key.pkcs8.as_slice(), pass, TEST_KDF).unwrap();
        write_backup_file_atomic(&backup_file, &enc_src, false).unwrap();

        // Put a directory at `default.bin` to trigger an unrelated I/O / non-regular-file error.
        let key_dir = target_dir.join("default.bin");
        fs::create_dir_all(&key_dir).unwrap();
        let sentinel = key_dir.join("keep.txt");
        fs::write(&sentinel, b"must-not-touch").unwrap();
        let origins_dir = target_dir.join("origins");
        fs::create_dir_all(&origins_dir).unwrap();
        let stale_origin = origins_dir.join("origin.bin");
        fs::write(&stale_origin, b"keep-binding").unwrap();

        // Launcher state reports unreadable (neither absent nor damaged).
        let state = launcher_noise_id_state_in(&target_dir);
        assert_eq!(state["present"], true);
        assert_eq!(state["unreadable"], true);
        assert!(state.get("damaged").is_none());

        // Direct import and path import both fail with Storage error in both modes.
        assert!(matches!(
            identity_signer::import_local_key_in(
                &target_dir,
                src_key.pkcs8.as_slice(),
                ImportMode::OnlyIfMissing,
            ),
            Err(IdentityError::Storage(_))
        ));
        assert!(matches!(
            identity_signer::import_local_key_in(
                &target_dir,
                src_key.pkcs8.as_slice(),
                ImportMode::ReplaceExisting,
            ),
            Err(IdentityError::Storage(_))
        ));
        assert!(matches!(
            import_backup_from_path_in(&target_dir, &backup_file, pass, ImportMode::ReplaceExisting),
            Err(BackupError::Storage(_))
        ));

        // Staged restore also returns Err (never replace-required or restored).
        let store = Mutex::new(PendingRestoreStore::default());
        let t0 = Instant::now();
        let tok = store.lock().unwrap().insert(3, enc_src, t0).unwrap();
        assert!(restore_staged(&store, &target_dir, 3, &tok, pass, false, t0).is_err());
        assert!(restore_staged(&store, &target_dir, 3, &tok, pass, true, t0).is_err());

        // Directory, sentinel, and bindings remain completely untouched; no damaged copies created.
        assert!(key_dir.is_dir());
        assert_eq!(fs::read(&sentinel).unwrap(), b"must-not-touch");
        assert!(stale_origin.exists());
        assert!(damaged_copies_in(&target_dir).is_empty());
    }

    #[test]
    fn async_decrypt_rechecks_token_doc_gen_expiry_and_replace_target_under_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("id-a");
        let dir_b = tmp.path().join("id-b");
        let dir_c = tmp.path().join("id-c");
        let pass = "async-recheck-passphrase-123";

        let key_a = identity_signer::ensure_local_key_for_backup_in(&dir_a).unwrap();
        let key_b = identity_signer::ensure_local_key_for_backup_in(&dir_b).unwrap();
        let key_c = identity_signer::ensure_local_key_for_backup_in(&dir_c).unwrap();
        let enc_a = encrypt_backup_with_params(key_a.pkcs8.as_slice(), pass, TEST_KDF).unwrap();
        let enc_b = encrypt_backup_with_params(key_b.pkcs8.as_slice(), pass, TEST_KDF).unwrap();

        let store = Mutex::new(PendingRestoreStore::default());
        let t0 = Instant::now();

        // 1. Token canceled during async decrypt MUST NOT commit to empty target dir.
        let target_cancel = tmp.path().join("target-cancel");
        let tok_cancel = store.lock().unwrap().insert(10, enc_a.clone(), t0).unwrap();
        let res_cancel = restore_staged_with(
            &store,
            &target_cancel,
            10,
            &tok_cancel,
            pass,
            false,
            || t0,
            || {
                store.lock().unwrap().remove(10, &tok_cancel);
            },
        )
        .unwrap();
        assert_eq!(res_cancel["status"], "expired");
        assert!(identity_signer::local_identity_info_in(&target_cancel).unwrap().is_none());

        // 2. Navigation / clear_pending_restores(Some(doc_gen)) during async decrypt
        //    on a confirmed damaged replacement MUST NOT commit or create damaged copy.
        let target_nav = tmp.path().join("target-nav");
        fs::create_dir_all(&target_nav).unwrap();
        let damaged = b"damaged-bytes-during-nav-cancel".to_vec();
        fs::write(target_nav.join("default.bin"), &damaged).unwrap();
        let tok_nav = store.lock().unwrap().insert(11, enc_a.clone(), t0).unwrap();
        let offered = restore_staged(&store, &target_nav, 11, &tok_nav, pass, false, t0).unwrap();
        assert_eq!(offered["status"], "replace-required");
        assert_eq!(offered["currentDamaged"], true);
        let res_nav = restore_staged_with(
            &store,
            &target_nav,
            11,
            &tok_nav,
            pass,
            true,
            || t0,
            || {
                store.lock().unwrap().clear(Some(11));
            },
        )
        .unwrap();
        assert_eq!(res_nav["status"], "expired");
        assert_eq!(fs::read(target_nav.join("default.bin")).unwrap(), damaged);
        assert!(damaged_copies_in(&target_nav).is_empty());

        // 3. Token expiring during async decrypt MUST NOT commit.
        let target_exp = tmp.path().join("target-exp");
        let tok_exp = store.lock().unwrap().insert(12, enc_a, t0).unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let res_exp = restore_staged_with(
            &store,
            &target_exp,
            12,
            &tok_exp,
            pass,
            false,
            || {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    t0 + PENDING_RESTORE_TTL - Duration::from_secs(1)
                } else {
                    t0 + PENDING_RESTORE_TTL
                }
            },
            || {},
        )
        .unwrap();
        assert_eq!(res_exp["status"], "expired");
        assert!(identity_signer::local_identity_info_in(&target_exp).unwrap().is_none());

        // 4. Offered replace target cleared/changed during async decrypt MUST NOT commit.
        let target_mut = tmp.path().join("target-mut");
        identity_signer::import_local_key_in(
            &target_mut,
            key_a.pkcs8.as_slice(),
            ImportMode::OnlyIfMissing,
        )
        .unwrap();
        let tok_mut = store.lock().unwrap().insert(13, enc_b.clone(), t0).unwrap();
        let offer_ab = restore_staged(&store, &target_mut, 13, &tok_mut, pass, false, t0).unwrap();
        assert_eq!(offer_ab["status"], "replace-required");
        // Simulate a wrong-passphrase attempt (or target change) clearing replace_offered_for
        // while the confirmed replace: true decrypt was in flight.
        let res_mut = restore_staged_with(
            &store,
            &target_mut,
            13,
            &tok_mut,
            pass,
            true,
            || t0,
            || {
                store.lock().unwrap().note_wrong_passphrase(13, &tok_mut, t0);
            },
        )
        .unwrap();
        assert_eq!(res_mut["status"], "replace-required");
        assert_eq!(
            identity_signer::local_identity_info_in(&target_mut).unwrap().unwrap().fingerprint,
            key_a.fingerprint
        );

        // 5. Damaged target replaced by a valid key C during async decrypt MUST NOT clobber C.
        let target_race = tmp.path().join("target-race");
        fs::create_dir_all(&target_race).unwrap();
        fs::write(target_race.join("default.bin"), b"damaged-before-race").unwrap();
        let tok_race = store.lock().unwrap().insert(14, enc_b, t0).unwrap();
        let offer_dmg = restore_staged(&store, &target_race, 14, &tok_race, pass, false, t0).unwrap();
        assert_eq!(offer_dmg["status"], "replace-required");
        assert_eq!(offer_dmg["currentDamaged"], true);
        let res_race = restore_staged_with(
            &store,
            &target_race,
            14,
            &tok_race,
            pass,
            true,
            || t0,
            || {
                identity_signer::import_local_key_in(
                    &target_race,
                    key_c.pkcs8.as_slice(),
                    ImportMode::ReplaceExisting,
                )
                .unwrap();
            },
        )
        .unwrap();
        assert_eq!(res_race["status"], "replace-required");
        assert_eq!(res_race["current"], identity_signer::short_fingerprint(&key_c.fingerprint));
        assert!(res_race.get("currentDamaged").is_none());
        assert_eq!(
            identity_signer::local_identity_info_in(&target_race).unwrap().unwrap().fingerprint,
            key_c.fingerprint
        );
    }
}
