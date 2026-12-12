use super::*;

/// Request passed to the streamed attachment GET handler.
pub(crate) struct AttachmentRequest {
    pub(crate) channel_id: i64,
    pub(crate) attachment_id: String,
    pub(crate) session: String,
    pub(crate) if_none_match: Option<String>,
    pub(crate) tasks: Weak<HttpTasks>,
    pub(crate) permit: tokio::sync::OwnedSemaphorePermit,
    pub(crate) auth: ConnectionAuth,
}

/// Reply returned by the streamed attachment GET handler.
pub(crate) enum AttachmentReply {
    NotModified {
        etag: String,
    },
    Stream {
        etag: String,
        sha256: String,
        size_bytes: u64,
        rx: mpsc::Receiver<io::Result<Bytes>>,
        guard: Option<Box<dyn Send + Sync>>,
    },
    Error {
        status: StatusCode,
        code: String,
        retry_after_secs: Option<u64>,
    },
}

pub(crate) type AttachmentHandler = Arc<
    dyn Fn(AttachmentRequest) -> Pin<Box<dyn Future<Output = AttachmentReply> + Send>> + Send + Sync,
>;

pub(super) enum BodyKind {
    Plain(Option<Bytes>),
    Stream {
        rx: mpsc::Receiver<io::Result<Bytes>>,
        remaining: u64,
        done: bool,
    },
}

pub(super) struct GuardedBody {
    pub(super) kind: BodyKind,
    pub(super) guard: Option<Box<dyn Send + Sync>>,
    pub(super) flush_slot: Option<Arc<FlushSlot>>,
}

impl GuardedBody {
    pub(super) fn plain(data: Bytes) -> Self {
        Self {
            kind: BodyKind::Plain(Some(data)),
            guard: None,
            flush_slot: None,
        }
    }

    pub(super) fn with_guard(
        data: Bytes,
        guard: Option<Box<dyn Send + Sync>>,
        flush_slot: Arc<FlushSlot>,
    ) -> Self {
        Self {
            kind: BodyKind::Plain(Some(data)),
            guard,
            flush_slot: Some(flush_slot),
        }
    }

    pub(super) fn stream(
        rx: mpsc::Receiver<io::Result<Bytes>>,
        size_bytes: u64,
        guard: Option<Box<dyn Send + Sync>>,
        flush_slot: Arc<FlushSlot>,
    ) -> Self {
        if size_bytes == 0 {
            return Self::with_guard(Bytes::new(), guard, flush_slot);
        }
        Self {
            kind: BodyKind::Stream {
                rx,
                remaining: size_bytes,
                done: false,
            },
            guard,
            flush_slot: Some(flush_slot),
        }
    }
}

impl hyper::body::Body for GuardedBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.as_mut().get_mut();
        match &mut this.kind {
            BodyKind::Plain(slot) => match slot.take() {
                Some(bytes) => {
                    if let (Some(guard), Some(flush)) = (this.guard.take(), this.flush_slot.take()) {
                        flush.arm(guard);
                    }
                    if bytes.is_empty() {
                        Poll::Ready(None)
                    } else {
                        Poll::Ready(Some(Ok(Frame::data(bytes))))
                    }
                }
                None => Poll::Ready(None),
            },
            BodyKind::Stream { rx, remaining, done } => {
                if *done {
                    if let (Some(guard), Some(flush)) = (this.guard.take(), this.flush_slot.take()) {
                        flush.arm(guard);
                    }
                    return Poll::Ready(None);
                }
                match rx.poll_recv(cx) {
                    Poll::Pending => Poll::Pending,
                    Poll::Ready(Some(Ok(bytes))) => {
                        *remaining = remaining.saturating_sub(bytes.len() as u64);
                        if *remaining == 0 {
                            *done = true;
                            if let (Some(guard), Some(flush)) =
                                (this.guard.take(), this.flush_slot.take())
                            {
                                flush.arm(guard);
                            }
                        }
                        if bytes.is_empty() {
                            cx.waker().wake_by_ref();
                            Poll::Pending
                        } else {
                            Poll::Ready(Some(Ok(Frame::data(bytes))))
                        }
                    }
                    Poll::Ready(Some(Err(err))) => {
                        *done = true;
                        this.guard.take();
                        this.flush_slot.take();
                        Poll::Ready(Some(Err(err)))
                    }
                    Poll::Ready(None) => {
                        *done = true;
                        if *remaining > 0 {
                            this.guard.take();
                            this.flush_slot.take();
                            Poll::Ready(Some(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "attachment stream ended early",
                            ))))
                        } else {
                            if let (Some(guard), Some(flush)) =
                                (this.guard.take(), this.flush_slot.take())
                            {
                                flush.arm(guard);
                            }
                            Poll::Ready(None)
                        }
                    }
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.kind {
            BodyKind::Plain(data) => data.is_none(),
            BodyKind::Stream { done, .. } => *done,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.kind {
            BodyKind::Plain(Some(bytes)) => SizeHint::with_exact(bytes.len() as u64),
            BodyKind::Plain(None) => SizeHint::with_exact(0),
            BodyKind::Stream { remaining, .. } => SizeHint::with_exact(*remaining),
        }
    }
}
