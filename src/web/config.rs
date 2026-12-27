use super::*;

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

/// Largest accepted request body (512 KiB, matching `product::MAX_LARGE_REQUEST`
/// so profile avatar uploads up to 256 KiB decoded fit in base64 JSON).
pub const MAX_BODY: usize = crate::product::MAX_LARGE_REQUEST;
/// Rejected bodies up to this size are read and dropped so the client sees the
/// error response; larger ones close the connection without reading.
pub const DISCARD_LIMIT: usize = 4 * MAX_BODY;
/// Default limit on open HTTP and HTTPS connections, shared by both listeners.
pub const DEFAULT_MAX_CONNECTIONS: usize = 1024;
/// Upper bound accepted for `NOISE_WEB_MAX_CONNECTIONS`.
pub const MAX_CONNECTIONS_LIMIT: usize = 4096;
/// Default limit on non-long-poll API handlers running at once, including
/// handlers whose client has already disconnected.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 512;
/// Upper bound accepted for `NOISE_WEB_MAX_IN_FLIGHT`.
pub const MAX_IN_FLIGHT_LIMIT: usize = 2048;
/// Default limit on concurrent unauthenticated (pre-auth) connections from a
/// single direct client IP so one IP cannot slowloris out the whole host.
pub const DEFAULT_MAX_PRE_AUTH_PER_IP: usize = 32;

/// Time allowed to complete a TLS handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time allowed to receive a complete request head, including while idle
/// between keep-alive requests.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Time allowed to receive a complete request body.
pub const BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections are asked to close after this age.
pub const MAX_CONNECTION_AGE: Duration = Duration::from_secs(300);
/// Streaming attachment responses stay alive past [`MAX_CONNECTION_AGE`] as
/// long as bytes are being written; no write progress for this long ends the
/// connection.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// Time in-flight requests get to finish after shutdown begins.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

pub const API_PATH: &str = "/api/v1/request";
pub const ATTACHMENTS_PREFIX: &str = "/api/v1/attachments/";
pub const DOWNLOADS_PREFIX: &str = "/download/";
pub const DOWNLOADS_MANIFEST_PATH: &str = "/download/manifest.json";
pub const HEALTH_PATH: &str = "/health";

pub const ENV_HTTP_ADDR: &str = "NOISE_WEB_HTTP_ADDR";
pub const ENV_HTTPS_ADDR: &str = "NOISE_WEB_HTTPS_ADDR";
pub const ENV_TLS_CERT: &str = "NOISE_WEB_TLS_CERT";
pub const ENV_TLS_KEY: &str = "NOISE_WEB_TLS_KEY";
pub const ENV_MAX_CONNECTIONS: &str = "NOISE_WEB_MAX_CONNECTIONS";
pub const ENV_MAX_IN_FLIGHT: &str = "NOISE_WEB_MAX_IN_FLIGHT";
pub const ENV_MAX_PRE_AUTH_PER_IP: &str = "NOISE_WEB_MAX_PRE_AUTH_PER_IP";
pub const ENV_TRUSTED_PROXIES: &str = "NOISE_WEB_TRUSTED_PROXIES";
pub const ENV_ORIGINS: &str = "NOISE_WEB_ORIGINS";
pub const ENV_PUBLIC_ORIGIN: &str = "NOISE_PUBLIC_ORIGIN";
/// Test harnesses only: `1` serves the browser client with its test hooks on.
pub const ENV_TEST_HOOKS: &str = "NOISE_WEB_TEST_HOOKS";
/// Optional directory of installer downloads served publicly under `/download/`.
pub const ENV_DOWNLOADS_DIR: &str = "NOISE_DOWNLOADS_DIR";
pub(super) const ENV_PREFIX: &str = "NOISE_WEB_";
pub(super) const ENV_KNOWN: [&str; 10] = [
    ENV_HTTP_ADDR,
    ENV_HTTPS_ADDR,
    ENV_TLS_CERT,
    ENV_TLS_KEY,
    ENV_MAX_CONNECTIONS,
    ENV_MAX_IN_FLIGHT,
    ENV_MAX_PRE_AUTH_PER_IP,
    ENV_TRUSTED_PROXIES,
    ENV_ORIGINS,
    ENV_TEST_HOOKS,
];

/// An IP address or CIDR block matching trusted reverse proxies whose peer
/// socket address aggregates many distinct clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let (addr_str, prefix_opt) = match trimmed.split_once('/') {
            Some((a, p)) => (a.trim(), Some(p.trim())),
            None => (trimmed, None),
        };
        let addr: IpAddr = addr_str
            .parse()
            .with_context(|| format!("invalid IP address {addr_str:?}"))?;
        let max_bits = match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        let prefix = match prefix_opt {
            None => max_bits,
            Some(p) => {
                let n: u8 = p
                    .parse()
                    .with_context(|| format!("invalid CIDR prefix {p:?}"))?;
                ensure!(n <= max_bits, "CIDR prefix /{n} exceeds {max_bits} bits");
                n
            }
        };
        Ok(Self { addr, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(cand)) => {
                if self.prefix == 0 {
                    true
                } else {
                    let mask = !0u32 << (32 - self.prefix);
                    (u32::from(net) & mask) == (u32::from(cand) & mask)
                }
            }
            (IpAddr::V6(net), IpAddr::V6(cand)) => {
                if self.prefix == 0 {
                    true
                } else {
                    let mask = !0u128 << (128 - self.prefix);
                    (u128::from(net) & mask) == (u128::from(cand) & mask)
                }
            }
            // Handle IPv4-mapped IPv6 addresses cleanly (e.g. ::ffff:127.0.0.1).
            (IpAddr::V4(_), IpAddr::V6(cand)) => cand
                .to_ipv4_mapped()
                .is_some_and(|v4| self.contains(IpAddr::V4(v4))),
            (IpAddr::V6(net), IpAddr::V4(cand)) => {
                let mapped = cand.to_ipv6_mapped();
                if self.prefix == 0 {
                    true
                } else {
                    let mask = !0u128 << (128 - self.prefix);
                    (u128::from(net) & mask) == (u128::from(mapped) & mask)
                }
            }
        }
    }
}

impl std::fmt::Display for IpNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

pub(super) fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

/// Buckets IPv4 peers by address and IPv6 peers by `/64` prefix so a single
/// IPv6 host cannot evade the per-peer pre-auth connection cap by rotating
/// interface identifiers.
pub(super) fn pre_auth_bucket(ip: IpAddr) -> IpAddr {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            let masked = u128::from(v6) & (!0u128 << 64);
            IpAddr::V6(std::net::Ipv6Addr::from(masked))
        }
    }
}

/// Whether `ip` is a loopback, private (RFC 1918 / IPv6 ULA `fc00::/7`), or
/// link-local address. Exempted by default when `NOISE_WEB_TRUSTED_PROXIES` is
/// unset so Docker/LAN reverse proxies (e.g. Nginx Proxy Manager or HTTP-only
/// proxies on a private network) are never throttled as one client IP.
pub(super) fn is_loopback_or_private(ip: IpAddr) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Marks the client page as served for a test harness. The client honours
/// its test hooks (`window.__noiseTest`) only on a page that carries it.
pub(super) const TEST_HOOKS_MARK: &str = r#"<meta name="noise-test-hooks" content="on">"#;

pub(super) const MAX_HEADERS: usize = 64;
pub(super) const MAX_HEAD_BYTES: usize = 16 * 1024;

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
    /// Unauthenticated (pre-auth) connections allowed at once per direct client
    /// IP (`0` disables the per-IP cap). Connections promote and release their
    /// pre-auth slot as soon as an authenticated request succeeds on them.
    pub max_pre_auth_per_ip: usize,
    /// Reverse proxy IPs or CIDRs exempt from the per-IP pre-auth connection
    /// cap because all clients arrive from the proxy's socket address. When
    /// empty, loopback and private/link-local peers (covering Docker networks
    /// and LAN reverse proxies such as Nginx Proxy Manager or HTTP-only
    /// proxies) are exempt by default while public peers are capped. When
    /// non-empty, only the configured CIDRs are exempt.
    pub trusted_proxies: Vec<IpNet>,
    /// Browser origins allowed to call the API, normalized as
    /// `scheme://host[:port]` without default ports. When empty, a browser
    /// origin must equal the listener's own scheme and `Host`, and that host
    /// must be an IP address or `localhost`. Requests without `Origin` are
    /// non-browser clients and are not origin checked.
    pub allowed_origins: Vec<String>,
    /// Serve the browser client with its test hooks on. Off unless a test
    /// harness sets [`ENV_TEST_HOOKS`]; a production host never honours them.
    pub test_hooks: bool,
    /// Optional directory containing `manifest.json` and installer files
    /// served publicly under `/download/`. When `None` or lacking a readable
    /// `manifest.json`, `/download/*` answers `404`.
    pub downloads_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsConfig {
    pub listen: SocketAddr,
    /// PEM file holding the leaf certificate first, followed by any intermediates.
    pub certificate: PathBuf,
    /// PEM file holding the PKCS#8, PKCS#1 or SEC1 private key for the leaf.
    pub private_key: PathBuf,
}

/// Bootstrap also runs in a separate process with no listener settings.
pub fn parse_origins(origins: &str) -> Result<Vec<String>> {
    let mut allowed = Vec::new();
    for entry in origins.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let origin = normalize_origin(entry).with_context(|| format!(
            "web: {ENV_ORIGINS} entry {entry:?} must be an origin such as https://noise.example.com or https://192.168.1.10:8443"
        ))?;
        if !allowed.contains(&origin) {
            allowed.push(origin);
        }
    }
    Ok(allowed)
}

/// Never derive a credential-bearing URL from a request or a proxy header.
pub fn public_https_origin(origins: &[String]) -> Option<&str> {
    origins.iter().find(|o| o.starts_with("https://")).map(String::as_str)
}

impl WebConfig {
    /// Configuration with the given listeners and default limits.
    pub fn new(http: Option<SocketAddr>, https: Option<HttpsConfig>) -> Self {
        Self {
            http,
            https,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            max_pre_auth_per_ip: DEFAULT_MAX_PRE_AUTH_PER_IP,
            trusted_proxies: Vec::new(),
            allowed_origins: Vec::new(),
            test_hooks: false,
            downloads_dir: None,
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
        let max_pre_auth_per_ip = get(ENV_MAX_PRE_AUTH_PER_IP);
        let trusted_proxies_raw = get(ENV_TRUSTED_PROXIES);
        let origins = get(ENV_ORIGINS).or_else(|| get(ENV_PUBLIC_ORIGIN));
        let test_hooks = get(ENV_TEST_HOOKS);
        let downloads_dir = get(ENV_DOWNLOADS_DIR).map(PathBuf::from);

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
                (ENV_MAX_PRE_AUTH_PER_IP, &max_pre_auth_per_ip),
                (ENV_TRUSTED_PROXIES, &trusted_proxies_raw),
                (ENV_ORIGINS, &origins),
                (ENV_TEST_HOOKS, &test_hooks),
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
        let max_pre_auth_per_ip = match max_pre_auth_per_ip {
            None => DEFAULT_MAX_PRE_AUTH_PER_IP,
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= MAX_CONNECTIONS_LIMIT)
                .with_context(|| {
                    format!(
                        "web: {ENV_MAX_PRE_AUTH_PER_IP} must be a whole number from 0 to {MAX_CONNECTIONS_LIMIT}"
                    )
                })?,
        };
        let mut trusted_proxies = Vec::new();
        for entry in trusted_proxies_raw
            .iter()
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            let net = IpNet::parse(entry).with_context(|| {
                format!(
                    "web: {ENV_TRUSTED_PROXIES} entry {entry:?} must be an IP or CIDR such as 172.16.0.0/12 or 127.0.0.1"
                )
            })?;
            if !trusted_proxies.contains(&net) {
                trusted_proxies.push(net);
            }
        }
        let allowed_origins = parse_origins(origins.as_deref().unwrap_or_default())?;
        let test_hooks = match test_hooks.as_deref() {
            None => false,
            Some("1") => true,
            Some(_) => bail!("web: {ENV_TEST_HOOKS} must be 1 (test harnesses only) or unset"),
        };
        let config = Self {
            http,
            https,
            max_connections,
            max_in_flight,
            max_pre_auth_per_ip,
            trusted_proxies,
            allowed_origins,
            test_hooks,
            downloads_dir,
        };
        config.check()?;
        Ok(Some(config))
    }

    pub(super) fn check(&self) -> Result<()> {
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
        ensure!(
            self.max_pre_auth_per_ip <= MAX_CONNECTIONS_LIMIT,
            "web: max pre-auth connections per IP must be from 0 to {MAX_CONNECTIONS_LIMIT}"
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
            max_pre_auth_per_ip: self.max_pre_auth_per_ip,
            trusted_proxies: self.trusted_proxies.clone().into(),
            origins: self.allowed_origins.clone().into(),
            test_hooks: self.test_hooks,
            downloads: self
                .downloads_dir
                .clone()
                .map(|dir| Arc::new(Downloads::new(dir))),
        })
    }
}

pub(super) fn parse_addr(name: &str, kind: &str, value: &str) -> Result<SocketAddr> {
    let addr: SocketAddr = value.parse()
        .with_context(|| format!("web {kind}: {name} must be an IP address and port, such as 127.0.0.1:8080 or [::1]:8443"))?;
    ensure!(
        addr.port() != 0,
        "web {kind}: {name} must name a fixed port"
    );
    Ok(addr)
}

pub(super) fn tls_acceptor(config: &HttpsConfig) -> Result<(TlsAcceptor, CertificateWindow)> {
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

pub(super) fn load_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_file_iter(path)?.collect::<Result<Vec<_>, _>>()?;
    ensure!(!certs.is_empty(), "no PEM CERTIFICATE block found");
    Ok(certs)
}

pub(super) fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    PrivateKeyDer::from_pem_file(path).map_err(|e| match e {
        rustls::pki_types::pem::Error::NoItemsFound => {
            anyhow::anyhow!("no PEM private key block found")
        }
        other => other.into(),
    })
}
