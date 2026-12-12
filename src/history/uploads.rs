use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::digest::{Context as DigestContext, SHA256};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use super::sync::{commit_cleanup_and_deny, finalize_purge_events, purge_expired_and_stale};
use super::{
    CommittedEvents, Denied, INLINE_IMAGE_TYPES, MAX_CHUNK_B64_LEN, MAX_CHUNK_BYTES,
    MAX_CONTENT_TYPE_BYTES, MAX_FILENAME_BYTES, MAX_RESPONSE_JSON_BYTES,
    MAX_STAGING_UPLOADS_PER_MEMBER, MAX_TOTAL_STAGING_UPLOADS, StagedUpload,
    authorize_channel, authorize_send_channel, build_storage_summary, deny, expiry_cutoff_ms,
    i64_to_u32, i64_to_u64, load_config, random_hex_id, storage_usage, validate_client_id,
    validate_i64_u64, validate_object_id,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_start_upload(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    client_upload_id: Option<&str>,
    filename: &str,
    content_type: &str,
    size_bytes: u64,
    sha256: Option<&str>,
    inline: bool,
    width: Option<u32>,
    height: Option<u32>,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_send_channel(&tx, token, channel_id)?;

    if let Some(cid) = client_upload_id {
        validate_client_id(cid, "client_upload_id")?;
    }
    validate_filename(filename)?;
    let normalized_ct = validate_and_normalize_content_type(content_type, inline)?;
    validate_i64_u64(size_bytes, "size_bytes")?;
    if inline && size_bytes == 0 {
        return deny(Denied::InvalidInput("empty_inline_image"));
    }
    if width == Some(0) || height == Some(0) {
        return deny(Denied::InvalidInput("dimensions"));
    }
    let normalized_sha = match sha256 {
        Some(hex) => Some(validate_and_normalize_sha256(hex)?),
        None => None,
    };

    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;

    if size_bytes > cfg.max_file_bytes {
        return commit_cleanup_and_deny(tx, &purge, Denied::FileTooLarge, on_commit);
    }

    // Idempotent start_upload if `client_upload_id` matches an active staging upload.
    if let Some(cid) = client_upload_id
        && let Some((existing, expires_at_ms)) = tx
            .query_row(
                "SELECT id, filename, content_type, size_bytes, received_bytes,
                        expected_sha256, inline_image, width, height, expires_at_ms
                 FROM history_uploads
                 WHERE channel_id = ?1 AND member_id = ?2
                   AND client_upload_id = ?3 AND state = 'staging'",
                params![channel_id, member_id, cid],
                |r| Ok((StagedUpload::from_row(r)?, r.get::<_, i64>(9)?)),
            )
            .optional()?
    {
        let matches = existing.filename == filename
            && existing.content_type == normalized_ct
            && existing.size_bytes == size_bytes
            && existing.expected_sha256 == normalized_sha
            && existing.inline == inline
            && existing.width == width
            && existing.height == height;
        if !matches {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::Conflict("client_upload_id_mismatch"),
                on_commit,
            );
        }
        let storage = build_storage_summary(&tx, &cfg)?;
        let expired = finalize_purge_events(&tx, &purge)?;
        on_commit(tx, CommittedEvents { expired, write: None })?;
        return Ok(json!({
            "upload_id": existing.id,
            "channel_id": channel_id,
            "filename": existing.filename,
            "content_type": existing.content_type,
            "size_bytes": existing.size_bytes,
            "received_bytes": existing.received_bytes,
            "complete": existing.received_bytes == existing.size_bytes,
            "max_chunk_bytes": MAX_CHUNK_BYTES,
            "expires_at_ms": expires_at_ms,
            "deduplicated": true,
            "storage": storage,
        }));
    }

    // Bound concurrent staging rows per member and server-wide to prevent zero-byte metadata floods.
    let member_staging: i64 = tx.query_row(
        "SELECT COUNT(*) FROM history_uploads WHERE state = 'staging' AND member_id = ?1",
        [member_id],
        |r| r.get(0),
    )?;
    if member_staging >= MAX_STAGING_UPLOADS_PER_MEMBER {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::Conflict("too_many_staged_uploads"),
            on_commit,
        );
    }
    let total_staging: i64 = tx.query_row(
        "SELECT COUNT(*) FROM history_uploads WHERE state = 'staging'",
        [],
        |r| r.get(0),
    )?;
    if total_staging >= MAX_TOTAL_STAGING_UPLOADS {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::Conflict("too_many_staged_uploads"),
            on_commit,
        );
    }

    // Reserve the full declared `size_bytes` upfront against `max_total_bytes` so concurrent
    // uploads cannot oversubscribe server storage.
    let (used_bytes, reserved_bytes) = storage_usage(&tx)?;
    let projected = (used_bytes as u128) + (reserved_bytes as u128) + (size_bytes as u128);
    if projected > cfg.max_total_bytes as u128 {
        return commit_cleanup_and_deny(tx, &purge, Denied::InsufficientSpace, on_commit);
    }

    let upload_id = random_hex_id()?;
    let expires_at_ms = upload_expires_at(now_ms, cfg.upload_ttl_secs);
    tx.execute(
        "INSERT INTO history_uploads (
            id, channel_id, member_id, client_upload_id, filename, content_type,
            size_bytes, received_bytes, expected_sha256, inline_image, width, height,
            state, committed_message_id, created_at_ms, updated_at_ms, expires_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10, ?11, 'staging', NULL, ?12, ?12, ?13)",
        params![
            &upload_id,
            channel_id,
            member_id,
            &client_upload_id,
            &filename,
            &normalized_ct,
            size_bytes as i64,
            &normalized_sha,
            i64::from(inline),
            width.map(i64::from),
            height.map(i64::from),
            now_ms,
            expires_at_ms,
        ],
    )?;

    let storage = build_storage_summary(&tx, &cfg)?;
    let expired = finalize_purge_events(&tx, &purge)?;
    on_commit(tx, CommittedEvents { expired, write: None })?;

    Ok(json!({
        "upload_id": upload_id,
        "channel_id": channel_id,
        "filename": filename,
        "content_type": normalized_ct,
        "size_bytes": size_bytes,
        "received_bytes": 0,
        "complete": size_bytes == 0,
        "max_chunk_bytes": MAX_CHUNK_BYTES,
        "expires_at_ms": expires_at_ms,
        "deduplicated": false,
        "storage": storage,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_upload_chunk(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    upload_id: &str,
    offset: u64,
    data_b64: &str,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_send_channel(&tx, token, channel_id)?;

    validate_object_id(upload_id, "upload_id")?;
    validate_i64_u64(offset, "offset")?;
    if data_b64.len() > MAX_CHUNK_B64_LEN {
        return deny(Denied::PayloadTooLarge);
    }
    let bytes = BASE64
        .decode(data_b64.as_bytes())
        .map_err(|_| anyhow!(Denied::InvalidInput("data_b64")))?;
    if bytes.is_empty() {
        return deny(Denied::InvalidInput("empty_chunk"));
    }
    if bytes.len() > MAX_CHUNK_BYTES {
        return deny(Denied::PayloadTooLarge);
    }

    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;

    let Some((size_bytes, received_bytes, state)) = tx
        .query_row(
            "SELECT size_bytes, received_bytes, state
             FROM history_uploads
             WHERE id = ?1 AND channel_id = ?2 AND member_id = ?3",
            params![&upload_id, channel_id, member_id],
            |r| {
                Ok((
                    i64_to_u64(r.get(0)?)?,
                    i64_to_u64(r.get(1)?)?,
                    r.get::<_, String>(2)?,
                ))
            },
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

    let end_offset = match offset.checked_add(bytes.len() as u64) {
        Some(v) => v,
        None => {
            return commit_cleanup_and_deny(tx, &purge, Denied::InvalidInput("offset"), on_commit);
        }
    };
    if end_offset > size_bytes {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::Conflict("exceeds_declared_size"),
            on_commit,
        );
    }

    let new_expires_at = upload_expires_at(now_ms, cfg.upload_ttl_secs);

    // Idempotent retry check if this chunk offset was already accepted.
    if offset < received_bytes {
        let existing: Option<Vec<u8>> = tx
            .query_row(
                "SELECT data FROM history_chunks WHERE upload_id = ?1 AND byte_offset = ?2",
                params![&upload_id, offset as i64],
                |r| r.get(0),
            )
            .optional()?;
        match existing {
            Some(ref prev) if prev.as_slice() == bytes.as_slice() => {
                tx.execute(
                    "UPDATE history_uploads SET updated_at_ms = ?1, expires_at_ms = ?2 WHERE id = ?3",
                    params![now_ms, new_expires_at, &upload_id],
                )?;
                let expired = finalize_purge_events(&tx, &purge)?;
                on_commit(tx, CommittedEvents { expired, write: None })?;
                return Ok(json!({
                    "upload_id": upload_id,
                    "channel_id": channel_id,
                    "offset": offset,
                    "length": bytes.len(),
                    "received_bytes": received_bytes,
                    "size_bytes": size_bytes,
                    "complete": received_bytes == size_bytes,
                    "deduplicated": true,
                    "expires_at_ms": new_expires_at,
                }));
            }
            _ => {
                return commit_cleanup_and_deny(
                    tx,
                    &purge,
                    Denied::Conflict("chunk_mismatch"),
                    on_commit,
                );
            }
        }
    }

    if offset != received_bytes {
        return commit_cleanup_and_deny(
            tx,
            &purge,
            Denied::Conflict("unexpected_offset"),
            on_commit,
        );
    }

    let next_index: i64 = tx.query_row(
        "SELECT COALESCE(MAX(chunk_index), -1) + 1 FROM history_chunks WHERE upload_id = ?1",
        [&upload_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO history_chunks (upload_id, chunk_index, byte_offset, byte_len, data)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            &upload_id,
            next_index,
            offset as i64,
            bytes.len() as i64,
            &bytes,
        ],
    )?;
    tx.execute(
        "UPDATE history_uploads
         SET received_bytes = ?1, updated_at_ms = ?2, expires_at_ms = ?3
         WHERE id = ?4",
        params![end_offset as i64, now_ms, new_expires_at, &upload_id],
    )?;

    let expired = finalize_purge_events(&tx, &purge)?;
    on_commit(tx, CommittedEvents { expired, write: None })?;
    Ok(json!({
        "upload_id": upload_id,
        "channel_id": channel_id,
        "offset": offset,
        "length": bytes.len(),
        "received_bytes": end_offset,
        "size_bytes": size_bytes,
        "complete": end_offset == size_bytes,
        "deduplicated": false,
        "expires_at_ms": new_expires_at,
    }))
}

pub(super) fn exec_abort_upload(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    upload_id: &str,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    validate_object_id(upload_id, "upload_id")?;

    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;

    let found: Option<(u64, String)> = tx
        .query_row(
            "SELECT size_bytes, state
             FROM history_uploads
             WHERE id = ?1 AND channel_id = ?2 AND member_id = ?3",
            params![&upload_id, channel_id, member_id],
            |r| Ok((i64_to_u64(r.get(0)?)?, r.get(1)?)),
        )
        .optional()?;

    let (aborted, released_bytes) = match found {
        None => (false, 0),
        Some((_, state)) if state != "staging" => {
            return commit_cleanup_and_deny(
                tx,
                &purge,
                Denied::Conflict("upload_already_committed"),
                on_commit,
            );
        }
        Some((size_bytes, _)) => {
            tx.execute(
                "DELETE FROM history_chunks WHERE upload_id = ?1",
                [&upload_id],
            )?;
            tx.execute(
                "DELETE FROM history_uploads WHERE id = ?1 AND state = 'staging'",
                [&upload_id],
            )?;
            (true, size_bytes)
        }
    };

    let storage = build_storage_summary(&tx, &cfg)?;
    let expired = finalize_purge_events(&tx, &purge)?;
    on_commit(tx, CommittedEvents { expired, write: None })?;
    Ok(json!({
        "upload_id": upload_id,
        "channel_id": channel_id,
        "aborted": aborted,
        "released_bytes": released_bytes,
        "storage": storage,
    }))
}

/// Metadata for an authorized attachment opened for streamed HTTP download.
#[derive(Clone, Debug)]
pub struct AttachmentMeta {
    pub upload_id: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256: String,
}

struct LiveAttachment {
    meta: AttachmentMeta,
    inline: bool,
    width: Option<u32>,
    height: Option<u32>,
}

fn load_live_attachment(
    tx: &Transaction<'_>,
    channel_id: i64,
    attachment_id: &str,
    expected_upload_id: Option<&str>,
    now_ms: i64,
) -> Result<LiveAttachment> {
    let cfg = load_config(tx)?;
    let Some((att, created_at_ms)) = tx
        .query_row(
            "SELECT a.upload_id, a.filename, a.content_type, a.size_bytes, a.sha256,
                    a.inline_image, a.width, a.height, m.created_at_ms
             FROM history_attachments a
             JOIN history_messages m ON m.id = a.message_id
             WHERE a.id = ?1 AND a.channel_id = ?2",
            params![attachment_id, channel_id],
            |r| {
                Ok((
                    LiveAttachment {
                        meta: AttachmentMeta {
                            upload_id: r.get(0)?,
                            filename: r.get(1)?,
                            content_type: r.get(2)?,
                            size_bytes: i64_to_u64(r.get(3)?)?,
                            sha256: r.get(4)?,
                        },
                        inline: r.get::<_, i64>(5)? != 0,
                        width: r.get::<_, Option<i64>>(6)?.map(i64_to_u32).transpose()?,
                        height: r.get::<_, Option<i64>>(7)?.map(i64_to_u32).transpose()?,
                    },
                    r.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()?
    else {
        return deny(Denied::NotFound);
    };
    if expected_upload_id.is_some_and(|id| att.meta.upload_id != id) {
        return deny(Denied::NotFound);
    }
    if let Some(cutoff_ms) = cfg
        .retention_secs
        .and_then(|secs| expiry_cutoff_ms(now_ms, secs))
        && created_at_ms <= cutoff_ms
    {
        return deny(Denied::Expired);
    }
    Ok(att)
}

/// Authorize a member for `channel_id` and return the attachment's metadata,
/// applying the exact same access, object-id, and retention checks as
/// `download_chunk`.
pub fn open_attachment(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    attachment_id: &str,
    now_ms: i64,
) -> Result<AttachmentMeta> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let _member_id = authorize_channel(&tx, token, channel_id)?;
    validate_object_id(attachment_id, "attachment_id")?;
    Ok(load_live_attachment(&tx, channel_id, attachment_id, None, now_ms)?.meta)
}

/// Re-authorize a member and read up to `max_bytes` raw attachment bytes
/// starting at `offset` directly from `history_chunks` (no base64 or JSON).
#[allow(clippy::too_many_arguments)]
pub fn read_attachment_batch(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    attachment_id: &str,
    upload_id: &str,
    offset: u64,
    total_size: u64,
    max_bytes: usize,
    now_ms: i64,
) -> Result<Vec<u8>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let _member_id = authorize_channel(&tx, token, channel_id)?;
    let _ = load_live_attachment(&tx, channel_id, attachment_id, Some(upload_id), now_ms)?;
    if offset >= total_size || max_bytes == 0 {
        return Ok(Vec::new());
    }
    let want = (total_size - offset).min(max_bytes as u64) as usize;
    read_upload_range(&tx, upload_id, offset, want)
}

fn read_upload_range(
    tx: &Transaction<'_>,
    upload_id: &str,
    offset: u64,
    want: usize,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(want);
    if want == 0 {
        return Ok(out);
    }
    let end = offset + want as u64;
    // O(log N) seek to the first chunk covering `offset`.
    let start_chunk_offset: Option<i64> = tx
        .prepare_cached(
            "SELECT byte_offset FROM history_chunks
             WHERE upload_id = ?1 AND byte_offset <= ?2
             ORDER BY byte_offset DESC
             LIMIT 1",
        )?
        .query_row(params![upload_id, offset as i64], |r| r.get(0))
        .optional()?;
    let start_chunk_offset = start_chunk_offset
        .ok_or_else(|| anyhow!("corrupt attachment storage: missing starting chunk"))?;

    let mut stmt = tx.prepare_cached(
        "SELECT byte_offset, data FROM history_chunks
         WHERE upload_id = ?1 AND byte_offset >= ?2 AND byte_offset < ?3
         ORDER BY byte_offset ASC",
    )?;
    let mut rows = stmt.query(params![upload_id, start_chunk_offset, end as i64])?;
    let mut cursor = offset;
    while let Some(row) = rows.next()? {
        let chunk_start = i64_to_u64(row.get(0)?)?;
        let data: Vec<u8> = row.get(1)?;
        let chunk_end = chunk_start
            .checked_add(data.len() as u64)
            .ok_or_else(|| anyhow!("chunk offset overflow"))?;
        if chunk_end <= cursor {
            continue;
        }
        if chunk_start > cursor {
            return Err(anyhow!("corrupt attachment storage: gap in chunks"));
        }
        let slice_start = (cursor - chunk_start) as usize;
        let slice_end = (end.min(chunk_end) - chunk_start) as usize;
        out.extend_from_slice(&data[slice_start..slice_end]);
        cursor += (slice_end - slice_start) as u64;
        if out.len() >= want {
            break;
        }
    }
    if out.len() != want {
        return Err(anyhow!(
            "corrupt attachment storage: expected {want} bytes, read {}",
            out.len()
        ));
    }
    Ok(out)
}

pub(super) fn exec_download_chunk(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    attachment_id: &str,
    offset: u64,
    max_bytes: Option<usize>,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let _member_id = authorize_channel(&tx, token, channel_id)?;

    validate_object_id(attachment_id, "attachment_id")?;
    validate_i64_u64(offset, "offset")?;
    let max_bytes = match max_bytes {
        None => MAX_CHUNK_BYTES,
        Some(0) => return deny(Denied::InvalidInput("max_bytes")),
        Some(n) if n > MAX_CHUNK_BYTES => return deny(Denied::PayloadTooLarge),
        Some(n) => n,
    };

    let att = load_live_attachment(&tx, channel_id, attachment_id, None, now_ms)?;
    let size_bytes = att.meta.size_bytes;

    if offset > size_bytes {
        return deny(Denied::InvalidInput("offset"));
    }

    let remaining = size_bytes - offset;
    let want = (remaining.min(max_bytes as u64)) as usize;
    let out = read_upload_range(&tx, &att.meta.upload_id, offset, want)?;

    let next_offset = offset + out.len() as u64;
    let eof = next_offset >= size_bytes;
    let data_b64 = BASE64.encode(&out);

    let response = json!({
        "attachment_id": attachment_id,
        "channel_id": channel_id,
        "filename": att.meta.filename,
        "content_type": att.meta.content_type,
        "inline": att.inline,
        "width": att.width,
        "height": att.height,
        "sha256": att.meta.sha256,
        "offset": offset,
        "length": out.len(),
        "next_offset": next_offset,
        "total_size": size_bytes,
        "eof": eof,
        "data_b64": data_b64,
    });
    debug_assert!(
        serde_json::to_vec(&response)
            .map(|b| b.len() <= MAX_RESPONSE_JSON_BYTES)
            .unwrap_or(false),
        "download_chunk response exceeded MAX_RESPONSE_JSON_BYTES"
    );
    Ok(response)
}

/// Stream chunks one at a time from SQLite to verify exact contiguous byte coverage and compute
/// SHA-256 without loading the whole file into memory.
pub(super) fn verify_and_hash_upload_chunks(
    tx: &Transaction<'_>,
    upload_id: &str,
    expected_size: u64,
) -> Result<String> {
    let mut ctx = DigestContext::new(&SHA256);
    let mut stmt = tx.prepare(
        "SELECT byte_offset, byte_len, data
         FROM history_chunks
         WHERE upload_id = ?1
         ORDER BY chunk_index ASC",
    )?;
    let mut rows = stmt.query([upload_id])?;
    let mut running_offset: u64 = 0;

    while let Some(row) = rows.next()? {
        let byte_offset = i64_to_u64(row.get(0)?)?;
        let byte_len = i64_to_u64(row.get(1)?)?;
        let data: Vec<u8> = row.get(2)?;
        if byte_offset != running_offset || data.len() as u64 != byte_len {
            return Err(anyhow!("corrupt upload chunk stream"));
        }
        ctx.update(&data);
        running_offset = running_offset
            .checked_add(byte_len)
            .ok_or_else(|| anyhow!("upload size overflow"))?;
    }

    if running_offset != expected_size {
        return deny(Denied::Conflict("upload_incomplete"));
    }

    let digest = ctx.finish();
    Ok(crate::hex_lower(digest.as_ref()))
}

fn upload_expires_at(now_ms: i64, upload_ttl_secs: u64) -> i64 {
    let ttl_ms = (upload_ttl_secs as i128).saturating_mul(1000);
    (now_ms as i128)
        .saturating_add(ttl_ms)
        .clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn validate_filename(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > MAX_FILENAME_BYTES
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        return deny(Denied::InvalidInput("filename"));
    }
    Ok(())
}

fn validate_and_normalize_content_type(ct: &str, inline: bool) -> Result<String> {
    let trimmed = ct.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CONTENT_TYPE_BYTES
        || !trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b))
    {
        return deny(Denied::InvalidInput("content_type"));
    }
    let base = trimmed
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let Some((ty, sub)) = base.split_once('/') else {
        return deny(Denied::InvalidInput("content_type"));
    };
    let valid_token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+' | b'_'))
    };
    if !valid_token(ty) || !valid_token(sub) {
        return deny(Denied::InvalidInput("content_type"));
    }
    if inline && !INLINE_IMAGE_TYPES.contains(&base.as_str()) {
        return deny(Denied::InvalidInput("inline_content_type"));
    }
    let normalized = match trimmed.split_once(';') {
        Some((_, params_str)) => format!("{base};{params_str}"),
        None => base,
    };
    Ok(normalized)
}

fn validate_and_normalize_sha256(hex: &str) -> Result<String> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return deny(Denied::InvalidInput("sha256"));
    }
    Ok(hex.to_ascii_lowercase())
}
