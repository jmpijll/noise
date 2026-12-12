//! The page's sign-in, kept across restarts in the Windows app (rc.3 F-11).
//!
//! A browser tab keeps its session in `sessionStorage`, which ends with the
//! tab; the app would sign out at every start. The page hands its session
//! (`{ token, pin }`) to the app, which keeps it per server origin, sealed
//! with DPAPI for the signed-in Windows user (the origin is the extra
//! entropy, so one server's file never opens as another's), in
//! `%LOCALAPPDATA%\Noise\sessions`. Only that origin's own page (each open
//! server has one, rc.8 P8-M) gets it back. Sign-out (or a session the
//! host refused) deletes the file. Nothing is kept in plain text.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

/// A session object is small; anything larger is not one.
pub const MAX_LEN: usize = 4096;

fn dir() -> PathBuf {
    super::config::app_data_dir().join("sessions")
}

/// The file for an origin: a stable hash of it (FNV-1a), never the name.
fn file(dir: &Path, origin: &str) -> PathBuf {
    let hash = origin.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    dir.join(format!("{hash:016x}.bin"))
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() }
}

fn seal(origin: &str, plain: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let entropy = blob(origin.as_bytes());
    // SAFETY: input blobs borrow live slices; the output is LocalAlloc'd by
    // DPAPI, copied, then freed.
    unsafe {
        CryptProtectData(&blob(plain), None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        let sealed = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Some(sealed)
    }
}

fn open(origin: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let entropy = blob(origin.as_bytes());
    // SAFETY: as in `seal`.
    unsafe {
        CryptUnprotectData(&blob(sealed), None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        let plain = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Some(plain)
    }
}

fn save_in(dir: &Path, origin: &str, session: &str) -> bool {
    if session.len() > MAX_LEN || std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let Some(sealed) = seal(origin, session.as_bytes()) else { return false };
    let path = file(dir, origin);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, sealed).is_ok() && std::fs::rename(&tmp, &path).is_ok()
}

fn load_in(dir: &Path, origin: &str) -> Option<String> {
    let sealed = std::fs::read(file(dir, origin)).ok()?;
    String::from_utf8(open(origin, &sealed)?).ok()
}

fn clear_in(dir: &Path, origin: &str) {
    let _ = std::fs::remove_file(file(dir, origin));
}

/// Keep `session` (the page's JSON) for `origin`.
pub fn save(origin: &str, session: &str) -> bool {
    save_in(&dir(), origin, session)
}

/// The session kept for `origin`, if any and if it still opens.
pub fn load(origin: &str) -> Option<String> {
    load_in(&dir(), origin)
}

/// Forget `origin`'s session.
pub fn clear(origin: &str) {
    clear_in(&dir(), origin);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_sealed_per_server() {
        let dir = std::env::temp_dir().join(format!("noise-session-test-{}", std::process::id()));
        let a = "https://a.example";
        let session = r#"{"token":"secret-token-value","pin":"abc"}"#;
        assert!(save_in(&dir, a, session));
        let on_disk = std::fs::read(file(&dir, a)).unwrap();
        assert!(!on_disk.windows(12).any(|w| w == b"secret-token"), "never in plain text");
        assert_eq!(load_in(&dir, a).as_deref(), Some(session));
        // Another server's page never gets it, even from the same bytes.
        assert_eq!(load_in(&dir, "https://b.example"), None);
        std::fs::copy(file(&dir, a), file(&dir, "https://b.example")).unwrap();
        assert_eq!(load_in(&dir, "https://b.example"), None, "bound to its origin");
        clear_in(&dir, a);
        assert_eq!(load_in(&dir, a), None);
        assert!(!save_in(&dir, a, &"x".repeat(MAX_LEN + 1)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
