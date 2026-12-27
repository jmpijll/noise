//! The Windows and Mac launchers use one authenticated Noise ID file format.
//! This module never opens a file or accesses a platform key store.

use std::{
    fmt,
    sync::atomic::{Ordering, compiler_fence},
};

use argon2::{Algorithm, Argon2, Params, Version};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use subtle::ConstantTimeEq;

use crate::cross_dm::{encode_b64, identity_fingerprint, identity_fingerprint_hex};

#[cfg(windows)]
use crate::desktop::identity_signer::SecretBytes;
#[cfg(not(windows))]
type SecretBytes = ZeroizingVec;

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

/// Best-effort volatile zeroing so the compiler cannot elide wiping secrets.
fn wipe_bytes(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable reference to a live byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Fixed-size zeroize-on-drop secret array.
pub(super) struct SecretArray<const N: usize>([u8; N]);

impl<const N: usize> SecretArray<N> {
    pub(super) fn zeroed() -> Self {
        Self([0u8; N])
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub(super) fn as_mut_slice(&mut self) -> &mut [u8] {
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
pub(super) struct ZeroizingVec(Vec<u8>);

impl ZeroizingVec {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub(super) fn as_slice(&self) -> &[u8] {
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
pub(super) struct SecretString(String);

impl SecretString {
    pub(super) fn new(s: String) -> Self {
        Self(s)
    }

    pub(super) fn as_str(&self) -> &str {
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
            Self::Io(_) => "Couldn’t access the selected backup file.".to_owned(),
            Self::Dialog(_) => "Couldn’t open the Windows file chooser.".to_owned(),
            Self::Storage(msg) if !msg.is_empty() => msg.clone(),
            Self::Storage(_) => "Couldn’t access the local Noise ID.".to_owned(),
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
pub(super) fn validate_pkcs8_and_derive(pkcs8: &[u8]) -> Result<([u8; 32], [u8; 32]), BackupError> {
    if !(MIN_PKCS8_LEN..=MAX_PKCS8_LEN).contains(&pkcs8.len()) {
        return Err(BackupError::InvalidKeyMaterial("pkcs8_len"));
    }
    let pair =
        Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| BackupError::InvalidKeyMaterial("pkcs8"))?;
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

/// Minimum valid bounded KDF params for fast synthetic tests (still inside
/// production bounds `>= 19 MiB, t >= 2`, while default-params roundtrip is
/// also explicitly tested).
#[cfg(test)]
pub(super) const TEST_KDF: KdfParams = KdfParams {
    m_cost_kib: MIN_M_COST_KIB,
    t_cost: MIN_T_COST,
    p_cost: 1,
};

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ED25519, UnparsedPublicKey};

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
        assert_eq!(
            u16::from_be_bytes([encrypted[8], encrypted[9]]),
            FORMAT_VERSION
        );

        // Neither passphrase, PKCS#8 key bytes, public key, nor fingerprint may appear in cleartext.
        assert!(
            !encrypted
                .windows(pkcs8.len())
                .any(|w| w == pkcs8.as_slice())
        );
        assert!(!encrypted.windows(32).any(|w| w == orig_pub));
        assert!(!encrypted.windows(32).any(|w| w == orig_fp));
        assert!(
            !encrypted
                .windows(orig_fp_hex.len())
                .any(|w| w == orig_fp_hex.as_bytes())
        );
        assert!(
            !encrypted
                .windows(passphrase.len())
                .any(|w| w == passphrase.as_bytes())
        );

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

        assert_eq!(
            decrypt_backup(&[], pass).unwrap_err(),
            BackupError::InvalidFormat("truncated")
        );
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
        assert_eq!(
            decrypt_backup(&oversized, pass).unwrap_err(),
            BackupError::FileTooLarge
        );

        let mut bad_magic = encrypted.clone();
        bad_magic[0] = b'X';
        assert_eq!(
            decrypt_backup(&bad_magic, pass).unwrap_err(),
            BackupError::InvalidFormat("magic")
        );

        let mut bad_ver = encrypted.clone();
        bad_ver[8..10].copy_from_slice(&2u16.to_be_bytes());
        assert_eq!(
            decrypt_backup(&bad_ver, pass).unwrap_err(),
            BackupError::UnsupportedVersion(2)
        );

        let mut bad_kdf = encrypted.clone();
        bad_kdf[10] = 99;
        assert_eq!(
            decrypt_backup(&bad_kdf, pass).unwrap_err(),
            BackupError::UnsupportedAlgorithm
        );

        let mut bad_aead = encrypted.clone();
        bad_aead[11] = 99;
        assert_eq!(
            decrypt_backup(&bad_aead, pass).unwrap_err(),
            BackupError::UnsupportedAlgorithm
        );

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
}
