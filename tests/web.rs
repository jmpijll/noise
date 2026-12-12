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

use anyhow::{Context, Result, bail, ensure};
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

/// The client page carries the test-hooks mark only from a host a test
/// harness configured (`NOISE_WEB_TEST_HOOKS=1`); the setting is off by
/// default, accepts only `1` and needs a listener.
#[tokio::test]
async fn test_hooks_mark_the_client_page_only_when_configured() -> Result<()> {
    bounded(async {
        const MARK: &str = r#"<meta name="noise-test-hooks" content="on">"#;
        let http_only = [(web::ENV_HTTP_ADDR, "127.0.0.1:8080")];
        assert!(!WebConfig::from_lookup(lookup(&http_only))?.unwrap().test_hooks);
        assert!(!WebConfig::new(Some(loopback()), None).test_hooks);
        let on = [http_only[0], (web::ENV_TEST_HOOKS, "1")];
        assert!(WebConfig::from_lookup(lookup(&on))?.unwrap().test_hooks);
        for value in ["0", "true", "yes"] {
            let vars = [http_only[0], (web::ENV_TEST_HOOKS, value)];
            assert!(WebConfig::from_lookup(lookup(&vars)).is_err(), "{value}");
        }
        assert!(WebConfig::from_lookup(lookup(&[(web::ENV_TEST_HOOKS, "1")])).is_err());

        let echo = Echo::default();
        for test_hooks in [false, true] {
            let config = WebConfig { test_hooks, ..WebConfig::new(Some(loopback()), None) };
            let server = start(config, &echo).await?;
            let page = http(server.http.unwrap(), &get("/client/")).await?;
            assert_eq!(page.status, 200);
            let html = String::from_utf8(page.body)?;
            assert_eq!(html.contains(MARK), test_hooks, "test_hooks={test_hooks}");
            if test_hooks {
                assert!(html.contains(&format!("<head>{MARK}")), "first in the head");
            }
            let script = http(server.http.unwrap(), &get("/client/app.mjs")).await?;
            assert!(!String::from_utf8(script.body)?.contains(MARK));
        }
        Ok(())
    })
    .await
}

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

        for path in ["/", "/client"] {
            let redir = http(addr, &get(path)).await?;
            assert_eq!(redir.status, 302, "expected redirect for {path}");
            assert_eq!(redir.header("location"), Some("/client/"));
            assert_eq!(redir.header("strict-transport-security"), None);
        }

        for (request, status, error) in [
            (get(API), 405, "method_not_allowed"),
            (post(b"{}", "application/json", "").replace_path("/health"), 405, "method_not_allowed"),
            (post(b"{}", "application/json", "").replace_path("/"), 405, "method_not_allowed"),
            (post(b"{}", "application/json", "").replace_path("/client"), 405, "method_not_allowed"),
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

// The web app (UX work package 13): manifest, home-screen icons and the
// service worker, with their types; the worker may only fetch its origin.
#[tokio::test]
async fn web_app_files() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        let server = start(WebConfig { http: Some(loopback()), https: None, max_connections: 16, ..WebConfig::new(None, None) }, &echo).await?;
        let addr = server.http.unwrap();

        let page = http(addr, &get("/client/")).await?;
        assert_eq!(page.status, 200);
        assert_eq!(page.header("cache-control"), Some("no-store"));
        assert_eq!(page.header("x-content-type-options"), Some("nosniff"));
        let csp = page.header("content-security-policy").unwrap();
        assert!(csp.contains("manifest-src 'self'"), "{csp}");
        // Frames: only the Windows app's bundled picker origin.
        assert!(csp.contains("; frame-src https://picker.noise.invalid; "), "{csp}");
        // Scripts from this host, local WebAssembly compilation, and the
        // page's one inline script (its shell fallback) by hash.
        let scripts = csp.split("; ").find(|d| d.starts_with("script-src ")).unwrap();
        assert!(scripts.starts_with("script-src 'self' 'wasm-unsafe-eval' 'sha256-") && scripts.matches(' ').count() == 3, "{csp}");
        let html = String::from_utf8(page.body.clone())?;
        let script_start = html.find("<script>").unwrap() + "<script>".len();
        let script_end = script_start + html[script_start..].find("</script>").unwrap();
        let normalized_script = html[script_start..script_end].replace("\r\n", "\n").replace('\r', "\n");
        let expected_hash = STANDARD.encode(ring::digest::digest(&ring::digest::SHA256, normalized_script.as_bytes()).as_ref());
        assert_eq!(scripts, format!("script-src 'self' 'wasm-unsafe-eval' 'sha256-{expected_hash}'"), "{csp}");

        let build = html.split(r#"<meta name="noise-build" content=""#).nth(1).and_then(|rest| rest.split('"').next()).unwrap().to_owned();
        assert_eq!(build.len(), 16, "{build}");
        assert!(build.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{build}");
        let at = |path: &str| format!("/client/v/{build}{path}");
        for needle in [
            format!(r#"rel="manifest" href="{}""#, at("/client/manifest.webmanifest")),
            r#"rel="apple-touch-icon""#.to_owned(),
            "viewport-fit=cover".to_owned(),
            format!(r#"src="{}""#, at("/client/pwa.mjs")),
        ] {
            assert!(html.contains(&needle), "{needle}");
        }
        // Rewrite completeness: every root-relative href/src in the served page is
        // addressed under this build and resolves to HTTP 200.
        let mut page_refs = Vec::new();
        for attr in ["href=\"/", "src=\"/"] {
            let mut rest = html.as_str();
            while let Some(pos) = rest.find(attr) {
                let after = &rest[pos + attr.len() - 1..];
                let end = after.find('"').unwrap();
                page_refs.push(&after[..end]);
                rest = &after[end + 1..];
            }
        }
        assert!(page_refs.len() >= 12, "{page_refs:?}");
        let version_prefix = format!("/client/v/{build}/");
        for href in &page_refs {
            assert!(href.starts_with(&version_prefix), "unversioned page reference: {href}");
            let r = http(addr, &get(href)).await?;
            assert_eq!(r.status, 200, "{href}");
        }

        let manifest_versioned = http(addr, &get(&at("/client/manifest.webmanifest"))).await?;
        let manifest_plain = http(addr, &get("/client/manifest.webmanifest")).await?;
        for reply in [&manifest_versioned, &manifest_plain] {
            assert_eq!(reply.status, 200);
            assert_eq!(reply.header("content-type"), Some("application/manifest+json"));
        }
        assert_eq!(manifest_versioned.body, manifest_plain.body);
        let manifest = manifest_versioned.json();
        assert_eq!(manifest["id"], "/client/");
        assert_eq!(manifest["start_url"], "/client/");
        assert_eq!(manifest["scope"], "/client/");
        assert_eq!(manifest["display"], "standalone");
        for key in ["id", "start_url", "scope"] {
            let url = manifest[key].as_str().unwrap();
            assert_eq!(http(addr, &get(url)).await?.status, 200, "manifest {key}: {url}");
        }
        // Every shell asset URL in the served manifest resolves to 200 under the current version.
        fn collect_manifest_srcs<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
            match value {
                serde_json::Value::Object(map) => {
                    for (k, v) in map {
                        if k == "src" {
                            if let Some(s) = v.as_str() {
                                out.push(s);
                            }
                        } else {
                            collect_manifest_srcs(v, out);
                        }
                    }
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        collect_manifest_srcs(item, out);
                    }
                }
                _ => {}
            }
        }
        let mut manifest_srcs = Vec::new();
        collect_manifest_srcs(&manifest, &mut manifest_srcs);
        assert_eq!(manifest_srcs.len(), 3, "{manifest_srcs:?}");
        for src in &manifest_srcs {
            assert!(
                src.starts_with(&version_prefix),
                "unversioned manifest asset URL: {src}"
            );
            let r = http(addr, &get(src)).await?;
            assert_eq!(r.status, 200, "{src}");
        }
        let icons = manifest["icons"].as_array().unwrap();
        assert!(icons.iter().any(|i| i["purpose"] == "maskable"));
        for icon in icons {
            let src = icon["src"].as_str().unwrap();
            assert!(src.starts_with(&version_prefix), "{src}");
            let reply = http(addr, &get(src)).await?;
            assert_eq!((reply.status, reply.header("content-type")), (200, Some("image/png")), "{src}");
            assert_eq!(&reply.body[..8], b"\x89PNG\r\n\x1a\n", "{src}");
            let side = |at: usize| u32::from_be_bytes(reply.body[at..at + 4].try_into().unwrap());
            let want: u32 = icon["sizes"].as_str().unwrap().split('x').next().unwrap().parse()?;
            assert_eq!((side(16), side(20)), (want, want), "{src}");
        }
        for (path, size) in [
            ("/client/icon-192.png", 192),
            ("/client/icon-512.png", 512),
            ("/client/icon-maskable-512.png", 512),
            ("/client/apple-touch-icon.png", 180),
        ] {
            let icon = http(addr, &get(path)).await?;
            assert_eq!((icon.status, icon.header("content-type")), (200, Some("image/png")), "{path}");
            assert_eq!(&icon.body[..8], b"\x89PNG\r\n\x1a\n", "{path}");
            let side = |at: usize| u32::from_be_bytes(icon.body[at..at + 4].try_into().unwrap());
            assert_eq!((side(16), side(20)), (size, size), "{path}");
        }

        let worker = http(addr, &get("/client/sw.js")).await?;
        assert_eq!(worker.status, 200);
        assert_eq!(worker.header("content-type"), Some("text/javascript; charset=utf-8"));
        assert_eq!(worker.header("cache-control"), Some("no-store"));
        assert_eq!(worker.header("content-security-policy"), Some("default-src 'none'; connect-src 'self'"));
        let script = String::from_utf8(worker.body)?;
        let first = script.lines().next().unwrap();
        let shell: serde_json::Value = serde_json::from_str(first.strip_prefix("self.NOISE_SHELL = ").unwrap().strip_suffix(';').unwrap())?;
        assert_eq!(shell["version"].as_str(), Some(build.as_str()), "the page and the worker name one build");
        let files: Vec<&str> = shell["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
        assert!(files.contains(&"/client/") && files.contains(&"/client/manifest.webmanifest"));
        assert!(!files.contains(&"/client/sw.js"), "the worker is not part of its own shell");
        // Every shell file is served at this build's address (the page at its
        // own) with the bytes its hash names; no API path is in the list.
        // Another build's address is not found: a page or cache of one
        // release is never given another's file.
        let other = if build.starts_with('0') { "1" } else { "0" }.repeat(16);
        for file in &files {
            assert!(file.starts_with("/client/") || *file == "/offline.mjs", "{file}");
            let address = if *file == "/client/" { file.to_string() } else { at(file) };
            let served = http(addr, &get(&address)).await?;
            assert_eq!(served.status, 200, "{address}");
            let expected_cc = if *file == "/client/" {
                "no-store"
            } else {
                "public, max-age=31536000, immutable"
            };
            assert_eq!(served.header("cache-control"), Some(expected_cc), "{address}");
            assert_eq!(served.header("x-content-type-options"), Some("nosniff"), "{address}");
            let hash: String = ring::digest::digest(&ring::digest::SHA256, &served.body).as_ref().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(shell["hashes"][*file].as_str(), Some(hash.as_str()), "{file}");
            if *file != "/client/" {
                let head = http(addr, format!("HEAD {address} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes()).await?;
                assert_eq!((head.status, head.body.len()), (200, 0), "HEAD {address}");
                let wrong_build = http(addr, &get(&format!("/client/v/{other}{file}"))).await?;
                assert_eq!(wrong_build.status, 404, "{file}");
                assert_eq!(wrong_build.json(), serde_json::json!({"ok": false, "error": "not_found"}));
                // Unversioned, as pages of older releases ask (stays no-store).
                let unversioned = http(addr, &get(file)).await?;
                assert_eq!(unversioned.header("cache-control"), Some("no-store"), "{file}");
                assert_eq!(unversioned.body, served.body, "{file}");
            }
        }
        assert_eq!(shell["hashes"].as_object().unwrap().len(), files.len());
        // Method and query handling on versioned files.
        let versioned_post = http(addr, &post(b"{}", "application/json", "").replace_path(&at("/client/app.mjs"))).await?;
        assert_eq!(versioned_post.status, 405);
        assert_eq!(versioned_post.header("allow"), Some("GET, HEAD"));
        assert_eq!(http(addr, &get(&format!("{}?v=1", at("/client/app.mjs")))).await?.status, 400);
        assert_eq!(http(addr, &get(&format!("{}?", at("/client/app.mjs")))).await?.status, 400);
        // Invalid versioned addresses are 404 not_found.
        let mut not_found_addrs = vec![
            at("/client/"),
            at("/client/sw.js"),
            at("/client/missing.mjs"),
            "/client/v/".to_owned(),
            format!("/client/v/{build}"),
            format!("/client/v/{build}/"),
            format!("/client/v/{}/client/app.mjs", &build[..15]),
        ];
        let upper = build.to_ascii_uppercase();
        if upper != build {
            not_found_addrs.push(format!("/client/v/{upper}/client/app.mjs"));
        }
        for address in not_found_addrs {
            let r = http(addr, &get(&address)).await?;
            assert_eq!(r.status, 404, "{address}");
            assert_eq!(r.json(), serde_json::json!({"ok": false, "error": "not_found"}));
        }
        // Any query, an empty one too, is refused: the worker answers neither.
        assert_eq!(http(addr, &get("/client/sw.js?v=2")).await?.status, 400);
        assert_eq!(http(addr, &get("/client/?")).await?.status, 400);
        assert_eq!(echo.calls(), 0);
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
async fn request_bodies_are_limited_to_512_kib() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        let server = start(WebConfig { http: Some(loopback()), https: None, max_connections: 16, ..WebConfig::new(None, None) }, &echo).await?;
        let addr = server.http.unwrap();
        assert_eq!(web::MAX_BODY, 512 * 1024);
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
        // An over-cap connection receives HTTP 503 + Retry-After and closes.
        let over_cap = http(addr, &get("/health")).await?;
        assert_eq!(over_cap.status, 503);
        assert_eq!(over_cap.header("retry-after"), Some("1"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&over_cap.body)?,
            serde_json::json!({"ok": false, "error": "server_busy"})
        );
        // Even an idle over-cap socket is closed promptly after the 503.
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

// ---------------------------------------------------------------- Docker build context guard

/// One `include_bytes!` / `include_str!` input as the guard reads it.
#[derive(Debug, PartialEq)]
enum Embedded {
    /// A literal path, relative to the including file.
    Relative(String),
    /// `concat!(env!("CARGO_MANIFEST_DIR"), "...")`: relative to the crate root.
    Manifest(String),
    /// An argument the guard cannot resolve; it fails rather than skip it.
    Unread(String),
}

/// Extract every `include_bytes!(...)` and `include_str!(...)` input from a
/// Rust source file, skipping comments and string/char literals so tests or
/// doc strings cannot produce false positives. Literals decode as UTF-8 with
/// Rust's escapes; `concat!` of literals and `env!("CARGO_MANIFEST_DIR")` is
/// resolved; anything else is reported as unread, never skipped.
fn extract_include_paths(source: &str) -> Vec<Embedded> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut out = Vec::new();

    fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
        let len = bytes.len();
        loop {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                let mut depth = 1usize;
                while i + 1 < len && depth > 0 {
                    if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            return i;
        }
    }

    fn read_string_literal(bytes: &[u8], i: usize) -> Option<(String, usize)> {
        let len = bytes.len();
        if i >= len {
            return None;
        }
        if bytes[i] == b'"' {
            let mut j = i + 1;
            // Raw bytes, decoded as UTF-8 at the end: a multi-byte character
            // is one character, not one per byte.
            let mut s: Vec<u8> = Vec::new();
            while j < len {
                if bytes[j] == b'\\' && j + 1 < len {
                    let mut push = |c: char| s.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                    match bytes[j + 1] {
                        b'n' => push('\n'),
                        b'r' => push('\r'),
                        b't' => push('\t'),
                        b'0' => push('\0'),
                        b'\\' => push('\\'),
                        b'"' => push('"'),
                        b'\'' => push('\''),
                        b'x' if j + 3 < len => {
                            let hex = std::str::from_utf8(&bytes[j + 2..j + 4]).ok()?;
                            push(char::from(u8::from_str_radix(hex, 16).ok()?));
                            j += 4;
                            continue;
                        }
                        b'u' if bytes.get(j + 2) == Some(&b'{') => {
                            let close = j + 3 + bytes[j + 3..].iter().position(|&b| b == b'}')?;
                            let hex = std::str::from_utf8(&bytes[j + 3..close]).ok()?.replace('_', "");
                            push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                            j = close + 1;
                            continue;
                        }
                        // A line continuation: the newline and the next
                        // line's leading whitespace are not in the string.
                        b'\n' | b'\r' => {
                            j += 1;
                            while j < len && bytes[j].is_ascii_whitespace() {
                                j += 1;
                            }
                            continue;
                        }
                        _ => return None,
                    }
                    j += 2;
                } else if bytes[j] == b'"' {
                    return Some((String::from_utf8(s).ok()?, j + 1));
                } else {
                    s.push(bytes[j]);
                    j += 1;
                }
            }
            return None;
        }
        if bytes[i] == b'r' {
            let mut hashes = 0usize;
            let mut j = i + 1;
            while j < len && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                j += 1;
                let start = j;
                while j < len {
                    if bytes[j] == b'"' {
                        let mut k = j + 1;
                        let mut seen = 0usize;
                        while k < len && seen < hashes && bytes[k] == b'#' {
                            seen += 1;
                            k += 1;
                        }
                        if seen == hashes {
                            let s = std::str::from_utf8(&bytes[start..j]).ok()?.to_owned();
                            return Some((s, k));
                        }
                    }
                    j += 1;
                }
            }
        }
        None
    }

    fn read_ident(bytes: &[u8], i: usize) -> Option<(&str, usize)> {
        let start = i;
        let mut j = i;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
        if j == start || bytes[start].is_ascii_digit() {
            return None;
        }
        Some((std::str::from_utf8(&bytes[start..j]).ok()?, j))
    }

    /// `name!(` at `i`: the index just past the opening delimiter.
    fn macro_open(bytes: &[u8], i: usize, name: &str) -> Option<usize> {
        let (ident, j) = read_ident(bytes, i)?;
        if ident != name {
            return None;
        }
        let j = skip_ws_and_comments(bytes, j);
        if bytes.get(j) != Some(&b'!') {
            return None;
        }
        let j = skip_ws_and_comments(bytes, j + 1);
        matches!(bytes.get(j), Some(b'(' | b'[' | b'{')).then_some(j + 1)
    }

    /// The argument of an include macro whose contents start at `i`, and
    /// where it ends (the closing delimiter).
    fn read_include_arg(bytes: &[u8], i: usize) -> Option<(Embedded, usize)> {
        let j = skip_ws_and_comments(bytes, i);
        if let Some((path, next)) = read_string_literal(bytes, j) {
            return Some((Embedded::Relative(path), next));
        }
        let mut j = macro_open(bytes, j, "concat")?;
        let (mut manifest, mut parts) = (false, String::new());
        let mut first = true;
        loop {
            j = skip_ws_and_comments(bytes, j);
            match bytes.get(j)? {
                b')' | b']' | b'}' => break,
                b',' => {
                    j += 1;
                    continue;
                }
                _ => {}
            }
            if let Some((part, next)) = read_string_literal(bytes, j) {
                parts.push_str(&part);
                j = next;
            } else {
                let k = macro_open(bytes, j, "env")?;
                let k = skip_ws_and_comments(bytes, k);
                let (var, next) = read_string_literal(bytes, k)?;
                let next = skip_ws_and_comments(bytes, next);
                if !first || var != "CARGO_MANIFEST_DIR" || !matches!(bytes.get(next), Some(b')' | b']' | b'}')) {
                    return None;
                }
                manifest = true;
                j = next + 1;
            }
            first = false;
        }
        Some((
            if manifest { Embedded::Manifest(parts) } else { Embedded::Relative(parts) },
            j + 1,
        ))
    }

    while i < len {
        // Comments.
        if i + 1 < len && bytes[i] == b'/' && (bytes[i + 1] == b'/' || bytes[i + 1] == b'*') {
            i = skip_ws_and_comments(bytes, i);
            continue;
        }
        // Byte/raw string literals.
        if bytes[i] == b'b'
            && i + 1 < len
            && (bytes[i + 1] == b'"' || bytes[i + 1] == b'r')
            && let Some((_, next)) = read_string_literal(bytes, i + 1)
        {
            i = next;
            continue;
        }
        if (bytes[i] == b'"'
            || (bytes[i] == b'r' && i + 1 < len && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#')))
            && let Some((_, next)) = read_string_literal(bytes, i)
        {
            i = next;
            continue;
        }
        // Char / byte literals (avoid eating lifetimes like `'a`).
        if bytes[i] == b'\'' && i + 2 < len {
            if bytes[i + 1] == b'\\' {
                let mut j = i + 3;
                while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' {
                    j += 1;
                }
                if j < len && bytes[j] == b'\'' {
                    i = j + 1;
                    continue;
                }
            } else if bytes[i + 2] == b'\'' {
                i += 3;
                continue;
            }
        }
        // Identifiers.
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &source[start..i];
            if (ident == "include_bytes" || ident == "include_str")
                && let Some(open) = macro_open(bytes, start, ident)
            {
                match read_include_arg(bytes, open) {
                    Some((embedded, next)) => {
                        out.push(embedded);
                        i = next;
                    }
                    None => {
                        let end = (open + 80).min(len);
                        out.push(Embedded::Unread(String::from_utf8_lossy(&bytes[start..end]).into_owned()));
                        i = open;
                    }
                }
            }
            continue;
        }
        // Skip a whole UTF-8 character (never split one).
        i += 1;
        while i < len && (bytes[i] & 0xC0) == 0x80 {
            i += 1;
        }
    }
    out
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn normalize_repo_path(root: &Path, path: &Path) -> Result<String> {
    let rel = path
        .strip_prefix(root)
        .with_context(|| format!("{} outside {}", path.display(), root.display()))?;
    let mut parts: Vec<String> = Vec::new();
    for component in rel.components() {
        match component {
            std::path::Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            std::path::Component::ParentDir => {
                ensure!(!parts.is_empty(), "path escapes repo root: {}", path.display());
                parts.pop();
            }
            std::path::Component::CurDir => {}
            _ => bail!("unexpected path component in {}", path.display()),
        }
    }
    Ok(parts.join("/"))
}

/// Match a POSIX path against a `.dockerignore` glob pattern (`*`, `?`, `**`).
fn dockerignore_glob(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    fn seg_match(p: &[u8], s: &[u8]) -> bool {
        let (mut pi, mut si) = (0usize, 0usize);
        let (mut star, mut retry) = (None, 0usize);
        while si < s.len() {
            if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
                pi += 1;
                si += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star = Some(pi);
                pi += 1;
                retry = si;
            } else if let Some(sp) = star {
                pi = sp + 1;
                retry += 1;
                si = retry;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == b'*' {
            pi += 1;
        }
        pi == p.len()
    }

    fn path_match(pat: &[&str], seg: &[&str]) -> bool {
        match (pat.first(), seg.first()) {
            (None, None) => true,
            (Some(&"**"), _) => {
                path_match(&pat[1..], seg)
                    || (!seg.is_empty() && path_match(pat, &seg[1..]))
            }
            (Some(p), Some(s)) => {
                seg_match(p.as_bytes(), s.as_bytes()) && path_match(&pat[1..], &seg[1..])
            }
            _ => false,
        }
    }

    path_match(&pat, &seg)
}

fn dockerignore_allows(rules_text: &str, repo_path: &str) -> bool {
    let rules: Vec<(bool, &str)> = rules_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| match line.strip_prefix('!') {
            Some(rest) => (true, rest.trim_matches('/')),
            None => (false, line.trim_matches('/')),
        })
        .collect();

    // Check every ancestor directory and the file itself, matching BuildKit's
    // directory traversal with a leading `**` rule.
    let segments: Vec<&str> = repo_path.split('/').collect();
    for depth in 1..=segments.len() {
        let candidate = segments[..depth].join("/");
        let mut ignored = false;
        for &(negated, pattern) in &rules {
            if dockerignore_glob(pattern, &candidate) {
                ignored = !negated;
            }
        }
        if ignored {
            return false;
        }
    }
    true
}

/// A POSIX path with `.` and empty segments dropped and `..` applied; the
/// empty string is the directory it is relative to.
fn clean_image_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// The repo paths each stage's `COPY` instructions put at the same path under
/// the stage's `WORKDIR` (the source tree `cargo` builds), so `include_*`
/// finds them where it looks. A directory source's contents land in the
/// destination itself; a file lands under its own name in a destination
/// directory (a trailing `/`, the workdir itself, or several sources), else
/// at the destination. A source copied anywhere else (`COPY assets/pwa
/// ./elsewhere/`) does not count. `root` tells directories from files.
fn dockerfile_stage_copies(dockerfile: &str, root: &Path) -> HashMap<String, Vec<String>> {
    // Per stage: its workdir (absolute, cleaned) and the sources it holds.
    let mut stages: HashMap<String, (String, Vec<String>)> = HashMap::new();
    let mut current: Option<String> = None;

    for raw in dockerfile.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        if tokens[0].eq_ignore_ascii_case("FROM") {
            let base = tokens.get(1).copied().unwrap_or("");
            let name = tokens
                .windows(2)
                .find(|w| w[0].eq_ignore_ascii_case("AS"))
                .map(|w| w[1].to_owned())
                .unwrap_or_else(|| base.to_owned());
            let inherited = stages.get(base).cloned().unwrap_or_default();
            stages.insert(name.clone(), inherited);
            current = Some(name);
        } else if tokens[0].eq_ignore_ascii_case("WORKDIR") {
            let (Some(stage), Some(dir)) = (current.as_ref(), tokens.get(1)) else { continue };
            let entry = stages.entry(stage.clone()).or_default();
            entry.0 = if dir.starts_with('/') {
                clean_image_path(dir)
            } else {
                clean_image_path(&format!("{}/{dir}", entry.0))
            };
        } else if tokens[0].eq_ignore_ascii_case("COPY") {
            let Some(stage) = current.as_ref() else { continue };
            let mut args = tokens[1..].iter().peekable();
            let mut from_stage = false;
            while let Some(&flag) = args.peek() {
                if !flag.starts_with("--") {
                    break;
                }
                if flag.starts_with("--from=") {
                    from_stage = true;
                }
                args.next();
            }
            if from_stage {
                continue;
            }
            let paths: Vec<&str> = args.copied().collect();
            let Some((&dest, sources)) = paths.split_last() else { continue };
            if sources.is_empty() {
                continue;
            }
            let entry = stages.entry(stage.clone()).or_default();
            // The destination relative to the workdir; outside it, nothing
            // lands in the source tree.
            // Resolved against the workdir first: a leading `..` leaves the
            // source tree (`../assets/pwa/` from /src is /assets/pwa).
            let dest_clean = {
                let absolute = if dest.starts_with('/') {
                    clean_image_path(dest)
                } else {
                    clean_image_path(&format!("{}/{dest}", entry.0))
                };
                if entry.0.is_empty() {
                    Some(absolute)
                } else if absolute == entry.0 {
                    Some(String::new())
                } else {
                    absolute.strip_prefix(&format!("{}/", entry.0)).map(str::to_owned)
                }
            };
            let Some(dest_clean) = dest_clean else { continue };
            let into_dir = dest.ends_with('/') || dest_clean.is_empty() || sources.len() > 1;
            for &src in sources {
                let src = clean_image_path(src);
                let landed = if src.is_empty() || root.join(&src).is_dir() {
                    dest_clean.clone()
                } else if into_dir {
                    let name = src.rsplit('/').next().unwrap_or(&src);
                    clean_image_path(&format!("{dest_clean}/{name}"))
                } else {
                    dest_clean.clone()
                };
                if landed == src {
                    entry.1.push(src);
                }
            }
        }
    }
    stages.into_iter().map(|(name, (_, copies))| (name, copies)).collect()
}

fn stage_copies_path(copies: &[String], repo_path: &str) -> bool {
    copies.iter().any(|src| {
        src.is_empty() || repo_path == src || repo_path.starts_with(&format!("{src}/"))
    })
}

/// Every `include_bytes!` / `include_str!` input in `src/` and `tests/` must be
/// present on disk, allowed by `.dockerignore`, and copied into the compiling
/// Docker stage (`build` for production sources, `test` for `tests/` fixtures).
#[test]
fn docker_context_includes_every_embedded_file() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dockerignore = std::fs::read_to_string(root.join(".dockerignore"))
        .context("reading .dockerignore")?;
    let dockerfile = std::fs::read_to_string(root.join("Dockerfile"))
        .context("reading Dockerfile")?;
    let stages = dockerfile_stage_copies(&dockerfile, root);
    let build_copies = stages.get("build").context("Dockerfile missing build stage")?;
    let test_copies = stages.get("test").context("Dockerfile missing test stage")?;

    // Guard self-checks: dropping the PWA ignore or COPY lines must be caught.
    let without_pwa_ignore = dockerignore
        .lines()
        .filter(|l| !l.contains("assets/pwa"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !dockerignore_allows(&without_pwa_ignore, "assets/pwa/icon-192.png"),
        "dockerignore matcher must reject excluded assets/pwa files"
    );
    let without_pwa_copy = dockerfile
        .lines()
        .filter(|l| !l.contains("assets/pwa"))
        .collect::<Vec<_>>()
        .join("\n");
    let stripped_stages = dockerfile_stage_copies(&without_pwa_copy, root);
    assert!(
        !stage_copies_path(
            stripped_stages.get("build").unwrap(),
            "assets/pwa/icon-192.png"
        ),
        "Dockerfile matcher must reject uncopied assets/pwa files"
    );
    // WP14 item 33: copied, but not where `include_*` looks for it.
    for elsewhere in [
        "COPY assets/pwa ./elsewhere/",
        "COPY assets/pwa ./assets/",
        "COPY assets/pwa /pwa/",
        // WP14 round 2: outside WORKDIR (/src) through `..`.
        "COPY assets/pwa ../assets/pwa/",
        "COPY assets/pwa ./src/../../assets/pwa",
    ] {
        let moved = dockerfile
            .lines()
            .map(|l| if l.contains("assets/pwa") { elsewhere } else { l })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !stage_copies_path(
                dockerfile_stage_copies(&moved, root).get("build").unwrap(),
                "assets/pwa/icon-192.png"
            ),
            "Dockerfile matcher must reject `{elsewhere}`"
        );
    }
    for same in ["COPY assets/pwa ./assets/pwa", "COPY assets/pwa /src/assets/pwa/", "COPY assets ./assets"] {
        let moved = dockerfile
            .lines()
            .map(|l| if l.contains("assets/pwa") { same } else { l })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            stage_copies_path(
                dockerfile_stage_copies(&moved, root).get("build").unwrap(),
                "assets/pwa/icon-192.png"
            ),
            "Dockerfile matcher must accept `{same}`"
        );
    }
    // WP14 item 33: the extractor reads every form an input can take.
    assert_eq!(
        extract_include_paths(concat!(
            "const A: &[u8] = include_bytes!(\"../assets/caf\u{e9}/\u{1F600}.png\");\n",
            "const B: &str = include_str!(\"x/\\u{e9}.txt\");\n",
            "const C: &[u8] = include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/assets/pwa/\", \"icon-192.png\"));\n",
            "const D: &str = include_str!(concat!(\"a/\", \"b.txt\"));\n",
            "const E: &[u8] = include_bytes!(SOME_PATH);",
        )),
        vec![
            Embedded::Relative("../assets/caf\u{e9}/\u{1F600}.png".into()),
            Embedded::Relative("x/\u{e9}.txt".into()),
            Embedded::Manifest("/assets/pwa/icon-192.png".into()),
            Embedded::Relative("a/b.txt".into()),
            Embedded::Unread("include_bytes!(SOME_PATH);".into()),
        ]
    );

    let mut rs_files = Vec::new();
    collect_rs_files(&root.join("src"), &mut rs_files)?;
    collect_rs_files(&root.join("tests"), &mut rs_files)?;
    rs_files.sort();

    let mut checked = 0usize;
    for rs_file in rs_files {
        let source = std::fs::read_to_string(&rs_file)?;
        let parent = rs_file.parent().unwrap();
        for embedded in extract_include_paths(&source) {
            let (resolved, included) = match embedded {
                Embedded::Relative(path) => (parent.join(&path), path),
                Embedded::Manifest(path) => (root.join(path.trim_start_matches('/')), path),
                Embedded::Unread(text) => {
                    bail!("{} embeds an input the guard cannot read: {text}", rs_file.display())
                }
            };
            let repo_path = normalize_repo_path(root, &resolved)?;
            ensure!(
                resolved.is_file(),
                "{} embeds missing file {included:?} ({repo_path})",
                rs_file.display()
            );
            ensure!(
                dockerignore_allows(&dockerignore, &repo_path),
                ".dockerignore excludes embedded file {repo_path} (from {})",
                rs_file.display()
            );
            let target_stage = if repo_path.starts_with("tests/") {
                ("test", test_copies)
            } else {
                ("build", build_copies)
            };
            ensure!(
                stage_copies_path(target_stage.1, &repo_path),
                "Dockerfile stage `{}` does not COPY embedded file {repo_path} (from {})",
                target_stage.0,
                rs_file.display()
            );
            checked += 1;
        }
    }
    ensure!(checked >= 50, "expected at least 50 include_* inputs, saw {checked}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_invite_web_pin_check_no_session_and_separate_rate_limit() -> Result<()> {
    use noise_relay::{accounts, identity, invite, product, transport};
    use serde_json::{Value, json};

    bounded(async {
        let temp = TempDir::new()?;
        let dir = temp.path().join("state");
        identity::initialize(&dir)?;
        let mut db = product::open_store(&dir, true)?;
        let boot = accounts::bootstrap(&mut db)?;
        let boot_invite = boot["invite"].as_str().context("boot invite")?.to_owned();
        let owner_secret = "owner-secret-0123456789abcdefghijklmnopqrstuvwxyz";
        accounts::execute(
            &mut db,
            None,
            serde_json::from_value(json!({
                "op": "join",
                "invite": boot_invite,
                "join_secret": owner_secret,
                "display_name": "Host",
            }))?,
        )?;
        accounts::execute(
            &mut db,
            Some(owner_secret),
            serde_json::from_value(json!({
                "op": "upgrade",
                "username": "host",
                "password": "correct horse battery",
            }))?,
        )?;
        accounts::execute(
            &mut db,
            Some(owner_secret),
            serde_json::from_value(json!({
                "op": "set_server_profile",
                "name": "After Hours",
            }))?,
        )?;
        let expires_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64
            + 3600;
        let created = accounts::execute(
            &mut db,
            Some(owner_secret),
            serde_json::from_value(json!({
                "op": "create_invite",
                "expires_at": expires_at,
                "max_uses": 5,
            }))?,
        )?;
        let member_invite = created["invite"].as_str().context("invite")?.to_owned();
        drop(db);

        let pin = invite::format_pin(&identity::fingerprint(&dir.join("client"))?);
        let wrong_pin = format!(
            "{}{}",
            if pin.starts_with('a') { 'b' } else { 'a' },
            &pin[1..]
        );

        // The web listener comes from the host's own config hook (port 0); the
        // host's local admin status names the address it bound.
        let endpoint = transport::server(loopback(), identity::server_config(&dir)?)?;
        let serve_dir = dir.clone();
        let hooks = product::PresenceHooks::default()
            .with_web(WebConfig::new(Some(loopback()), None));
        let task = tokio::spawn(async move {
            product::serve_with_hooks(endpoint, &serve_dir, None, hooks).await
        });
        let deadline = Instant::now() + WAIT;
        let web_addr: std::net::SocketAddr = loop {
            if let Ok(status) = product::local_admin(&dir, json!({"op": "status"})).await
                && let Some(http) = status["result"]["listeners"]["http"].as_str()
            {
                break http.parse()?;
            }
            ensure!(Instant::now() < deadline, "host never reported its web listener");
            sleep(Duration::from_millis(25)).await;
        };

        // Wait for the web listener to answer /health.
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(reply) = http(web_addr, &get("/health")).await
                && reply.status == 200
            {
                break;
            }
            ensure!(Instant::now() < deadline, "web listener never came up");
            sleep(Duration::from_millis(25)).await;
        }

        let preview_body = serde_json::to_vec(&json!({
            "request": {
                "area": "account",
                "command": { "op": "preview_invite", "invite": member_invite }
            }
        }))?;
        let pin_hdr = format!("X-Noise-Server-Pin: {pin}\r\n");
        let wrong_pin_hdr = format!("X-Noise-Server-Pin: {wrong_pin}\r\n");

        // 1. Wrong pin returns HTTP 409 server_identity_changed before dispatch or any field.
        let mismatch = http(web_addr, &post(&preview_body, "application/json", &wrong_pin_hdr)).await?;
        assert_eq!(mismatch.status, 409);
        assert_eq!(
            mismatch.json(),
            json!({"ok": false, "error": "server_identity_changed"})
        );

        // 2. Unauthenticated preview (no session) returns the extended valid payload,
        //    and up to PREVIEW_BURST calls succeed immediately from one IP.
        for i in 0..product::PREVIEW_BURST {
            let reply = http(web_addr, &post(&preview_body, "application/json", &pin_hdr)).await?;
            assert_eq!(reply.status, 200, "burst call {i}");
            let data: Value = reply.json();
            assert_eq!(data["ok"], true, "burst call {i}: {data}");
            if i == 0 {
                let r = &data["result"];
                assert_eq!(r["status"], "valid");
                assert_eq!(r["max_uses"], 5);
                assert_eq!(r["grants_owner"], false);
                assert_eq!(r["server"], json!({"name": "After Hours"}));
                assert_eq!(r["inviter"]["display_name"], "Host");
                assert_eq!(r["version"], env!("CARGO_PKG_VERSION"));
            }
        }

        // 3. The next preview past the burst is rate_limited.
        let limited = http(web_addr, &post(&preview_body, "application/json", &pin_hdr)).await?;
        assert_eq!(limited.status, 200);
        assert_eq!(limited.json(), json!({"ok": false, "error": "rate_limited"}));

        // 4. Even while preview is rate-limited, a wrong pin still answers 409 first.
        let mismatch_after =
            http(web_addr, &post(&preview_body, "application/json", &wrong_pin_hdr)).await?;
        assert_eq!(mismatch_after.status, 409);
        assert_eq!(
            mismatch_after.json(),
            json!({"ok": false, "error": "server_identity_changed"})
        );

        // 5. Password sign-in uses its own bucket and still succeeds immediately.
        let signin_body = serde_json::to_vec(&json!({
            "request": {
                "area": "account",
                "command": {
                    "op": "sign_in",
                    "username": "host",
                    "password": "correct horse battery"
                }
            }
        }))?;
        let signed_in = http(web_addr, &post(&signin_body, "application/json", &pin_hdr)).await?;
        assert_eq!(signed_in.status, 200);
        let sign_json = signed_in.json();
        assert_eq!(sign_json["ok"], true, "{sign_json}");
        assert_eq!(sign_json["result"]["username"], "host");
        assert!(sign_json["result"]["token"].is_string());

        let stopped = product::local_admin(&dir, json!({"op": "stop"})).await?;
        assert_eq!(stopped["ok"], true, "{stopped}");
        timeout(WAIT, task).await.context("host shutdown timed out")???;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn versioned_assets_precompress_gzip_with_vary_and_immutable_cache() -> Result<()> {
    bounded(async {
        use std::io::Read;

        let echo = Echo::default();
        let server = start(
            WebConfig {
                http: Some(loopback()),
                https: None,
                max_connections: 16,
                ..WebConfig::new(None, None)
            },
            &echo,
        )
        .await?;
        let addr = server.http.unwrap();

        let page_raw = http(addr, &get("/client/")).await?;
        assert_eq!(page_raw.status, 200);
        assert_eq!(page_raw.header("cache-control"), Some("no-store"));
        assert_eq!(page_raw.header("vary"), Some("Accept-Encoding"));
        assert_eq!(page_raw.header("content-encoding"), None);

        let html = String::from_utf8(page_raw.body.clone())?;
        let build = html
            .split(r#"<meta name="noise-build" content=""#)
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .context("missing noise-build meta")?
            .to_owned();

        let get_with_ae = |path: &str, ae: &str| {
            format!(
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: {ae}\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        };

        // Versioned JS: immutable, gzipped when accepted, Vary: Accept-Encoding.
        let app_path = format!("/client/v/{build}/client/app.mjs");
        let app_raw = http(addr, &get(&app_path)).await?;
        assert_eq!(app_raw.status, 200);
        assert_eq!(
            app_raw.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(app_raw.header("vary"), Some("Accept-Encoding"));
        assert_eq!(app_raw.header("content-encoding"), None);

        let app_gz = http(addr, &get_with_ae(&app_path, "br, gzip, deflate")).await?;
        assert_eq!(app_gz.status, 200);
        assert_eq!(
            app_gz.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(app_gz.header("vary"), Some("Accept-Encoding"));
        assert_eq!(app_gz.header("content-encoding"), Some("gzip"));
        assert!(
            app_gz.body.len() < app_raw.body.len() / 2,
            "expected significant gzip reduction: {} vs {}",
            app_gz.body.len(),
            app_raw.body.len()
        );
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(&app_gz.body[..]).read_to_end(&mut decoded)?;
        assert_eq!(decoded, app_raw.body);

        // Explicit q=0 disables gzip.
        let app_q0 = http(addr, &get_with_ae(&app_path, "gzip;q=0, identity")).await?;
        assert_eq!(app_q0.status, 200);
        assert_eq!(app_q0.header("content-encoding"), None);
        assert_eq!(app_q0.header("vary"), Some("Accept-Encoding"));
        assert_eq!(app_q0.body, app_raw.body);

        // Unversioned index.html stays no-store even when gzipped.
        let page_gz = http(addr, &get_with_ae("/client/", "gzip")).await?;
        assert_eq!(page_gz.status, 200);
        assert_eq!(page_gz.header("cache-control"), Some("no-store"));
        assert_eq!(page_gz.header("content-encoding"), Some("gzip"));
        assert_eq!(page_gz.header("vary"), Some("Accept-Encoding"));
        let mut decoded_page = Vec::new();
        flate2::read::GzDecoder::new(&page_gz.body[..]).read_to_end(&mut decoded_page)?;
        assert_eq!(decoded_page, page_raw.body);

        // Already-compressed woff2/png stay uncompressed with immutable cache.
        let font_path = format!("/client/v/{build}/client/Figtree-Variable.woff2");
        let font = http(addr, &get_with_ae(&font_path, "gzip")).await?;
        assert_eq!(font.status, 200);
        assert_eq!(
            font.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(font.header("content-encoding"), None);

        server.stop().await
    })
    .await
}

#[tokio::test]
async fn events_wait_bypasses_in_flight_and_cancels_on_disconnect() -> Result<()> {
    bounded(async {
        use tokio::sync::Notify;

        let started = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let notified = Arc::new(Notify::new());

        struct DropCounter(Arc<AtomicUsize>, Arc<Notify>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
                self.1.notify_waiters();
            }
        }

        let server = WebConfig {
            http: Some(loopback()),
            https: None,
            max_connections: 16,
            max_in_flight: 1,
            ..WebConfig::new(None, None)
        }
        .bind()
        .await?;
        let addr = server.http_addr().unwrap();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let started_h = started.clone();
        let dropped_h = dropped.clone();
        let notified_h = notified.clone();
        let task = tokio::spawn(server.run(
            move |body: Vec<u8>| {
                let started = started_h.clone();
                let dropped = dropped_h.clone();
                let notified = notified_h.clone();
                Box::pin(async move {
                    if String::from_utf8_lossy(&body).contains(r#""area":"events""#) {
                        started.fetch_add(1, Ordering::SeqCst);
                        let _guard = DropCounter(dropped, notified);
                        sleep(Duration::from_secs(30)).await;
                        b"{\"ok\":true,\"result\":{\"events\":[]}}".to_vec()
                    } else {
                        b"{\"ok\":true,\"result\":{\"fast\":true}}".to_vec()
                    }
                })
            },
            async {
                let _ = stop_rx.await;
            },
        ));

        let wait_body = br#"{"session":"tok","request":{"area":"events","command":{"op":"wait","since":1,"timeout_ms":15000}}}"#;
        let wait_req = post(wait_body, "application/json", "");

        // Park 3 events.wait connections while max_in_flight == 1.
        let mut parked = Vec::new();
        for _ in 0..3 {
            let mut s = TcpStream::connect(addr).await?;
            s.write_all(&wait_req).await?;
            s.flush().await?;
            parked.push(s);
        }
        timeout(WAIT, async {
            while started.load(Ordering::SeqCst) < 3 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;

        // Normal RPC still succeeds even with max_in_flight == 1 and 3 parked waits.
        let rpc_body = br#"{"session":"tok","request":{"area":"account","command":{"op":"whoami"}}}"#;
        let reply = http(addr, &post(rpc_body, "application/json", "")).await?;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json()["result"]["fast"], true);

        // Dropping the 3 TCP sockets cancels their events.wait futures immediately.
        drop(parked);
        timeout(Duration::from_secs(2), async {
            while dropped.load(Ordering::SeqCst) < 3 {
                notified.notified().await;
            }
        })
        .await
        .context("disconnected events.wait futures were not cancelled promptly")?;

        let _ = stop_tx.send(());
        timeout(WAIT, task).await??
    })
    .await
}

#[tokio::test]
async fn pre_auth_per_ip_cap_limits_slowloris_and_respects_reverse_proxy() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        // 1. Explicit trusted_proxies allowlist that does NOT include 127.0.0.1:
        //    loopback is treated like an untrusted direct peer and capped at 2.
        let server = start(
            WebConfig {
                http: Some(loopback()),
                https: None,
                max_connections: 16,
                max_pre_auth_per_ip: 2,
                trusted_proxies: vec![web::IpNet::parse("198.51.100.1/32")?],
                ..WebConfig::new(None, None)
            },
            &echo,
        )
        .await?;
        let addr = server.http.unwrap();

        // Hold 2 idle (unauthenticated) sockets from 127.0.0.1.
        let s1 = TcpStream::connect(addr).await?;
        let s2 = TcpStream::connect(addr).await?;
        sleep(Duration::from_millis(50)).await;

        // A 3rd connection from 127.0.0.1 is rejected with HTTP 503 + Retry-After.
        let over_cap = http(addr, &get("/health")).await?;
        assert_eq!(
            over_cap.status, 503,
            "3rd pre-auth connection from capped IP must receive 503"
        );
        assert_eq!(over_cap.header("retry-after"), Some("1"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&over_cap.body)?,
            serde_json::json!({"ok": false, "error": "server_busy"})
        );
        drop((s1, s2));
        sleep(Duration::from_millis(50)).await;

        // Once the idle sockets close, 127.0.0.1 can connect normally again.
        let ok_health = http(addr, &get("/health")).await?;
        assert_eq!(ok_health.status, 200);
        server.stop().await?;

        // 2. Default mode (trusted_proxies empty): loopback and private peers
        //    are exempt even without an `https://` origin (covers Docker/LAN
        //    reverse proxies including HTTP-only proxies on private IPs).
        let proxied = start(
            WebConfig {
                http: Some(loopback()),
                https: None,
                max_connections: 16,
                max_pre_auth_per_ip: 1,
                ..WebConfig::new(None, None)
            },
            &echo,
        )
        .await?;
        let paddr = proxied.http.unwrap();
        let p1 = TcpStream::connect(paddr).await?;
        let p2 = TcpStream::connect(paddr).await?;
        sleep(Duration::from_millis(30)).await;
        let p_health = http(paddr, &get("/health")).await?;
        assert_eq!(p_health.status, 200);
        drop((p1, p2));
        proxied.stop().await
    })
    .await
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = String::with_capacity(64);
    for &b in digest.as_ref() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn head_req(path: &str) -> Vec<u8> {
    format!("HEAD {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").into_bytes()
}

#[test]
fn downloads_dir_env_config_is_optional() -> Result<()> {
    // Setting NOISE_DOWNLOADS_DIR alone without a web listener keeps web off.
    assert_eq!(
        WebConfig::from_lookup(lookup(&[(web::ENV_DOWNLOADS_DIR, "/downloads")]))?,
        None
    );
    // With a web listener, NOISE_DOWNLOADS_DIR is captured; blank means None.
    let with_dir = WebConfig::from_lookup(lookup(&[
        (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
        (web::ENV_DOWNLOADS_DIR, "/downloads"),
    ]))?
    .unwrap();
    assert_eq!(
        with_dir.downloads_dir.as_deref(),
        Some(Path::new("/downloads"))
    );
    let blank_dir = WebConfig::from_lookup(lookup(&[
        (web::ENV_HTTP_ADDR, "127.0.0.1:8080"),
        (web::ENV_DOWNLOADS_DIR, "   "),
    ]))?
    .unwrap();
    assert_eq!(blank_dir.downloads_dir, None);
    Ok(())
}

#[tokio::test]
async fn downloads_unset_or_missing_manifest_returns_404() -> Result<()> {
    bounded(async {
        let echo = Echo::default();
        // 1. Unset downloads_dir -> /download/* is 404, existing routes untouched.
        let unset = start(WebConfig::new(Some(loopback()), None), &echo).await?;
        let addr = unset.http.unwrap();
        for req in [
            get("/download/manifest.json"),
            head_req("/download/manifest.json"),
            get("/download/Noise-Setup.exe"),
            head_req("/download/Noise-Setup.exe"),
            b"POST /download/manifest.json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ] {
            assert_eq!(http(addr, &req).await?.status, 404);
        }
        assert_eq!(http(addr, &get("/health")).await?.status, 200);
        unset.stop().await?;

        // 2. Empty directory (no manifest.json) and malformed manifest.json -> 404.
        let dir = TempDir::new()?;
        let server = start(
            WebConfig {
                downloads_dir: Some(dir.path().to_path_buf()),
                ..WebConfig::new(Some(loopback()), None)
            },
            &echo,
        )
        .await?;
        let addr = server.http.unwrap();
        assert_eq!(http(addr, &get("/download/manifest.json")).await?.status, 404);
        assert_eq!(http(addr, &get("/download/Noise-Setup.exe")).await?.status, 404);

        std::fs::write(dir.path().join("manifest.json"), b"{not valid json")?;
        assert_eq!(http(addr, &get("/download/manifest.json")).await?.status, 404);
        assert_eq!(http(addr, &get("/download/Noise-Setup.exe")).await?.status, 404);

        server.stop().await
    })
    .await
}

#[tokio::test]
async fn downloads_serves_filtered_manifest_streams_files_and_blocks_traversal() -> Result<()> {
    bounded(async {
        let dir = TempDir::new()?;
        // Multi-chunk (> 64 KiB) setup payload + small MSI payload.
        let setup_bytes: Vec<u8> = (0..192 * 1024 + 37).map(|i| ((i * 31) % 251) as u8).collect();
        let msi_bytes = b"fake-msi-installer-bytes-for-test".to_vec();
        let wrong_hash_bytes = b"bytes-whose-hash-does-not-match".to_vec();
        let wrong_size_bytes = b"actual-size-differs".to_vec();

        std::fs::write(dir.path().join("Noise-Setup.exe"), &setup_bytes)?;
        std::fs::write(dir.path().join("Noise-Windows-x64.msi"), &msi_bytes)?;
        std::fs::write(dir.path().join("WrongHash.exe"), &wrong_hash_bytes)?;
        std::fs::write(dir.path().join("WrongSize.exe"), &wrong_size_bytes)?;
        std::fs::write(dir.path().join("SHA256SUMS.txt"), b"unlisted checksums")?;
        std::fs::create_dir_all(dir.path().join("sub"))?;
        std::fs::write(dir.path().join("sub").join("x"), b"nested secret")?;

        let raw_manifest = serde_json::json!({
            "version": "2.0.0-rc.7",
            "extra_field_must_not_pass_through": true,
            "files": [
                {
                    "name": "Noise-Setup.exe",
                    "kind": "setup",
                    "size": setup_bytes.len(),
                    "sha256": sha256_hex(&setup_bytes),
                },
                {
                    "name": "../escape.exe",
                    "kind": "setup",
                    "size": 1,
                    "sha256": sha256_hex(b"a"),
                },
                {
                    "name": "sub/x",
                    "kind": "setup",
                    "size": 13,
                    "sha256": sha256_hex(b"nested secret"),
                },
                {
                    "name": "Missing.exe",
                    "kind": "msi",
                    "size": 10,
                    "sha256": sha256_hex(b"0123456789"),
                },
                {
                    "name": "WrongHash.exe",
                    "kind": "setup",
                    "size": wrong_hash_bytes.len(),
                    "sha256": "0".repeat(64),
                },
                {
                    "name": "WrongSize.exe",
                    "kind": "setup",
                    "size": wrong_size_bytes.len() + 5,
                    "sha256": sha256_hex(&wrong_size_bytes),
                },
                {
                    "name": "Noise-Windows-x64.msi",
                    "kind": "msi",
                    "size": msi_bytes.len(),
                    "sha256": sha256_hex(&msi_bytes),
                },
            ]
        });
        // Write pretty-printed JSON so we also verify the host re-serializes it.
        let pretty = serde_json::to_vec_pretty(&raw_manifest)?;
        std::fs::write(dir.path().join("manifest.json"), &pretty)?;

        let echo = Echo::default();
        let server = start(
            WebConfig {
                downloads_dir: Some(dir.path().to_path_buf()),
                ..WebConfig::new(Some(loopback()), None)
            },
            &echo,
        )
        .await?;
        let addr = server.http.unwrap();

        // 1. GET /download/manifest.json returns re-serialized filtered manifest.
        let manifest_get = http(addr, &get("/download/manifest.json")).await?;
        assert_eq!(manifest_get.status, 200);
        assert_eq!(manifest_get.header("content-type"), Some("application/json"));
        assert_eq!(manifest_get.header("cache-control"), Some("no-cache"));
        assert_eq!(manifest_get.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(manifest_get.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(
            manifest_get.header("cross-origin-resource-policy"),
            Some("same-origin")
        );
        assert_ne!(manifest_get.body, pretty, "manifest must be re-serialized");
        let parsed = manifest_get.json();
        assert_eq!(parsed["version"], "2.0.0-rc.7");
        assert!(parsed.get("extra_field_must_not_pass_through").is_none());
        let files = parsed["files"].as_array().context("files array")?;
        assert_eq!(files.len(), 2, "only the 2 valid entries survive: {files:?}");
        assert_eq!(files[0]["name"], "Noise-Setup.exe");
        assert_eq!(files[1]["name"], "Noise-Windows-x64.msi");

        // 2. HEAD /download/manifest.json carries matching headers & Content-Length, empty body.
        let manifest_head = http(addr, &head_req("/download/manifest.json")).await?;
        assert_eq!(manifest_head.status, 200);
        assert!(manifest_head.body.is_empty());
        assert_eq!(manifest_head.header("content-type"), Some("application/json"));
        assert_eq!(manifest_head.header("cache-control"), Some("no-cache"));
        assert_eq!(
            manifest_head.header("content-length"),
            Some(manifest_get.body.len().to_string().as_str())
        );

        // 3. GET /download/Noise-Setup.exe streams exact bytes with required headers.
        let dl_get = http(addr, &get("/download/Noise-Setup.exe")).await?;
        assert_eq!(dl_get.status, 200);
        assert_eq!(dl_get.body, setup_bytes);
        assert_eq!(dl_get.header("content-type"), Some("application/octet-stream"));
        assert_eq!(
            dl_get.header("content-disposition"),
            Some(r#"attachment; filename="Noise-Setup.exe""#)
        );
        assert_eq!(
            dl_get.header("content-length"),
            Some(setup_bytes.len().to_string().as_str())
        );
        assert_eq!(dl_get.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(dl_get.header("cache-control"), Some("no-cache"));
        assert_eq!(dl_get.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(
            dl_get.header("cross-origin-resource-policy"),
            Some("same-origin")
        );

        // 4. HEAD /download/Noise-Setup.exe returns headers + exact Content-Length, empty body.
        let dl_head = http(addr, &head_req("/download/Noise-Setup.exe")).await?;
        assert_eq!(dl_head.status, 200);
        assert!(dl_head.body.is_empty());
        assert_eq!(dl_head.header("content-type"), Some("application/octet-stream"));
        assert_eq!(
            dl_head.header("content-disposition"),
            Some(r#"attachment; filename="Noise-Setup.exe""#)
        );
        assert_eq!(
            dl_head.header("content-length"),
            Some(setup_bytes.len().to_string().as_str())
        );
        assert_eq!(dl_head.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(dl_head.header("cache-control"), Some("no-cache"));

        // 5. POST on valid download routes -> 405 Allow: GET, HEAD.
        let post_manifest = http(
            addr,
            b"POST /download/manifest.json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )
        .await?;
        assert_eq!(post_manifest.status, 405);
        assert_eq!(post_manifest.header("allow"), Some("GET, HEAD"));

        // 6. Traversal attempts, dropped entries, and unlisted files -> 404.
        for bad_path in [
            "/download/../x",
            "/download/%2e%2e",
            "/download/%2e%2e/Noise-Setup.exe",
            "/download/sub/x",
            "/download/SHA256SUMS.txt",
            "/download/WrongHash.exe",
            "/download/WrongSize.exe",
            "/download/Missing.exe",
            "/download/",
            "/download",
        ] {
            let reply = http(addr, &get(bad_path)).await?;
            assert_eq!(reply.status, 404, "expected 404 for {bad_path}");
        }

        // Query strings remain rejected globally.
        let with_query = http(addr, &get("/download/manifest.json?v=1")).await?;
        assert_eq!(with_query.status, 400);

        server.stop().await
    })
    .await
}

#[tokio::test]
async fn downloads_revalidates_changed_file_and_respects_pre_auth_cap() -> Result<()> {
    use std::time::SystemTime;

    bounded(async {
        let dir = TempDir::new()?;
        let initial = b"original-installer-v1".to_vec();
        let file_path = dir.path().join("Noise-Setup.exe");
        let manifest_path = dir.path().join("manifest.json");
        std::fs::write(&file_path, &initial)?;
        let write_manifest = |bytes: &[u8], bump_secs: u64| -> Result<()> {
            let m = serde_json::json!({
                "version": "2.0.0-rc.7",
                "files": [{
                    "name": "Noise-Setup.exe",
                    "kind": "setup",
                    "size": bytes.len(),
                    "sha256": sha256_hex(bytes),
                }]
            });
            std::fs::write(&manifest_path, serde_json::to_vec(&m)?)?;
            if bump_secs > 0 {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&manifest_path)?
                    .set_modified(SystemTime::now() + Duration::from_secs(bump_secs))?;
            }
            Ok(())
        };
        write_manifest(&initial, 0)?;

        let echo = Echo::default();
        let server = start(
            WebConfig {
                http: Some(loopback()),
                max_pre_auth_per_ip: 1,
                trusted_proxies: vec![web::IpNet::parse("198.51.100.1/32")?],
                downloads_dir: Some(dir.path().to_path_buf()),
                ..WebConfig::new(None, None)
            },
            &echo,
        )
        .await?;
        let addr = server.http.unwrap();

        // Valid initially.
        let r1 = http(addr, &get("/download/Noise-Setup.exe")).await?;
        assert_eq!(r1.status, 200);
        assert_eq!(r1.body, initial);

        // Pre-auth per-IP cap applies to /download/* as to other unauthenticated GETs.
        let held = TcpStream::connect(addr).await?;
        sleep(Duration::from_millis(50)).await;
        let capped = http(addr, &get("/download/manifest.json")).await?;
        assert_eq!(capped.status, 503);
        assert_eq!(capped.header("retry-after"), Some("1"));
        drop(held);
        sleep(Duration::from_millis(50)).await;

        // 1. File size changes -> revalidation drops it immediately (404).
        std::fs::write(&file_path, b"truncated")?;
        assert_eq!(http(addr, &get("/download/Noise-Setup.exe")).await?.status, 404);
        assert_eq!(
            http(addr, &get("/download/manifest.json")).await?.json()["files"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // 2. Same size, different bytes, bumped mtime -> rehashed and rejected (404).
        let tampered = b"tampered-installer-v1".to_vec();
        assert_eq!(tampered.len(), initial.len());
        std::fs::write(&file_path, &tampered)?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file_path)?
            .set_modified(SystemTime::now() + Duration::from_secs(10))?;
        assert_eq!(http(addr, &get("/download/Noise-Setup.exe")).await?.status, 404);

        // 3. Updating manifest.json to match the new file makes it downloadable again.
        write_manifest(&tampered, 10)?;
        let r2 = http(addr, &get("/download/Noise-Setup.exe")).await?;
        assert_eq!(r2.status, 200);
        assert_eq!(r2.body, tampered);

        server.stop().await
    })
    .await
}
