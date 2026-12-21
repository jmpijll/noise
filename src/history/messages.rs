use std::collections::HashSet;

use anyhow::{Result, anyhow};
use ring::digest::{Context as DigestContext, SHA256};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use super::read_state::{ensure_thread_marker, index_mentions};
use super::sync::{
    PurgeResult, commit_cleanup_and_deny, commit_cleanup_and_err, finalize_purge_events,
    purge_expired_and_stale,
};
use super::uploads::verify_and_hash_upload_chunks;
use super::{
    AttachmentRecord, CommittedEvents, DEFAULT_CONTEXT_BOUND, Denied, HookFn,
    MAX_ATTACHMENTS_PER_MESSAGE, MAX_CONTEXT_BOUND, MAX_DELETION_TOMBSTONES_PER_CHANNEL,
    MAX_PINS_PER_CHANNEL, MAX_RESPONSE_JSON_BYTES, MessageRecord, PIN_ROW_BODY, PinInfo,
    ReactionSummary, StagedUpload, ThreadSummary, WriteEvent, allocate_next_seq,
    authorize_channel, authorize_readable_channel, authorize_send_channel, build_storage_summary,
    current_change_seq, deny, ensure_channel_state, expiry_cutoff_ms, i64_to_u32, i64_to_u64,
    is_dm_channel, load_config, message_expires_at, parse_positive_safe_int, parse_safe_int,
    random_hex_id, storage_usage, validate_body, validate_client_id, validate_object_id,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_send_message(
    db: &mut Connection,
    token: &str,
    channel_id_val: &Value,
    client_message_id_val: Option<Value>,
    body_val: Option<Value>,
    upload_ids_val: Option<Value>,
    reply_to_seq_val: Option<&Value>,
    thread_root_seq_val: Option<&Value>,
    local_server_pin: Option<&crate::identity::Fingerprint>,
    now_ms: i64,
    hook: Option<&HookFn>,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    if let Some(h) = hook {
        h("before_send_tx");
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 1. Authenticate first.
    let member_id = crate::accounts::authenticate(&tx, token)?;
    // 2. Identify integer channel ID and authorize channel access.
    let channel_id = match parse_safe_int(channel_id_val) {
        Some(id) => id,
        None => return deny(Denied::InvalidInput("seq")),
    };
    crate::accounts::require_chat_permission(
        &tx,
        member_id,
        channel_id,
        crate::accounts::PERM_SEND_MESSAGES,
    )?;

    // 3. Look up receipt before cleanup. A match returns immediately from
    //    stored state without cleanup, cursor advance or event.
    let mut receipt_mismatch = false;
    if let Some(Value::String(ref cid)) = client_message_id_val
        && let Some((msg_id, seq, existing_hash, existing_root, deleted_reason, deleted_at_ms)) = tx
            .prepare_cached(
                "SELECT message_id, message_seq, payload_hash, thread_root_seq, deleted_reason, deleted_at_ms
                 FROM history_receipts
                 WHERE channel_id = ?1 AND author_id = ?2 AND client_message_id = ?3",
            )?
            .query_row(
                params![channel_id, member_id, cid],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()?
    {
        let req_body = match &body_val {
            None => Some(""),
            Some(Value::String(s)) => Some(s.as_str()),
            _ => None,
        };
        let req_uploads: Option<Vec<String>> = match &upload_ids_val {
            None => Some(Vec::new()),
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => None,
        };
        let req_root: Option<Option<i64>> = match thread_root_seq_val {
            None | Some(Value::Null) => Some(None),
            Some(v) => parse_positive_safe_int(v).map(Some),
        };
        let matched = match (req_body, req_uploads, req_root) {
            (Some(body), Some(uploads), Some(root)) => {
                root == existing_root
                    && compute_payload_hash_with_root(body, &uploads, root) == existing_hash
            }
            _ => false,
        };
        if matched {
            let cfg = load_config(&tx)?;
            let storage = build_storage_summary(&tx, &cfg)?;
            if let Some(reason) = deleted_reason {
                return Ok(json!({
                    "message": Value::Null,
                    "deleted": {
                        "message_id": msg_id,
                        "seq": seq,
                        "reason": reason,
                        "deleted_at_ms": deleted_at_ms,
                    },
                    "deduplicated": true,
                    "storage": storage,
                }));
            }
            if let Some(message) = load_message_by_id(&tx, msg_id, cfg.retention_secs)? {
                return Ok(json!({
                    "message": message,
                    "deduplicated": true,
                    "storage": storage,
                }));
            }
            return Ok(json!({
                "message": Value::Null,
                "deleted": {
                    "message_id": msg_id,
                    "seq": seq,
                    "reason": "deleted",
                    "deleted_at_ms": deleted_at_ms,
                },
                "deduplicated": true,
                "storage": storage,
            }));
        }
        receipt_mismatch = true;
    }

    // 4. Run request-triggered retention cleanup.
    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;

    // 5.1 Receipt mismatch precedes any new-send validation.
    if receipt_mismatch {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::Conflict("client_message_id_mismatch"),
            on_commit,
        );
    }

    // 5.1b Active co-signed secondary DM route blocks new ordinary sends on
    //      this host (after idempotent receipt lookup above).
    if let Some(pin) = local_server_pin
        && let Err(err) = crate::cross_dm::check_dm_send_allowed(&tx, channel_id, pin)
    {
        return commit_cleanup_and_err(tx, &purge, err, on_commit);
    }

    // 5.2-5.4 Thread root validation and lookup before ordinary send checks.
    let (thread_root_seq, root_message_id): (Option<i64>, Option<i64>) = match thread_root_seq_val {
        None | Some(Value::Null) => (None, None),
        Some(v) => {
            let Some(root_seq) = parse_positive_safe_int(v) else {
                return commit_cleanup_and_deny(
                    tx,
                    &purge,
                    Denied::InvalidInput("thread_root_seq"),
                    on_commit,
                );
            };
            // 5.3 With a valid root number, non-null reply_to_seq fails before lookup.
            if matches!(reply_to_seq_val, Some(q) if !q.is_null()) {
                return commit_cleanup_and_deny(
                    tx,
                    &purge,
                    Denied::InvalidInput("reply_to_seq"),
                    on_commit,
                );
            }
            // 5.4 Resolve root_seq in this channel.
            let live_root: Option<(i64, Option<String>, Option<i64>)> = tx
                .query_row(
                    "SELECT id, kind, thread_root_seq
                     FROM history_messages
                     WHERE channel_id = ?1 AND seq = ?2",
                    params![channel_id, root_seq],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match live_root {
                Some((root_id, None, None)) => (Some(root_seq), Some(root_id)),
                Some(_) => {
                    return commit_cleanup_and_deny(
                        tx,
                        &purge,
                        Denied::InvalidInput("thread_root_seq"),
                        on_commit,
                    );
                }
                None => {
                    // Check durable receipt for removed ordinary root (survives tombstone pruning).
                    let removed: Option<(Option<i64>, Option<String>)> = tx
                        .query_row(
                            "SELECT thread_root_seq, deleted_reason
                             FROM history_receipts
                             WHERE channel_id = ?1 AND message_seq = ?2
                             LIMIT 1",
                            params![channel_id, root_seq],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    match removed {
                        Some((None, Some(reason))) if reason == "deleted" => {
                            return commit_cleanup_and_deny(
                                tx,
                                &purge,
                                Denied::ConflictDetail("thread_root_gone", "deleted"),
                                on_commit,
                            );
                        }
                        Some((None, Some(reason))) if reason == "expired" => {
                            return commit_cleanup_and_deny(
                                tx,
                                &purge,
                                Denied::ConflictDetail("thread_root_gone", "expired"),
                                on_commit,
                            );
                        }
                        _ => {
                            return commit_cleanup_and_deny(
                                tx,
                                &purge,
                                Denied::InvalidInput("thread_root_seq"),
                                on_commit,
                            );
                        }
                    }
                }
            }
        }
    };

    if thread_root_seq.is_some()
        && let Some(h) = hook
    {
        h("after_send_root_lookup");
    }

    // 5.5 Ordinary send checks in Host order (client ID, body, upload IDs and
    //     empty message, staged uploads, storage limit).
    let client_message_id = match client_message_id_val {
        Some(Value::String(s)) => s,
        _ => {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::InvalidInput("client_message_id"),
                on_commit,
            );
        }
    };
    if let Err(err) = validate_client_id(&client_message_id, "client_message_id") {
        return commit_cleanup_and_err(tx, &purge, err, on_commit);
    }

    let body = match body_val {
        None => String::new(),
        Some(Value::String(s)) => s,
        _ => {
            return commit_cleanup_and_deny(tx, &purge, Denied::InvalidInput("body"), on_commit);
        }
    };
    if let Err(err) = validate_body(&body) {
        return commit_cleanup_and_err(tx, &purge, err, on_commit);
    }

    let upload_ids: Vec<String> = match upload_ids_val {
        None => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_ATTACHMENTS_PER_MESSAGE {
                return commit_cleanup_and_deny(
                    tx,
                    &purge,
                    Denied::InvalidInput("upload_ids"),
                    on_commit,
                );
            }
            let mut ids = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return commit_cleanup_and_deny(
                        tx,
                        &purge,
                        Denied::InvalidInput("upload_ids"),
                        on_commit,
                    );
                };
                ids.push(s.to_owned());
            }
            ids
        }
        _ => {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::InvalidInput("upload_ids"),
                on_commit,
            );
        }
    };
    let mut seen_uploads = HashSet::with_capacity(upload_ids.len());
    for upload_id in &upload_ids {
        if let Err(err) = validate_object_id(upload_id, "upload_ids") {
            return commit_cleanup_and_err(tx, &purge, err, on_commit);
        }
        if !seen_uploads.insert(upload_id.as_str()) {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::InvalidInput("duplicate_upload_id"),
                on_commit,
            );
        }
    }
    if body.is_empty() && upload_ids.is_empty() {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::InvalidInput("empty_message"),
            on_commit,
        );
    }

    let reply_to_seq: Option<i64> = match reply_to_seq_val {
        None | Some(Value::Null) => None,
        Some(v) => match parse_safe_int(v) {
            Some(s) => (s > 0).then_some(s),
            None => {
                return commit_cleanup_and_deny(
                    tx,
                    &purge,
                    Denied::InvalidInput("reply_to_seq"),
                    on_commit,
                );
            }
        },
    };

    // Validate and stream-verify all staged uploads before mutating state.
    let mut ready_uploads: Vec<(StagedUpload, String)> = Vec::with_capacity(upload_ids.len());
    for upload_id in &upload_ids {
        let Some((upload, state)) = tx
            .query_row(
                "SELECT id, filename, content_type, size_bytes, received_bytes,
                        expected_sha256, inline_image, width, height, state
                 FROM history_uploads
                 WHERE id = ?1 AND channel_id = ?2 AND member_id = ?3",
                params![upload_id, channel_id, member_id],
                |r| Ok((StagedUpload::from_row(r)?, r.get::<_, String>(9)?)),
            )
            .optional()?
        else {
            return commit_cleanup_and_deny(tx, &purge, Denied::NotFound, on_commit);
        };

        if state != "staging" {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::Conflict("upload_already_committed"),
                on_commit,
            );
        }
        if upload.received_bytes != upload.size_bytes {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::Conflict("upload_incomplete"),
                on_commit,
            );
        }
        if upload.size_bytes > cfg.max_file_bytes {
            return commit_cleanup_and_deny(tx, &purge, Denied::FileTooLarge, on_commit);
        }

        let actual_sha256 = match verify_and_hash_upload_chunks(&tx, &upload.id, upload.size_bytes) {
            Ok(h) => h,
            Err(err) => return commit_cleanup_and_err(tx, &purge, err, on_commit),
        };
        if let Some(expected) = &upload.expected_sha256
            && expected != &actual_sha256
        {
            // Both the completed bytes and the declared digest are immutable.
            // Release this failed transfer's reservation; the other files
            // remain staged and no message or receipt has been created.
            tx.execute("DELETE FROM history_uploads WHERE id = ?1", [&upload.id])?;
            let expired = finalize_purge_events(&tx, &purge)?;
            on_commit(tx, CommittedEvents { expired, write: None })?;
            return deny(Denied::Conflict("sha256_mismatch"));
        }
        ready_uploads.push((upload, actual_sha256));
    }

    // Staged upload bytes are already accounted in `reserved_bytes`; committing them transfers
    // those bytes from `reserved_bytes` to `used_bytes`, while `body.len()` is newly added.
    let (used_bytes, reserved_bytes) = storage_usage(&tx)?;
    let projected_total = (used_bytes as u128) + (reserved_bytes as u128) + (body.len() as u128);
    if projected_total > cfg.max_total_bytes as u128 {
        return commit_cleanup_and_deny(tx, &purge, Denied::InsufficientSpace, on_commit);
    }

    // 6. Apply valid mutation.
    let payload_hash = compute_payload_hash_with_root(&body, &upload_ids, thread_root_seq);
    let seq = allocate_next_seq(&tx, channel_id)?;
    let body_bytes = i64::try_from(body.len()).map_err(|_| anyhow!("body size overflow"))?;
    tx.prepare_cached(
        "INSERT INTO history_messages (
            channel_id, seq, author_id, client_message_id, payload_hash,
            body, body_bytes, created_at_ms, reply_to_seq, thread_root_seq
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        channel_id,
        seq,
        member_id,
        &client_message_id,
        &payload_hash,
        &body,
        body_bytes,
        now_ms,
        reply_to_seq,
        thread_root_seq,
    ])?;
    let message_id = tx.last_insert_rowid();
    let dm_route_qualified =
        crate::cross_dm::record_ordinary_dm_send_in_tx(&tx, channel_id, member_id, now_ms / 1000)?;

    tx.prepare_cached(
        "INSERT INTO history_receipts (
            channel_id, author_id, client_message_id, message_id, message_seq,
            payload_hash, thread_root_seq, deleted_reason, deleted_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL)",
    )?
    .execute(params![
        channel_id,
        member_id,
        &client_message_id,
        message_id,
        seq,
        &payload_hash,
        thread_root_seq,
    ])?;
    index_mentions(
        &tx,
        channel_id,
        message_id,
        seq,
        member_id,
        &body,
        thread_root_seq,
        false,
    )?;
    // A replier holds a marker row for the thread (at the baseline, so
    // nothing reads differently): their own replies then never make it a
    // candidate in thread_read_totals.
    if let Some(root) = thread_root_seq {
        ensure_thread_marker(&tx, member_id, channel_id, root)?;
    }

    let mut attachments = Vec::with_capacity(ready_uploads.len());
    for (pos, (upload, sha256)) in ready_uploads.into_iter().enumerate() {
        let attachment_id = random_hex_id()?;
        tx.execute(
            "INSERT INTO history_attachments (
                id, message_id, channel_id, position, upload_id,
                filename, content_type, size_bytes, sha256, inline_image, width, height
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                &attachment_id,
                message_id,
                channel_id,
                pos as i64,
                &upload.id,
                &upload.filename,
                &upload.content_type,
                upload.size_bytes as i64,
                &sha256,
                i64::from(upload.inline),
                upload.width.map(i64::from),
                upload.height.map(i64::from),
            ],
        )?;
        tx.execute(
            "UPDATE history_uploads
             SET state = 'committed', committed_message_id = ?1, updated_at_ms = ?2
             WHERE id = ?3",
            params![message_id, now_ms, &upload.id],
        )?;
        attachments.push(AttachmentRecord {
            attachment_id,
            filename: upload.filename,
            content_type: upload.content_type,
            size_bytes: upload.size_bytes,
            sha256,
            inline: upload.inline,
            width: upload.width,
            height: upload.height,
        });
    }

    let has_image = attachments
        .iter()
        .any(|a| a.inline || a.content_type.starts_with("image/"));
    let has_file = attachments
        .iter()
        .any(|a| !(a.inline || a.content_type.starts_with("image/")));
    crate::search::index_new(&tx, message_id, channel_id, Some(member_id), &body, has_image, has_file)?;
    if let Some(root_id) = root_message_id {
        record_update(&tx, channel_id, root_id)?;
    }

    let message = MessageRecord {
        message_id,
        channel_id,
        seq,
        author_id: Some(member_id),
        client_message_id,
        body,
        created_at_ms: now_ms,
        edited_at_ms: None,
        reply_to_seq,
        thread_root_seq,
        thread: None,
        pinned: None,
        expires_at_ms: message_expires_at(now_ms, cfg.retention_secs),
        attachments,
        reactions: Vec::new(),
        kind: None,
        event: None,
    };
    let storage = build_storage_summary(&tx, &cfg)?;
    commit_chat_write_with_route(
        tx,
        &purge,
        channel_id,
        Some(member_id),
        dm_route_qualified,
        on_commit,
    )?;

    Ok(json!({
        "message": message,
        "deduplicated": false,
        "storage": storage,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_pin_message(
    db: &mut Connection,
    token: &str,
    channel_id_val: &Value,
    message_id_val: &Value,
    pinned_val: &Value,
    now_ms: i64,
    hook: Option<&HookFn>,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    if let Some(h) = hook {
        h("before_pin_tx");
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 1. Authenticate first.
    let member_id = crate::accounts::authenticate(&tx, token)?;
    // 2. Identify integer channel ID, authorize read access (not_found otherwise),
    //    then check live pin permission (forbidden otherwise) before target validation.
    let channel_id = match parse_safe_int(channel_id_val) {
        Some(id) => id,
        None => return deny(Denied::InvalidInput("message_id")),
    };
    authorize_readable_channel(&tx, member_id, channel_id)?;
    let may_pin = is_dm_channel(&tx, channel_id)?
        || crate::accounts::can_manage_messages(&tx, member_id, channel_id)?;
    if !may_pin {
        return deny(Denied::Forbidden);
    }

    // 4. Run request-triggered retention cleanup.
    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;

    // 5. Validate target against post-cleanup state.
    let (Some(message_id), Some(want_pinned)) =
        (parse_safe_int(message_id_val), pinned_val.as_bool())
    else {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::InvalidInput("message_id"),
            on_commit,
        );
    };
    let Some((target_seq, target_kind, target_root)) = tx
        .query_row(
            "SELECT seq, kind, thread_root_seq
             FROM history_messages
             WHERE id = ?1 AND channel_id = ?2",
            params![message_id, channel_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return commit_cleanup_and_deny(tx, &purge, Denied::NotFound, on_commit);
    };
    if target_kind.is_some() || target_root.is_some() {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::InvalidInput("message_id"),
            on_commit,
        );
    }

    let existing_pin: Option<(i64, i64)> = tx
        .query_row(
            "SELECT pinned_by, pinned_at_ms
             FROM history_pins
             WHERE channel_id = ?1 AND message_id = ?2",
            params![channel_id, message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let pin_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM history_pins WHERE channel_id = ?1",
        [channel_id],
        |r| r.get(0),
    )?;

    // Repeats are no-ops (even at the 50-pin limit), committing cleanup only.
    if want_pinned && let Some((by, at_ms)) = existing_pin {
        if purge.has_changes() {
            let expired = finalize_purge_events(&tx, &purge)?;
            on_commit(tx, CommittedEvents { expired, write: None })?;
        }
        return Ok(json!({
            "channel_id": channel_id,
            "message_id": message_id,
            "pinned": { "by": by, "at_ms": at_ms },
            "pin_count": pin_count,
        }));
    }
    if !want_pinned && existing_pin.is_none() {
        if purge.has_changes() {
            let expired = finalize_purge_events(&tx, &purge)?;
            on_commit(tx, CommittedEvents { expired, write: None })?;
        }
        return Ok(json!({
            "channel_id": channel_id,
            "message_id": message_id,
            "pinned": Value::Null,
            "pin_count": pin_count,
        }));
    }

    if want_pinned && pin_count >= MAX_PINS_PER_CHANNEL {
        return commit_cleanup_and_deny(tx, &purge, Denied::Conflict("pin_limit"), on_commit);
    }
    // The pin row is charged payload that outlives an unpin, so a pin
    // respects the payload limit exactly as a send does.
    if want_pinned {
        let (used_bytes, reserved_bytes) = storage_usage(&tx)?;
        if (used_bytes as u128) + (reserved_bytes as u128) + (PIN_ROW_BODY.len() as u128)
            > cfg.max_total_bytes as u128
        {
            return commit_cleanup_and_deny(tx, &purge, Denied::InsufficientSpace, on_commit);
        }
    }

    if let Some(h) = hook {
        h("after_pin_target_lookup");
    }

    // 6. Apply valid state-changing mutation.
    let (result_pinned, new_pin_count) = if want_pinned {
        tx.execute(
            "INSERT INTO history_pins (channel_id, message_id, pinned_by, pinned_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![channel_id, message_id, member_id, now_ms],
        )?;
        record_update(&tx, channel_id, message_id)?;
        let pin_row_seq = allocate_next_seq(&tx, channel_id)?;
        let pin_body = PIN_ROW_BODY;
        let pin_meta = json!({
            "message_id": message_id,
            "seq": target_seq,
        })
        .to_string();
        let pin_cid = format!("pin:{message_id}:{}", random_hex_id()?);
        tx.execute(
            "INSERT INTO history_messages (
                channel_id, seq, author_id, client_message_id, payload_hash,
                body, body_bytes, created_at_ms, kind, meta
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pin', ?9)",
            params![
                channel_id,
                pin_row_seq,
                member_id,
                &pin_cid,
                compute_payload_hash(pin_body, &[]),
                pin_body,
                pin_body.len() as i64,
                now_ms,
                &pin_meta,
            ],
        )?;
        (
            json!({ "by": member_id, "at_ms": now_ms }),
            pin_count + 1,
        )
    } else {
        tx.execute(
            "DELETE FROM history_pins WHERE channel_id = ?1 AND message_id = ?2",
            params![channel_id, message_id],
        )?;
        record_update(&tx, channel_id, message_id)?;
        (Value::Null, pin_count - 1)
    };

    commit_chat_write(tx, &purge, channel_id, None, on_commit)?;

    Ok(json!({
        "channel_id": channel_id,
        "message_id": message_id,
        "pinned": result_pinned,
        "pin_count": new_pin_count,
    }))
}

/// Bytes a WP6 list reply may spend on its records: the response limit less
/// the reply's own fields and a margin.
const LIST_RECORD_BUDGET: usize = MAX_RESPONSE_JSON_BYTES - 1024;

pub(super) fn exec_list_pins(
    db: &mut Connection,
    token: &str,
    channel_id_val: &Value,
    cursor_val: Option<Value>,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let member_id = crate::accounts::authenticate(&tx, token)?;
    let channel_id = match parse_safe_int(channel_id_val) {
        Some(id) => id,
        None => return deny(Denied::InvalidInput("seq")),
    };
    authorize_readable_channel(&tx, member_id, channel_id)?;
    // The previous page's last pin: (pinned_at_ms, seq), in list order.
    let cursor: Option<(i64, i64)> = match cursor_val {
        None | Some(Value::Null) => None,
        Some(v) => match (v.get("at_ms").and_then(parse_safe_int), v.get("seq").and_then(parse_safe_int)) {
            (Some(at), Some(seq)) => Some((at, seq)),
            _ => return deny(Denied::InvalidInput("cursor")),
        },
    };
    let cfg = load_config(&tx)?;
    let cutoff = cfg.retention_secs.and_then(|s| expiry_cutoff_ms(now_ms, s));
    let pin_ids: Vec<(i64, i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT p.message_id, p.pinned_at_ms, m.seq
             FROM history_pins p
             JOIN history_messages m ON m.id = p.message_id
             WHERE p.channel_id = ?1
               AND (?2 IS NULL OR p.pinned_at_ms < ?2 OR (p.pinned_at_ms = ?2 AND m.seq < ?3))
               AND (?4 IS NULL OR m.created_at_ms > ?4)
             ORDER BY p.pinned_at_ms DESC, m.seq DESC
             LIMIT ?5",
        )?;
        stmt.query_map(
            params![
                channel_id,
                cursor.map(|c| c.0),
                cursor.map(|c| c.1),
                cutoff,
                MAX_PINS_PER_CHANNEL
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    // Whole records only: a page stops before the record that would not
    // fit, and `next_cursor` resumes after the last one it holds.
    let mut pins = Vec::with_capacity(pin_ids.len());
    let mut used = 0usize;
    let mut next_cursor = Value::Null;
    let mut last: Option<(i64, i64)> = None;
    for (msg_id, at_ms, seq) in pin_ids {
        let Some(msg) = load_message_by_id(&tx, msg_id, cfg.retention_secs)? else {
            continue;
        };
        let len = serde_json::to_vec(&msg)?.len() + 1;
        if !pins.is_empty() && used + len > LIST_RECORD_BUDGET {
            let (at, seq) = last.expect("a page holds a record");
            next_cursor = json!({"at_ms": at, "seq": seq});
            break;
        }
        used += len;
        last = Some((at_ms, seq));
        pins.push(msg);
    }
    Ok(json!({
        "channel_id": channel_id,
        "pins": pins,
        "next_cursor": next_cursor,
    }))
}

pub(super) fn exec_message_context(
    db: &mut Connection,
    token: &str,
    channel_id_val: &Value,
    seq_val: &Value,
    before_val: Option<Value>,
    after_val: Option<Value>,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let member_id = crate::accounts::authenticate(&tx, token)?;
    let channel_id = match parse_safe_int(channel_id_val) {
        Some(id) => id,
        None => return deny(Denied::InvalidInput("seq")),
    };
    authorize_readable_channel(&tx, member_id, channel_id)?;
    let target_seq = match parse_safe_int(seq_val) {
        Some(s) => s,
        None => return deny(Denied::InvalidInput("seq")),
    };
    let parse_bound = |opt: Option<Value>| -> Result<i64> {
        match opt {
            None => Ok(DEFAULT_CONTEXT_BOUND),
            Some(v) => match parse_safe_int(&v) {
                Some(n) if (0..=MAX_CONTEXT_BOUND).contains(&n) => Ok(n),
                _ => deny(Denied::InvalidInput("seq")),
            },
        }
    };
    let before = parse_bound(before_val)?;
    let after = parse_bound(after_val)?;

    let cfg = load_config(&tx)?;
    let cutoff = cfg.retention_secs.and_then(|s| expiry_cutoff_ms(now_ms, s));
    let Some((target_id, target_root, target_created)) = tx
        .query_row(
            "SELECT id, thread_root_seq, created_at_ms
             FROM history_messages
             WHERE channel_id = ?1 AND seq = ?2",
            params![channel_id, target_seq],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, i64>(2)?)),
        )
        .optional()?
    else {
        return deny(Denied::NotFound);
    };
    if target_root.is_some() || cutoff.is_some_and(|c| target_created <= c) {
        return deny(Denied::NotFound);
    }

    let before_ids: Vec<i64> = if before > 0 {
        let mut stmt = tx.prepare(
            "SELECT id FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq IS NULL AND seq < ?2
               AND (?3 IS NULL OR created_at_ms > ?3)
             ORDER BY seq DESC
             LIMIT ?4",
        )?;
        stmt.query_map(params![channel_id, target_seq, cutoff, before], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?
    } else {
        Vec::new()
    };

    let after_ids: Vec<i64> = if after > 0 {
        let mut stmt = tx.prepare(
            "SELECT id FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq IS NULL AND seq > ?2
               AND (?3 IS NULL OR created_at_ms > ?3)
             ORDER BY seq ASC
             LIMIT ?4",
        )?;
        stmt.query_map(params![channel_id, target_seq, cutoff, after], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?
    } else {
        Vec::new()
    };

    // The target always; then neighbours nearest first, one side and then
    // the other, while whole records fit the response. A side cut short
    // for size says so (`more_before` / `more_after`): the reader asks
    // again from the outermost message it got on that side.
    let Some(target) = load_message_by_id(&tx, target_id, cfg.retention_secs)? else {
        return deny(Denied::NotFound);
    };
    let mut used = serde_json::to_vec(&target)?.len() + 1;
    let mut earlier: Vec<MessageRecord> = Vec::new();
    let mut later: Vec<MessageRecord> = Vec::new();
    let mut pending_before = before_ids.into_iter().peekable();
    let mut pending_after = after_ids.into_iter().peekable();
    let (mut more_before, mut more_after) = (false, false);
    let mut turn_before = true;
    loop {
        let side_before = if pending_before.peek().is_none() || more_before {
            false
        } else if pending_after.peek().is_none() || more_after {
            true
        } else {
            turn_before
        };
        let next = if side_before { pending_before.next() } else { pending_after.next() };
        let Some(id) = next else { break };
        turn_before = !side_before;
        let Some(msg) = load_message_by_id(&tx, id, cfg.retention_secs)? else {
            continue;
        };
        let len = serde_json::to_vec(&msg)?.len() + 1;
        if used + len > LIST_RECORD_BUDGET {
            if side_before {
                more_before = true;
            } else {
                more_after = true;
            }
            if (more_before || pending_before.peek().is_none())
                && (more_after || pending_after.peek().is_none())
            {
                break;
            }
            continue;
        }
        used += len;
        if side_before {
            earlier.push(msg);
        } else {
            later.push(msg);
        }
    }
    earlier.reverse();
    let mut messages = earlier;
    messages.push(target);
    messages.extend(later);

    Ok(json!({
        "channel_id": channel_id,
        "target_seq": target_seq,
        "messages": messages,
        "more_before": more_before,
        "more_after": more_after,
    }))
}

pub(super) fn is_live_ordinary_root(tx: &Transaction<'_>, channel_id: i64, seq: i64) -> Result<bool> {
    is_live_ordinary_root_at(tx, channel_id, seq, None)
}

pub(super) fn is_live_ordinary_root_at(
    tx: &Transaction<'_>,
    channel_id: i64,
    seq: i64,
    cutoff_ms: Option<i64>,
) -> Result<bool> {
    if seq < 1 {
        return Ok(false);
    }
    Ok(tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM history_messages
            WHERE channel_id = ?1 AND seq = ?2 AND kind IS NULL AND thread_root_seq IS NULL
              AND (?3 IS NULL OR created_at_ms > ?3)
        )",
        params![channel_id, seq, cutoff_ms],
        |r| r.get(0),
    )?)
}

pub(super) fn exec_get_receipt(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    client_message_id: &str,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    validate_client_id(client_message_id, "client_message_id")?;

    let cfg = load_config(&tx)?;

    let Some((message_id, seq, deleted_reason, deleted_at_ms)) = tx
        .query_row(
            "SELECT message_id, message_seq, deleted_reason, deleted_at_ms
             FROM history_receipts
             WHERE channel_id = ?1 AND author_id = ?2 AND client_message_id = ?3",
            params![channel_id, member_id, client_message_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(json!({
            "status": "not_found",
            "channel_id": channel_id,
            "client_message_id": client_message_id,
        }));
    };

    if let Some(reason) = deleted_reason {
        return Ok(json!({
            "status": "deleted",
            "channel_id": channel_id,
            "client_message_id": client_message_id,
            "message_id": message_id,
            "seq": seq,
            "reason": reason,
            "deleted_at_ms": deleted_at_ms,
        }));
    }

    // Read stored state until a retention sweep commits (never a computed deadline).
    if let Some(message) = load_message_by_id(&tx, message_id, cfg.retention_secs)? {
        return Ok(json!({
            "status": "delivered",
            "channel_id": channel_id,
            "client_message_id": client_message_id,
            "message": message,
        }));
    }

    Ok(json!({
        "status": "deleted",
        "channel_id": channel_id,
        "client_message_id": client_message_id,
        "message_id": message_id,
        "seq": seq,
        "reason": "deleted",
        "deleted_at_ms": deleted_at_ms,
    }))
}

pub(super) fn exec_delete_message(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    message_id: i64,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 1-2. Authenticate and authorize channel access (author/mod check runs at step 5).
    let member_id = authorize_channel(&tx, token, channel_id)?;

    // 4. Run request-triggered retention cleanup.
    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;

    // 5. Lookup target and check author/moderator permission against post-cleanup state.
    let Some((seq, author_id, body_bytes, thread_root_seq, kind)) = tx
        .query_row(
            "SELECT seq, author_id, body_bytes, thread_root_seq, kind
             FROM history_messages
             WHERE id = ?1 AND channel_id = ?2",
            params![message_id, channel_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    i64_to_u64(r.get(2)?)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?
    else {
        return commit_cleanup_and_deny(tx, &purge, Denied::NotFound, on_commit);
    };

    if author_id != Some(member_id)
        && !crate::accounts::can_manage_messages(&tx, member_id, channel_id)?
    {
        return commit_cleanup_and_deny(tx, &purge, Denied::Forbidden, on_commit);
    }

    // 6. Apply valid deletion atomically (with full root cascade when deleting a root).
    let children: Vec<(i64, i64, u64)> = if thread_root_seq.is_none() && kind.is_none() {
        let mut stmt = tx.prepare(
            "SELECT id, seq, body_bytes
             FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq = ?2
             ORDER BY seq ASC",
        )?;
        stmt.query_map(params![channel_id, seq], |r| {
            Ok((r.get(0)?, r.get(1)?, i64_to_u64(r.get(2)?)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };

    let attachment_bytes = delete_message_rows(&tx, message_id)?;
    let mut freed_bytes = body_bytes.saturating_add(attachment_bytes);

    mark_receipt_deleted(&tx, channel_id, message_id, "deleted", now_ms)?;
    let change_seq = record_deletion(&tx, channel_id, message_id, seq, "deleted", now_ms)?;

    if thread_root_seq.is_none() && kind.is_none() {
        for (child_id, child_seq, child_body_bytes) in children {
            let child_att_bytes = delete_message_rows(&tx, child_id)?;
            freed_bytes = freed_bytes
                .saturating_add(child_body_bytes)
                .saturating_add(child_att_bytes);
            mark_receipt_deleted(&tx, channel_id, child_id, "deleted", now_ms)?;
            record_deletion(&tx, channel_id, child_id, child_seq, "deleted", now_ms)?;
        }
        tx.execute(
            "DELETE FROM history_thread_read WHERE channel_id = ?1 AND root_seq = ?2",
            params![channel_id, seq],
        )?;
    } else if let Some(root_seq) = thread_root_seq {
        // Bump surviving root's change cursor so sync delivers its updated/absent thread summary.
        bump_thread_root(&tx, channel_id, root_seq)?;
    }

    let storage = build_storage_summary(&tx, &cfg)?;
    commit_chat_write(tx, &purge, channel_id, None, on_commit)?;

    Ok(json!({
        "deleted": true,
        "channel_id": channel_id,
        "message_id": message_id,
        "seq": seq,
        "change_seq": change_seq,
        "freed_bytes": freed_bytes,
        "storage": storage,
    }))
}

pub(super) fn exec_edit_message(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    message_id: i64,
    body: &str,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_send_channel(&tx, token, channel_id)?;
    validate_body(body)?;
    if body.trim().is_empty() {
        return deny(Denied::InvalidInput("empty_message"));
    }
    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;
    let Some((author_id, kind, seq, thread_root_seq)) = tx
        .query_row(
            "SELECT author_id, kind, seq, thread_root_seq
             FROM history_messages
             WHERE id = ?1 AND channel_id = ?2",
            params![message_id, channel_id],
            |r| {
                Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return commit_cleanup_and_deny(tx, &purge, Denied::NotFound, on_commit);
    };
    // Host-posted rows (go-live, pin and join events) are not the member's words to edit.
    if author_id != Some(member_id) || kind.is_some() {
        return commit_cleanup_and_deny(tx, &purge, Denied::Forbidden, on_commit);
    }
    let body_bytes = body.len() as i64;
    tx.execute(
        "UPDATE history_messages SET body = ?1, body_bytes = ?2, edited_at_ms = ?3 WHERE id = ?4",
        params![&body, body_bytes, now_ms, message_id],
    )?;
    // Mentions follow the edited text; an edit cannot make an already-read
    // message unread (its seq is unchanged).
    index_mentions(
        &tx,
        channel_id,
        message_id,
        seq,
        member_id,
        body,
        thread_root_seq,
        true,
    )?;
    crate::search::index(&tx, message_id)?;
    record_update(&tx, channel_id, message_id)?;
    if let Some(root_seq) = thread_root_seq {
        bump_thread_root(&tx, channel_id, root_seq)?;
    }
    let message = load_message_by_id(&tx, message_id, cfg.retention_secs)?
        .ok_or_else(|| anyhow!("edited message missing"))?;
    commit_chat_write(tx, &purge, channel_id, None, on_commit)?;
    Ok(json!({"message": message}))
}

pub(super) fn exec_toggle_reaction(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    message_id: i64,
    emoji: &str,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_send_channel(&tx, token, channel_id)?;
    let clean = emoji.trim();
    if clean.is_empty()
        || clean.len() > 48
        || clean.chars().any(|c| c.is_control())
    {
        return deny(Denied::InvalidInput("emoji"));
    }
    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM history_messages WHERE id = ?1 AND channel_id = ?2)",
        params![message_id, channel_id],
        |r| r.get(0),
    )?;
    if !exists {
        return commit_cleanup_and_deny(tx, &purge, Denied::NotFound, on_commit);
    }
    let removed = tx.execute(
        "DELETE FROM history_reactions WHERE message_id = ?1 AND member_id = ?2 AND emoji = ?3",
        params![message_id, member_id, clean],
    )?;
    let added = removed == 0;
    if added {
        let distinct: i64 = tx.query_row(
            "SELECT COUNT(DISTINCT emoji) FROM history_reactions WHERE message_id = ?1",
            [message_id],
            |r| r.get(0),
        )?;
        if distinct >= 24 {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::Conflict("reaction_limit"),
                on_commit,
            );
        }
        tx.execute(
            "INSERT OR IGNORE INTO history_reactions(channel_id, message_id, member_id, emoji)
             VALUES (?1, ?2, ?3, ?4)",
            params![channel_id, message_id, member_id, clean],
        )?;
    }
    record_update(&tx, channel_id, message_id)?;
    let reactions = load_reactions(&tx, message_id)?;
    commit_chat_write(tx, &purge, channel_id, None, on_commit)?;
    Ok(json!({
        "channel_id": channel_id,
        "message_id": message_id,
        "emoji": clean,
        "added": added,
        "reactions": reactions,
    }))
}

pub(super) fn load_thread_summary(
    tx: &Transaction<'_>,
    channel_id: i64,
    root_seq: i64,
) -> Result<Option<ThreadSummary>> {
    let reply_count: i64 = tx
        .prepare_cached(
            "SELECT COUNT(*) FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq = ?2",
        )?
        .query_row(params![channel_id, root_seq], |r| r.get(0))?;
    if reply_count == 0 {
        return Ok(None);
    }
    let last: Option<(i64, i64, Option<i64>)> = tx
        .prepare_cached(
            "SELECT seq, created_at_ms, author_id
             FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq = ?2
             ORDER BY seq DESC
             LIMIT 1",
        )?
        .query_row(params![channel_id, root_seq], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    Ok(last.map(|(last_reply_seq, last_reply_at_ms, last_author_id)| ThreadSummary {
        reply_count,
        last_reply_seq,
        last_reply_at_ms,
        last_author_id,
    }))
}

fn load_reactions(tx: &Transaction<'_>, message_id: i64) -> Result<Vec<ReactionSummary>> {
    let mut stmt = tx.prepare_cached(
        "SELECT emoji, member_id FROM history_reactions WHERE message_id = ?1 ORDER BY emoji, member_id",
    )?;
    let mut map: std::collections::BTreeMap<String, Vec<i64>> = std::collections::BTreeMap::new();
    let mut rows = stmt.query([message_id])?;
    while let Some(row) = rows.next()? {
        map.entry(row.get(0)?).or_default().push(row.get(1)?);
    }
    Ok(map
        .into_iter()
        .map(|(emoji, member_ids)| ReactionSummary {
            emoji,
            count: member_ids.len(),
            member_ids,
        })
        .collect())
}

pub(super) struct RawMessageRow {
    message_id: i64,
    channel_id: i64,
    seq: i64,
    author_id: Option<i64>,
    client_message_id: String,
    body: String,
    created_at_ms: i64,
    edited_at_ms: Option<i64>,
    reply_to_seq: Option<i64>,
    thread_root_seq: Option<i64>,
    kind: Option<String>,
    meta: Option<String>,
}

impl RawMessageRow {
    pub(super) fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            message_id: r.get(0)?,
            channel_id: r.get(1)?,
            seq: r.get(2)?,
            author_id: r.get(3)?,
            client_message_id: r.get(4)?,
            body: r.get(5)?,
            created_at_ms: r.get(6)?,
            edited_at_ms: r.get(7)?,
            reply_to_seq: r.get(8)?,
            thread_root_seq: r.get(9)?,
            kind: r.get(10)?,
            meta: r.get(11)?,
        })
    }
}

fn in_placeholders(count: usize, start_index: usize) -> String {
    let mut out = String::with_capacity(count * 4);
    for i in 0..count {
        if i > 0 {
            out.push(',');
        }
        use std::fmt::Write as _;
        let _ = write!(out, "?{}", start_index + i);
    }
    out
}

fn for_each_in(
    tx: &Transaction<'_>,
    prefix_sql: &str,
    suffix_sql: &str,
    placeholder_start: usize,
    params: &[&dyn rusqlite::ToSql],
    count: usize,
    mut on_row: impl FnMut(&rusqlite::Row<'_>) -> Result<()>,
) -> Result<()> {
    let mut run = |stmt: &mut rusqlite::Statement<'_>| -> Result<()> {
        let mut rows = stmt.query(params)?;
        while let Some(r) = rows.next()? {
            on_row(r)?;
        }
        Ok(())
    };
    if count == 1 {
        let sql = format!("{prefix_sql} = ?{placeholder_start} {suffix_sql}");
        let mut stmt = tx.prepare_cached(&sql)?;
        run(&mut stmt)
    } else {
        let ph = in_placeholders(count, placeholder_start);
        let sql = format!("{prefix_sql} IN ({ph}) {suffix_sql}");
        let mut stmt = tx.prepare(&sql)?;
        run(&mut stmt)
    }
}

pub(super) fn hydrate_messages(
    tx: &Transaction<'_>,
    raw_rows: Vec<RawMessageRow>,
    retention_secs: Option<u64>,
) -> Result<Vec<MessageRecord>> {
    if raw_rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = raw_rows.iter().map(|r| r.message_id).collect();
    let id_params: Vec<&dyn rusqlite::ToSql> =
        ids.iter().map(|id| id as &dyn rusqlite::ToSql).collect();

    // 1. Batch-load attachments for all messages in one query.
    let mut attachments_map: std::collections::HashMap<i64, Vec<AttachmentRecord>> =
        std::collections::HashMap::new();
    for_each_in(
        tx,
        "SELECT message_id, id, filename, content_type, size_bytes, sha256, inline_image, width, height
         FROM history_attachments WHERE message_id",
        "ORDER BY message_id ASC, position ASC",
        1,
        id_params.as_slice(),
        ids.len(),
        |r| {
            let mid: i64 = r.get(0)?;
            attachments_map.entry(mid).or_default().push(AttachmentRecord {
                attachment_id: r.get(1)?,
                filename: r.get(2)?,
                content_type: r.get(3)?,
                size_bytes: i64_to_u64(r.get(4)?)?,
                sha256: r.get(5)?,
                inline: r.get::<_, i64>(6)? != 0,
                width: r.get::<_, Option<i64>>(7)?.map(i64_to_u32).transpose()?,
                height: r.get::<_, Option<i64>>(8)?.map(i64_to_u32).transpose()?,
            });
            Ok(())
        },
    )?;

    // 2. Batch-load reactions for all messages in one query.
    let mut reactions_map: std::collections::HashMap<i64, std::collections::BTreeMap<String, Vec<i64>>> =
        std::collections::HashMap::new();
    for_each_in(
        tx,
        "SELECT message_id, emoji, member_id FROM history_reactions WHERE message_id",
        "ORDER BY message_id ASC, emoji ASC, member_id ASC",
        1,
        id_params.as_slice(),
        ids.len(),
        |r| {
            let mid: i64 = r.get(0)?;
            reactions_map
                .entry(mid)
                .or_default()
                .entry(r.get(1)?)
                .or_default()
                .push(r.get(2)?);
            Ok(())
        },
    )?;

    // 3. Batch-load pins for main-feed ordinary messages.
    let ordinary_ids: Vec<i64> = raw_rows
        .iter()
        .filter(|r| r.thread_root_seq.is_none() && r.kind.is_none())
        .map(|r| r.message_id)
        .collect();
    let mut pins_map: std::collections::HashMap<i64, PinInfo> = std::collections::HashMap::new();
    if !ordinary_ids.is_empty() {
        let pin_params: Vec<&dyn rusqlite::ToSql> = ordinary_ids
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        for_each_in(
            tx,
            "SELECT message_id, pinned_by, pinned_at_ms FROM history_pins WHERE message_id",
            "",
            1,
            pin_params.as_slice(),
            ordinary_ids.len(),
            |r| {
                pins_map.insert(
                    r.get(0)?,
                    PinInfo {
                        by: r.get(1)?,
                        at_ms: r.get(2)?,
                    },
                );
                Ok(())
            },
        )?;
    }

    // 4. Batch-check which ordinary main-feed roots actually have threads.
    // `history_threads` is kept in sync with `history_messages` synchronously by
    // AFTER INSERT / AFTER DELETE triggers (and no UPDATE mutates channel_id or
    // thread_root_seq), so membership is exact inside read and write transactions.
    let mut thread_map: std::collections::HashMap<(i64, i64), ThreadSummary> =
        std::collections::HashMap::new();
    let mut by_channel: std::collections::HashMap<i64, Vec<i64>> = std::collections::HashMap::new();
    for r in &raw_rows {
        if r.thread_root_seq.is_none() && r.kind.is_none() {
            by_channel.entry(r.channel_id).or_default().push(r.seq);
        }
    }
    for (ch, seqs) in by_channel {
        let has_threads: bool = tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM history_threads WHERE channel_id = ?1)")?
            .query_row([ch], |r| r.get(0))?;
        if !has_threads {
            continue;
        }
        let mut params_vec: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(seqs.len() + 1);
        params_vec.push(&ch);
        for s in &seqs {
            params_vec.push(s);
        }
        let mut active_roots: Vec<i64> = Vec::new();
        for_each_in(
            tx,
            "SELECT root_seq FROM history_threads WHERE channel_id = ?1 AND root_seq",
            "",
            2,
            params_vec.as_slice(),
            seqs.len(),
            |r| {
                active_roots.push(r.get(0)?);
                Ok(())
            },
        )?;
        for root_seq in active_roots {
            if let Some(summary) = load_thread_summary(tx, ch, root_seq)? {
                thread_map.insert((ch, root_seq), summary);
            }
        }
    }

    let mut out = Vec::with_capacity(raw_rows.len());
    for r in raw_rows {
        let attachments = attachments_map.remove(&r.message_id).unwrap_or_default();
        let reactions = reactions_map
            .remove(&r.message_id)
            .map(|m| {
                m.into_iter()
                    .map(|(emoji, member_ids)| ReactionSummary {
                        emoji,
                        count: member_ids.len(),
                        member_ids,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let thread = if r.thread_root_seq.is_none() && r.kind.is_none() {
            thread_map.remove(&(r.channel_id, r.seq))
        } else {
            None
        };
        let pinned = if r.thread_root_seq.is_none() && r.kind.is_none() {
            pins_map.remove(&r.message_id)
        } else {
            None
        };
        out.push(MessageRecord {
            message_id: r.message_id,
            channel_id: r.channel_id,
            seq: r.seq,
            author_id: r.author_id,
            client_message_id: r.client_message_id,
            body: r.body,
            created_at_ms: r.created_at_ms,
            edited_at_ms: r.edited_at_ms,
            reply_to_seq: r.reply_to_seq,
            thread_root_seq: r.thread_root_seq,
            thread,
            pinned,
            expires_at_ms: message_expires_at(r.created_at_ms, retention_secs),
            attachments,
            reactions,
            event: r
                .kind
                .as_ref()
                .and(r.meta.as_deref())
                .and_then(|m| serde_json::from_str(m).ok()),
            kind: r.kind,
        });
    }
    Ok(out)
}

pub(super) fn load_messages_map_by_ids(
    tx: &Transaction<'_>,
    ids: &[i64],
    retention_secs: Option<u64>,
) -> Result<std::collections::HashMap<i64, MessageRecord>> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let id_params: Vec<&dyn rusqlite::ToSql> =
        ids.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
    let mut raw_rows = Vec::with_capacity(ids.len());
    for_each_in(
        tx,
        "SELECT id, channel_id, seq, author_id, client_message_id, body, created_at_ms,
                edited_at_ms, reply_to_seq, thread_root_seq, kind, meta
         FROM history_messages WHERE id",
        "",
        1,
        id_params.as_slice(),
        ids.len(),
        |r| {
            raw_rows.push(RawMessageRow::from_row(r)?);
            Ok(())
        },
    )?;
    let records = hydrate_messages(tx, raw_rows, retention_secs)?;
    Ok(records.into_iter().map(|m| (m.message_id, m)).collect())
}

pub(crate) fn load_message_by_id(
    tx: &Transaction<'_>,
    message_id: i64,
    retention_secs: Option<u64>,
) -> Result<Option<MessageRecord>> {
    Ok(load_messages_map_by_ids(tx, &[message_id], retention_secs)?.remove(&message_id))
}

/// Delete a message, its attachments, and underlying upload/chunk rows; returns attachment bytes freed.
pub(super) fn delete_message_rows(tx: &Transaction<'_>, message_id: i64) -> Result<u64> {
    let mut stmt =
        tx.prepare("SELECT upload_id, size_bytes FROM history_attachments WHERE message_id = ?1")?;
    let attachments: Vec<(String, u64)> = stmt
        .query_map([message_id], |r| {
            Ok((r.get::<_, String>(0)?, i64_to_u64(r.get(1)?)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let mut attachment_bytes: u64 = 0;
    tx.execute(
        "DELETE FROM history_attachments WHERE message_id = ?1",
        [message_id],
    )?;
    tx.execute("DELETE FROM history_messages WHERE id = ?1", [message_id])?;
    for (upload_id, size) in attachments {
        attachment_bytes = attachment_bytes.saturating_add(size);
        tx.execute(
            "DELETE FROM history_chunks WHERE upload_id = ?1",
            [&upload_id],
        )?;
        tx.execute("DELETE FROM history_uploads WHERE id = ?1", [&upload_id])?;
    }
    Ok(attachment_bytes)
}

pub(super) fn mark_receipt_deleted(
    tx: &Transaction<'_>,
    channel_id: i64,
    message_id: i64,
    reason: &str,
    deleted_at_ms: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE history_receipts
         SET deleted_reason = ?1, deleted_at_ms = ?2
         WHERE channel_id = ?3 AND message_id = ?4",
        params![reason, deleted_at_ms, channel_id, message_id],
    )?;
    Ok(())
}

/// Mark `message_id` changed (edit, reaction, system-row detail) at the
/// channel's next change cursor, so `sync` with `after_change_seq` returns it
/// however old it is.
pub(super) fn record_update(tx: &Transaction<'_>, channel_id: i64, message_id: i64) -> Result<i64> {
    ensure_channel_state(tx, channel_id)?;
    let change_seq: i64 = tx.query_row(
        "UPDATE history_channel_state SET next_change_seq = next_change_seq + 1
         WHERE channel_id = ?1 RETURNING next_change_seq - 1",
        [channel_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE history_messages SET changed_seq = ?1 WHERE id = ?2",
        params![change_seq, message_id],
    )?;
    Ok(change_seq)
}

pub(super) fn record_deletion(
    tx: &Transaction<'_>,
    channel_id: i64,
    message_id: i64,
    message_seq: i64,
    reason: &str,
    deleted_at_ms: i64,
) -> Result<i64> {
    ensure_channel_state(tx, channel_id)?;
    let change_seq: i64 = tx.query_row(
        "SELECT next_change_seq FROM history_channel_state WHERE channel_id = ?1",
        [channel_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE history_channel_state SET next_change_seq = next_change_seq + 1 WHERE channel_id = ?1",
        [channel_id],
    )?;
    tx.execute(
        "INSERT INTO history_deletions (
            channel_id, change_seq, message_id, message_seq, reason, deleted_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            channel_id,
            change_seq,
            message_id,
            message_seq,
            reason,
            deleted_at_ms,
        ],
    )?;

    // Keep deletion tombstone log bounded per channel; record compacted horizon so lagging
    // clients receive `snapshot_required: true`. Durable receipts in `history_receipts` are
    // intentionally preserved across tombstone pruning.
    let horizon = change_seq - MAX_DELETION_TOMBSTONES_PER_CHANNEL;
    if horizon > 0 {
        tx.execute(
            "DELETE FROM history_deletions WHERE channel_id = ?1 AND change_seq <= ?2",
            params![channel_id, horizon],
        )?;
        tx.execute(
            "UPDATE history_channel_state
                 SET compacted_change_seq = MAX(compacted_change_seq, ?1)
                 WHERE channel_id = ?2",
            params![horizon, channel_id],
        )?;
    }

    Ok(change_seq)
}

fn commit_chat_write(
    tx: Transaction<'_>,
    purge: &PurgeResult,
    channel_id: i64,
    clear_typing_author: Option<i64>,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<()> {
    commit_chat_write_with_route(tx, purge, channel_id, clear_typing_author, false, on_commit)
}

fn commit_chat_write_with_route(
    tx: Transaction<'_>,
    purge: &PurgeResult,
    channel_id: i64,
    clear_typing_author: Option<i64>,
    dm_route_qualified: bool,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<()> {
    let expired = finalize_purge_events(&tx, purge)?;
    let change_seq = current_change_seq(&tx, channel_id)?;
    on_commit(
        tx,
        CommittedEvents {
            expired,
            write: Some(WriteEvent::Chat {
                channel_id,
                change_seq,
                clear_typing_author,
                dm_route_qualified,
            }),
        },
    )
}

fn bump_thread_root(tx: &Transaction<'_>, channel_id: i64, root_seq: i64) -> Result<()> {
    let root_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM history_messages WHERE channel_id = ?1 AND seq = ?2",
            params![channel_id, root_seq],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(root_id) = root_id {
        record_update(tx, channel_id, root_id)?;
    }
    Ok(())
}

pub(super) fn compute_payload_hash(body: &str, upload_ids: &[String]) -> String {
    compute_payload_hash_with_root(body, upload_ids, None)
}

/// Receipt payload hash: main-feed sends (`None`, omitted or null root) keep the
/// legacy v1 digest so pre-upgrade receipts replay seamlessly; thread replies
/// bind their root seq into a v2 digest.
fn compute_payload_hash_with_root(
    body: &str,
    upload_ids: &[String],
    thread_root_seq: Option<i64>,
) -> String {
    let mut ctx = DigestContext::new(&SHA256);
    match thread_root_seq {
        None => ctx.update(b"noise/history/msg/v1"),
        Some(root_seq) => {
            ctx.update(b"noise/history/msg/v2");
            ctx.update(&root_seq.to_le_bytes());
        }
    }
    ctx.update(&(body.len() as u64).to_le_bytes());
    ctx.update(body.as_bytes());
    ctx.update(&(upload_ids.len() as u64).to_le_bytes());
    for id in upload_ids {
        ctx.update(&(id.len() as u64).to_le_bytes());
        ctx.update(id.as_bytes());
    }
    crate::hex_lower(ctx.finish().as_ref())
}
