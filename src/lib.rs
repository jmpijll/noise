pub mod accounts;
pub mod av1;
mod bandwidth;
pub mod client;
pub mod control;
pub mod cross_dm;
#[cfg(all(windows, feature = "windows-desktop"))]
pub mod desktop;
pub mod frame;
pub mod health;
pub mod history;
pub mod identity;
pub mod invite;
pub mod klipy;
pub mod mentions;
#[cfg(all(windows, feature = "windows-audio"))]
pub mod native_audio;
#[cfg(all(windows, feature = "native-nvidia"))]
pub mod native_video;
pub mod offline;
pub mod product;
pub mod relay;
pub mod rendition;
pub mod rtc;
pub mod search;
pub mod share_bridge;
pub mod transport;
pub mod web;
#[cfg(all(windows, feature = "windows-capture"))]
pub mod window_capture;
#[cfg(windows)]
mod windows_timer;

/// Formats `bytes` as lowercase hexadecimal without per-byte allocations.
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn hex_lower_formats_empty_single_byte_and_sha256() {
        assert_eq!(super::hex_lower(b""), "");
        assert_eq!(super::hex_lower(&[0x00]), "00");
        assert_eq!(super::hex_lower(&[0x0f]), "0f");
        assert_eq!(super::hex_lower(&[0xa5]), "a5");
        assert_eq!(super::hex_lower(&[0xff]), "ff");
        let digest = ring::digest::digest(&ring::digest::SHA256, b"noise");
        assert_eq!(
            super::hex_lower(digest.as_ref()),
            "efe2a5c09e6d49d7eb735c9875f77404be5b887bb3f56378038968d4e3ff8198"
        );
    }
}
