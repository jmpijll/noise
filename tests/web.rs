//! Loopback tests of the opt-in browser control endpoint (`web`).
//!
//! Every listener binds 127.0.0.1 on an ephemeral port and every wait is
//! bounded. Requests are written as raw HTTP/1.1 so the tests also cover
//! framing the browser does not control, such as chunked bodies.
use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use noise_relay::web::{self, HttpsConfig, WebConfig};
use rustls::pki_types::{CertificateDer, ServerName};
use tempfile::TempDir;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use tokio_rustls::TlsConnector;

const WAIT: Duration = Duration::from_secs(10);
const TEST_LIMIT: Duration = Duration::from_secs(60);
const API: &str = "/api/v1/request";

async fn bounded<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(TEST_LIMIT, work)
        .await
        .context("test exceeded its time limit")?
}

fn lookup(vars: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name| map.get(name).cloned()
}

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn pem(label: &str, der: &[u8]) -> String {
    let body = STANDARD.encode(der);
    let lines: Vec<_> = body
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

/// Self-signed `localhost` certificate written as PEM files.
struct Certificate {
    _dir: TempDir,
    cert: PathBuf,
    key: PathBuf,
    der: CertificateDer<'static>,
}

fn self_signed() -> Certificate {
    let dir = TempDir::new().unwrap();
    let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = dir.path().join("cert.pem");
    let key = dir.path().join("key.pem");
    std::fs::write(&cert, pem("CERTIFICATE", generated.cert.der())).unwrap();
    std::fs::write(
        &key,
        pem("PRIVATE KEY", &generated.signing_key.serialize_der()),
    )
    .unwrap();
    Certificate {
        _dir: dir,
        cert,
        key,
        der: generated.cert.der().clone(),
    }
}

fn https(cert: &Certificate) -> HttpsConfig {
    HttpsConfig {
        listen: loopback(),
        certificate: cert.cert.clone(),
        private_key: cert.key.clone(),
    }
}

/// Handler that answers in the product envelope shape and counts calls.
#[derive(Clone, Default)]
struct Echo {
    calls: Arc<AtomicUsize>,
    delay: Option<Duration>,
}

impl Echo {
    fn handler(
        &self,
    ) -> impl Fn(Vec<u8>) -> std::pin::Pin<Box<dyn Future<Output = Vec<u8>> + Send>>
    + Clone
    + Send
    + Sync
    + 'static {
        let calls = self.calls.clone();
        let delay = self.delay;
        move |body: Vec<u8>| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if let Some(delay) = delay {
                    sleep(delay).await;
                }
                format!(r#"{{"ok":true,"result":{{"bytes":{}}}}}"#, body.len()).into_bytes()
            })
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

struct Running {
    http: Option<SocketAddr>,
    https: Option<SocketAddr>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<()>>,
}

impl Running {
    async fn stop(mut self) -> Result<()> {
        let _ = self.stop.take().unwrap().send(());
        timeout(WAIT, self.task)
            .await
            .context("shutdown timed out")??
    }
}

async fn start(config: WebConfig, echo: &Echo) -> Result<Running> {
    let server = config.bind().await?;
    let (http, https) = (server.http_addr(), server.https_addr());
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.run(echo.handler(), async {
        let _ = stopped.await;
    }));
    Ok(Running {
        http,
        https,
        stop: Some(stop),
        task,
    })
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("JSON response body")
    }
}

fn parse(raw: &[u8], head_request: bool) -> Result<Reply> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("no response head")?;
    let head = std::str::from_utf8(&raw[..split])?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .context("no status line")?
        .split(' ')
        .nth(1)
        .context("no status")?
        .parse()?;
    let headers: Vec<_> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let body = raw[split + 4..].to_vec();
    let reply = Reply {
        status,
        headers,
        body,
    };
    if let Some(len) = reply.header("content-length").filter(|_| !head_request) {
        ensure!(
            reply.body.len() == len.parse::<usize>()?,
            "truncated response body"
        );
    }
    Ok(reply)
}

/// Send raw bytes on a fresh stream and read the response until close.
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    request: &[u8],
) -> Result<Reply> {
    timeout(WAIT, async {
        // The server may answer and close before the whole upload is sent.
        let _ = stream.write_all(request).await;
        let _ = stream.flush().await;
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw).await;
        parse(&raw, request.starts_with(b"HEAD "))
    })
    .await
    .context("HTTP exchange timed out")?
}

async fn http(addr: SocketAddr, request: &[u8]) -> Result<Reply> {
    exchange(TcpStream::connect(addr).await?, request).await
}

fn tls_client(cert: &CertificateDer<'static>) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn https_request(
    addr: SocketAddr,
    cert: &CertificateDer<'static>,
    request: &[u8],
) -> Result<Reply> {
    let tcp = TcpStream::connect(addr).await?;
    let tls = timeout(
        WAIT,
        tls_client(cert).connect(ServerName::try_from("localhost")?, tcp),
    )
    .await??;
    exchange(tls, request).await
}

fn post(body: &[u8], content_type: &str, extra: &str) -> Vec<u8> {
    let mut request = format!(
        "POST {API} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    ).into_bytes();
    request.extend_from_slice(body);
    request
}

fn get(path: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").into_bytes()
}

fn chunked(body: &[u8], chunk: usize) -> Vec<u8> {
    let mut request = format!(
        "POST {API} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n"
    ).into_bytes();
    for part in body.chunks(chunk) {
        request.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
        request.extend_from_slice(part);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"0\r\n\r\n");
    request
}

fn envelope() -> Vec<u8> {
    br#"{"session":null,"request":{"area":"account","command":{"op":"status"}}}"#.to_vec()
}

/// Wait until the server closes an idle connection; returns the elapsed time.
async fn closed_after(mut stream: TcpStream, limit: Duration) -> Result<Duration> {
    let started = Instant::now();
    let mut buf = [0u8; 256];
    loop {
        match timeout(limit, stream.read(&mut buf))
            .await
            .context("server kept the connection open")?
        {
            Ok(0) | Err(_) => return Ok(started.elapsed()),
            Ok(_) => continue,
        }
    }
}

// ---------------------------------------------------------------- configuration

#[test]
fn web_is_off_by_default() -> Result<()> {
    assert_eq!(WebConfig::from_lookup(lookup(&[]))?, None);
    let blank = [
        (web::ENV_HTTP_ADDR, ""),
        (web::ENV_HTTPS_ADDR, "  "),
        (web::ENV_TLS_CERT, ""),
        (web::ENV_TLS_KEY, ""),
    ];
    assert_eq!(WebConfig::from_lookup(lookup(&blank))?, None);
    Ok(())
}

#[test]
fn explicit_listeners_parse() -> Result<()> {
    let http = WebConfig::from_lookup(lookup(&[(web::ENV_HTTP_ADDR, "127.0.0.1:8080")]))?.unwrap();
    assert_eq!(http.http, Some("127.0.0.1:8080".parse()?));
    assert_eq!(http.https, None);
    assert_eq!(http.max_connections, web::DEFAULT_MAX_CONNECTIONS);

    let both = WebConfig::from_lookup(lookup(&[
        (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
        (web::ENV_HTTPS_ADDR, "[::]:8443"),
        (web::ENV_TLS_CERT, "/certs/fullchain.pem"),
        (web::ENV_TLS_KEY, "/certs/key.pem"),
        (web::ENV_MAX_CONNECTIONS, "32"),
    ]))?
    .unwrap();
    let tls = both.https.unwrap();
    assert_eq!(tls.listen, "[::]:8443".parse()?);
    assert_eq!(tls.certificate, Path::new("/certs/fullchain.pem"));
    assert_eq!(tls.private_key, Path::new("/certs/key.pem"));
    assert_eq!(both.max_connections, 32);
    Ok(())
}

#[test]
fn invalid_settings_name_the_listener() {
    let error =
        |vars: &[(&str, &str)]| format!("{:#}", WebConfig::from_lookup(lookup(vars)).unwrap_err());
    let cases: &[(&[(&str, &str)], &str)] = &[
        (&[(web::ENV_HTTP_ADDR, "localhost:8080")], "web HTTP:"),
        (&[(web::ENV_HTTP_ADDR, "127.0.0.1:0")], "web HTTP:"),
        (&[(web::ENV_HTTPS_ADDR, "8443")], "web HTTPS:"),
        (
            &[(web::ENV_HTTPS_ADDR, "127.0.0.1:8443")],
            web::ENV_TLS_CERT,
        ),
        (
            &[
                (web::ENV_HTTPS_ADDR, "127.0.0.1:8443"),
                (web::ENV_TLS_CERT, "c.pem"),
            ],
            web::ENV_TLS_KEY,
        ),
        (
            &[(web::ENV_TLS_CERT, "c.pem"), (web::ENV_TLS_KEY, "k.pem")],
            web::ENV_HTTPS_ADDR,
        ),
        (&[(web::ENV_MAX_CONNECTIONS, "8")], "no web listener"),
        (
            &[
                (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
                (web::ENV_MAX_CONNECTIONS, "0"),
            ],
            web::ENV_MAX_CONNECTIONS,
        ),
        (
            &[
                (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
                (web::ENV_HTTPS_ADDR, "127.0.0.1:8080"),
                (web::ENV_TLS_CERT, "c.pem"),
                (web::ENV_TLS_KEY, "k.pem"),
            ],
            "both use",
        ),
    ];
    for (vars, expected) in cases {
        let message = error(vars);
        assert!(
            message.contains(expected),
            "{vars:?}: {message:?} lacks {expected:?}"
        );
    }
}

#[test]
fn https_material_is_validated_before_serving() {
    let good = self_signed();
    let other = self_signed();
    let dir = TempDir::new().unwrap();
    let garbage = dir.path().join("garbage.pem");
    std::fs::write(&garbage, "not a pem file").unwrap();
    let missing = dir.path().join("missing.pem");

    let check = |cert: &Path, key: &Path| {
        let config = WebConfig {
            http: None,
            https: Some(HttpsConfig {
                listen: loopback(),
                certificate: cert.into(),
                private_key: key.into(),
            }),
            max_connections: 4,
            ..WebConfig::new(None, None)
        };
        config.validate().map_err(|e| format!("{e:#}"))
    };
    assert_eq!(check(&good.cert, &good.key), Ok(()));
    for (cert, key, expected) in [
        (&missing, &good.key, "certificate chain"),
        (&garbage, &good.key, "certificate chain"),
        (&good.cert, &missing, "private key"),
        (&good.cert, &garbage, "private key"),
        (&good.cert, &other.key, "usable pair"),
        (&good.key, &good.key, "certificate chain"),
    ] {
        let message = check(cert, key).unwrap_err();
        assert!(message.starts_with("web HTTPS:"), "{message}");
        assert!(message.contains(expected), "{message} lacks {expected}");
    }
    let none = WebConfig {
        http: None,
        https: None,
        max_connections: 4,
        ..WebConfig::new(None, None)
    };
    assert!(none.validate().is_err());
}

#[tokio::test]
async fn bind_failures_name_the_listener() -> Result<()> {
    bounded(async {
        let occupied = std::net::TcpListener::bind(loopback())?;
        let addr = occupied.local_addr()?;
        let config = WebConfig {
            http: Some(addr),
            https: None,
            max_connections: 4,
            ..WebConfig::new(None, None)
        };
        let message = format!(
            "{:#}",
            config.bind().await.err().context("bind should fail")?
        );
        assert!(message.starts_with("web HTTP: binding"), "{message}");
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------- HTTP

#[tokio::test]
async fn http_routes_and_statuses() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        let server = start(WebConfig { http: Some(loopback()), https: None, max_connections: 16, ..WebConfig::new(None, None) }, &echo).await?;
        let addr = server.http.unwrap();
        assert_eq!(server.https, None);

        let health = http(addr, &get("/health")).await?;
        assert_eq!(health.status, 200);
        assert_eq!(health.json(), serde_json::json!({"ok": true}));
        assert_eq!(health.header("content-type"), Some("application/json"));
        assert_eq!(health.header("cache-control"), Some("no-store"));
        assert_eq!(health.header("x-content-type-options"), Some("nosniff"));
        let head = http(addr, b"HEAD /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await?;
        assert_eq!((head.status, head.body.len()), (200, 0));

        let client = http(addr, &get("/client/")).await?;
        assert_eq!(client.status, 200);
        assert_eq!(client.header("content-type"), Some("text/html; charset=utf-8"));
        assert!(client.header("content-security-policy").unwrap().contains("connect-src 'self'"));
        let asset = http(addr, b"HEAD /client/app.mjs HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await?;
        assert_eq!((asset.status, asset.body.len()), (200, 0));
        let body = envelope();
        let ok = http(addr, &post(&body, "application/json", "")).await?;
        assert_eq!(ok.status, 200);
        assert_eq!(ok.json()["result"]["bytes"], body.len());
        let charset = http(addr, &post(&body, "Application/JSON; charset=UTF-8", "")).await?;
        assert_eq!(charset.status, 200);
        let same_origin = http(addr, &post(&body, "application/json", "Sec-Fetch-Site: same-origin\r\nOrigin: http://localhost\r\n")).await?;
        assert_eq!(same_origin.status, 200);
        assert_eq!(echo.calls(), 3);

        for (request, status, error) in [
            (get(API), 405, "method_not_allowed"),
            (post(b"{}", "application/json", "").replace_path("/health"), 405, "method_not_allowed"),
            (get("/"), 404, "not_found"),
            (get("/admin"), 404, "not_found"),
            (get("/client/missing.js"), 404, "not_found"),
            (get("/client/?token=test"), 400, "query_not_allowed"),
            (post(b"{}", "application/json", "").replace_path("/client/"), 405, "method_not_allowed"),
            (get("/api/v1/media"), 404, "not_found"),
            (get("/api/v1/request/"), 404, "not_found"),
            (get("/health?session=secret"), 400, "query_not_allowed"),
            (post(&body, "application/json", "").replace_path("/api/v1/request?session=secret"), 400, "query_not_allowed"),
            (post(&body, "text/plain", ""), 415, "unsupported_media_type"),
            (post(&body, "application/x-www-form-urlencoded", ""), 415, "unsupported_media_type"),
            (post(&body, "multipart/form-data; boundary=x", ""), 415, "unsupported_media_type"),
            (post(&body, "application/json; charset=latin1", ""), 415, "unsupported_media_type"),
            (post(&body, "application/jsonp", ""), 415, "unsupported_media_type"),
            (post(&body, "application/json", "Content-Encoding: gzip\r\n"), 415, "unsupported_content_encoding"),
            (post(&body, "application/json", "Sec-Fetch-Site: cross-site\r\nOrigin: https://evil.example\r\n"), 403, "cross_origin_forbidden"),
            (post(&body, "application/json", "Sec-Fetch-Site: same-site\r\n"), 403, "cross_origin_forbidden"),
            (post(&body, "application/json", "Origin: null\r\n"), 403, "cross_origin_forbidden"),
        ] {
            let reply = http(addr, &request).await?;
            assert_eq!(reply.status, status, "{}", String::from_utf8_lossy(&request[..40.min(request.len())]));
            assert_eq!(reply.json(), serde_json::json!({"ok": false, "error": error}));
            assert_eq!(reply.header("content-type"), Some("application/json"));
        }
        let allow = http(addr, &get(API)).await?;
        assert_eq!(allow.header("allow"), Some("POST"));
        assert_eq!(echo.calls(), 3, "rejected requests must not reach the handler");

        // CORS preflight gets no grant, and no response sets cookies.
        let preflight = http(addr, format!(
            "OPTIONS {API} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nOrigin: https://evil.example\r\n\
             Access-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type\r\n\r\n"
        ).as_bytes()).await?;
        assert_eq!(preflight.status, 405);
        for reply in [&preflight, &health, &ok] {
            assert!(reply.headers.iter().all(|(k, _)| !k.to_ascii_lowercase().starts_with("access-control-")));
            assert!(reply.header("set-cookie").is_none());
        }

        // Malformed HTTP is answered by the protocol layer, not the handler.
        let garbage = http(addr, b"NOT HTTP\r\n\r\n").await?;
        assert_eq!(garbage.status, 400);
        // The plain listener does not speak TLS.
        assert!(https_request(addr, &self_signed().der, &get("/health")).await.is_err());
        assert_eq!(echo.calls(), 3);
        server.stop().await
    }).await
}

trait ReplacePath {
    fn replace_path(self, path: &str) -> Vec<u8>;
}

impl ReplacePath for Vec<u8> {
    fn replace_path(self, path: &str) -> Vec<u8> {
        let text = String::from_utf8(self).unwrap();
        text.replacen(API, path, 1).into_bytes()
    }
}

#[tokio::test]
async fn keep_alive_serves_sequential_requests() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        let server = start(WebConfig { http: Some(loopback()), https: None, max_connections: 4, ..WebConfig::new(None, None) }, &echo).await?;
        let mut stream = TcpStream::connect(server.http.unwrap()).await?;
        let body = envelope();
        for _ in 0..3 {
            let request = format!(
                "POST {API} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all(request.as_bytes()).await?;
            stream.write_all(&body).await?;
            let mut raw = Vec::new();
            let mut buf = [0u8; 1024];
            while parse(&raw, false).is_err() {
                let n = timeout(WAIT, stream.read(&mut buf)).await??;
                ensure!(n > 0, "connection closed early");
                raw.extend_from_slice(&buf[..n]);
            }
            assert_eq!(parse(&raw, false)?.status, 200);
        }
        assert_eq!(echo.calls(), 3);
        server.stop().await
    }).await
}

// ---------------------------------------------------------------- payload limit

#[tokio::test]
async fn request_bodies_are_limited_to_128_kib() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        let server = start(WebConfig { http: Some(loopback()), https: None, max_connections: 16, ..WebConfig::new(None, None) }, &echo).await?;
        let addr = server.http.unwrap();
        assert_eq!(web::MAX_BODY, 128 * 1024);
        let at_limit = vec![b' '; web::MAX_BODY];
        let over_limit = vec![b' '; web::MAX_BODY + 1];

        // Declared length at the limit is accepted, one byte more is refused
        // before the body is read.
        let reply = http(addr, &post(&at_limit, "application/json", "")).await?;
        assert_eq!((reply.status, reply.json()["result"]["bytes"].as_u64()), (200, Some(web::MAX_BODY as u64)));
        let reply = http(addr, &post(&over_limit, "application/json", "")).await?;
        assert_eq!(reply.status, 413);
        assert_eq!(reply.json(), serde_json::json!({"ok": false, "error": "request_too_large"}));
        let huge = format!(
            "POST {API} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 1099511627776\r\n\r\n"
        );
        assert_eq!(http(addr, huge.as_bytes()).await?.status, 413);

        // Without a length header the streamed byte count is enforced.
        let reply = http(addr, &chunked(&at_limit, 8000)).await?;
        assert_eq!((reply.status, reply.json()["result"]["bytes"].as_u64()), (200, Some(web::MAX_BODY as u64)));
        let reply = http(addr, &chunked(&over_limit, 8000)).await?;
        assert_eq!(reply.status, 413);
        let reply = http(addr, &chunked(&vec![b' '; 4 * web::MAX_BODY], 16 * 1024)).await?;
        assert_eq!(reply.status, 413);

        assert_eq!(echo.calls(), 2, "oversized bodies must not reach the handler");
        server.stop().await
    }).await
}

// ---------------------------------------------------------------- HTTPS

#[tokio::test]
async fn https_checks_the_served_chain_dates_before_listening() -> Result<()> {
    use time::{Duration as Days, OffsetDateTime};
    let now = OffsetDateTime::now_utc();
    let fixture = self_signed();
    let original_pem = std::fs::read_to_string(&fixture.cert)?;
    let cfg = WebConfig::new(None, Some(https(&fixture)));
    let window = cfg
        .bind()
        .await?
        .certificate_window()
        .context("HTTPS window")?;
    assert!(window.valid_now());

    for (from, until, error) in [(-2, -1, "expired"), (1, 2, "becomes valid")] {
        let mut params = rcgen::CertificateParams::new(vec!["localhost".into()])?;
        params.not_before = now + Days::days(from);
        params.not_after = now + Days::days(until);
        let key = rcgen::KeyPair::generate()?;
        let dated = params.self_signed(&key)?;
        std::fs::write(&fixture.key, key.serialize_pem())?;
        for (chain, position) in [(dated.pem(), 0), (original_pem.clone() + &dated.pem(), 1)] {
            std::fs::write(&fixture.cert, chain)?;
            let err = format!(
                "{:#}",
                cfg.bind().await.err().context("accepted unusable chain")?
            );
            assert!(
                err.contains(error) && err.contains(&format!("position {position}")),
                "{err}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn https_with_self_signed_certificate() -> Result<()> {
    bounded(async {
        let cert = self_signed();
        let echo = Echo::default();
        let config = WebConfig {
            http: Some(loopback()),
            https: Some(https(&cert)),
            max_connections: 16,
            ..WebConfig::new(None, None)
        };
        let server = start(config, &echo).await?;
        let (http_addr, tls_addr) = (server.http.unwrap(), server.https.unwrap());
        assert_ne!(http_addr, tls_addr);

        let health = https_request(tls_addr, &cert.der, &get("/health")).await?;
        assert_eq!(
            (health.status, health.json()),
            (200, serde_json::json!({"ok": true}))
        );
        let body = envelope();
        let reply =
            https_request(tls_addr, &cert.der, &post(&body, "application/json", "")).await?;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json()["result"]["bytes"], body.len());
        let too_large = https_request(
            tls_addr,
            &cert.der,
            &chunked(&vec![b' '; web::MAX_BODY + 1], 8000),
        )
        .await?;
        assert_eq!(too_large.status, 413);
        let wrong_type = https_request(tls_addr, &cert.der, &post(&body, "text/plain", "")).await?;
        assert_eq!(wrong_type.status, 415);

        // Both listeners run at once.
        assert_eq!(http(http_addr, &get("/health")).await?.status, 200);

        // A client that does not trust the certificate fails the handshake.
        let untrusted = self_signed();
        assert!(
            https_request(tls_addr, &untrusted.der, &get("/health"))
                .await
                .is_err()
        );
        // Plain HTTP on the TLS port gets no HTTP response.
        let plain = http(tls_addr, &get("/health")).await;
        assert!(plain.is_err(), "TLS listener answered plain HTTP");

        assert_eq!(echo.calls(), 1);
        server.stop().await
    })
    .await
}

// ---------------------------------------------------------------- limits

#[tokio::test]
async fn stalled_handshakes_and_headers_are_closed() -> Result<()> {
    bounded(async {
        let cert = self_signed();
        let echo = Echo::default();
        let config = WebConfig { http: Some(loopback()), https: Some(https(&cert)), max_connections: 16, ..WebConfig::new(None, None) };
        let server = start(config, &echo).await?;
        let limit = web::HANDSHAKE_TIMEOUT.max(web::HEADER_TIMEOUT) + Duration::from_secs(5);

        // TLS: connect and never send a ClientHello.
        let stalled_tls = TcpStream::connect(server.https.unwrap()).await?;
        // HTTP: send a partial request head and stop.
        let mut stalled_head = TcpStream::connect(server.http.unwrap()).await?;
        stalled_head.write_all(b"POST /api/v1/request HTTP/1.1\r\nHost: x\r\n").await?;
        // HTTP: send a head, then only part of the declared body.
        let mut stalled_body = TcpStream::connect(server.http.unwrap()).await?;
        stalled_body.write_all(format!(
            "POST {API} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{"
        ).as_bytes()).await?;

        let (tls, head, body) = tokio::join!(
            closed_after(stalled_tls, limit),
            closed_after(stalled_head, limit),
            closed_after(stalled_body, limit),
        );
        assert!(tls? >= web::HANDSHAKE_TIMEOUT - Duration::from_secs(1));
        assert!(head? >= web::HEADER_TIMEOUT - Duration::from_secs(1));
        assert!(body? >= web::BODY_TIMEOUT - Duration::from_secs(1));
        assert_eq!(echo.calls(), 0);
        server.stop().await
    }).await
}

#[tokio::test]
async fn connection_count_is_bounded() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        let server = start(
            WebConfig {
                http: Some(loopback()),
                https: None,
                max_connections: 1,
                ..WebConfig::new(None, None)
            },
            &echo,
        )
        .await?;
        let addr = server.http.unwrap();
        let holder = TcpStream::connect(addr).await?;
        sleep(Duration::from_millis(200)).await;
        // The second connection is closed without a response.
        let refused = TcpStream::connect(addr).await?;
        closed_after(refused, Duration::from_secs(3)).await?;
        drop(holder);
        // Once the slot frees, requests succeed again.
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(reply) = http(addr, &get("/health")).await
                && reply.status == 200
            {
                break;
            }
            ensure!(Instant::now() < deadline, "slot was not released");
            sleep(Duration::from_millis(50)).await;
        }
        server.stop().await
    })
    .await
}

#[tokio::test]
async fn shutdown_drains_in_flight_requests_and_stops_listening() -> Result<()> {
    bounded(async {
        let echo = Echo {
            delay: Some(Duration::from_millis(500)),
            ..Default::default()
        };
        let server = start(
            WebConfig {
                http: Some(loopback()),
                https: None,
                max_connections: 4,
                ..WebConfig::new(None, None)
            },
            &echo,
        )
        .await?;
        let addr = server.http.unwrap();
        let in_flight =
            tokio::spawn(
                async move { http(addr, &post(&envelope(), "application/json", "")).await },
            );
        let deadline = Instant::now() + WAIT;
        while echo.calls() == 0 {
            ensure!(
                Instant::now() < deadline,
                "request never reached the handler"
            );
            sleep(Duration::from_millis(10)).await;
        }
        server.stop().await?;
        let reply = in_flight.await??;
        assert_eq!(reply.status, 200, "in-flight request was cut off");
        assert!(
            TcpStream::connect(addr).await.is_err(),
            "listener still accepts after shutdown"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn dropping_serve_closes_listeners() -> Result<()> {
    bounded(async {
        let probe = std::net::TcpListener::bind(loopback())?;
        let addr = probe.local_addr()?;
        drop(probe);
        let echo = Echo::default();
        let serving = tokio::spawn(web::serve(
            WebConfig {
                http: Some(addr),
                https: None,
                max_connections: 4,
                ..WebConfig::new(None, None)
            },
            echo.handler(),
        ));
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(reply) = http(addr, &get("/health")).await
                && reply.status == 200
            {
                break;
            }
            ensure!(!serving.is_finished(), "serve exited early");
            ensure!(Instant::now() < deadline, "serve never answered");
            sleep(Duration::from_millis(50)).await;
        }
        serving.abort();
        let _ = serving.await;
        assert!(
            TcpStream::connect(addr).await.is_err(),
            "listener still open after cancellation"
        );
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------- origins and handler cap

/// API request with an explicit `Host` (or none) and extra header lines.
fn api_request(host: Option<&str>, extra: &str) -> Vec<u8> {
    let body = envelope();
    let host = host.map(|h| format!("Host: {h}\r\n")).unwrap_or_default();
    let mut request = format!(
        "POST {API} HTTP/1.1\r\n{host}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    ).into_bytes();
    request.extend_from_slice(&body);
    request
}

#[test]
fn origin_and_in_flight_settings_parse() -> Result<()> {
    let config = WebConfig::from_lookup(lookup(&[
        (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
        (
            web::ENV_ORIGINS,
            "HTTPS://Noise.Example.com:443, https://192.168.1.10:8443,https://noise.example.com",
        ),
        (web::ENV_MAX_IN_FLIGHT, "8"),
    ]))?
    .unwrap();
    assert_eq!(
        config.allowed_origins,
        ["https://noise.example.com", "https://192.168.1.10:8443"]
    );
    assert_eq!(config.max_in_flight, 8);
    let defaults =
        WebConfig::from_lookup(lookup(&[(web::ENV_HTTP_ADDR, "127.0.0.1:8080")]))?.unwrap();
    assert_eq!(
        (defaults.max_in_flight, defaults.allowed_origins.len()),
        (web::DEFAULT_MAX_IN_FLIGHT, 0)
    );

    for value in [
        "https://noise.example.com/",
        "https://user@noise.example.com",
        "null",
        "*",
        "ftp://noise.example.com",
        "https://noise.example.com:0",
    ] {
        let vars = [
            (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
            (web::ENV_ORIGINS, value),
        ];
        let message = format!("{:#}", WebConfig::from_lookup(lookup(&vars)).unwrap_err());
        assert!(message.contains(web::ENV_ORIGINS), "{value}: {message}");
    }
    for vars in [
        &[
            (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
            (web::ENV_MAX_IN_FLIGHT, "0"),
        ][..],
        &[(web::ENV_ORIGINS, "https://noise.example.com")][..],
        &[(web::ENV_MAX_IN_FLIGHT, "4")][..],
    ] {
        assert!(WebConfig::from_lookup(lookup(vars)).is_err(), "{vars:?}");
    }
    let unnormalized = WebConfig {
        allowed_origins: vec!["HTTPS://X.example".into()],
        ..WebConfig::new(Some(loopback()), None)
    };
    assert!(unnormalized.validate().is_err());
    Ok(())
}

#[tokio::test]
async fn foreign_origins_are_refused_without_fetch_metadata() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        let server = start(WebConfig::new(Some(loopback()), None), &echo).await?;
        let addr = server.http.unwrap();
        let own = format!("127.0.0.1:{}", addr.port());

        let allowed: Vec<(Option<String>, String)> = vec![
            (Some(own.clone()), String::new()), // non-browser client
            (Some(own.clone()), format!("Origin: http://{own}\r\n")),
            (Some(own.clone()), format!("Origin: HTTP://127.0.0.1:{}\r\n", addr.port())),
            (Some("localhost:8080".into()), "Origin: http://localhost:8080\r\n".into()),
            (Some("[::1]:8080".into()), "Origin: http://[::1]:8080\r\n".into()),
            (Some("localhost".into()), "Origin: http://localhost:80\r\n".into()), // default port
        ];
        for (host, extra) in &allowed {
            let reply = http(addr, &api_request(host.as_deref(), extra)).await?;
            assert_eq!(reply.status, 200, "{host:?} {extra:?}");
        }
        let refused: Vec<(Option<String>, String)> = vec![
            (Some(own.clone()), "Origin: https://evil.example\r\n".into()),
            (Some(own.clone()), "Origin: null\r\n".into()),
            // Wrong scheme for this listener.
            (Some(own.clone()), format!("Origin: https://{own}\r\n")),
            (Some(own.clone()), format!("Origin: http://127.0.0.1:{}\r\n", addr.port() ^ 1)),
            (Some(own.clone()), format!("Origin: http://{own}/path\r\n")),
            (Some(own.clone()), format!("Origin: http://{own}\r\nOrigin: http://{own}\r\n")),
            // DNS rebinding: Origin matches Host, but Host is a name.
            (Some("rebind.example:8080".into()), "Origin: http://rebind.example:8080\r\n".into()),
            // No Host to compare against.
            (None, format!("Origin: http://{own}\r\n")),
            // Forwarded headers are not trusted.
            (Some(own.clone()), "Origin: https://evil.example\r\nX-Forwarded-Host: evil.example\r\nX-Forwarded-Proto: https\r\n".into()),
            (Some(own.clone()), "Origin: https://evil.example\r\nForwarded: host=evil.example;proto=https\r\n".into()),
        ];
        for (host, extra) in &refused {
            let reply = http(addr, &api_request(host.as_deref(), extra)).await?;
            assert_eq!(reply.status, 403, "{host:?} {extra:?}");
            assert_eq!(reply.json(), serde_json::json!({"ok": false, "error": "cross_origin_forbidden"}));
        }
        assert_eq!(echo.calls(), allowed.len());
        // Health stays public for any origin.
        let health = format!("GET /health HTTP/1.1\r\nHost: {own}\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n");
        assert_eq!(http(addr, health.as_bytes()).await?.status, 200);
        server.stop().await
    }).await
}

#[tokio::test]
async fn reverse_proxy_origins_are_explicit() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        // A TLS proxy forwards https://noise.example.com to this plain listener.
        let config = WebConfig {
            allowed_origins: vec!["https://noise.example.com".into()],
            ..WebConfig::new(Some(loopback()), None)
        };
        let server = start(config, &echo).await?;
        let addr = server.http.unwrap();
        let own = format!("127.0.0.1:{}", addr.port());
        let own_origin = format!("http://{own}");
        for (host, origin, status) in [
            (own.as_str(), "https://noise.example.com", 200), // proxy rewrote Host
            ("noise.example.com", "https://noise.example.com", 200), // proxy kept Host
            (own.as_str(), "https://NOISE.example.com:443", 200),
            (own.as_str(), "http://noise.example.com", 403),
            (own.as_str(), "https://noise.example.com:8443", 403),
            (own.as_str(), "https://evil.example", 403),
            ("evil.example", "https://evil.example", 403),
            // The allowlist replaces the default same-host rule.
            (own.as_str(), own_origin.as_str(), 403),
        ] {
            let forwarded = origin.split("//").nth(1).unwrap();
            let extra = format!(
                "Origin: {origin}\r\nX-Forwarded-Host: {forwarded}\r\nX-Forwarded-Proto: https\r\n"
            );
            let reply = http(addr, &api_request(Some(host), &extra)).await?;
            assert_eq!(reply.status, status, "{host} {origin}");
        }
        assert_eq!(
            http(addr, &api_request(Some(&own), "")).await?.status,
            200,
            "non-browser client"
        );
        // Fetch Metadata still applies on top of an allowed Origin.
        let reply = http(
            addr,
            &api_request(
                Some(&own),
                "Origin: https://noise.example.com\r\nSec-Fetch-Site: cross-site\r\n",
            ),
        )
        .await?;
        assert_eq!(reply.status, 403);
        server.stop().await
    })
    .await
}

#[tokio::test]
async fn https_listener_requires_https_origin() -> Result<()> {
    bounded(async {
        let cert = self_signed();
        let echo = Echo::default();
        let server = start(WebConfig::new(None, Some(https(&cert))), &echo).await?;
        let addr = server.https.unwrap();
        let host = format!("localhost:{}", addr.port());
        let ok = https_request(
            addr,
            &cert.der,
            &api_request(Some(&host), &format!("Origin: https://{host}\r\n")),
        )
        .await?;
        assert_eq!(ok.status, 200);
        let wrong = https_request(
            addr,
            &cert.der,
            &api_request(Some(&host), &format!("Origin: http://{host}\r\n")),
        )
        .await?;
        assert_eq!(wrong.status, 403);
        server.stop().await
    })
    .await
}

#[tokio::test]
async fn detached_handlers_are_capped() -> Result<()> {
    bounded(async {
        let echo = Echo {
            delay: Some(Duration::from_secs(2)),
            ..Default::default()
        };
        let config = WebConfig {
            max_in_flight: 1,
            ..WebConfig::new(Some(loopback()), None)
        };
        let server = start(config, &echo).await?;
        let addr = server.http.unwrap();

        // Start a request and hang up while its handler runs.
        let mut abandoned = TcpStream::connect(addr).await?;
        abandoned.write_all(&api_request(Some("x"), "")).await?;
        let deadline = Instant::now() + WAIT;
        while echo.calls() == 0 {
            ensure!(
                Instant::now() < deadline,
                "request never reached the handler"
            );
            sleep(Duration::from_millis(10)).await;
        }
        drop(abandoned);

        // The detached handler still holds the only slot.
        let busy = http(addr, &api_request(Some("x"), "")).await?;
        assert_eq!(busy.status, 503);
        assert_eq!(
            busy.json(),
            serde_json::json!({"ok": false, "error": "server_busy"})
        );
        assert_eq!(busy.header("retry-after"), Some("1"));
        assert_eq!(
            echo.calls(),
            1,
            "a refused request must not start a handler"
        );
        // Health is not gated by handler capacity.
        assert_eq!(http(addr, &get("/health")).await?.status, 200);

        // Once it finishes, requests are served again.
        let deadline = Instant::now() + WAIT;
        loop {
            let reply = http(addr, &api_request(Some("x"), "")).await?;
            if reply.status == 200 {
                break;
            }
            assert_eq!(reply.status, 503);
            ensure!(Instant::now() < deadline, "handler slot was not released");
            sleep(Duration::from_millis(100)).await;
        }
        server.stop().await
    })
    .await
}
