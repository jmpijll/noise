use super::*;

/// Per-IP counter for unauthenticated (pre-auth) connections so one direct IP
/// cannot slowloris out the whole host.
pub(super) struct PreAuthTracker {
    pub(super) limit: usize,
    pub(super) counts: std::sync::Mutex<HashMap<IpAddr, usize>>,
}

pub(super) struct PreAuthGuard {
    pub(super) tracker: Arc<PreAuthTracker>,
    pub(super) ip: IpAddr,
}

impl Drop for PreAuthGuard {
    fn drop(&mut self) {
        let mut counts = self
            .tracker
            .counts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(count) = counts.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}

impl PreAuthTracker {
    pub(super) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            counts: std::sync::Mutex::new(HashMap::new()),
        })
    }

    pub(super) fn try_acquire(self: &Arc<Self>, ip: IpAddr) -> Option<PreAuthGuard> {
        let ip = pre_auth_bucket(ip);
        let mut counts = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        let entry = counts.entry(ip).or_insert(0);
        if *entry >= self.limit {
            return None;
        }
        *entry += 1;
        Some(PreAuthGuard {
            tracker: self.clone(),
            ip,
        })
    }
}

/// Handle allowing a handler to promote its connection out of the per-IP
/// pre-auth pool as soon as authentication succeeds (releasing the pre-auth
/// slot immediately even if the request stays parked, e.g. `events.wait`).
#[derive(Clone, Default)]
pub(crate) struct ConnectionAuth {
    guard: Arc<std::sync::Mutex<Option<PreAuthGuard>>>,
}

impl ConnectionAuth {
    pub(super) fn with_guard(guard: Option<PreAuthGuard>) -> Self {
        Self {
            guard: Arc::new(std::sync::Mutex::new(guard)),
        }
    }

    pub(crate) fn mark_authenticated(&self) {
        let _ = self
            .guard
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }
}

/// Reply produced by an HTTP API handler, optionally carrying an opaque guard
/// that stays alive until Hyper has written and flushed the response bytes to
/// the connection stream (or the connection drops).
pub(crate) struct Reply {
    pub(crate) body: Vec<u8>,
    pub(crate) guard: Option<Box<dyn Send + Sync>>,
    /// A rate-limit refusal: sent as HTTP 429 with `Retry-After`.
    pub(crate) retry_after_ms: Option<u64>,
}

impl Reply {
    pub(crate) fn bytes(body: Vec<u8>) -> Self {
        Self {
            body,
            guard: None,
            retry_after_ms: None,
        }
    }

    pub(crate) fn with_guard(body: Vec<u8>, guard: impl Send + Sync + 'static) -> Self {
        Self {
            body,
            guard: Some(Box::new(guard)),
            retry_after_ms: None,
        }
    }

    /// Answer with HTTP 429 and `Retry-After` (whole seconds, rounded up).
    pub(crate) fn rate_limited(mut self, retry_after_ms: Option<u64>) -> Self {
        self.retry_after_ms = retry_after_ms;
        self
    }
}

#[derive(Default)]
pub(super) struct TaskGroup {
    pub(super) closed: bool,
    pub(super) tasks: JoinSet<()>,
}

/// Tracks every active HTTP connection task and per-request API handler task
/// so host shutdown can abort and await them all (cancelling outbound calls
/// such as Klipy and releasing any captured `Arc<Product>` references).
#[derive(Default)]
pub(crate) struct HttpTasks {
    pub(crate) ignored_forwarding: Arc<std::sync::atomic::AtomicBool>,
    forwarding_hints: std::sync::Mutex<ForwardingHints>,
    connections: tokio::sync::Mutex<TaskGroup>,
    handlers: tokio::sync::Mutex<TaskGroup>,
}

impl HttpTasks {
    // Diagnostic only. Even a direct client can send these headers. Never
    // infer trust, log a header value or change the rate-limit key.
    pub(super) fn observe_forwarding(&self, peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) {
        if (headers.contains_key("x-forwarded-for") || headers.contains_key("x-real-ip"))
            && !trusted.iter().any(|net| net.contains(peer))
        {
            self.ignored_forwarding.store(true, Ordering::Relaxed);
            let hint = self.forwarding_hints.lock().unwrap().observe(peer, trusted);
            if let Some(hint) = hint {
                eprintln!("{hint}");
            }
        }
    }

    pub(super) async fn spawn_connection(&self, task: impl Future<Output = ()> + Send + 'static) -> bool {
        let mut group = self.connections.lock().await;
        if group.closed {
            return false;
        }
        while group.tasks.try_join_next().is_some() {}
        group.tasks.spawn(task);
        true
    }

    pub(crate) async fn spawn_handler(&self, task: impl Future<Output = ()> + Send + 'static) -> bool {
        let mut group = self.handlers.lock().await;
        if group.closed {
            return false;
        }
        while group.tasks.try_join_next().is_some() {}
        group.tasks.spawn(task);
        true
    }

    pub(super) async fn reap_connections(&self) {
        let mut group = self.connections.lock().await;
        while group.tasks.try_join_next().is_some() {}
    }

    pub(super) async fn drain_connections(&self, deadline: Instant) {
        let mut group = self.connections.lock().await;
        group.closed = true;
        let drained = timeout_at(deadline, async {
            while group.tasks.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            group.tasks.shutdown().await;
        }
    }

    pub(super) async fn drain_handlers(&self, deadline: Instant) {
        let mut group = self.handlers.lock().await;
        group.closed = true;
        let drained = timeout_at(deadline, async {
            while group.tasks.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            group.tasks.shutdown().await;
        }
    }

    /// Abort and await every tracked HTTP connection and per-request handler.
    pub(crate) async fn shutdown(&self) {
        {
            let mut group = self.connections.lock().await;
            group.closed = true;
            group.tasks.shutdown().await;
        }
        {
            let mut group = self.handlers.lock().await;
            group.closed = true;
            group.tasks.shutdown().await;
        }
    }
}

#[derive(Default)]
struct ForwardingHints {
    private: Vec<IpAddr>,
    warned_public: bool,
}

impl ForwardingHints {
    fn observe(&mut self, peer: IpAddr, trusted: &[IpNet]) -> Option<String> {
        let peer = normalize_ip(peer);
        if !is_loopback_or_private(peer) {
            // A direct client can send this header. Never retain or print
            // its public address, or spend a private proxy's suggestion.
            if self.warned_public {
                return None;
            }
            self.warned_public = true;
            return Some("Ignored forwarding headers from an untrusted public peer. If you run a proxy, check NOISE_WEB_TRUSTED_PROXIES.".into());
        }
        if self.private.len() >= 4 || self.private.contains(&peer) {
            return None;
        }
        self.private.push(peer);
        let setting = proxy_setting(peer, trusted);
        Some(format!("Ignored forwarding headers. Clients may share rate limits. Only if you verify this peer is your proxy, set\n{setting}"))
    }
}

fn proxy_setting(peer: IpAddr, trusted: &[IpNet]) -> String {
    let peer = normalize_ip(peer);
    let prefix = if peer.is_ipv4() { 32 } else { 128 };
    let mut list: Vec<_> = trusted.iter().map(ToString::to_string).collect();
    list.push(format!("{peer}/{prefix}"));
    format!("{ENV_TRUSTED_PROXIES}={}", list.join(","))
}

#[test]
fn suggested_proxy_is_one_socket_peer_and_keeps_the_existing_list() {
    let proxy = "::ffff:172.18.0.2".parse().unwrap();
    assert_eq!(
        proxy_setting(proxy, &[]),
        "NOISE_WEB_TRUSTED_PROXIES=172.18.0.2/32"
    );
    let trusted = [IpNet::parse("172.18.0.2").unwrap()];
    assert_eq!(
        proxy_setting("fd00::1".parse().unwrap(), &trusted),
        "NOISE_WEB_TRUSTED_PROXIES=172.18.0.2/32,fd00::1/128"
    );
}

#[test]
fn a_public_sender_never_uses_a_private_hint_or_discloses_its_address() {
    let mut hints = ForwardingHints::default();
    let public = "93.184.216.34".parse().unwrap();
    let warning = hints.observe(public, &[]).unwrap();
    assert!(!warning.contains("93.184.") && !warning.contains('='));
    assert!(hints.observe("2001:db8::1".parse().unwrap(), &[]).is_none());
    for i in 1..=4 {
        let peer = IpAddr::from([10, 0, 0, i]);
        let warning = hints.observe(peer, &[]).unwrap();
        assert!(warning.ends_with(&format!("NOISE_WEB_TRUSTED_PROXIES={peer}/32")));
        assert!(hints.observe(peer, &[]).is_none());
    }
    assert!(hints.observe("10.0.0.5".parse().unwrap(), &[]).is_none());
    assert_eq!(hints.private.len(), 4);
}

#[derive(Default)]
pub(super) struct FlushSlot {
    pub(super) pending: std::sync::Mutex<Vec<Box<dyn Send + Sync>>>,
}

impl FlushSlot {
    pub(super) fn arm(&self, guard: Box<dyn Send + Sync>) {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(guard);
    }

    pub(super) fn release(&self) {
        let guards = std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        drop(guards);
    }
}

/// Tracks whether a streaming attachment response is active on a connection
/// and when the last non-empty write completed on its underlying stream.
pub(super) struct StreamProgress {
    pub(super) conn_start: Instant,
    pub(super) last_write_us: AtomicU64,
    pub(super) streaming: watch::Sender<bool>,
}

impl StreamProgress {
    pub(super) fn new(conn_start: Instant) -> (Arc<Self>, watch::Receiver<bool>) {
        let (streaming, rx) = watch::channel(false);
        (
            Arc::new(Self {
                conn_start,
                last_write_us: AtomicU64::new(0),
                streaming,
            }),
            rx,
        )
    }

    pub(super) fn elapsed_us(&self) -> u64 {
        self.conn_start
            .elapsed()
            .as_micros()
            .min(u128::from(u64::MAX)) as u64
    }

    pub(super) fn begin_stream(self: &Arc<Self>) -> StreamActiveGuard {
        self.last_write_us
            .store(self.elapsed_us(), Ordering::Release);
        self.streaming.send_replace(true);
        StreamActiveGuard {
            progress: self.clone(),
        }
    }

    pub(super) fn note_write(&self) {
        self.last_write_us
            .store(self.elapsed_us(), Ordering::Release);
    }

    pub(super) fn last_write_us(&self) -> u64 {
        self.last_write_us.load(Ordering::Acquire)
    }
}

pub(super) struct StreamActiveGuard {
    pub(super) progress: Arc<StreamProgress>,
}

impl Drop for StreamActiveGuard {
    fn drop(&mut self) {
        self.progress.streaming.send_replace(false);
    }
}

/// Wraps an HTTP/1.1 connection stream so response guards armed by
/// [`GuardedBody`] are dropped only after Hyper flushes the encoded response
/// bytes to the underlying stream (or the stream itself is dropped), while
/// recording write progress for streaming attachment idle timeouts.
pub(super) struct FlushedStream<S> {
    pub(super) inner: S,
    pub(super) slot: Arc<FlushSlot>,
    pub(super) progress: Arc<StreamProgress>,
}

impl<S> Drop for FlushedStream<S> {
    fn drop(&mut self) {
        self.slot.release();
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for FlushedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for FlushedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let res = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = res
            && n > 0
        {
            self.progress.note_write();
        }
        res
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let res = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        if let Poll::Ready(Ok(n)) = res
            && n > 0
        {
            self.progress.note_write();
        }
        res
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let res = Pin::new(&mut self.inner).poll_flush(cx);
        if res.is_ready() {
            self.slot.release();
        }
        res
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let res = Pin::new(&mut self.inner).poll_shutdown(cx);
        if res.is_ready() {
            self.slot.release();
        }
        res
    }
}
