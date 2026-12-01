use std::{fs, net::SocketAddr, path::Path, sync::Arc, time::Duration};

use anyhow::{Result, anyhow};
use noise_relay::identity::{self, Fingerprint};
use quinn::{
    ClientConfig, Connection, ConnectionError, Endpoint, ServerConfig, TransportErrorCode,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rcgen::{CertificateParams, KeyPair, PublicKeyData};
use ring::digest::{SHA256, digest};
use rustls::{
    crypto::ring::default_provider,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    sign::{CertifiedKey, SingleCertAndKey},
    version::TLS13,
};
use tokio::{task::JoinHandle, time::timeout};

/// TLS `no_application_protocol` alert carried as a QUIC crypto error (RFC 9001 8.1).
const NO_APPLICATION_PROTOCOL: u8 = 120;

struct Server {
    endpoint: Endpoint,
    task: JoinHandle<()>,
}

impl Server {
    fn start(config: ServerConfig) -> Result<Self> {
        let endpoint = Endpoint::server(config, "127.0.0.1:0".parse()?)?;
        let accept = endpoint.clone();
        let task = tokio::spawn(async move {
            while let Some(incoming) = accept.accept().await {
                tokio::spawn(async move {
                    if let Ok(connection) = incoming.await {
                        connection.closed().await;
                    }
                });
            }
        });
        Ok(Self { endpoint, task })
    }

    fn addr(&self) -> Result<SocketAddr> {
        Ok(self.endpoint.local_addr()?)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.endpoint.close(0u8.into(), b"done");
        self.task.abort();
    }
}

async fn connect(config: ClientConfig, addr: SocketAddr) -> Result<Connection, ConnectionError> {
    let endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let connecting = endpoint
        .connect_with(config, addr, identity::SERVER_NAME)
        .unwrap();
    timeout(Duration::from_secs(10), connecting)
        .await
        .expect("handshake timed out")
}

fn negotiated_alpn(connection: &Connection) -> Option<Vec<u8>> {
    connection
        .handshake_data()?
        .downcast::<quinn::crypto::rustls::HandshakeData>()
        .ok()?
        .protocol
}

fn private_key(directory: &Path) -> Result<KeyPair> {
    Ok(KeyPair::try_from(
        fs::read(directory.join("private.der"))?.as_slice(),
    )?)
}

fn copy_identity(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to.join("client"))?;
    for file in ["private.der", "client/server.der", "client/room.key"] {
        fs::copy(from.join(file), to.join(file))?;
    }
    Ok(())
}

fn new_identity(root: &Path, name: &str) -> Result<std::path::PathBuf> {
    let directory = root.join(name);
    identity::initialize(&directory)?;
    Ok(directory)
}

fn assert_tls_rejected(result: Result<Connection, ConnectionError>) {
    match result {
        Ok(_) => panic!("handshake unexpectedly succeeded"),
        Err(ConnectionError::TransportError(_) | ConnectionError::ConnectionClosed(_)) => (),
        Err(other) => panic!("unexpected failure: {other:?}"),
    }
}

fn assert_no_application_protocol(result: Result<Connection, ConnectionError>) {
    match result {
        Err(ConnectionError::ConnectionClosed(close)) => assert_eq!(
            close.error_code,
            TransportErrorCode::crypto(NO_APPLICATION_PROTOCOL)
        ),
        Err(other) => panic!("expected ALPN rejection, got {other:?}"),
        Ok(_) => panic!("handshake unexpectedly succeeded"),
    }
}

#[tokio::test]
async fn existing_identity_directory_connects_with_alpn() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let state = new_identity(temp.path(), "state")?;
    let client_dir = state.join("client");

    // The pin is the SHA-256 of the key's SubjectPublicKeyInfo, computable from
    // the private key alone, and derivable from directories written before pinning.
    let spki = private_key(&state)?.subject_public_key_info();
    let expected: Fingerprint = digest(&SHA256, &spki).as_ref().try_into()?;
    assert_eq!(identity::fingerprint(&client_dir)?, expected);
    assert_eq!(identity::spki_fingerprint(&spki), expected);

    let server = Server::start(identity::server_config(&state)?)?;
    let connection = connect(identity::client_config(&client_dir)?, server.addr()?).await?;
    assert_eq!(
        negotiated_alpn(&connection).as_deref(),
        Some(identity::ALPN)
    );
    let pinned = connect(identity::pinned_client_config(expected)?, server.addr()?).await?;
    assert_eq!(negotiated_alpn(&pinned).as_deref(), Some(identity::ALPN));
    Ok(())
}

#[tokio::test]
async fn same_key_reissued_certificate_is_accepted() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let original = new_identity(temp.path(), "original")?;
    let reissued = temp.path().join("reissued");
    copy_identity(&original, &reissued)?;

    let mut params = CertificateParams::new(vec!["reissued.invalid".into()])?;
    params.serial_number = Some(42u64.into());
    let certificate = params.self_signed(&private_key(&original)?)?;
    fs::write(reissued.join("client/server.der"), certificate.der())?;
    assert_ne!(
        fs::read(original.join("client/server.der"))?,
        fs::read(reissued.join("client/server.der"))?
    );

    let invite = identity::fingerprint(&original.join("client"))?;
    assert_eq!(identity::fingerprint(&reissued.join("client"))?, invite);

    let server = Server::start(identity::server_config(&reissued)?)?;
    connect(identity::pinned_client_config(invite)?, server.addr()?).await?;
    // A client holding the old certificate file keeps working too.
    connect(
        identity::client_config(&original.join("client"))?,
        server.addr()?,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn different_server_key_is_rejected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let trusted = new_identity(temp.path(), "trusted")?;
    let other = new_identity(temp.path(), "other")?;

    let server = Server::start(identity::server_config(&other)?)?;
    let invite = identity::fingerprint(&trusted.join("client"))?;
    match connect(identity::pinned_client_config(invite)?, server.addr()?).await {
        // The client aborts locally before sending any application data.
        Err(ConnectionError::TransportError(_)) => (),
        other => panic!("expected local certificate rejection, got {other:?}"),
    }
    assert_tls_rejected(
        connect(
            identity::client_config(&trusted.join("client"))?,
            server.addr()?,
        )
        .await,
    );
    Ok(())
}

#[tokio::test]
async fn pinned_certificate_without_its_private_key_is_rejected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let trusted = new_identity(temp.path(), "trusted")?;
    let attacker = new_identity(temp.path(), "attacker")?;

    // server_config refuses a certificate and key that do not match.
    let mismatched = temp.path().join("mismatched");
    copy_identity(&trusted, &mismatched)?;
    fs::copy(attacker.join("private.der"), mismatched.join("private.der"))?;
    assert!(identity::server_config(&mismatched).is_err());

    // A server that bypasses that check and replays the trusted certificate with
    // another key fails CertificateVerify on the client.
    let provider = Arc::new(default_provider());
    let cert = CertificateDer::from(fs::read(trusted.join("client/server.der"))?);
    let key = PrivatePkcs8KeyDer::from(fs::read(attacker.join("private.der"))?);
    let signer = provider.key_provider.load_private_key(key.into())?;
    let certified = CertifiedKey::new(vec![cert], signer);
    assert!(certified.keys_match().is_err());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified)));
    tls.alpn_protocols = vec![identity::ALPN.to_vec()];
    let server = Server::start(ServerConfig::with_crypto(Arc::new(
        QuicServerConfig::try_from(tls)?,
    )))?;

    let invite = identity::fingerprint(&trusted.join("client"))?;
    match connect(identity::pinned_client_config(invite)?, server.addr()?).await {
        Err(ConnectionError::TransportError(_)) => (),
        other => panic!("expected signature rejection, got {other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn alpn_mismatch_is_rejected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let state = new_identity(temp.path(), "state")?;
    let invite = identity::fingerprint(&state.join("client"))?;
    let server = Server::start(identity::server_config(&state)?)?;

    for offered in [vec![b"other/1".to_vec()], vec![]] {
        let mut tls = identity::client_tls_config(invite)?;
        tls.alpn_protocols = offered;
        let config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
        assert_no_application_protocol(connect(config, server.addr()?).await);
    }

    // A server that does not speak the protocol is rejected too.
    let cert = CertificateDer::from(fs::read(state.join("client/server.der"))?);
    let key = PrivatePkcs8KeyDer::from(fs::read(state.join("private.der"))?);
    let plain = Server::start(ServerConfig::with_single_cert(vec![cert], key.into())?)?;
    assert_no_application_protocol(
        connect(identity::pinned_client_config(invite)?, plain.addr()?).await,
    );
    Ok(())
}

#[test]
fn unreadable_certificate_is_an_error() -> Result<()> {
    let temp = tempfile::tempdir()?;
    fs::write(temp.path().join("server.der"), b"not a certificate")?;
    let error = identity::fingerprint(temp.path())
        .err()
        .ok_or_else(|| anyhow!("garbage certificate accepted"))?;
    assert!(format!("{error:#}").contains("server certificate"));
    assert!(identity::fingerprint(&temp.path().join("missing")).is_err());
    Ok(())
}
