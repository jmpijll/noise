//! Single-use local pipe. No publisher, network, file paths or text diagnostics.
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::AsFd,
    process::ExitCode,
};

use ring::signature::Ed25519KeyPair;

// Compile the Windows format and its original tests, without the Windows UI.
#[path = "../../desktop/identity_backup/codec.rs"]
#[allow(dead_code)]
mod codec;
use codec::{BackupError, MAX_BACKUP_FILE_BYTES, MAX_PASSPHRASE_BYTES, SecretArray};

const CHECK: u8 = 0;
const EXPORT: u8 = 1;
const IMPORT: u8 = 2;

pub(super) fn run() -> ExitCode {
    // Use unbuffered descriptors so stdin/stdout don't retain secret copies.
    let pipe = || -> io::Result<()> {
        let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        exchange(input, output)
    };
    if pipe().is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// One request: operation, u16be UTF-8 length, passphrase, payload, EOF.
// One reply: status, u16be payload length, payload, EOF. No partial success.
fn exchange(mut input: impl Read, mut output: impl Write) -> io::Result<()> {
    let mut bytes =
        SecretArray::<{ 3 + MAX_PASSPHRASE_BYTES + MAX_BACKUP_FILE_BYTES + 1 }>::zeroed();
    let mut n = 0;
    while n < bytes.as_slice().len() {
        let read = input.read(&mut bytes.as_mut_slice()[n..])?;
        if read == 0 {
            break;
        }
        n += read;
    }
    let frame = &bytes.as_slice()[..n];
    let invalid = || BackupError::InvalidFormat("request");
    let handle = || {
        let [op, high, low, rest @ ..] = frame else {
            return Err(invalid());
        };
        let size = u16::from_be_bytes([*high, *low]) as usize;
        if size > MAX_PASSPHRASE_BYTES || size > rest.len() {
            return Err(invalid());
        }
        let (pass, body) = rest.split_at(size);
        let pass = std::str::from_utf8(pass).map_err(|_| invalid())?;
        if body.len() > MAX_BACKUP_FILE_BYTES {
            return Err(invalid());
        }

        match *op {
            CHECK if pass.is_empty() => {
                codec::validate_backup_header(body)?;
                Ok(codec::ZeroizingVec::new(Vec::new()))
            }
            EXPORT if body.len() == 64 => {
                // RFC 8410 PKCS#8 v2. ring verifies the supplied public key
                // against the CryptoKit seed before the codec encrypts it.
                let mut der = SecretArray::<83>::zeroed();
                let dst = der.as_mut_slice();
                dst[..16].copy_from_slice(
                    b"\x30\x51\x02\x01\x01\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20",
                );
                dst[16..48].copy_from_slice(&body[..32]);
                dst[48..51].copy_from_slice(b"\x81\x21\x00");
                dst[51..].copy_from_slice(&body[32..]);
                codec::encrypt_backup(dst, pass).map(codec::ZeroizingVec::new)
            }
            IMPORT => {
                let restored = codec::decrypt_backup(body, pass)?;
                let seed = restored.pkcs8_bytes().get(16..48).ok_or_else(invalid)?;
                let public = restored.public_key();
                Ed25519KeyPair::from_seed_and_public_key(seed, public).map_err(|_| invalid())?;
                Ok(codec::ZeroizingVec::new([seed, public].concat()))
            }
            _ => Err(invalid()),
        }
    };
    match handle() {
        Ok(reply) => {
            output.write_all(&[0])?;
            output.write_all(&(reply.as_slice().len() as u16).to_be_bytes())?;
            output.write_all(reply.as_slice())
        }
        Err(err) => {
            let code = match err {
                BackupError::DecryptionFailed => 1,
                BackupError::InvalidPassphrase(_) => 3,
                BackupError::Io(_) => 4,
                _ => 2,
            };
            output.write_all(&[code, 0, 0])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;

    const PASS: &str = "synthetic example 🗝️ words";

    fn invoke(op: u8, pass: &str, body: &[u8], status: u8) -> Vec<u8> {
        let request = [
            &[op][..],
            &(pass.len() as u16).to_be_bytes(),
            pass.as_bytes(),
            body,
        ]
        .concat();
        let mut reply = Vec::new();
        exchange(request.as_slice(), &mut reply).unwrap();
        assert_eq!(reply[0], status);
        assert_eq!(
            reply.len(),
            3 + u16::from_be_bytes([reply[1], reply[2]]) as usize
        );
        if status != 0 {
            assert_eq!(reply.len(), 3);
        }
        reply.split_off(3)
    }

    #[test]
    fn windows_to_mac_and_back_preserves_the_original_pkcs8() {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let windows = codec::encrypt_backup(der.as_ref(), PASS).unwrap();
        assert!(invoke(CHECK, "", &windows, 0).is_empty());
        let keys = invoke(IMPORT, PASS, &windows, 0);
        assert_eq!(keys.len(), 64);
        let mac = invoke(EXPORT, PASS, &keys, 0);
        let restored = codec::decrypt_backup(&mac, PASS).unwrap();
        assert!(restored.pkcs8_bytes() == der.as_ref());
        assert_ne!(mac, windows);
    }

    #[test]
    fn damaged_files_wrong_passphrases_and_huge_costs_never_return_key_bytes() {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let mut file =
            codec::encrypt_backup_with_params(der.as_ref(), PASS, codec::TEST_KDF).unwrap();
        invoke(IMPORT, "wrong", &file, 1);
        *file.last_mut().unwrap() ^= 1;
        invoke(IMPORT, PASS, &file, 1);
        for offset in [12, 16, 20, 52] {
            let mut bad = file.clone();
            bad[offset..offset + 4].fill(0xff);
            invoke(CHECK, "", &bad, 2);
            invoke(IMPORT, PASS, &bad, 2);
        }
    }

    #[test]
    fn reject_malformed_requests_and_mismatched_public_key() {
        for frame in [&[][..], &[1, 0], &[2, 0, 1], &[1, 0, 1, 255], &[4, 0, 0]] {
            let mut reply = Vec::new();
            exchange(frame, &mut reply).unwrap();
            assert!(reply == [2, 0, 0]);
        }
        invoke(CHECK, "", &vec![0; MAX_BACKUP_FILE_BYTES + 1], 2);
        invoke(EXPORT, PASS, &[0; 63], 2);
        invoke(EXPORT, PASS, &[0; 64], 2);
        invoke(EXPORT, "short", &[0; 64], 3);
        invoke(IMPORT, &"X".repeat(MAX_PASSPHRASE_BYTES + 1), &[], 2);
    }
}
