//! RFC 8292 signing identity and RFC 8291 single-record Web Push.
use super::*;
use ring::{
    aead, agreement, hkdf,
    rand::{SecureRandom, SystemRandom},
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use std::fs;

pub(super) struct Identity {
    key: EcdsaKeyPair,
    subject: String,
    pub public: String,
}

impl Identity {
    pub fn load(directory: &Path, origin: &str) -> Result<Self> {
        let path = directory.join("vapid.der");
        // Host lock held. Publish a complete key only, and never replace a
        // damaged or unreadable one silently. Backups keep this alongside private.der.
        if !path.try_exists()? {
            use std::io::Write;
            let der = EcdsaKeyPair::generate_pkcs8(
                &ECDSA_P256_SHA256_FIXED_SIGNING,
                &SystemRandom::new(),
            )
            .map_err(|_| anyhow!("push key generation"))?;
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.as_file()
                    .set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(der.as_ref())?;
            file.as_file().sync_all()?;
            file.persist_noclobber(&path)?;
        }
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.len() <= 1024,
            "invalid push identity"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o777 != 0o600 {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            }
        }
        let key = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            &fs::read(path)?,
            &SystemRandom::new(),
        )
        .map_err(|_| anyhow!("invalid push identity"))?;
        Ok(Self {
            public: URL_SAFE_NO_PAD.encode(key.public_key().as_ref()),
            subject: origin.to_owned(),
            key,
        })
    }

    pub fn authorization(&self, host: &str, now: i64) -> Result<String> {
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
            "aud": format!("https://{host}"), "sub": self.subject, "exp": now + 12 * 3600,
        }))?);
        let input = format!("{header}.{claims}");
        let signature = self
            .key
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| anyhow!("push signing"))?;
        Ok(format!(
            "vapid t={input}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.as_ref()),
            self.public
        ))
    }
}

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("push random"))?;
    Ok(bytes)
}

// ring validates the remote point during agreement. Use a fresh ephemeral
// key per encryption, entirely separate from the long-lived signing key.
fn agree<T>(ua: &[u8], use_secret: impl FnOnce(&[u8], &[u8]) -> T) -> Result<T> {
    let algorithm = &agreement::ECDH_P256;
    let private = agreement::EphemeralPrivateKey::generate(algorithm, &SystemRandom::new())
        .map_err(|_| anyhow!("push key generation"))?;
    let public = private
        .compute_public_key()
        .map_err(|_| anyhow!("push public key"))?;
    let peer = agreement::UnparsedPublicKey::new(algorithm, ua);
    agreement::agree_ephemeral(private, &peer, |secret| use_secret(public.as_ref(), secret))
        .map_err(|_| accounts::Denied::InvalidInput("p256dh").into())
}

pub(super) fn validate(ua: &[u8]) -> Result<()> {
    agree(ua, |_, _| ())
}

pub(super) fn encrypt(ua: &[u8], auth: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let salt = random::<16>()?;
    agree(ua, |public, secret| {
        record(ua, public, auth, secret, &salt, data)
    })?
}

struct Length(usize);
impl hkdf::KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand<const N: usize>(prk: &hkdf::Prk, info: &[&[u8]]) -> Result<[u8; N]> {
    let mut out = [0; N];
    prk.expand(info, Length(N))
        .and_then(|okm| okm.fill(&mut out))
        .map_err(|_| anyhow!("push key derivation"))?;
    Ok(out)
}

fn content_key(
    ua: &[u8],
    public: &[u8],
    auth: &[u8],
    secret: &[u8],
    salt: &[u8],
) -> Result<(aead::UnboundKey, [u8; 12])> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, auth).extract(secret);
    let ikm = expand::<32>(&prk, &[b"WebPush: info\0", ua, public])?;
    let content = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
    let cek = expand::<16>(&content, &[b"Content-Encoding: aes128gcm\0"])?;
    let nonce = expand::<12>(&content, &[b"Content-Encoding: nonce\0"])?;
    let key =
        aead::UnboundKey::new(&aead::AES_128_GCM, &cek).map_err(|_| anyhow!("push AES key"))?;
    Ok((key, nonce))
}

// Receive a single packet as the synthetic subscribed browser in the TLS test.
#[cfg(test)]
pub(super) fn receive(
    private: agreement::EphemeralPrivateKey,
    auth: &[u8],
    record: &mut [u8],
) -> Result<Value> {
    let ua = private.compute_public_key().unwrap();
    let (header, encrypted) = record.split_at_mut(86);
    let public = &header[21..];
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, public);
    let (key, nonce) = agreement::agree_ephemeral(private, &peer, |secret| {
        content_key(ua.as_ref(), public, auth, secret, &header[..16])
    })
    .unwrap()?;
    let plain = aead::LessSafeKey::new(key)
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            encrypted,
        )
        .unwrap();
    Ok(serde_json::from_slice(plain.strip_suffix(&[2]).unwrap())?)
}

fn record(
    ua: &[u8],
    public: &[u8],
    auth: &[u8],
    secret: &[u8],
    salt: &[u8; 16],
    data: &[u8],
) -> Result<Vec<u8>> {
    ensure!(
        data.len() <= 3993 && auth.len() == 16 && public.len() == 65,
        "invalid push record"
    );
    let (key, nonce) = content_key(ua, public, auth, secret, salt)?;
    let mut output = Vec::with_capacity(data.len() + 103);
    output.extend_from_slice(salt);
    output.extend_from_slice(&4096u32.to_be_bytes());
    output.push(65);
    output.extend_from_slice(public);
    let header = output.len();
    output.extend_from_slice(data);
    output.push(2);
    let tag = aead::LessSafeKey::new(key)
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut output[header..],
        )
        .map_err(|_| anyhow!("push encryption"))?;
    output.extend_from_slice(tag.as_ref());
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8291_appendix_a() -> Result<()> {
        // Use the published result of ECDH. ring never imports a fixed
        // ephemeral private key. Compare the complete header and ciphertext.
        let decode = |s: &str| URL_SAFE_NO_PAD.decode(s).unwrap();
        let ua = decode(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        );
        let server = decode(
            "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
        );
        let auth = decode("BTBZMqHH6r4Tts7J_aSIgg");
        let salt = decode("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let secret = decode("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs");
        let plain = decode("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24");
        validate(&ua)?;
        let result = record(&ua, &server, &auth, &secret, &salt, &plain)?;
        assert_eq!(
            URL_SAFE_NO_PAD.encode(&result[..86]),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
        );
        assert_eq!(
            URL_SAFE_NO_PAD.encode(&result[86..]),
            "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ"
        );
        assert_ne!(encrypt(&ua, &auth, &plain)?, encrypt(&ua, &auth, &plain)?);
        Ok(())
    }

    #[test]
    fn identity_survives_restart_signs_for_the_service_and_refuses_damage() -> Result<()> {
        use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
        let dir = tempfile::tempdir()?;
        let open = || Identity::load(dir.path(), "https://noise.example");
        let id = open()?;
        assert_eq!(open()?.public, id.public);
        assert!(
            super::super::super::STATE_ENTRIES
                .iter()
                .any(|e| e.0 == "vapid.der")
        );
        let path = dir.path().join("vapid.der");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        }
        let header = id.authorization("push.example.net", 10)?;
        let (token, public) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(public, id.public);
        let (input, sig) = token.rsplit_once('.').unwrap();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, URL_SAFE_NO_PAD.decode(public)?)
            .verify(input.as_bytes(), &URL_SAFE_NO_PAD.decode(sig)?)
            .unwrap();
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(input.split_once('.').unwrap().1)?)?;
        assert_eq!(
            claims,
            json!({"aud":"https://push.example.net","exp":43210,"sub":"https://noise.example"})
        );
        fs::write(&path, b"broken")?;
        assert!(open().is_err());
        assert_eq!(fs::read(path)?, b"broken");
        Ok(())
    }
}
