//! Server authentication by SubjectPublicKeyInfo (SPKI) pin.
//!
//! The pin covers the server's public key, not its certificate, so a
//! certificate reissued for the same key stays trusted. The TLS 1.3
//! CertificateVerify signature is still checked by the rustls provider,
//! which proves the server holds the matching private key.

use std::sync::Arc;

use ring::digest::{SHA256, digest};
use rustls::{
    CertificateError, DigitallySignedStruct, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
};
use subtle::ConstantTimeEq;

/// Raw SHA-256 digest of a DER-encoded SubjectPublicKeyInfo.
pub type Fingerprint = [u8; 32];

/// Fingerprint of the public key in a DER-encoded X.509 certificate.
pub fn certificate_fingerprint(certificate: &CertificateDer<'_>) -> Result<Fingerprint, Error> {
    let parsed = ParsedCertificate::try_from(certificate)?;
    Ok(spki_fingerprint(parsed.subject_public_key_info().as_ref()))
}

/// Fingerprint of a DER-encoded SubjectPublicKeyInfo.
pub fn spki_fingerprint(spki: &[u8]) -> Fingerprint {
    digest(&SHA256, spki)
        .as_ref()
        .try_into()
        .expect("SHA-256 digest is 32 bytes")
}

#[derive(Debug)]
pub(super) struct SpkiPin {
    fingerprint: Fingerprint,
    algorithms: WebPkiSupportedAlgorithms,
}

impl SpkiPin {
    pub(super) fn new(fingerprint: Fingerprint, provider: &CryptoProvider) -> Arc<Self> {
        Arc::new(Self {
            fingerprint,
            algorithms: provider.signature_verification_algorithms,
        })
    }
}

impl ServerCertVerifier for SpkiPin {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // The pin replaces issuer, name and validity-period checks.
        let actual = certificate_fingerprint(end_entity)?;
        if bool::from(actual.ct_eq(&self.fingerprint)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2 is not permitted".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}
