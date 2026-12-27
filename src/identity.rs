use std::{fs, io::Write, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use quinn::{
    ClientConfig, ServerConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::{
    crypto::{CryptoProvider, ring as provider},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    version::TLS13,
};

mod pin;

pub use pin::{Fingerprint, certificate_fingerprint, spki_fingerprint};

/// TLS server name sent by clients. Authentication uses the SPKI pin, not this name.
pub const SERVER_NAME: &str = "noise.invalid";
/// ALPN identifier for the native protocol. Both peers require it.
pub const ALPN: &[u8] = b"noise/1";
pub type RoomKey = [u8; 32];

fn install(destination: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    ensure!(!destination.exists(), "identity directory already exists");
    let parent = destination.parent().filter(|p| !p.as_os_str().is_empty());
    let mut builder = tempfile::Builder::new();
    builder.prefix(".noise-init-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let staging = builder.tempdir_in(parent.unwrap_or(Path::new(".")))?;
    write(staging.path())?;
    #[cfg(unix)]
    fs::File::open(staging.path())?.sync_all()?;
    fs::rename(staging.path(), destination).context("installing identity")?;
    let _old_path = staging.keep();
    #[cfg(unix)]
    fs::File::open(parent.unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}

pub(crate) fn write_file(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

/// Publish a complete identity in one rename. A restart uses these same files.
pub fn initialize(destination: &Path) -> Result<()> {
    install(destination, write_identity)
}

pub(crate) fn write_identity(directory: &Path) -> Result<()> {
    let client = directory.join("client");
    fs::create_dir(&client)?;
    let identity = rcgen::generate_simple_self_signed(vec![SERVER_NAME.into()])?;
    let mut room_key = RoomKey::default();
    SystemRandom::new()
        .fill(&mut room_key)
        .map_err(|_| anyhow!("OS random number generator unavailable"))?;
    write_file(&client.join("room.key"), &room_key)?;
    write_file(&client.join("server.der"), identity.cert.der())?;
    write_file(
        &directory.join("private.der"),
        &identity.signing_key.serialize_der(),
    )?;
    #[cfg(unix)]
    fs::File::open(&client)?.sync_all()?;
    // Part of the atomic install, even for an explicit CLI init. The host
    // consumes this permission to create a database exactly once.
    write_file(&directory.join(NEW_STORE), &setup_stamp(directory)?)
}

pub(crate) const NEW_STORE: &str = ".noise-new";

/// Bind setup to both the public pin and the private room credential.
pub(crate) fn setup_stamp(directory: &Path) -> Result<[u8; 32]> {
    let client = directory.join("client");
    let mut stamp = ring::digest::Context::new(&ring::digest::SHA256);
    stamp.update(&fingerprint(&client)?);
    stamp.update(&room_key(&client)?);
    Ok(stamp.finish().as_ref().try_into().unwrap())
}

/// Generate an independent, explicitly requested browser TLS identity.
pub fn web_certificate(destination: &Path, hostname: &str) -> Result<()> {
    ensure!(
        hostname.parse::<std::net::IpAddr>().is_ok()
            || crate::invite::valid_address(&format!("{hostname}:443")),
        "expected a DNS name or IP address"
    );
    let mut params = rcgen::CertificateParams::new(vec![hostname.to_owned()])?;
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::hours(1);
    params.not_after = now + time::Duration::days(365);
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    install(destination, |dir| {
        write_file(&dir.join("cert.pem"), cert.pem().as_bytes())?;
        write_file(&dir.join("key.pem"), key.serialize_pem().as_bytes())
    })
}

fn certificate(client_dir: &Path) -> Result<CertificateDer<'static>> {
    Ok(fs::read(client_dir.join("server.der"))
        .context("reading trusted server certificate")?
        .into())
}

pub fn room_key(client_dir: &Path) -> Result<RoomKey> {
    fs::read(client_dir.join("room.key"))
        .context("reading room credential")?
        .try_into()
        .map_err(|_| anyhow!("invalid room credential length"))
}

/// SPKI fingerprint of the server certificate in a client directory.
/// Same value a native invite carries.
pub fn fingerprint(client_dir: &Path) -> Result<Fingerprint> {
    certificate_fingerprint(&certificate(client_dir)?).context("parsing trusted server certificate")
}

fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(provider::default_provider())
}

/// TLS 1.3 server configuration. rustls rejects a private key that does not match
/// the certificate, and a client that does not offer [`ALPN`].
pub fn server_config(directory: &Path) -> Result<ServerConfig> {
    server_config_for(directory, crate::transport::NativeTransport::configured()?)
}

pub fn server_config_for(
    directory: &Path,
    mode: crate::transport::NativeTransport,
) -> Result<ServerConfig> {
    let cert = certificate(&directory.join("client"))?;
    let key = PrivatePkcs8KeyDer::from(
        fs::read(directory.join("private.der")).context("reading server private key")?,
    );
    let mut tls = rustls::ServerConfig::builder_with_provider(crypto_provider())
        .with_protocol_versions(&[&TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key.into())
        .context("loading server identity")?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    let mut transport = media_transport(mode, true)?;
    transport.max_concurrent_bidi_streams(4u8.into());
    transport.max_concurrent_uni_streams(8u8.into());
    transport.max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
    transport.datagram_send_buffer_size(512 * 1024);
    transport.datagram_receive_buffer_size(Some(1024 * 1024));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// Client configuration pinned to the public key of `client_dir/server.der`.
/// A certificate reissued for the same key is accepted.
pub fn client_config(client_dir: &Path) -> Result<ClientConfig> {
    pinned_client_config(fingerprint(client_dir)?)
}

/// TLS 1.3 client configuration pinned to a raw SHA-256 SPKI fingerprint, offering
/// [`ALPN`]. Exposed so callers can wrap it with their own transport settings.
pub fn client_tls_config(fingerprint: Fingerprint) -> Result<rustls::ClientConfig> {
    let provider = crypto_provider();
    let verifier = pin::SpkiPin::new(fingerprint, &provider);
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    Ok(tls)
}

/// Client configuration for an invite's raw SHA-256 SPKI fingerprint.
pub fn pinned_client_config(fingerprint: Fingerprint) -> Result<ClientConfig> {
    pinned_client_config_for(
        fingerprint,
        crate::transport::NativeTransport::configured()?,
    )
}

pub fn pinned_client_config_for(
    fingerprint: Fingerprint,
    mode: crate::transport::NativeTransport,
) -> Result<ClientConfig> {
    pinned_config(fingerprint, mode, false)
}

pub(crate) fn pinned_config(
    fingerprint: Fingerprint,
    mode: crate::transport::NativeTransport,
    ordered_video: bool,
) -> Result<ClientConfig> {
    let tls = client_tls_config(fingerprint)?;
    let mut config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    let mut transport = media_transport(mode, ordered_video)?;
    if ordered_video && mode == crate::transport::NativeTransport::Tcp {
        // A 60 Hz frame can fit in one 8 KiB carrier packet. Waiting for
        // the next packet to acknowledge it adds a whole frame to the
        // upload controller's queue estimate. Bound that wait on peers
        // supporting ACK_FREQUENCY while retaining packet-pair batching.
        let mut ack = quinn::AckFrequencyConfig::default();
        ack.max_ack_delay(Some(Duration::from_millis(3)));
        transport.ack_frequency_config(Some(ack));
    }
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    transport.max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
    transport.max_concurrent_uni_streams(64u8.into());
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// Starting UDP CUBIC window for live video connections (video publishers and
/// the relay server). Quinn's 12 KiB default needs six slow-start RTTs
/// (> 700 ms at 120 ms RTT) to reach high-bitrate BDP, queuing a burst of
/// early deltas behind the startup ramp. 128 KiB (half TCP's 256 KiB initial
/// window) is still smoothly paced across the RTT by Quinn's RFC 9002
/// token-bucket pacer and backs off immediately on any loss.
const UDP_VIDEO_INITIAL_WINDOW: u64 = 128 * 1024;

fn media_transport(
    mode: crate::transport::NativeTransport,
    video_stream: bool,
) -> Result<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    if video_stream {
        // Each video frame uses its own uni-stream. Equal-priority dependent
        // pictures should complete in write order rather than round-robining
        // across a burst and stretching every frame's completion to the tail of
        // the queue; control streams (0) and keyframes (-1) still preempt
        // deltas (-2). Non-video clients keep Quinn's default stream fairness.
        transport.send_fairness(false);
    }
    if mode == crate::transport::NativeTransport::Tcp {
        let size = crate::transport::TCP_PACKET;
        // Quinn's default CUBIC startup window assumes small UDP packets.
        // Start with 256 KiB (half a carrier queue) for the first keyframe.
        // The outer TCP connection still paces its own network segments.
        let mut cubic = quinn::congestion::CubicConfig::default();
        cubic.initial_window(u64::from(crate::transport::TCP_INITIAL_PACKETS) * u64::from(size));
        transport
            .initial_mtu(size)
            .min_mtu(size)
            .mtu_discovery_config(None)
            .congestion_controller_factory(Arc::new(cubic));
    } else if video_stream {
        let mut cubic = quinn::congestion::CubicConfig::default();
        cubic.initial_window(UDP_VIDEO_INITIAL_WINDOW);
        transport.congestion_controller_factory(Arc::new(cubic));
    }
    match std::env::var("NOISE_CONGESTION").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("cubic") => (),
        Ok("bbr") => {
            transport
                .congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
        }
        _ => anyhow::bail!("NOISE_CONGESTION must be cubic or bbr"),
    }
    Ok(transport)
}
