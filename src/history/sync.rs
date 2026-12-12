use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use super::messages::{
    RawMessageRow, delete_message_rows, hydrate_messages, load_messages_map_by_ids,
    load_thread_summary, mark_receipt_deleted, record_deletion, record_update,
};
use super::{
    CommittedEvents, ConfigRow, DEFAULT_SYNC_LIMIT, Denied, ExpiredEvent, HookFn,
    MAX_DELETIONS_PER_SYNC, MAX_EXPIRED_SEQS_PER_EVENT, MAX_RESPONSE_JSON_BYTES,
    MAX_SYNC_LIMIT, MessageRecord, ThreadRootChange, ThreadSummary, authorize_channel,
    build_policy, current_change_seq, deny, expiry_cutoff_ms, i64_to_u64, json_byte_len,
    load_channel_cursors, load_config,
};

#[derive(Debug, Clone, Serialize)]
struct DeletionRecord {
    change_seq: i64,
    message_id: i64,
    seq: i64,
    reason: String,
    deleted_at_ms: i64,
}

/// One entry of a sync page's change replay.
enum Change {
    Deleted {
        cursor_seq: i64,
        record: DeletionRecord,
    },
    Updated {
        change_seq: i64,
        message: Box<MessageRecord>,
    },
}

impl Change {
    fn change_seq(&self) -> i64 {
        match self {
            Change::Deleted { cursor_seq, .. } => *cursor_seq,
            Change::Updated { change_seq, .. } => *change_seq,
        }
    }

    fn wire_len(&self) -> Result<usize> {
        Ok(match self {
            Change::Deleted { record, .. } => json_byte_len(record)? + 1,
            Change::Updated { message, .. } => json_byte_len(message.as_ref())? + 1,
        })
    }
}

pub(super) struct PurgeStats {
    pub(super) expired_messages: u64,
    pub(super) reclaimed_uploads: u64,
    pub(super) freed_payload_bytes: u64,
}

struct ChannelPurge {
    removed_seqs: BTreeSet<i64>,
    pinned_seqs: BTreeSet<i64>,
    affected_roots: BTreeMap<i64, i64>,
    first_tombstone_cs: i64,
    last_tombstone_cs: i64,
}

pub(super) struct PurgeResult {
    pub(super) stats: PurgeStats,
    channels: BTreeMap<i64, ChannelPurge>,
}

impl PurgeResult {
    pub(super) fn has_changes(&self) -> bool {
        self.stats.expired_messages > 0 || self.stats.reclaimed_uploads > 0
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_sync(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    after_seq: Option<i64>,
    before_seq: Option<i64>,
    after_change_seq: Option<i64>,
    limit: Option<usize>,
    now_ms: i64,
    hook: Option<&HookFn>,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    exec_sync_inner(
        db,
        token,
        channel_id,
        after_seq,
        before_seq,
        after_change_seq,
        limit,
        now_ms,
        true,
        hook,
        Some(on_commit),
    )?
    .ok_or_else(|| anyhow!("sync with write allowance returned no result"))
}

/// Hook invoked inside `exec_sync_inner` when retention purging commits.
type SyncCommitHook<'a> = &'a mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>;

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_sync_inner(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    after_seq: Option<i64>,
    before_seq: Option<i64>,
    after_change_seq: Option<i64>,
    limit: Option<usize>,
    now_ms: i64,
    allow_write: bool,
    hook: Option<&HookFn>,
    on_commit: Option<SyncCommitHook<'_>>,
) -> Result<Option<Value>> {
    let mut tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    authorize_channel(&tx, token, channel_id)?;

    let limit = match limit {
        None => DEFAULT_SYNC_LIMIT,
        Some(0) => return deny(Denied::InvalidInput("limit")),
        Some(n) if n > MAX_SYNC_LIMIT => return deny(Denied::InvalidInput("limit")),
        Some(n) => n,
    };
    if let Some(a) = after_seq
        && a < 0
    {
        return deny(Denied::InvalidInput("after_seq"));
    }
    if let Some(b) = before_seq
        && b <= 0
    {
        return deny(Denied::InvalidInput("before_seq"));
    }
    if let (Some(a), Some(b)) = (after_seq, before_seq)
        && a >= b
    {
        return deny(Denied::InvalidInput("seq_range"));
    }
    if let Some(c) = after_change_seq
        && c < 0
    {
        return deny(Denied::InvalidInput("after_change_seq"));
    }

    let mut cfg = load_config(&tx)?;
    let cutoff = cfg.retention_secs.and_then(|s| expiry_cutoff_ms(now_ms, s));
    let cleanup_due: bool = tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM history_messages WHERE created_at_ms <= ?1)
             OR EXISTS (SELECT 1 FROM history_uploads WHERE state='staging' AND expires_at_ms <= ?2)
             OR EXISTS (SELECT 1 FROM history_uploads WHERE state='staging' AND member_id IS NULL)",
        )?
        .query_row(params![cutoff, now_ms], |row| row.get(0))?;
    let mut purge: Option<PurgeResult> = None;
    if cleanup_due {
        if !allow_write {
            return Ok(None);
        }
        // Reopen as a writer rather than upgrading a potentially stale WAL
        // snapshot. Reauthorize and reload retention in the new transaction.
        drop(tx);
        tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        authorize_channel(&tx, token, channel_id)?;
        cfg = load_config(&tx)?;
        let p = purge_expired_and_stale(&tx, &cfg, now_ms)?;
        if p.has_changes() {
            purge = Some(p);
        }
    }

    let expired = match &purge {
        Some(p) => finalize_purge_events(&tx, p)?,
        None => Vec::new(),
    };

    let (latest_seq, current_change_seq, compacted_change_seq) =
        load_channel_cursors(&tx, channel_id)?;
    let policy = build_policy(&tx, &cfg)?;

    let backward = before_seq.is_some() && after_seq.is_none();
    let fetch_limit = (limit + 1) as i64;
    let mut raw_rows: Vec<RawMessageRow> = if backward {
        let b = before_seq.unwrap_or(i64::MAX);
        let mut stmt = tx.prepare_cached(
            "SELECT id, channel_id, seq, author_id, client_message_id, body, created_at_ms,
                    edited_at_ms, reply_to_seq, thread_root_seq, kind, meta
             FROM history_messages
             WHERE channel_id = ?1 AND seq < ?2
             ORDER BY seq DESC
             LIMIT ?3",
        )?;
        stmt.query_map(params![channel_id, b, fetch_limit], RawMessageRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else if let Some(b) = before_seq {
        let a = after_seq.unwrap_or(0);
        let mut stmt = tx.prepare_cached(
            "SELECT id, channel_id, seq, author_id, client_message_id, body, created_at_ms,
                    edited_at_ms, reply_to_seq, thread_root_seq, kind, meta
             FROM history_messages
             WHERE channel_id = ?1 AND seq > ?2 AND seq < ?3
             ORDER BY seq ASC
             LIMIT ?4",
        )?;
        stmt.query_map(params![channel_id, a, b, fetch_limit], RawMessageRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let a = after_seq.unwrap_or(0);
        let mut stmt = tx.prepare_cached(
            "SELECT id, channel_id, seq, author_id, client_message_id, body, created_at_ms,
                    edited_at_ms, reply_to_seq, thread_root_seq, kind, meta
             FROM history_messages
             WHERE channel_id = ?1 AND seq > ?2
             ORDER BY seq ASC
             LIMIT ?3",
        )?;
        stmt.query_map(params![channel_id, a, fetch_limit], RawMessageRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut has_more = raw_rows.len() > limit;
    raw_rows.truncate(limit);
    let hydrated = hydrate_messages(&tx, raw_rows, cfg.retention_secs)?;

    // Measure exact response envelope overhead against MAX_RESPONSE_JSON_BYTES
    // (128 KiB minus 64-byte reserve for the caller's outer JSON wrapper)
    // without allocating temporary Vec<u8> buffers.
    let skeleton = json!({
        "channel_id": channel_id,
        "server_time_ms": now_ms,
        "latest_seq": latest_seq,
        "current_change_seq": current_change_seq,
        "snapshot_required": false,
        "has_more": false,
        "next_after_seq": latest_seq,
        "next_before_seq": latest_seq,
        "has_more_deletions": false,
        "next_change_seq": current_change_seq,
        "messages": [],
        "deletions": [],
        "updates": [],
        "policy": &policy,
    });
    let base_len = json_byte_len(&skeleton)?;
    let byte_budget = MAX_RESPONSE_JSON_BYTES
        .saturating_sub(base_len)
        .saturating_sub(64);
    let mut used_budget: usize = 0;

    let mut messages: Vec<MessageRecord> = Vec::with_capacity(hydrated.len());
    for msg in hydrated {
        let item_len = json_byte_len(&msg)? + 1;
        if !messages.is_empty() && used_budget + item_len > byte_budget {
            has_more = true;
            break;
        }
        used_budget += item_len;
        messages.push(msg);
    }

    if backward {
        messages.reverse();
    }

    if let Some(h) = hook {
        h("after_sync_messages");
    }

    // Replay changes after `after_change_seq`, deletions and updates (edits,
    // reactions, system-row detail) in one cursor order.
    let mut snapshot_required = false;
    let mut changes: Vec<Change> = Vec::new();
    let mut has_more_deletions = false;

    if let Some(cursor) = after_change_seq {
        if cursor < compacted_change_seq || cursor > current_change_seq {
            snapshot_required = true;
        } else {
            let fetch = (MAX_DELETIONS_PER_SYNC + 1) as i64;
            let mut stmt = tx.prepare_cached(
                "SELECT change_seq, COALESCE(commit_change_seq, change_seq),
                        message_id, message_seq, reason, deleted_at_ms
                 FROM history_deletions
                 WHERE channel_id = ?1 AND change_seq > ?2
                 ORDER BY change_seq ASC
                 LIMIT ?3",
            )?;
            let mut candidates: Vec<(i64, Option<DeletionRecord>, i64)> = stmt
                .query_map(params![channel_id, cursor, fetch], |r| {
                    let cursor_seq: i64 = r.get(0)?;
                    let del = DeletionRecord {
                        change_seq: r.get(1)?,
                        message_id: r.get(2)?,
                        seq: r.get(3)?,
                        reason: r.get(4)?,
                        deleted_at_ms: r.get(5)?,
                    };
                    Ok((cursor_seq, Some(del), 0))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            let mut stmt = tx.prepare_cached(
                "SELECT changed_seq, id FROM history_messages
                 WHERE channel_id = ?1 AND changed_seq > ?2
                 ORDER BY changed_seq ASC
                 LIMIT ?3",
            )?;
            candidates.extend(
                stmt.query_map(params![channel_id, cursor, fetch], |r| {
                    Ok((r.get::<_, i64>(0)?, None, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            );
            drop(stmt);
            candidates.sort_by_key(|(seq, _, _)| *seq);
            has_more_deletions = candidates.len() > MAX_DELETIONS_PER_SYNC;
            candidates.truncate(MAX_DELETIONS_PER_SYNC);
            let update_ids: Vec<i64> = candidates
                .iter()
                .filter_map(|(_, del, id)| del.is_none().then_some(*id))
                .collect();
            let mut updated_map = load_messages_map_by_ids(&tx, &update_ids, cfg.retention_secs)?;
            for (cursor_seq, deletion, message_id) in candidates {
                let change = match deletion {
                    Some(record) => Change::Deleted { cursor_seq, record },
                    None => match updated_map.remove(&message_id) {
                        Some(message) => Change::Updated {
                            change_seq: cursor_seq,
                            message: Box::new(message),
                        },
                        None => continue,
                    },
                };
                let item_len = change.wire_len()?;
                // Always make progress: the first change goes in even when the
                // page is otherwise full.
                let progress = changes.is_empty() && messages.is_empty();
                if !progress && used_budget + item_len > byte_budget {
                    has_more_deletions = true;
                    break;
                }
                used_budget += item_len;
                changes.push(change);
            }
        }
    }

    // A sync that purged commits (and publishes its `expired` chunks)
    // through `on_commit`; the read-only path never purges.
    match on_commit {
        Some(on_commit) if purge.is_some() => {
            on_commit(tx, CommittedEvents { expired, write: None })?;
        }
        _ => tx.commit()?,
    }

    // Construct final response; since `base_len + used_budget` already tracks
    // exact serialized byte sizes with a 64-byte safety margin, skip re-measuring
    // the entire JSON tree unless a single oversized item exceeded `byte_budget`.
    let fits_without_recheck = used_budget <= byte_budget;
    loop {
        let next_after_seq = if backward {
            None
        } else {
            messages.last().map(|m| m.seq).or(after_seq)
        };
        let next_before_seq = if backward {
            messages.first().map(|m| m.seq)
        } else {
            None
        };
        let next_change_seq = if has_more_deletions {
            changes
                .last()
                .map(Change::change_seq)
                .or(after_change_seq)
                .unwrap_or(0)
        } else {
            current_change_seq
        };
        let deletions: Vec<&DeletionRecord> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Deleted { record, .. } => Some(record),
                Change::Updated { .. } => None,
            })
            .collect();
        let updates: Vec<&MessageRecord> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Updated { message, .. } => Some(message.as_ref()),
                Change::Deleted { .. } => None,
            })
            .collect();

        let response = json!({
            "channel_id": channel_id,
            "server_time_ms": now_ms,
            "latest_seq": latest_seq,
            "current_change_seq": current_change_seq,
            "snapshot_required": snapshot_required,
            "has_more": has_more,
            "next_after_seq": next_after_seq,
            "next_before_seq": next_before_seq,
            "has_more_deletions": has_more_deletions,
            "next_change_seq": next_change_seq,
            "messages": &messages,
            "deletions": &deletions,
            "updates": &updates,
            "policy": &policy,
        });

        if fits_without_recheck || json_byte_len(&response)? <= MAX_RESPONSE_JSON_BYTES {
            return Ok(Some(response));
        }
        if changes.len() > 1 || (!changes.is_empty() && !messages.is_empty()) {
            changes.pop();
            has_more_deletions = true;
        } else if messages.len() > 1 {
            if backward {
                // Keep the newest messages closest to `before_seq` so backward pagination has no gaps.
                messages.remove(0);
            } else {
                messages.pop();
            }
            has_more = true;
        } else {
            return Ok(Some(response));
        }
    }
}

pub(super) fn purge_expired_and_stale(
    tx: &Transaction<'_>,
    cfg: &ConfigRow,
    now_ms: i64,
) -> Result<PurgeResult> {
    let mut stats = PurgeStats {
        expired_messages: 0,
        reclaimed_uploads: 0,
        freed_payload_bytes: 0,
    };
    let mut channels: BTreeMap<i64, ChannelPurge> = BTreeMap::new();

    // 1. Reclaim stale or orphaned staging uploads and their chunks. Two
    //    disjoint index seeks (`idx_history_uploads_staging_expires`, then
    //    `idx_history_uploads_staging_member` for the orphans not yet
    //    expired): an `OR` of the two would walk every staging upload.
    let (stale_count, stale_bytes): (i64, i64) = tx
        .prepare_cached(
            "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM (
                 SELECT size_bytes FROM history_uploads
                 WHERE state = 'staging' AND expires_at_ms <= ?1
                 UNION ALL
                 SELECT size_bytes FROM history_uploads
                 WHERE state = 'staging' AND member_id IS NULL AND expires_at_ms > ?1
             )",
        )?
        .query_row([now_ms], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if stale_count > 0 {
        tx.execute(
            "DELETE FROM history_chunks
             WHERE upload_id IN (
                 SELECT id FROM history_uploads
                 WHERE state = 'staging' AND (expires_at_ms <= ?1 OR member_id IS NULL)
             )",
            [now_ms],
        )?;
        tx.execute(
            "DELETE FROM history_uploads
             WHERE state = 'staging' AND (expires_at_ms <= ?1 OR member_id IS NULL)",
            [now_ms],
        )?;
        stats.reclaimed_uploads = i64_to_u64(stale_count)?;
        stats.freed_payload_bytes = stats
            .freed_payload_bytes
            .saturating_add(i64_to_u64(stale_bytes)?);
    }

    // 2. Purge messages expired under the active age-based retention policy (if configured),
    //    cascading any due root to all of its surviving replies in the same transaction.
    let Some(cutoff_ms) = cfg
        .retention_secs
        .and_then(|secs| expiry_cutoff_ms(now_ms, secs))
    else {
        return Ok(PurgeResult { stats, channels });
    };

    type DoomedRow = (i64, i64, i64, u64, Option<i64>, Option<String>);
    let doomed_from_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<DoomedRow> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            i64_to_u64(r.get(3)?)?,
            r.get(4)?,
            r.get(5)?,
        ))
    };
    let mut doomed: Vec<DoomedRow> = {
        let mut stmt = tx.prepare_cached(
            "SELECT id, channel_id, seq, body_bytes, thread_root_seq, kind
             FROM history_messages
             WHERE created_at_ms <= ?1",
        )?;
        stmt.query_map([cutoff_ms], doomed_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    if doomed.is_empty() {
        return Ok(PurgeResult { stats, channels });
    }

    // Cascade every due ordinary root to all of its surviving replies, regardless of reply age.
    let due_roots: Vec<(i64, i64)> = doomed
        .iter()
        .filter(|(_, _, _, _, root_seq, kind)| root_seq.is_none() && kind.is_none())
        .map(|(_, channel_id, seq, _, _, _)| (*channel_id, *seq))
        .collect();
    if !due_roots.is_empty() {
        let mut child_stmt = tx.prepare(
            "SELECT id, channel_id, seq, body_bytes, thread_root_seq, kind
             FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq = ?2",
        )?;
        for (channel_id, root_seq) in due_roots {
            let children: Vec<DoomedRow> = child_stmt
                .query_map(params![channel_id, root_seq], doomed_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            doomed.extend(children);
        }
    }

    // Order strictly by (channel_id, seq) ascending and deduplicate (in case a child was also due).
    doomed.sort_by_key(|&(_, channel_id, seq, _, _, _)| (channel_id, seq));
    doomed.dedup_by_key(|row| row.0);

    for (msg_id, channel_id, seq, body_bytes, thread_root_seq, kind) in doomed {
        let was_pinned: bool = tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM history_pins WHERE message_id = ?1)")?
            .query_row([msg_id], |r| r.get(0))?;
        let att_bytes = delete_message_rows(tx, msg_id)?;
        mark_receipt_deleted(tx, channel_id, msg_id, "expired", now_ms)?;
        let del_cs = record_deletion(tx, channel_id, msg_id, seq, "expired", now_ms)?;
        if thread_root_seq.is_none() && kind.is_none() {
            tx.execute(
                "DELETE FROM history_thread_read WHERE channel_id = ?1 AND root_seq = ?2",
                params![channel_id, seq],
            )?;
        }
        let entry = channels.entry(channel_id).or_insert_with(|| ChannelPurge {
            removed_seqs: BTreeSet::new(),
            pinned_seqs: BTreeSet::new(),
            affected_roots: BTreeMap::new(),
            first_tombstone_cs: del_cs,
            last_tombstone_cs: del_cs,
        });
        entry.removed_seqs.insert(seq);
        if was_pinned {
            entry.pinned_seqs.insert(seq);
        }
        if let Some(root_seq) = thread_root_seq {
            entry
                .affected_roots
                .entry(root_seq)
                .and_modify(|m| *m = (*m).max(seq))
                .or_insert(seq);
        }
        entry.first_tombstone_cs = entry.first_tombstone_cs.min(del_cs);
        entry.last_tombstone_cs = entry.last_tombstone_cs.max(del_cs);

        stats.expired_messages = stats.expired_messages.saturating_add(1);
        stats.freed_payload_bytes = stats
            .freed_payload_bytes
            .saturating_add(body_bytes)
            .saturating_add(att_bytes);
    }

    // Bump each surviving changed root's change cursor so reconnects recover via sync.
    for (&channel_id, ch_purge) in &channels {
        for &root_seq in ch_purge.affected_roots.keys() {
            if ch_purge.removed_seqs.contains(&root_seq) {
                continue;
            }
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
        }
    }

    Ok(PurgeResult { stats, channels })
}

/// Stamp the final commit revision onto every expiry tombstone inserted in this
/// transaction and build the ordered, chunked content-free `expired` events.
pub(super) fn finalize_purge_events(tx: &Transaction<'_>, purge: &PurgeResult) -> Result<Vec<ExpiredEvent>> {
    if purge.channels.is_empty() {
        return Ok(Vec::new());
    }
    let mut events = Vec::new();
    for (&channel_id, ch_purge) in &purge.channels {
        let final_change_seq = current_change_seq(tx, channel_id)?;
        tx.execute(
            "UPDATE history_deletions
             SET commit_change_seq = ?1
             WHERE channel_id = ?2
               AND change_seq >= ?3
               AND change_seq <= ?4
               AND reason = 'expired'",
            params![
                final_change_seq,
                channel_id,
                ch_purge.first_tombstone_cs,
                ch_purge.last_tombstone_cs,
            ],
        )?;

        let mut surviving_roots: Vec<(i64, i64, Option<ThreadSummary>)> = Vec::new();
        for (&root_seq, &max_removed_reply_seq) in &ch_purge.affected_roots {
            if ch_purge.removed_seqs.contains(&root_seq) {
                continue;
            }
            let summary = load_thread_summary(tx, channel_id, root_seq)?;
            surviving_roots.push((root_seq, max_removed_reply_seq, summary));
        }

        let seqs: Vec<i64> = ch_purge.removed_seqs.iter().copied().collect();
        for chunk in seqs.chunks(MAX_EXPIRED_SEQS_PER_EVENT) {
            let pins_removed: Vec<i64> = chunk
                .iter()
                .copied()
                .filter(|s| ch_purge.pinned_seqs.contains(s))
                .collect();
            let mut thread_roots_changed = Vec::new();
            for (root_seq, max_removed_reply_seq, summary) in &surviving_roots {
                if chunk.binary_search(max_removed_reply_seq).is_ok() {
                    thread_roots_changed.push(ThreadRootChange {
                        root_seq: *root_seq,
                        thread: summary.clone(),
                    });
                }
            }
            events.push(ExpiredEvent {
                channel_id,
                change_seq: final_change_seq,
                seqs: chunk.to_vec(),
                pins_removed,
                thread_roots_changed,
            });
        }
    }
    Ok(events)
}

pub(super) fn commit_cleanup_and_deny<T>(
    tx: Transaction<'_>,
    purge: &PurgeResult,
    denied: Denied,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<T> {
    if purge.has_changes() {
        let expired = finalize_purge_events(&tx, purge)?;
        on_commit(tx, CommittedEvents { expired, write: None })?;
    }
    deny(denied)
}

pub(super) fn commit_cleanup_and_err<T>(
    tx: Transaction<'_>,
    purge: &PurgeResult,
    err: anyhow::Error,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<T> {
    if purge.has_changes() {
        let expired = finalize_purge_events(&tx, purge)?;
        on_commit(tx, CommittedEvents { expired, write: None })?;
    }
    Err(err)
}
