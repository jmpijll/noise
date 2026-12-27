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
//!
//! The kept `pin` is what the page said; the app never treats it as proof of
//! the host's identity. The Noise ID signer (`identity_signer`) compares it
//! with the pin the person confirmed in a native dialog when linking, and
//! with the pin owner log across origins; a page that saves another pin does
//! not move that link ([`pin_changed`]).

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

pub(super) fn seal(origin: &str, plain: &[u8]) -> Option<Vec<u8>> {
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

pub(super) fn open(origin: &str, sealed: &[u8]) -> Option<Vec<u8>> {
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

/// Writes and removals of the kept sessions, one at a time: a discard
/// compares and removes without a save landing in between.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn writes() -> std::sync::MutexGuard<'static, ()> {
    WRITES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep `session` (the page's JSON) for `origin`.
pub fn save(origin: &str, session: &str) -> bool {
    let _write = writes();
    save_in(&dir(), origin, session)
}

/// The session kept for `origin`, if any and if it still opens.
pub fn load(origin: &str) -> Option<String> {
    load_in(&dir(), origin)
}

/// Forget `origin`'s session.
pub fn clear(origin: &str) {
    let _write = writes();
    clear_in(&dir(), origin);
}

/// Forget `origin`'s session only if it is still the one with `token`: the
/// page's account deadline passed for that sign-in. A newer sign-in saved
/// meanwhile stays, and nothing else (a Noise ID link) is touched. Whether
/// it was removed.
pub fn discard_expired(origin: &str, token: &str) -> bool {
    let _write = writes();
    discard_expired_in(&dir(), origin, token)
}

fn discard_expired_in(dir: &Path, origin: &str, token: &str) -> bool {
    if token.is_empty() || token.len() > MAX_LEN {
        return false;
    }
    let same = load_in(dir, origin)
        .and_then(|kept| serde_json::from_str::<serde_json::Value>(&kept).ok())
        .is_some_and(|kept| kept.get("token").and_then(serde_json::Value::as_str) == Some(token));
    same && std::fs::remove_file(file(dir, origin)).is_ok()
}

/// Whether `session` (the page's JSON) names a server pin other than
/// `before`, the valid pin the origin's kept session had. A first session
/// (`before` is `None`) is not a change; an unreadable pin after a valid one is.
pub fn pin_changed(before: Option<&crate::identity::Fingerprint>, session: &str) -> bool {
    let Some(before) = before else { return false };
    let after = serde_json::from_str::<serde_json::Value>(session)
        .ok()
        .and_then(|v| v.get("pin").and_then(serde_json::Value::as_str).map(str::to_owned))
        .and_then(|pin| crate::invite::parse_pin(&pin).ok());
    after.as_ref() != Some(before)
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

    #[test]
    fn only_the_expired_session_is_discarded() {
        let dir =
            std::env::temp_dir().join(format!("noise-session-discard-{}", std::process::id()));
        let (a, b) = ("https://a.example", "https://b.example");
        let old = r#"{"token":"old-token","pin":"abc"}"#;
        assert!(save_in(&dir, a, old));
        assert!(save_in(&dir, b, old));
        assert!(
            !discard_expired_in(&dir, a, ""),
            "no token, nothing removed"
        );
        assert!(!discard_expired_in(&dir, a, "other-token"));
        assert!(
            !discard_expired_in(&dir, a, "old"),
            "the whole token, not a prefix"
        );
        assert_eq!(load_in(&dir, a).as_deref(), Some(old));
        // A newer sign-in saved before the discard arrives stays.
        let new = r#"{"token":"new-token","pin":"abc"}"#;
        assert!(save_in(&dir, a, new));
        assert!(!discard_expired_in(&dir, a, "old-token"));
        assert_eq!(load_in(&dir, a).as_deref(), Some(new));
        assert!(discard_expired_in(&dir, a, "new-token"));
        assert_eq!(load_in(&dir, a), None);
        assert!(!discard_expired_in(&dir, a, "new-token"), "already gone");
        // Per origin: B's identical session is untouched by A's discard.
        assert_eq!(load_in(&dir, b).as_deref(), Some(old));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_session_that_names_another_pin_is_a_change() {
        let old = [0xAA; 32];
        let same = format!(r#"{{"token":"t","pin":"{}"}}"#, "aa".repeat(32));
        let other = format!(r#"{{"token":"t","pin":"{}"}}"#, "bb".repeat(32));
        assert!(!pin_changed(None, &other), "first sign-in is not a change");
        assert!(!pin_changed(Some(&old), &same));
        let same_upper = format!(r#"{{"token":"t","pin":"{}"}}"#, "AA".repeat(32));
        assert!(!pin_changed(Some(&old), &same_upper), "the same pin in another case");
        assert!(pin_changed(Some(&old), &other));
        assert!(pin_changed(Some(&old), r#"{"token":"t","pin":"not-a-pin"}"#));
        assert!(pin_changed(Some(&old), "not json"));
    }
}
