//! Opt-in HTTP(S) control endpoint for browser clients.
//!
//! The web endpoint is off unless an operator configures a listener. It exposes
//! the browser chat client at `/client/`, its bundled assets and two control routes:
//!
//! - `GET`/`HEAD /health`, which reports liveness and carries no state.
//! - `POST /api/v1/request`, which passes a JSON request envelope to the
//!   caller's handler and returns the handler's bytes as `application/json`.
//!
//! The endpoint serves no administration or media routes, sets no cookies and
//! grants no cross-origin access. Its TLS certificate is separate from the
//! pinned native QUIC identity.
use std::{
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body as _, Incoming},
    header::{self, HeaderMap, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
    task::JoinSet,
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_rustls::TlsAcceptor;
use x509_cert::{Certificate, der::Decode};

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct CertificateWindow {
    pub valid_from_unix_s: u64,
    pub valid_until_unix_s: u64,
}

impl CertificateWindow {
    pub fn valid_now(&self) -> bool {
        let now = rustls::pki_types::UnixTime::now().as_secs();
        (self.valid_from_unix_s..=self.valid_until_unix_s).contains(&now)
    }
}

/// Largest accepted request body, equal to the native request limit.
pub const MAX_BODY: usize = crate::product::MAX_REQUEST;
/// Rejected bodies up to this size are read and dropped so the client sees the
/// error response; larger ones close the connection without reading.
pub const DISCARD_LIMIT: usize = 1024 * 1024;
/// Default limit on open HTTP and HTTPS connections, shared by both listeners.
pub const DEFAULT_MAX_CONNECTIONS: usize = 128;
/// Upper bound accepted for `NOISE_WEB_MAX_CONNECTIONS`.
pub const MAX_CONNECTIONS_LIMIT: usize = 4096;
/// Default limit on API handlers running at once, including handlers whose
/// client has already disconnected.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 128;
/// Upper bound accepted for `NOISE_WEB_MAX_IN_FLIGHT`.
pub const MAX_IN_FLIGHT_LIMIT: usize = 1024;

/// Time allowed to complete a TLS handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time allowed to receive a complete request head, including while idle
/// between keep-alive requests.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Time allowed to receive a complete request body.
pub const BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections are asked to close after this age.
pub const MAX_CONNECTION_AGE: Duration = Duration::from_secs(300);
/// Time in-flight requests get to finish after shutdown begins.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

pub const API_PATH: &str = "/api/v1/request";
pub const HEALTH_PATH: &str = "/health";

pub const ENV_HTTP_ADDR: &str = "NOISE_WEB_HTTP_ADDR";
pub const ENV_HTTPS_ADDR: &str = "NOISE_WEB_HTTPS_ADDR";
pub const ENV_TLS_CERT: &str = "NOISE_WEB_TLS_CERT";
pub const ENV_TLS_KEY: &str = "NOISE_WEB_TLS_KEY";
pub const ENV_MAX_CONNECTIONS: &str = "NOISE_WEB_MAX_CONNECTIONS";
pub const ENV_MAX_IN_FLIGHT: &str = "NOISE_WEB_MAX_IN_FLIGHT";
pub const ENV_ORIGINS: &str = "NOISE_WEB_ORIGINS";
const ENV_PREFIX: &str = "NOISE_WEB_";
const ENV_KNOWN: [&str; 7] = [
    ENV_HTTP_ADDR,
    ENV_HTTPS_ADDR,
    ENV_TLS_CERT,
    ENV_TLS_KEY,
    ENV_MAX_CONNECTIONS,
    ENV_MAX_IN_FLIGHT,
    ENV_ORIGINS,
];

const MAX_HEADERS: usize = 64;
const MAX_HEAD_BYTES: usize = 16 * 1024;

/// Browser control endpoint configuration. At least one listener is enabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebConfig {
    /// Plain HTTP listener, for loopback use or behind an operator-run TLS proxy.
    pub http: Option<SocketAddr>,
    /// HTTPS listener with a PEM certificate chain and private key.
    pub https: Option<HttpsConfig>,
    /// Open connections allowed across both listeners.
    pub max_connections: usize,
    /// API handlers allowed to run at once across both listeners. Excess
    /// requests get `503 server_busy` instead of queueing.
    pub max_in_flight: usize,
    /// Browser origins allowed to call the API, normalized as
    /// `scheme://host[:port]` without default ports. When empty, a browser
    /// origin must equal the listener's own scheme and `Host`, and that host
    /// must be an IP address or `localhost`. Requests without `Origin` are
    /// non-browser clients and are not origin checked.
    pub allowed_origins: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsConfig {
    pub listen: SocketAddr,
    /// PEM file holding the leaf certificate first, followed by any intermediates.
    pub certificate: PathBuf,
    /// PEM file holding the PKCS#8, PKCS#1 or SEC1 private key for the leaf.
    pub private_key: PathBuf,
}

impl WebConfig {
    /// Configuration with the given listeners and default limits.
    pub fn new(http: Option<SocketAddr>, https: Option<HttpsConfig>) -> Self {
        Self {
            http,
            https,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            allowed_origins: Vec::new(),
        }
    }

    /// Read the configuration from `NOISE_WEB_*` environment variables.
    ///
    /// Returns `Ok(None)` when no listener is configured, which is the default.
    /// Unknown `NOISE_WEB_*` variables, incomplete HTTPS settings and unusable
    /// certificates are errors, so misconfiguration fails before serving.
    pub fn from_env() -> Result<Option<Self>> {
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(ENV_PREFIX) && !ENV_KNOWN.contains(&name) {
                bail!(
                    "unknown web setting {name}; expected one of {}",
                    ENV_KNOWN.join(", ")
                );
            }
        }
        let mut error = None;
        let config = Self::from_lookup(|name| match std::env::var(name) {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => {
                error.get_or_insert_with(|| format!("{name} is not valid Unicode"));
                None
            }
        });
        if let Some(error) = error {
            bail!(error)
        }
        let config = config?;
        if let Some(config) = &config {
            config.validate()?;
        }
        Ok(config)
    }

    /// Parse settings from an arbitrary lookup. Empty values count as unset.
    /// This checks syntax and consistency; [`WebConfig::validate`] also loads
    /// the TLS material.
    pub fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Result<Option<Self>> {
        let mut get = |name: &str| {
            lookup(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let http = get(ENV_HTTP_ADDR)
            .map(|v| parse_addr(ENV_HTTP_ADDR, "HTTP", &v))
            .transpose()?;
        let https_addr = get(ENV_HTTPS_ADDR)
            .map(|v| parse_addr(ENV_HTTPS_ADDR, "HTTPS", &v))
            .transpose()?;
        let certificate = get(ENV_TLS_CERT).map(PathBuf::from);
        let private_key = get(ENV_TLS_KEY).map(PathBuf::from);
        let max_connections = get(ENV_MAX_CONNECTIONS);
        let max_in_flight = get(ENV_MAX_IN_FLIGHT);
        let origins = get(ENV_ORIGINS);

        let https = match (https_addr, certificate, private_key) {
            (None, None, None) => None,
            (Some(listen), Some(certificate), Some(private_key)) => Some(HttpsConfig {
                listen,
                certificate,
                private_key,
            }),
            (None, ..) => {
                bail!("web HTTPS: {ENV_TLS_CERT} and {ENV_TLS_KEY} require {ENV_HTTPS_ADDR}")
            }
            (Some(_), None, _) => {
                bail!("web HTTPS: {ENV_HTTPS_ADDR} requires {ENV_TLS_CERT} (PEM certificate chain)")
            }
            (Some(_), _, None) => {
                bail!("web HTTPS: {ENV_HTTPS_ADDR} requires {ENV_TLS_KEY} (PEM private key)")
            }
        };
        if http.is_none() && https.is_none() {
            for (name, value) in [
                (ENV_MAX_CONNECTIONS, &max_connections),
                (ENV_MAX_IN_FLIGHT, &max_in_flight),
                (ENV_ORIGINS, &origins),
            ] {
                ensure!(
                    value.is_none(),
                    "web: {name} is set but no web listener is enabled"
                );
            }
            return Ok(None);
        }
        let limit = |name: &str, value: Option<String>, default: usize, max: usize| match value {
            None => Ok(default),
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=max).contains(n))
                .with_context(|| format!("web: {name} must be a whole number from 1 to {max}")),
        };
        let max_connections = limit(
            ENV_MAX_CONNECTIONS,
            max_connections,
            DEFAULT_MAX_CONNECTIONS,
            MAX_CONNECTIONS_LIMIT,
        )?;
        let max_in_flight = limit(
            ENV_MAX_IN_FLIGHT,
            max_in_flight,
            DEFAULT_MAX_IN_FLIGHT,
            MAX_IN_FLIGHT_LIMIT,
        )?;
        let mut allowed_origins = Vec::new();
        for entry in origins
            .iter()
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            let origin = normalize_origin(entry).with_context(|| format!(
                "web: {ENV_ORIGINS} entry {entry:?} must be an origin such as https://noise.example.com or https://192.168.1.10:8443"
            ))?;
            if !allowed_origins.contains(&origin) {
                allowed_origins.push(origin);
            }
        }
        let config = Self {
            http,
            https,
            max_connections,
            max_in_flight,
            allowed_origins,
        };
        config.check()?;
        Ok(Some(config))
    }

    fn check(&self) -> Result<()> {
        ensure!(
            self.http.is_some() || self.https.is_some(),
            "web: no listener is enabled"
        );
        ensure!(
            (1..=MAX_CONNECTIONS_LIMIT).contains(&self.max_connections),
            "web: max connections must be from 1 to {MAX_CONNECTIONS_LIMIT}"
        );
        ensure!(
            (1..=MAX_IN_FLIGHT_LIMIT).contains(&self.max_in_flight),
            "web: max in-flight requests must be from 1 to {MAX_IN_FLIGHT_LIMIT}"
        );
        for origin in &self.allowed_origins {
            ensure!(
                normalize_origin(origin).as_ref() == Some(origin),
                "web: allowed origin {origin:?} is not a normalized scheme://host[:port] origin"
            );
        }
        if let (Some(http), Some(https)) = (self.http, &self.https) {
            ensure!(
                http.port() == 0 || http != https.listen,
                "web: HTTP and HTTPS listeners both use {http}"
            );
        }
        Ok(())
    }

    /// Check consistency and load the HTTPS certificate and key without binding.
    pub fn validate(&self) -> Result<()> {
        self.check()?;
        if let Some(https) = &self.https {
            tls_acceptor(https)?;
        }
        Ok(())
    }

    /// Validate the configuration and bind every enabled listener.
    pub async fn bind(&self) -> Result<WebServer> {
        self.check()?;
        let tls = self.https.as_ref().map(tls_acceptor).transpose()?;
        let certificate_window = tls.as_ref().map(|(_, window)| *window);
        let http = match self.http {
            Some(addr) => Some(
                TcpListener::bind(addr)
                    .await
                    .with_context(|| format!("web HTTP: binding {addr}"))?,
            ),
            None => None,
        };
        let https = match (&self.https, tls) {
            (Some(config), Some((acceptor, _))) => {
                let addr = config.listen;
                Some((
                    TcpListener::bind(addr)
                        .await
                        .with_context(|| format!("web HTTPS: binding {addr}"))?,
                    acceptor,
                ))
            }
            _ => None,
        };
        Ok(WebServer {
            certificate_window,
            http,
            https,
            max_connections: self.max_connections,
            max_in_flight: self.max_in_flight,
            origins: self.allowed_origins.clone().into(),
        })
    }
}

fn parse_addr(name: &str, kind: &str, value: &str) -> Result<SocketAddr> {
    let addr: SocketAddr = value.parse()
        .with_context(|| format!("web {kind}: {name} must be an IP address and port, such as 127.0.0.1:8080 or [::1]:8443"))?;
    ensure!(
        addr.port() != 0,
        "web {kind}: {name} must name a fixed port"
    );
    Ok(addr)
}

fn tls_acceptor(config: &HttpsConfig) -> Result<(TlsAcceptor, CertificateWindow)> {
    let certs = load_certificates(&config.certificate).with_context(|| {
        format!(
            "web HTTPS: loading certificate chain {}",
            config.certificate.display()
        )
    })?;
    let now = rustls::pki_types::UnixTime::now().as_secs();
    let mut window = CertificateWindow {
        valid_from_unix_s: 0,
        valid_until_unix_s: u64::MAX,
    };
    for (index, der) in certs.iter().enumerate() {
        let cert = Certificate::from_der(der).map_err(|e| {
            anyhow::anyhow!("web HTTPS: invalid certificate at chain position {index}: {e}")
        })?;
        let validity = cert.tbs_certificate().validity();
        let from = validity.not_before.to_unix_duration().as_secs();
        let until = validity.not_after.to_unix_duration().as_secs();
        ensure!(
            now >= from,
            "web HTTPS: certificate at chain position {index} becomes valid at {}",
            validity.not_before
        );
        ensure!(
            now <= until,
            "web HTTPS: certificate at chain position {index} expired at {}",
            validity.not_after
        );
        window.valid_from_unix_s = window.valid_from_unix_s.max(from);
        window.valid_until_unix_s = window.valid_until_unix_s.min(until);
    }
    let key = load_private_key(&config.private_key).with_context(|| {
        format!(
            "web HTTPS: loading private key {}",
            config.private_key.display()
        )
    })?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("web HTTPS: TLS protocol setup")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("web HTTPS: certificate and private key do not form a usable pair")?;
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    server.session_storage = rustls::server::ServerSessionMemoryCache::new(256);
    Ok((TlsAcceptor::from(Arc::new(server)), window))
}

fn load_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_file_iter(path)?.collect::<Result<Vec<_>, _>>()?;
    ensure!(!certs.is_empty(), "no PEM CERTIFICATE block found");
    Ok(certs)
}

fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    PrivateKeyDer::from_pem_file(path).map_err(|e| match e {
        rustls::pki_types::pem::Error::NoItemsFound => {
            anyhow::anyhow!("no PEM private key block found")
        }
        other => other.into(),
    })
}

/// Bound listeners, ready to serve.
pub struct WebServer {
    certificate_window: Option<CertificateWindow>,
    http: Option<TcpListener>,
    https: Option<(TcpListener, TlsAcceptor)>,
    max_connections: usize,
    max_in_flight: usize,
    origins: Arc<[String]>,
}

/// Request policy shared by the connections of one listener.
#[derive(Clone)]
struct Policy {
    server_pin: Option<HeaderValue>,
    tls: bool,
    origins: Arc<[String]>,
    in_flight: Arc<Semaphore>,
}

impl WebServer {
    /// Common validity period of the PEM certificates loaded for direct HTTPS.
    pub fn certificate_window(&self) -> Option<CertificateWindow> {
        self.certificate_window
    }

    /// Local address of the plain HTTP listener, when enabled.
    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.http.as_ref().and_then(|l| l.local_addr().ok())
    }

    /// Local address of the HTTPS listener, when enabled.
    pub fn https_addr(&self) -> Option<SocketAddr> {
        self.https.as_ref().and_then(|(l, _)| l.local_addr().ok())
    }

    /// Serve until `shutdown` completes. Shutdown stops accepting connections,
    /// lets in-flight requests finish for up to [`DRAIN_TIMEOUT`] and then
    /// closes the remaining connections. Dropping the returned future closes
    /// every connection immediately; handlers that already started still run
    /// to completion.
    pub async fn run<F, Fut>(self, handler: F, shutdown: impl Future<Output = ()>) -> Result<()>
    where
        F: Fn(Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Vec<u8>> + Send + 'static,
    {
        self.run_with_peer(None, move |_, body| handler(body), shutdown)
            .await
    }

    /// Supplies the TCP peer address for connection-level accounting.
    pub(crate) async fn run_with_peer<F, Fut>(
        self,
        server_pin: Option<HeaderValue>,
        handler: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()>
    where
        F: Fn(std::net::IpAddr, Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Vec<u8>> + Send + 'static,
    {
        let Self {
            http,
            https,
            max_connections,
            max_in_flight,
            origins,
            ..
        } = self;
        let slots = Arc::new(Semaphore::new(max_connections));
        let in_flight = Arc::new(Semaphore::new(max_in_flight));
        let (stop, stopping) = watch::channel(false);
        let mut connections = JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            let (stream, tls) = tokio::select! {
                () = &mut shutdown => break,
                accepted = accept(http.as_ref()) => (accepted, None),
                accepted = accept(https.as_ref().map(|(l, _)| l)) => (accepted, https.as_ref().map(|(_, a)| a.clone())),
            };
            while connections.try_join_next().is_some() {}
            let stream = match stream {
                Ok(stream) => stream,
                Err(error) if is_transient(&error) => continue,
                Err(_) => {
                    // Typically descriptor exhaustion; back off instead of spinning.
                    tokio::select! {
                        () = &mut shutdown => break,
                        () = sleep(Duration::from_millis(100)) => continue,
                    }
                }
            };
            // At capacity, close the new connection at once rather than queue it.
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                drop(stream);
                continue;
            };
            let _ = stream.set_nodelay(true);
            let Ok(peer) = stream.peer_addr() else {
                continue;
            };
            let peer_handler = handler.clone();
            let handler = move |body| peer_handler(peer.ip(), body);
            let stopping = stopping.clone();
            let policy = Policy {
                server_pin: server_pin.clone(),
                tls: tls.is_some(),
                origins: origins.clone(),
                in_flight: in_flight.clone(),
            };
            connections.spawn(async move {
                let _slot = slot;
                match tls {
                    None => connection(stream, handler, policy, stopping).await,
                    Some(acceptor) => {
                        let tls = tokio::select! {
                            result = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)) => result,
                            _ = wait_stop(stopping.clone()) => return,
                        };
                        if let Ok(Ok(stream)) = tls {
                            connection(stream, handler, policy, stopping).await
                        }
                    }
                }
            });
        }
        drop(http);
        drop(https);
        let _ = stop.send(true);
        let drained = timeout(DRAIN_TIMEOUT, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            connections.shutdown().await;
        }
        Ok(())
    }
}

/// Bind the configured listeners and serve until the future is dropped.
pub async fn serve<F, Fut>(config: WebConfig, handler: F) -> Result<()>
where
    F: Fn(Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Vec<u8>> + Send + 'static,
{
    config
        .bind()
        .await?
        .run(handler, std::future::pending())
        .await
}

/// Like [`serve`], with graceful shutdown when `shutdown` completes.
pub async fn serve_until<F, Fut>(
    config: WebConfig,
    handler: F,
    shutdown: impl Future<Output = ()>,
) -> Result<()>
where
    F: Fn(Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Vec<u8>> + Send + 'static,
{
    config.bind().await?.run(handler, shutdown).await
}

async fn accept(listener: Option<&TcpListener>) -> io::Result<TcpStream> {
    match listener {
        Some(listener) => listener.accept().await.map(|(stream, _)| stream),
        None => std::future::pending().await,
    }
}

fn is_transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    )
}

async fn wait_stop(mut stopping: watch::Receiver<bool>) {
    // A closed channel means the server future is gone; treat it as a stop.
    let _ = stopping.wait_for(|stop| *stop).await;
}

async fn connection<S, F, Fut>(
    stream: S,
    handler: F,
    policy: Policy,
    stopping: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: Fn(Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Vec<u8>> + Send + 'static,
{
    let service = service_fn(move |request| {
        let handler = handler.clone();
        let policy = policy.clone();
        async move { Ok::<_, Infallible>(route(request, handler, policy).await) }
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_headers(MAX_HEADERS)
        .max_buf_size(MAX_HEAD_BYTES)
        .half_close(false)
        .keep_alive(true);
    let conn = builder.serve_connection(TokioIo::new(stream), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => return,
        () = wait_stop(stopping) => {},
        () = sleep(MAX_CONNECTION_AGE) => {},
    }
    conn.as_mut().graceful_shutdown();
    let _ = timeout(DRAIN_TIMEOUT, conn).await;
}

fn browser_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match path {
        "/client/" => (
            "text/html; charset=utf-8",
            include_bytes!("browser/index.html"),
        ),
        "/client/app.mjs" => ("text/javascript", include_bytes!("browser/app.mjs")),
        "/client/extras.mjs" => ("text/javascript", include_bytes!("browser/extras.mjs")),
        "/client/attachments.mjs" => ("text/javascript", include_bytes!("browser/attachments.mjs")),
        "/client/room-media.mjs" => ("text/javascript", include_bytes!("browser/room-media.mjs")),
        "/client/screen-share.mjs" => (
            "text/javascript",
            include_bytes!("browser/screen-share.mjs"),
        ),
        "/client/invites.mjs" => ("text/javascript", include_bytes!("browser/invites.mjs")),
        "/client/settings.mjs" => ("text/javascript", include_bytes!("browser/settings.mjs")),
        "/client/invite-management.mjs" => (
            "text/javascript",
            include_bytes!("browser/invite-management.mjs"),
        ),
        "/client/room-media.css" => ("text/css", include_bytes!("browser/room-media.css")),
        "/client/themes.js" => ("text/javascript", include_bytes!("browser/themes.js")),
        "/client/shell.js" => ("text/javascript", include_bytes!("browser/shell.js")),
        "/client/client.css" => ("text/css", include_bytes!("browser/client.css")),
        "/client/live.css" => ("text/css", include_bytes!("browser/live.css")),
        "/client/Figtree-Regular.ttf" => (
            "font/ttf",
            include_bytes!("../assets/fonts/figtree/Figtree-Regular.ttf"),
        ),
        "/client/Figtree-Bold.ttf" => (
            "font/ttf",
            include_bytes!("../assets/fonts/figtree/Figtree-Bold.ttf"),
        ),
        "/client/Figtree-OFL.txt" => (
            "text/plain",
            include_bytes!("../assets/fonts/figtree/OFL.txt"),
        ),
        "/client/icon.svg" => ("image/svg+xml", include_bytes!("../assets/icon.svg")),
        "/client/portraits.svg" => ("image/svg+xml", include_bytes!("../assets/portraits.svg")),
        "/client/wordmark.svg" => ("image/svg+xml", include_bytes!("../assets/wordmark.svg")),
        "/offline.mjs" => (
            "text/javascript; charset=utf-8",
            include_bytes!("browser/offline.mjs"),
        ),
        _ => return None,
    })
}

async fn route<F, Fut>(
    request: Request<Incoming>,
    handler: F,
    policy: Policy,
) -> Response<Full<Bytes>>
where
    F: Fn(Vec<u8>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Vec<u8>> + Send + 'static,
{
    let (parts, body) = request.into_parts();
    let rejection = if parts.uri.query().is_some() {
        // Session tokens travel only in JSON bodies; refuse anything in the URL.
        (StatusCode::BAD_REQUEST, "query_not_allowed")
    } else if let Some((mime, data)) = browser_asset(parts.uri.path()) {
        if matches!(parts.method, Method::GET | Method::HEAD) {
            let mut response = json(StatusCode::OK, Bytes::from_static(data));
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            if parts.uri.path() == "/client/" {
                response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
                            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' blob: https:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
                        ));
            }
            return response;
        }
        (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
    } else {
        match (parts.uri.path(), &parts.method) {
            (HEALTH_PATH, &Method::GET | &Method::HEAD) => {
                return json(StatusCode::OK, Bytes::from_static(br#"{"ok":true}"#));
            }
            (HEALTH_PATH, _) => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            (API_PATH, &Method::POST) => match api_rejection(&parts.headers, &policy) {
                Some(rejection) => rejection,
                None => return api(body, handler, &policy.in_flight).await,
            },
            (API_PATH, _) => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            _ => (StatusCode::NOT_FOUND, "not_found"),
        }
    };
    if !parts.headers.contains_key(header::EXPECT) {
        discard(body).await;
    }
    let mut response = failure(rejection.0, rejection.1);
    if rejection.0 == StatusCode::METHOD_NOT_ALLOWED {
        let allow = if parts.uri.path() == HEALTH_PATH || browser_asset(parts.uri.path()).is_some()
        {
            "GET, HEAD"
        } else {
            "POST"
        };
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(allow));
    }
    response
}

fn api_rejection(headers: &HeaderMap, policy: &Policy) -> Option<(StatusCode, &'static str)> {
    if cross_origin(headers) || !origin_allowed(headers, policy) {
        return Some((StatusCode::FORBIDDEN, "cross_origin_forbidden"));
    }
    if let Some(expected) = headers.get("x-noise-server-pin")
        && policy.server_pin.as_ref() != Some(expected)
    {
        return Some((StatusCode::CONFLICT, "server_identity_changed"));
    }
    if !is_json(headers) {
        return Some((StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type"));
    }
    if headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Some((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_content_encoding",
        ));
    }
    None
}

async fn api<F, Fut>(
    body: Incoming,
    handler: F,
    in_flight: &Arc<Semaphore>,
) -> Response<Full<Bytes>>
where
    F: Fn(Vec<u8>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Vec<u8>> + Send + 'static,
{
    let bytes = match read_body(body).await {
        Ok(bytes) => bytes,
        Err((status, code)) => return failure(status, code),
    };
    // Handlers keep running after a client disconnects, so their number is
    // capped separately from connections. Refuse rather than queue.
    let Ok(permit) = in_flight.clone().try_acquire_owned() else {
        let mut response = failure(StatusCode::SERVICE_UNAVAILABLE, "server_busy");
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    };
    // Run the handler on its own task so a client disconnect cannot cancel a
    // state change halfway through. The permit lives until the handler ends.
    let work = handler(bytes);
    match tokio::spawn(async move {
        let _permit = permit;
        work.await
    })
    .await
    {
        Ok(reply) => json(StatusCode::OK, Bytes::from(reply)),
        Err(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, "request_failed"),
    }
}

/// Collect at most [`MAX_BODY`] bytes. The streamed byte count is enforced,
/// so bodies without a length header are bounded like declared ones. An
/// oversized body is read and discarded up to [`DISCARD_LIMIT`] so that the
/// client receives the 413 instead of a connection reset.
async fn read_body(mut body: Incoming) -> Result<Vec<u8>, (StatusCode, &'static str)> {
    const TOO_LARGE: (StatusCode, &str) = (StatusCode::PAYLOAD_TOO_LARGE, "request_too_large");
    if body.size_hint().lower() > DISCARD_LIMIT as u64 {
        return Err(TOO_LARGE);
    }
    let deadline = Instant::now() + BODY_TIMEOUT;
    let mut data = Vec::new();
    let mut seen = 0usize;
    loop {
        let frame = match timeout_at(deadline, body.frame()).await {
            Err(_) => return Err((StatusCode::REQUEST_TIMEOUT, "request_timeout")),
            Ok(None) => break,
            Ok(Some(Err(_))) => return Err((StatusCode::BAD_REQUEST, "invalid_request")),
            Ok(Some(Ok(frame))) => frame,
        };
        let Ok(chunk) = frame.into_data() else {
            continue;
        };
        seen = seen.saturating_add(chunk.len());
        if seen > DISCARD_LIMIT {
            return Err(TOO_LARGE);
        }
        if seen <= MAX_BODY {
            data.extend_from_slice(&chunk)
        }
    }
    if seen > MAX_BODY {
        Err(TOO_LARGE)
    } else {
        Ok(data)
    }
}

/// Read and drop a rejected request body, within the same bounds.
async fn discard(body: Incoming) {
    let _ = read_body(body).await;
}

/// Browsers mark cross-site requests; refuse them even though the CORS
/// preflight that `application/json` needs would already fail.
fn cross_origin(headers: &HeaderMap) -> bool {
    let site = headers.get("sec-fetch-site").map(HeaderValue::as_bytes);
    let opaque = headers
        .get(header::ORIGIN)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"null"));
    opaque
        || site.is_some_and(|s| {
            !s.eq_ignore_ascii_case(b"same-origin") && !s.eq_ignore_ascii_case(b"none")
        })
}

/// Origin policy for API requests. Browsers send `Origin` on every POST, so
/// a missing header means a non-browser client, which a web page cannot
/// drive. `X-Forwarded-*` headers are ignored: only the explicit allowlist, or
/// the listener's own scheme with the literal `Host` header, can match.
fn origin_allowed(headers: &HeaderMap, policy: &Policy) -> bool {
    let mut values = headers.get_all(header::ORIGIN).iter();
    let origin = match (values.next(), values.next()) {
        (None, _) => return true,
        (Some(value), None) => value.to_str().ok().and_then(normalize_origin),
        (Some(_), Some(_)) => return false,
    };
    let Some(origin) = origin else { return false }; // includes "null"
    if !policy.origins.is_empty() {
        return policy.origins.contains(&origin);
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    let scheme = if policy.tls { "https" } else { "http" };
    let Some(own) = host
        .to_str()
        .ok()
        .and_then(|h| normalize_origin(&format!("{scheme}://{h}")))
    else {
        return false;
    };
    // Without configuration, trust only hosts that DNS rebinding cannot
    // point at this listener: IP literals and localhost.
    origin == own && literal_host(&own)
}

/// Normalize `scheme://host[:port]` for comparison: lowercase, default port
/// removed. Anything else, including paths, credentials and `null`, is `None`.
fn normalize_origin(value: &str) -> Option<String> {
    let (scheme, authority) = value.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = authority.to_ascii_lowercase();
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (address, after) = rest.split_once(']')?;
        address.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (format!("[{address}]"), port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority.as_str(), None),
        };
        let valid = !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            && !host.starts_with(['.', '-'])
            && !host.ends_with('-');
        if !valid {
            return None;
        }
        (host.to_owned(), port)
    };
    let port = match port {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            Some(p.parse::<u16>().ok().filter(|&n| n != 0)?)
        }
        Some(_) => return None,
    };
    Some(match port {
        Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
        _ => format!("{scheme}://{host}"),
    })
}

fn literal_host(origin: &str) -> bool {
    let authority = origin.split_once("://").map_or(origin, |(_, a)| a);
    if let Some(rest) = authority.strip_prefix('[') {
        return rest
            .split_once(']')
            .is_some_and(|(a, _)| a.parse::<std::net::Ipv6Addr>().is_ok());
    }
    let host = authority.split(':').next().unwrap_or("");
    host == "localhost" || host.parse::<std::net::Ipv4Addr>().is_ok()
}

fn is_json(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    let mut parts = value.split(';').map(str::trim);
    if !parts
        .next()
        .is_some_and(|t| t.eq_ignore_ascii_case("application/json"))
    {
        return false;
    }
    parts.all(|param| {
        let Some((name, value)) = param.split_once('=') else {
            return param.is_empty();
        };
        name.trim().eq_ignore_ascii_case("charset")
            && value.trim().trim_matches('"').eq_ignore_ascii_case("utf-8")
    })
}

fn failure(status: StatusCode, code: &'static str) -> Response<Full<Bytes>> {
    let mut response = json(
        status,
        Bytes::from(format!(r#"{{"ok":false,"error":"{code}"}}"#)),
    );
    // The rest of the request may be unread; do not reuse the connection.
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

fn json(status: StatusCode, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, "application/json"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; frame-ancestors 'none'",
        ),
        (
            header::HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}
