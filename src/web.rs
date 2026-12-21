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
    collections::HashMap,
    convert::Infallible,
    future::Future,
    io::{self, Write as _},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body as _, Frame, Incoming, SizeHint},
    header::{self, HeaderMap, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, watch},
    task::JoinSet,
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_rustls::TlsAcceptor;
use x509_cert::{Certificate, der::Decode};

mod assets;
mod body;
mod config;
mod downloads;
mod tasks;
#[cfg(test)]
mod tests;

use assets::*;
pub(crate) use body::*;
pub use config::*;
use downloads::Downloads;
pub(crate) use tasks::*;

/// Bound listeners, ready to serve.
pub struct WebServer {
    certificate_window: Option<CertificateWindow>,
    http: Option<TcpListener>,
    https: Option<(TcpListener, TlsAcceptor)>,
    max_connections: usize,
    max_in_flight: usize,
    max_pre_auth_per_ip: usize,
    trusted_proxies: Arc<[IpNet]>,
    origins: Arc<[String]>,
    test_hooks: bool,
    downloads: Option<Arc<Downloads>>,
}

/// Request policy shared by the connections of one listener.
#[derive(Clone)]
struct Policy {
    server_pin: Option<HeaderValue>,
    tls: bool,
    peer_ip: IpAddr,
    trusted_proxies: Arc<[IpNet]>,
    origins: Arc<[String]>,
    in_flight: Arc<Semaphore>,
    /// Weak handle to the listener's task registry so connection tasks stored
    /// inside `HttpTasks` never form a strong reference cycle; dropping
    /// `WebServer::run`'s future drops `HttpTasks` and aborts every connection
    /// and handler immediately.
    tasks: Weak<HttpTasks>,
    test_hooks: bool,
    downloads: Option<Arc<Downloads>>,
    attachments: Option<AttachmentHandler>,
    auth: ConnectionAuth,
    max_connection_age: Duration,
    stream_idle_timeout: Duration,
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
    /// aborts and awaits remaining connections and handlers. Dropping the
    /// returned future aborts tracked connections and handlers.
    pub async fn run<F, Fut>(self, handler: F, shutdown: impl Future<Output = ()>) -> Result<()>
    where
        F: Fn(Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Vec<u8>> + Send + 'static,
    {
        let tasks = Arc::new(HttpTasks::default());
        self.run_with_peer(
            None,
            tasks,
            move |_, _, body, _| {
                let fut = handler(body);
                async move { Reply::bytes(fut.await) }
            },
            None,
            shutdown,
        )
        .await
    }

    /// Supplies the TCP peer address and per-connection auth promotion handle
    /// for connection-level accounting and registers every connection and
    /// per-request handler task in `tasks`.
    pub(crate) async fn run_with_peer<F, Fut>(
        self,
        server_pin: Option<HeaderValue>,
        tasks: Arc<HttpTasks>,
        handler: F,
        attachments: Option<AttachmentHandler>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()>
    where
        F: Fn(std::net::IpAddr, Option<String>, Vec<u8>, ConnectionAuth) -> Fut
            + Clone
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Reply> + Send + 'static,
    {
        let Self {
            http,
            https,
            max_connections,
            max_in_flight,
            max_pre_auth_per_ip,
            trusted_proxies,
            origins,
            test_hooks,
            downloads,
            ..
        } = self;
        let slots = Arc::new(Semaphore::new(max_connections));
        let in_flight = Arc::new(Semaphore::new(max_in_flight));
        let reject_slots = Arc::new(Semaphore::new(MAX_OVER_CAP_REJECTORS));
        let pre_auth = (max_pre_auth_per_ip > 0).then(|| PreAuthTracker::new(max_pre_auth_per_ip));
        if max_pre_auth_per_ip == 0 {
            eprintln!("web pre-auth cap: disabled");
        } else if trusted_proxies.is_empty() {
            eprintln!(
                "web pre-auth cap: {max_pre_auth_per_ip} per peer (mode: loopback and private peers exempt; set {ENV_TRUSTED_PROXIES} for an explicit proxy allowlist)"
            );
        } else {
            let list = trusted_proxies
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            eprintln!(
                "web pre-auth cap: {max_pre_auth_per_ip} per peer (mode: explicit {ENV_TRUSTED_PROXIES}=[{list}])"
            );
        }
        let (stop, stopping) = watch::channel(false);
        tokio::pin!(shutdown);
        loop {
            let (stream, tls) = tokio::select! {
                () = &mut shutdown => break,
                accepted = accept(http.as_ref()) => (accepted, None),
                accepted = accept(https.as_ref().map(|(l, _)| l)) => (accepted, https.as_ref().map(|(_, a)| a.clone())),
            };
            tasks.reap_connections().await;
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
            // At capacity, answer with HTTP 503 + Retry-After rather than queueing
            // or dropping silently.
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                reject_over_cap(stream, tls, &reject_slots, &tasks, stopping.clone()).await;
                continue;
            };
            let _ = stream.set_nodelay(true);
            let Ok(peer) = stream.peer_addr() else {
                continue;
            };
            let skip_pre_auth = if trusted_proxies.is_empty() {
                is_loopback_or_private(peer.ip())
            } else {
                trusted_proxies.iter().any(|net| net.contains(peer.ip()))
            };
            let pre_auth_guard = if skip_pre_auth {
                None
            } else if let Some(tracker) = &pre_auth {
                let Some(guard) = tracker.try_acquire(peer.ip()) else {
                    drop(slot);
                    reject_over_cap(stream, tls, &reject_slots, &tasks, stopping.clone()).await;
                    continue;
                };
                Some(guard)
            } else {
                None
            };
            let auth = ConnectionAuth::with_guard(pre_auth_guard);
            let peer_handler = handler.clone();
            let handler_auth = auth.clone();
            let handler = move |client_ip, approved_origin, body| {
                peer_handler(client_ip, approved_origin, body, handler_auth.clone())
            };
            let stopping = stopping.clone();
            let policy = Policy {
                server_pin: server_pin.clone(),
                tls: tls.is_some(),
                peer_ip: peer.ip(),
                trusted_proxies: trusted_proxies.clone(),
                origins: origins.clone(),
                in_flight: in_flight.clone(),
                tasks: Arc::downgrade(&tasks),
                test_hooks,
                downloads: downloads.clone(),
                attachments: attachments.clone(),
                auth: auth.clone(),
                max_connection_age: MAX_CONNECTION_AGE,
                stream_idle_timeout: STREAM_IDLE_TIMEOUT,
            };
            if !tasks
                .spawn_connection(async move {
                    let _slot = slot;
                    let _auth = auth;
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
                })
                .await
            {
                break;
            }
        }
        drop(http);
        drop(https);
        let _ = stop.send(true);
        let drain_deadline = Instant::now() + DRAIN_TIMEOUT;
        tasks.drain_connections(drain_deadline).await;
        tasks.drain_handlers(drain_deadline).await;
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

const OVER_CAP_HTTP_503: &[u8] = concat!(
    "HTTP/1.1 503 Service Unavailable\r\n",
    "Retry-After: 1\r\n",
    "Content-Type: application/json\r\n",
    "Content-Length: 34\r\n",
    "Connection: close\r\n",
    "\r\n",
    r#"{"ok":false,"error":"server_busy"}"#,
)
.as_bytes();
const MAX_OVER_CAP_REJECTORS: usize = 32;

async fn write_over_cap_503<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, limit: Duration) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _ = timeout(limit, async {
        let _ = stream.write_all(OVER_CAP_HTTP_503).await;
        let _ = stream.shutdown().await;
        // Drain any pipelined request bytes briefly so the peer reads the 503
        // cleanly instead of seeing a TCP RST on close.
        let mut discard = [0u8; 1024];
        while matches!(stream.read(&mut discard).await, Ok(n) if n > 0) {}
    })
    .await;
}

async fn reject_over_cap(
    stream: TcpStream,
    tls: Option<TlsAcceptor>,
    reject_slots: &Arc<Semaphore>,
    tasks: &Arc<HttpTasks>,
    stopping: watch::Receiver<bool>,
) {
    let Ok(permit) = reject_slots.clone().try_acquire_owned() else {
        drop(stream);
        return;
    };
    let _ = stream.set_nodelay(true);
    let _ = tasks
        .spawn_connection(async move {
            let _permit = permit;
            match tls {
                None => {
                    tokio::select! {
                        biased;
                        _ = wait_stop(stopping) => {}
                        () = write_over_cap_503(stream, Duration::from_millis(250)) => {}
                    }
                }
                Some(acceptor) => {
                    let accepted = tokio::select! {
                        biased;
                        _ = wait_stop(stopping.clone()) => return,
                        res = timeout(Duration::from_millis(500), acceptor.accept(stream)) => res,
                    };
                    if let Ok(Ok(tls_stream)) = accepted {
                        tokio::select! {
                            biased;
                            _ = wait_stop(stopping) => {}
                            () = write_over_cap_503(tls_stream, Duration::from_millis(250)) => {}
                        }
                    }
                }
            }
        })
        .await;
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

enum ConnectionTimeout {
    MaxAge,
    StreamIdle,
}

async fn wait_connection_timeout(
    progress: &StreamProgress,
    mut streaming_rx: watch::Receiver<bool>,
    conn_start: Instant,
    max_age: Duration,
    stream_idle: Duration,
) -> ConnectionTimeout {
    let age_deadline = conn_start + max_age;
    loop {
        let streaming = *streaming_rx.borrow_and_update();
        if !streaming {
            let now = Instant::now();
            if now >= age_deadline {
                return ConnectionTimeout::MaxAge;
            }
            tokio::select! {
                () = tokio::time::sleep_until(age_deadline) => {
                    if !*streaming_rx.borrow() {
                        return ConnectionTimeout::MaxAge;
                    }
                }
                changed = streaming_rx.changed() => {
                    if changed.is_err() {
                        return ConnectionTimeout::MaxAge;
                    }
                }
            }
        } else {
            let last_us = progress.last_write_us();
            let idle_deadline = conn_start + Duration::from_micros(last_us) + stream_idle;
            let now = Instant::now();
            if now >= idle_deadline {
                if progress.last_write_us() == last_us {
                    if *streaming_rx.borrow() {
                        return ConnectionTimeout::StreamIdle;
                    }
                    continue;
                }
                continue;
            }
            tokio::select! {
                () = tokio::time::sleep_until(idle_deadline) => {
                    if *streaming_rx.borrow() && progress.last_write_us() == last_us {
                        return ConnectionTimeout::StreamIdle;
                    }
                }
                changed = streaming_rx.changed() => {
                    if changed.is_err() {
                        return ConnectionTimeout::MaxAge;
                    }
                }
            }
        }
    }
}

async fn connection<S, F, Fut>(
    stream: S,
    handler: F,
    policy: Policy,
    stopping: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: Fn(IpAddr, Option<String>, Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Reply> + Send + 'static,
{
    let conn_start = Instant::now();
    let max_connection_age = policy.max_connection_age;
    let stream_idle_timeout = policy.stream_idle_timeout;
    let flush_slot = Arc::new(FlushSlot::default());
    let (progress, streaming_rx) = StreamProgress::new(conn_start);
    let service_slot = flush_slot.clone();
    let service_progress = progress.clone();
    let service = service_fn(move |request| {
        let handler = handler.clone();
        let policy = policy.clone();
        let flush_slot = service_slot.clone();
        let progress = service_progress.clone();
        async move {
            let tls = policy.tls;
            let mut response = route(request, handler, policy, flush_slot, progress).await;
            if tls {
                response.headers_mut().entry(header::STRICT_TRANSPORT_SECURITY).or_insert_with(
                    || HeaderValue::from_static("max-age=31536000"),
                );
            }
            Ok::<_, Infallible>(response)
        }
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_headers(MAX_HEADERS)
        .max_buf_size(MAX_HEAD_BYTES)
        .half_close(false)
        .keep_alive(true);
    let stream = FlushedStream {
        inner: stream,
        slot: flush_slot,
        progress: progress.clone(),
    };
    let conn = builder.serve_connection(TokioIo::new(stream), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => return,
        () = wait_stop(stopping) => {},
        reason = wait_connection_timeout(
            &progress,
            streaming_rx,
            conn_start,
            max_connection_age,
            stream_idle_timeout,
        ) => {
            if matches!(reason, ConnectionTimeout::StreamIdle) {
                return;
            }
        }
    }
    conn.as_mut().graceful_shutdown();
    let _ = timeout(DRAIN_TIMEOUT, conn).await;
}

async fn route<F, Fut>(
    request: Request<Incoming>,
    handler: F,
    policy: Policy,
    flush_slot: Arc<FlushSlot>,
    progress: Arc<StreamProgress>,
) -> Response<GuardedBody>
where
    F: Fn(IpAddr, Option<String>, Vec<u8>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Reply> + Send + 'static,
{
    let (parts, body) = request.into_parts();
    let rejection = if parts.uri.query().is_some() {
        // Session tokens travel only in JSON bodies; refuse anything in the URL.
        (StatusCode::BAD_REQUEST, "query_not_allowed")
    } else if let Some((mime, raw, gz, versioned)) =
        client_file(parts.uri.path(), policy.test_hooks)
    {
        if matches!(parts.method, Method::GET | Method::HEAD) {
            let (body_bytes, send_gzip) = match gz {
                Some(compressed) if accepts_gzip(&parts.headers) => (compressed, true),
                _ => (raw, false),
            };
            let mut response = json(StatusCode::OK, Bytes::from_static(body_bytes));
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            if versioned {
                headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                );
            }
            if gz.is_some() {
                headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
            }
            if send_gzip {
                headers.insert(
                    header::CONTENT_ENCODING,
                    HeaderValue::from_static("gzip"),
                );
            }
            if parts.uri.path() == CLIENT_PAGE {
                headers.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(&build().csp),
                );
            } else if parts.uri.path() == SERVICE_WORKER_PATH {
                // The worker fetches the shell from this origin and nothing else.
                headers.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("default-src 'none'; connect-src 'self'"),
                );
            }
            return response;
        }
        (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
    } else {
        match (parts.uri.path(), &parts.method) {
            ("/" | "/client", &Method::GET | &Method::HEAD) => {
                let mut response = json(StatusCode::FOUND, Bytes::new());
                let headers = response.headers_mut();
                headers.remove(header::CONTENT_TYPE);
                headers.insert(header::LOCATION, HeaderValue::from_static(CLIENT_PAGE));
                return response;
            }
            ("/" | "/client", _) => {
                (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
            }
            (HEALTH_PATH, &Method::GET | &Method::HEAD) => {
                return json(StatusCode::OK, Bytes::from_static(br#"{"ok":true}"#));
            }
            (API_PATH, &Method::POST) => match api_rejection(&parts.headers, &policy) {
                Some(rejection) => rejection,
                None => {
                    let client_ip =
                        resolve_client_ip(policy.peer_ip, &parts.headers, &policy.trusted_proxies);
                    if client_ip == policy.peer_ip
                        && let Some(tasks) = policy.tasks.upgrade()
                    {
                        tasks.observe_forwarding(
                            policy.peer_ip,
                            &parts.headers,
                            &policy.trusted_proxies,
                        );
                    }
                    let approved_origin = validated_origin(&parts.headers, &policy)
                        .ok()
                        .flatten();
                    return api(body, client_ip, approved_origin, handler, &policy, flush_slot)
                        .await;
                }
            },
            (HEALTH_PATH, _) | (API_PATH, _) => {
                (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
            }
            (path, &Method::GET | &Method::HEAD) if path.starts_with(DOWNLOADS_PREFIX) => {
                return downloads::serve_download(
                    path,
                    &parts.method,
                    &policy,
                    flush_slot,
                    progress,
                )
                .await;
            }
            (path, _) if path.starts_with(DOWNLOADS_PREFIX) => {
                if let Some(downloads) = &policy.downloads
                    && downloads.has_route(path).await
                {
                    (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
                } else {
                    (StatusCode::NOT_FOUND, "not_found")
                }
            }
            (path, &Method::GET) if path.starts_with(ATTACHMENTS_PREFIX) => {
                match common_api_rejection(&parts.headers, &policy) {
                    Some(rejection) => rejection,
                    None => {
                        return attachment_get(
                            path,
                            &parts.headers,
                            &policy,
                            flush_slot,
                            progress,
                        )
                        .await;
                    }
                }
            }
            (path, _) if path.starts_with(ATTACHMENTS_PREFIX) => {
                (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
            }
            _ => (StatusCode::NOT_FOUND, "not_found"),
        }
    };
    if !parts.headers.contains_key(header::EXPECT) {
        discard(body).await;
    }
    let mut response = failure(rejection.0, rejection.1);
    if rejection.0 == StatusCode::METHOD_NOT_ALLOWED {
        let allow = if matches!(parts.uri.path(), "/" | "/client" | HEALTH_PATH)
            || client_file(parts.uri.path(), policy.test_hooks).is_some()
            || parts.uri.path().starts_with(DOWNLOADS_PREFIX)
        {
            "GET, HEAD"
        } else if parts.uri.path().starts_with(ATTACHMENTS_PREFIX) {
            "GET"
        } else {
            "POST"
        };
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(allow));
    }
    response
}

fn common_api_rejection(headers: &HeaderMap, policy: &Policy) -> Option<(StatusCode, &'static str)> {
    if cross_origin(headers) || !origin_allowed(headers, policy) {
        return Some((StatusCode::FORBIDDEN, "cross_origin_forbidden"));
    }
    if let Some(expected) = headers.get("x-noise-server-pin")
        && policy.server_pin.as_ref() != Some(expected)
    {
        return Some((StatusCode::CONFLICT, "server_identity_changed"));
    }
    None
}

fn api_rejection(headers: &HeaderMap, policy: &Policy) -> Option<(StatusCode, &'static str)> {
    if let Some(rejection) = common_api_rejection(headers, policy) {
        return Some(rejection);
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

fn parse_attachment_path(path: &str) -> Option<(i64, String)> {
    let rest = path.strip_prefix(ATTACHMENTS_PREFIX)?;
    let (chan, id) = rest.split_once('/')?;
    if id.is_empty() || id.contains('/') {
        return None;
    }
    let channel_id: i64 = chan.parse().ok()?;
    if channel_id <= 0 {
        return None;
    }
    Some((channel_id, id.to_owned()))
}

fn bearer_session(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(raw), None) = (values.next(), values.next()) else {
        return None;
    };
    let text = raw.to_str().ok()?;
    let (scheme, token) = text.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() || token.contains(' ') {
        return None;
    }
    Some(token.to_owned())
}

fn collect_if_none_match(headers: &HeaderMap) -> Option<String> {
    let mut values = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let first = values.next()?;
    let mut combined = first.to_owned();
    for next in values {
        combined.push(',');
        combined.push_str(next);
    }
    Some(combined)
}

async fn attachment_get(
    path: &str,
    headers: &HeaderMap,
    policy: &Policy,
    flush_slot: Arc<FlushSlot>,
    progress: Arc<StreamProgress>,
) -> Response<GuardedBody> {
    let Some(handler) = policy.attachments.clone() else {
        return failure(StatusCode::NOT_FOUND, "not_found");
    };
    let Some((channel_id, attachment_id)) = parse_attachment_path(path) else {
        return failure(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Some(session) = bearer_session(headers) else {
        return failure(StatusCode::UNAUTHORIZED, "unauthenticated");
    };
    let if_none_match = collect_if_none_match(headers);
    let Ok(permit) = policy.in_flight.clone().try_acquire_owned() else {
        let mut response = failure(StatusCode::SERVICE_UNAVAILABLE, "server_busy");
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    };
    let req = AttachmentRequest {
        channel_id,
        attachment_id,
        session,
        if_none_match,
        tasks: policy.tasks.clone(),
        permit,
        auth: policy.auth.clone(),
    };
    match handler(req).await {
        AttachmentReply::NotModified { etag } => {
            let mut response = Response::new(GuardedBody::plain(Bytes::new()));
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            let h = response.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&etag) {
                h.insert(header::ETAG, v);
            }
            for (name, value) in [
                (header::CACHE_CONTROL, "private, no-cache"),
                (header::VARY, "Authorization"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::REFERRER_POLICY, "no-referrer"),
                (
                    header::HeaderName::from_static("cross-origin-resource-policy"),
                    "same-origin",
                ),
            ] {
                h.insert(name, HeaderValue::from_static(value));
            }
            response
        }
        AttachmentReply::Stream {
            etag,
            sha256,
            size_bytes,
            rx,
            guard,
        } => {
            let stream_guard = if size_bytes > 0 {
                Some(progress.begin_stream())
            } else {
                None
            };
            let combined_guard: Option<Box<dyn Send + Sync>> = match (guard, stream_guard) {
                (Some(g), Some(s)) => Some(Box::new((g, s))),
                (Some(g), None) => Some(g),
                (None, Some(s)) => Some(Box::new(s)),
                (None, None) => None,
            };
            let mut response = Response::new(GuardedBody::stream(
                rx,
                size_bytes,
                combined_guard,
                flush_slot,
            ));
            *response.status_mut() = StatusCode::OK;
            let h = response.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&etag) {
                h.insert(header::ETAG, v);
            }
            if let Ok(v) = HeaderValue::from_str(&sha256) {
                h.insert(header::HeaderName::from_static("x-noise-sha256"), v);
            }
            for (name, value) in [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CONTENT_DISPOSITION, "attachment"),
                (header::CACHE_CONTROL, "private, no-cache"),
                (header::VARY, "Authorization"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::REFERRER_POLICY, "no-referrer"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; sandbox; frame-ancestors 'none'",
                ),
                (
                    header::HeaderName::from_static("cross-origin-resource-policy"),
                    "same-origin",
                ),
            ] {
                h.insert(name, HeaderValue::from_static(value));
            }
            response
        }
        AttachmentReply::Error {
            status,
            code,
            retry_after_secs,
        } => {
            let body = serde_json::to_vec(&serde_json::json!({"ok": false, "error": code}))
                .expect("JSON error is serializable");
            let mut response = json(status, Bytes::from(body));
            if let Some(secs) = retry_after_secs
                && let Ok(v) = HeaderValue::from_str(&secs.max(1).to_string())
            {
                response.headers_mut().insert(header::RETRY_AFTER, v);
            }
            response
        }
    }
}

/// Peek at a JSON request envelope's `(area, command.op)` without copying other
/// fields (such as an upload's base64 body), and test them with `pred`.
pub(crate) fn match_request_op(bytes: &[u8], pred: impl FnOnce(&str, &str) -> bool) -> bool {
    #[derive(serde::Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow)]
        request: Req<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Req<'a> {
        #[serde(borrow)]
        area: std::borrow::Cow<'a, str>,
        #[serde(borrow)]
        command: Cmd<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Cmd<'a> {
        #[serde(borrow)]
        op: std::borrow::Cow<'a, str>,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .is_ok_and(|msg| pred(msg.request.area.as_ref(), msg.request.command.op.as_ref()))
}

/// Whether a JSON RPC body is a read-only `events.wait` long-poll.
/// Side-effect-free long-polls run inline on the connection future so a client
/// disconnect cancels them immediately (releasing the slot without lingering
/// for the remaining `timeout_ms`) and parked waiters never starve `in_flight`.
fn is_events_wait(bytes: &[u8]) -> bool {
    // A body naming the area and op in plain text holds both words; one
    // without either (and without escapes, which could spell them) is some
    // other request, known without parsing it.
    fn holds(bytes: &[u8], word: &[u8]) -> bool {
        bytes.windows(word.len()).any(|window| window == word)
    }
    let may_be_wait =
        bytes.contains(&b'\\') || (holds(bytes, b"wait") && holds(bytes, b"events"));
    may_be_wait && match_request_op(bytes, |area, op| area == "events" && op == "wait")
}

fn reply_response(reply: Reply, flush_slot: Arc<FlushSlot>) -> Response<GuardedBody> {
    match reply.retry_after_ms {
        Some(ms) => {
            let seconds = ms.div_ceil(1000).max(1);
            let mut response = json_reply(StatusCode::TOO_MANY_REQUESTS, reply, flush_slot);
            if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        None => json_reply(StatusCode::OK, reply, flush_slot),
    }
}

/// Resolves the client IP for per-origin rate limiting.
///
/// Forwarded headers (`X-Forwarded-For`, `X-Real-IP`) are ignored unless
/// `NOISE_WEB_TRUSTED_PROXIES` is explicitly configured AND the TCP peer socket
/// address matches one of the configured trusted proxy CIDRs. When trusted,
/// walks `X-Forwarded-For` from right to left and picks the rightmost address
/// not itself inside `trusted_proxies`, preventing client-supplied left-side
/// spoofing.
fn resolve_client_ip(peer_ip: IpAddr, headers: &HeaderMap, trusted_proxies: &[IpNet]) -> IpAddr {
    if trusted_proxies.is_empty() || !trusted_proxies.iter().any(|net| net.contains(peer_ip)) {
        return peer_ip;
    }
    let mut xff_ips: Vec<IpAddr> = Vec::new();
    let mut saw_xff = false;
    for raw in headers.get_all("x-forwarded-for") {
        saw_xff = true;
        let Ok(text) = raw.to_str() else {
            return peer_ip;
        };
        for part in text.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(ip) = trimmed.parse::<IpAddr>() {
                xff_ips.push(ip);
            } else {
                // Keep only the suffix after any malformed client-injected prefix.
                xff_ips.clear();
            }
        }
    }
    if saw_xff {
        if let Some(&client) = xff_ips
            .iter()
            .rev()
            .find(|&&ip| !trusted_proxies.iter().any(|net| net.contains(ip)))
        {
            return client;
        }
        if let Some(&first) = xff_ips.first() {
            return first;
        }
        return peer_ip;
    }
    if let Some(real_ip) = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return real_ip;
    }
    peer_ip
}

async fn api<F, Fut>(
    body: Incoming,
    client_ip: IpAddr,
    approved_origin: Option<String>,
    handler: F,
    policy: &Policy,
    flush_slot: Arc<FlushSlot>,
) -> Response<GuardedBody>
where
    F: Fn(IpAddr, Option<String>, Vec<u8>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Reply> + Send + 'static,
{
    let bytes = match read_body(body).await {
        Ok(bytes) => bytes,
        Err((status, code)) => return failure(status, code),
    };
    if is_events_wait(&bytes) {
        if policy.tasks.upgrade().is_none() {
            return failure(StatusCode::SERVICE_UNAVAILABLE, "server_stopping");
        }
        // Run read-only long-polls directly on the connection future so TCP
        // disconnect drops and cancels the wait immediately and parked waiters
        // never pin `in_flight` slots.
        let reply = handler(client_ip, approved_origin, bytes).await;
        return reply_response(reply, flush_slot);
    }
    // Handlers keep running after a client disconnects, so their number is
    // capped separately from connections. Refuse rather than queue.
    let Ok(permit) = policy.in_flight.clone().try_acquire_owned() else {
        let mut response = failure(StatusCode::SERVICE_UNAVAILABLE, "server_busy");
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    };
    // Run the handler on a tracked task so a client disconnect cannot cancel a
    // state change halfway through while host shutdown can still abort and
    // await every in-flight handler. The permit lives until the handler ends.
    let Some(tasks) = policy.tasks.upgrade() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "server_stopping");
    };
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let work = handler(client_ip, approved_origin, bytes);
    let spawned = tasks
        .spawn_handler(async move {
            let _permit = permit;
            let reply = work.await;
            let _ = reply_tx.send(reply);
        })
        .await;
    if !spawned {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "server_stopping");
    }
    match reply_rx.await {
        Ok(reply) => reply_response(reply, flush_slot),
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
fn validated_origin(
    headers: &HeaderMap,
    policy: &Policy,
) -> std::result::Result<Option<String>, ()> {
    let mut values = headers.get_all(header::ORIGIN).iter();
    let origin = match (values.next(), values.next()) {
        (None, _) => return Ok(None),
        (Some(value), None) => value.to_str().ok().and_then(normalize_origin),
        (Some(_), Some(_)) => return Err(()),
    };
    let Some(origin) = origin else {
        return Err(());
    }; // includes "null"
    if !policy.origins.is_empty() {
        return if policy.origins.contains(&origin) {
            Ok(Some(origin))
        } else {
            Err(())
        };
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return Err(());
    };
    let scheme = if policy.tls { "https" } else { "http" };
    let Some(own) = host
        .to_str()
        .ok()
        .and_then(|h| normalize_origin(&format!("{scheme}://{h}")))
    else {
        return Err(());
    };
    // Without configuration, trust only hosts that DNS rebinding cannot
    // point at this listener: IP literals and localhost.
    if origin == own && literal_host(&own) {
        Ok(Some(origin))
    } else {
        Err(())
    }
}

fn origin_allowed(headers: &HeaderMap, policy: &Policy) -> bool {
    validated_origin(headers, policy).is_ok()
}

/// Normalize `scheme://host[:port]` for comparison: lowercase, default port
/// removed. Anything else, including paths, credentials and `null`, is `None`.
pub fn normalize_origin(value: &str) -> Option<String> {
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
        let addr = address.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (format!("[{addr}]"), port)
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

fn failure(status: StatusCode, code: &'static str) -> Response<GuardedBody> {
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

fn json(status: StatusCode, body: Bytes) -> Response<GuardedBody> {
    json_with_body(status, GuardedBody::plain(body))
}

fn json_reply(status: StatusCode, reply: Reply, flush_slot: Arc<FlushSlot>) -> Response<GuardedBody> {
    json_with_body(
        status,
        GuardedBody::with_guard(Bytes::from(reply.body), reply.guard, flush_slot),
    )
}

fn json_with_body(status: StatusCode, body: GuardedBody) -> Response<GuardedBody> {
    let mut response = Response::new(body);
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
