use super::*;

pub(super) const ATTACHMENT_DB_BATCH_BYTES: usize = 256 * 1024;
pub(super) const ATTACHMENT_LIVE_SLICE_BYTES: usize = 64 * 1024;
pub(super) const ATTACHMENT_READ_SLOT_WAIT: Duration = Duration::from_secs(10);

pub(super) enum SliceRead {
    Bytes(Vec<u8>),
    Cancelled,
    Error(anyhow::Error),
}

pub(super) fn is_transient_read_busy(error: &anyhow::Error) -> bool {
    error.to_string() == "server busy"
        || matches!(
            sqlite_failure(error),
            Some((
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                _,
            ))
        )
}

pub(super) fn etag_matches(if_none_match: &str, expected: &str) -> bool {
    if_none_match.split(',').any(|part| {
        let tag = part.trim();
        if tag == "*" {
            return true;
        }
        let tag = tag.strip_prefix("W/").unwrap_or(tag);
        tag == expected
    })
}

pub(super) fn attachment_error(error: &anyhow::Error) -> crate::web::AttachmentReply {
    use hyper::StatusCode;
    if let Some(code) = error.downcast_ref::<accounts::Denied>() {
        let status = match code {
            accounts::Denied::Unauthenticated => StatusCode::UNAUTHORIZED,
            accounts::Denied::Removed
            | accounts::Denied::Banned
            | accounts::Denied::Forbidden => StatusCode::FORBIDDEN,
            accounts::Denied::NotFound => StatusCode::NOT_FOUND,
            accounts::Denied::InvalidInput(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::CONFLICT,
        };
        return crate::web::AttachmentReply::Error {
            status,
            code: code.to_string(),
            retry_after_secs: None,
        };
    }
    if let Some(code) = error.downcast_ref::<history::Denied>() {
        let status = match code {
            history::Denied::Unauthenticated => StatusCode::UNAUTHORIZED,
            history::Denied::Forbidden => StatusCode::FORBIDDEN,
            history::Denied::NotFound => StatusCode::NOT_FOUND,
            history::Denied::Expired => StatusCode::GONE,
            history::Denied::InvalidInput(_) => StatusCode::BAD_REQUEST,
            history::Denied::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            _ => StatusCode::CONFLICT,
        };
        return crate::web::AttachmentReply::Error {
            status,
            code: code.to_string(),
            retry_after_secs: None,
        };
    }
    match error.to_string().as_str() {
        "server busy" => crate::web::AttachmentReply::Error {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "server_busy".into(),
            retry_after_secs: Some(1),
        },
        "server stopping" => crate::web::AttachmentReply::Error {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "server_stopping".into(),
            retry_after_secs: Some(1),
        },
        _ => match sqlite_failure(error) {
            Some((rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked, _)) => {
                crate::web::AttachmentReply::Error {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    code: "server_busy".into(),
                    retry_after_secs: Some(1),
                }
            }
            _ => {
                log_failure("history.attachment_get", error);
                crate::web::AttachmentReply::Error {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code: "request_failed".into(),
                    retry_after_secs: None,
                }
            }
        },
    }
}

pub(super) async fn stream_attachment(
    product: Arc<Product>,
    req: crate::web::AttachmentRequest,
) -> crate::web::AttachmentReply {
    let Some(in_flight) = product.requests.try_admit() else {
        return crate::web::AttachmentReply::Error {
            status: hyper::StatusCode::SERVICE_UNAVAILABLE,
            code: "server_stopping".into(),
            retry_after_secs: Some(1),
        };
    };
    let session = req.session.clone();
    let channel_id = req.channel_id;
    let attachment_id = req.attachment_id.clone();
    let now_ms = product.now_ms();
    let meta = match product
        .with_read_db(move |db| {
            history::open_attachment(db, &session, channel_id, &attachment_id, now_ms)
        })
        .await
    {
        Ok(meta) => meta,
        Err(err) => return attachment_error(&err),
    };
    req.auth.mark_authenticated();

    let etag = format!("\"{}\"", meta.sha256);
    if req
        .if_none_match
        .as_deref()
        .is_some_and(|hdr| etag_matches(hdr, &etag))
    {
        return crate::web::AttachmentReply::NotModified { etag };
    }

    let shared_guard = Arc::new((in_flight, req.permit));
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<bytes::Bytes>>(1);
    if meta.size_bytes == 0 {
        drop(tx);
        return crate::web::AttachmentReply::Stream {
            etag,
            sha256: meta.sha256,
            size_bytes: 0,
            rx,
            guard: Some(Box::new(shared_guard)),
        };
    }

    let Some(tasks) = req.tasks.upgrade() else {
        return crate::web::AttachmentReply::Error {
            status: hyper::StatusCode::SERVICE_UNAVAILABLE,
            code: "server_stopping".into(),
            retry_after_secs: Some(1),
        };
    };

    let prod = product.clone();
    let token = req.session;
    let att_id = req.attachment_id;
    let upload_id = meta.upload_id;
    let total_size = meta.size_bytes;
    let producer_guard = shared_guard.clone();
    let spawned = tasks
        .spawn_handler(async move {
            let _guard = producer_guard;
            let mut offset = 0u64;
            while offset < total_size {
                if prod.requests.is_stopping() || tx.is_closed() {
                    return;
                }
                // Wait for channel capacity before pacing or reading so a
                // stalled client never holds the shared pacer and we never read
                // ahead of what can be sent immediately.
                let send_permit = tokio::select! {
                    biased;
                    () = prod.requests.wait_stopping() => return,
                    res = tx.reserve() => match res {
                        Ok(permit) => permit,
                        Err(_) => return,
                    },
                };

                let live = !prod.live.lock().unwrap().is_empty();
                let max_bytes = if live {
                    ATTACHMENT_LIVE_SLICE_BYTES
                } else {
                    ATTACHMENT_DB_BATCH_BYTES
                };

                // During a live call, wait on the shared pacer BEFORE
                // authorizing and reading the next slice, and do not advance
                // the pacer until the slice is actually ready to send.
                let mut pace = if live {
                    let gate = tokio::select! {
                        biased;
                        () = prod.requests.wait_stopping() => return,
                        () = tx.closed() => return,
                        gate = prod.attachment_pace.lock() => gate,
                    };
                    let scheduled = *gate;
                    let now = Instant::now();
                    let waited = if scheduled > now {
                        tokio::select! {
                            biased;
                            () = prod.requests.wait_stopping() => return,
                            () = tx.closed() => return,
                            () = tokio::time::sleep_until(scheduled) => {}
                        }
                        true
                    } else {
                        false
                    };
                    Some((gate, scheduled, waited))
                } else {
                    None
                };

                let batch = match prod
                    .read_attachment_slice_patient(
                        &tx,
                        &token,
                        channel_id,
                        &att_id,
                        &upload_id,
                        offset,
                        total_size,
                        max_bytes,
                    )
                    .await
                {
                    SliceRead::Bytes(bytes) => bytes,
                    SliceRead::Cancelled => return,
                    SliceRead::Error(err) => {
                        drop(pace);
                        let kind = if err.downcast_ref::<accounts::Denied>().is_some()
                            || err.downcast_ref::<history::Denied>().is_some()
                        {
                            std::io::ErrorKind::PermissionDenied
                        } else {
                            std::io::ErrorKind::Other
                        };
                        send_permit.send(Err(std::io::Error::new(kind, err.to_string())));
                        return;
                    }
                };
                if batch.is_empty() {
                    drop(pace);
                    send_permit.send(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "short attachment read",
                    )));
                    return;
                }
                if prod.requests.is_stopping() || tx.is_closed() {
                    return;
                }

                // Advance the shared pacer only now that the slice is
                // authorized, read, and ready to send on an open channel.
                if let Some((ref mut gate, scheduled, waited)) = pace
                    && !prod.live.lock().unwrap().is_empty()
                {
                    let duration = Duration::from_secs_f64(
                        batch.len() as f64 * 0.008 / f64::from(prod.attachment_kbps),
                    );
                    let now = Instant::now();
                    **gate = if waited && now.saturating_duration_since(scheduled) <= duration {
                        (scheduled + duration).max(now)
                    } else {
                        now + duration
                    };
                }
                drop(pace);

                offset += batch.len() as u64;
                send_permit.send(Ok(bytes::Bytes::from(batch)));
            }
        })
        .await;
    if !spawned {
        return crate::web::AttachmentReply::Error {
            status: hyper::StatusCode::SERVICE_UNAVAILABLE,
            code: "server_stopping".into(),
            retry_after_secs: Some(1),
        };
    }

    crate::web::AttachmentReply::Stream {
        etag,
        sha256: meta.sha256,
        size_bytes: meta.size_bytes,
        rx,
        guard: Some(Box::new(shared_guard)),
    }
}
