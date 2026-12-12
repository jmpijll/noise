//! The rc.4 `exec_search`, kept verbatim (test builds only) so the rc.5
//! rewrite can be checked against it on randomized corpora: same results,
//! same order, same cursor, same reply.
use super::*;

pub(crate) fn exec_search(db: &mut Connection, token: &str, q: Query, now_ms: i64) -> Result<Value> {
    let limit = match q.limit {
        None => DEFAULT_LIMIT,
        Some(n) if (1..=MAX_LIMIT).contains(&n) => n,
        Some(_) => return Err(Denied::InvalidInput("limit").into()),
    };
    if q.cursor.is_some_and(|c| c <= 0) {
        return Err(Denied::InvalidInput("cursor").into());
    }
    if let (Some(a), Some(b)) = (q.after_ms, q.before_ms)
        && a >= b
    {
        return Err(Denied::InvalidInput("during").into());
    }
    if q.has.len() > 4 {
        return Err(Denied::InvalidInput("has").into());
    }
    let (expr, phrases) = match_expr(&q)?;
    let terms = !phrases.is_empty();

    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let member = crate::accounts::authenticate(&tx, token)?;
    let readable: HashSet<i64> = crate::accounts::readable_chat_channel_ids(&tx, member)?
        .into_iter()
        .collect();
    let indexing = tx
        .query_row(
            "SELECT below_id FROM history_search_backfill WHERE id = 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0)
        > 0;
    // The host's clock and retention go with every reply, so the client can
    // let a result go when its message expires (as `sync` pages do).
    let retention: Option<i64> = tx.query_row(
        "SELECT retention_secs FROM history_config WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    let empty = json!({"results": [], "cursor": Value::Null, "indexing": indexing, "server_time_ms": now_ms, "retention_secs": retention});
    // The channels searched: readable now (in: narrows to one of them). An
    // unreadable in: and a member with nothing readable answer as no match.
    let mut channels: Vec<i64> = match q.in_channel {
        Some(c) if readable.contains(&c) => vec![c],
        Some(_) => Vec::new(),
        None => readable.iter().copied().collect(),
    };
    if channels.is_empty() {
        tx.commit()?;
        return Ok(empty);
    }
    channels.sort_unstable();
    let allowed = channels
        .iter()
        .map(|c| format!("scope : \"c{c}\""))
        .collect::<Vec<_>>()
        .join(" OR ");
    let expr = if expr.is_empty() {
        allowed
    } else {
        format!("{expr} AND ({allowed})")
    };
    let expired_at = retention.map(|s| now_ms.saturating_sub(s.saturating_mul(1000)));
    let newest = q.order == Order::Newest;

    // Resolve date filters to an exact inclusive [lo, hi] id bound across the
    // caller's readable channels using `idx_history_messages_channel_created`.
    // Because MIN(id)/MAX(id) covers every matching row in the window, this
    // skips out-of-window pages while losing nothing even after clock rollbacks,
    // and never reads any unreadable channel.
    let (mut lo, mut hi) = if q.after_ms.is_some() || q.before_ms.is_some() {
        let eff_after = match (q.after_ms, expired_at) {
            (Some(a), Some(e)) => Some(a.max(e.saturating_add(1))),
            (Some(a), None) => Some(a),
            (None, Some(e)) => Some(e.saturating_add(1)),
            (None, None) => None,
        };
        let eff_before = q.before_ms;
        if let (Some(a), Some(b)) = (eff_after, eff_before)
            && a >= b
        {
            tx.commit()?;
            return Ok(empty);
        }
        let (mut range_min, mut range_max): (Option<i64>, Option<i64>) = (None, None);
        match (eff_after, eff_before) {
            (Some(a), Some(b)) => {
                let mut stmt = tx.prepare_cached(
                    "SELECT MIN(id), MAX(id) FROM history_messages
                     WHERE channel_id = ?1 AND created_at_ms >= ?2 AND created_at_ms < ?3",
                )?;
                for &ch in &channels {
                    let (rlo, rhi): (Option<i64>, Option<i64>) =
                        stmt.query_row(params![ch, a, b], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    if let Some(rlo) = rlo {
                        range_min = Some(range_min.map_or(rlo, |cur| cur.min(rlo)));
                    }
                    if let Some(rhi) = rhi {
                        range_max = Some(range_max.map_or(rhi, |cur| cur.max(rhi)));
                    }
                }
            }
            (Some(a), None) => {
                let mut stmt = tx.prepare_cached(
                    "SELECT MIN(id), MAX(id) FROM history_messages
                     WHERE channel_id = ?1 AND created_at_ms >= ?2",
                )?;
                for &ch in &channels {
                    let (rlo, rhi): (Option<i64>, Option<i64>) =
                        stmt.query_row(params![ch, a], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    if let Some(rlo) = rlo {
                        range_min = Some(range_min.map_or(rlo, |cur| cur.min(rlo)));
                    }
                    if let Some(rhi) = rhi {
                        range_max = Some(range_max.map_or(rhi, |cur| cur.max(rhi)));
                    }
                }
            }
            (None, Some(b)) => {
                let mut stmt = tx.prepare_cached(
                    "SELECT MIN(id), MAX(id) FROM history_messages
                     WHERE channel_id = ?1 AND created_at_ms < ?2",
                )?;
                for &ch in &channels {
                    let (rlo, rhi): (Option<i64>, Option<i64>) =
                        stmt.query_row(params![ch, b], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    if let Some(rlo) = rlo {
                        range_min = Some(range_min.map_or(rlo, |cur| cur.min(rlo)));
                    }
                    if let Some(rhi) = rhi {
                        range_max = Some(range_max.map_or(rhi, |cur| cur.max(rhi)));
                    }
                }
            }
            (None, None) => unreachable!("date filter branch"),
        }
        match (range_min, range_max) {
            (Some(rlo), Some(rhi)) => (rlo, rhi),
            _ => {
                tx.commit()?;
                return Ok(empty);
            }
        }
    } else {
        (0, i64::MAX)
    };
    if let Some(c) = q.cursor {
        if newest {
            hi = hi.min(c.saturating_sub(1));
        } else {
            lo = lo.max(c.saturating_add(1));
        }
    }
    if lo > hi {
        tx.commit()?;
        return Ok(empty);
    }

    // Scan rowid only so FTS5 never computes `snippet()` or reads indexed body
    // text for filtered-out candidates (up to `SCAN_CAP`). Once the page of
    // matched rowids is known (at most `MAX_LIMIT`), fetch snippets/scope/body
    // in one bounded query over `rowid IN (hits)`.
    let sql = if newest {
        "SELECT rowid
         FROM history_search
         WHERE history_search MATCH ?1 AND rowid >= ?2 AND rowid <= ?3
         ORDER BY rowid DESC"
    } else {
        "SELECT rowid
         FROM history_search
         WHERE history_search MATCH ?1 AND rowid >= ?2 AND rowid <= ?3
         ORDER BY rowid ASC"
    };
    let mut candidates = tx.prepare_cached(sql)?;
    let mut meta = tx.prepare_cached(
        "SELECT channel_id, seq, author_id, created_at_ms, edited_at_ms, kind, thread_root_seq, body
         FROM history_messages WHERE id = ?1",
    )?;
    let mut rows = candidates.query(params![expr, lo, hi])?;
    struct Hit {
        id: i64,
        channel: i64,
        seq: i64,
        author: Option<i64>,
        created: i64,
        edited: Option<i64>,
        root: Option<i64>,
        body: String,
    }
    let mut hits = Vec::new();
    let mut scanned = 0;
    let mut cursor = None;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        scanned += 1;
        let found = meta
            .query_row([id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })
            .optional()?;
        if let Some((channel, seq, author, created, edited, kind, root, body)) = found {
            // Every predicate on every candidate (the index already kept to
            // readable channels; checked again here). Time is not in id
            // order when the host clock stepped back, so nothing stops early.
            let shown = readable.contains(&channel)
                && kind.is_none()
                && expired_at.is_none_or(|cut| created > cut)
                && q.after_ms.is_none_or(|a| created >= a)
                && q.before_ms.is_none_or(|b| created < b);
            if shown {
                hits.push(Hit {
                    id,
                    channel,
                    seq,
                    author,
                    created,
                    edited,
                    root,
                    body,
                });
                if hits.len() >= limit {
                    cursor = Some(id);
                    break;
                }
            }
        }
        if scanned >= SCAN_CAP {
            cursor = Some(id);
            break;
        }
    }
    drop(rows);
    drop(candidates);
    drop(meta);

    let mut details: HashMap<i64, (Vec<String>, String, String)> = HashMap::with_capacity(hits.len());
    if !hits.is_empty() {
        if terms {
            let min_id = hits.iter().map(|h| h.id).min().expect("non-empty hits");
            let max_id = hits.iter().map(|h| h.id).max().expect("non-empty hits");
            let placeholders = (0..hits.len())
                .map(|i| format!("?{}", i + 5))
                .collect::<Vec<_>>()
                .join(", ");
            let detail_sql = format!(
                "SELECT rowid, snippet(history_search, 0, char(1), char(2), '…', ?2), scope, body
                 FROM history_search
                 WHERE history_search MATCH ?1 AND rowid >= ?3 AND rowid <= ?4 AND rowid IN ({placeholders})"
            );
            let mut detail_params: Vec<rusqlite::types::Value> =
                Vec::with_capacity(hits.len() + 4);
            detail_params.push(rusqlite::types::Value::Text(expr.clone()));
            detail_params.push(rusqlite::types::Value::Integer(EXCERPT_TOKENS));
            detail_params.push(rusqlite::types::Value::Integer(min_id));
            detail_params.push(rusqlite::types::Value::Integer(max_id));
            for hit in &hits {
                detail_params.push(rusqlite::types::Value::Integer(hit.id));
            }
            let mut stmt = tx.prepare(&detail_sql)?;
            let mut detail_rows = stmt.query(rusqlite::params_from_iter(detail_params))?;
            while let Some(row) = detail_rows.next()? {
                let id: i64 = row.get(0)?;
                let snip_raw: String = row.get(1)?;
                let scope: String = row.get(2)?;
                let indexed: String = row.get(3)?;
                let mut parts = vec![String::new()];
                for c in snip_raw.chars() {
                    match c {
                        MARK_OPEN | MARK_CLOSE => parts.push(String::new()),
                        c => parts.last_mut().expect("a part").push(c),
                    }
                }
                details.insert(id, (parts, scope, indexed));
            }
        } else {
            let placeholders = (0..hits.len())
                .map(|i| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let detail_sql = format!(
                "SELECT rowid, scope, body FROM history_search WHERE rowid IN ({placeholders})"
            );
            let detail_params: Vec<rusqlite::types::Value> = hits
                .iter()
                .map(|h| rusqlite::types::Value::Integer(h.id))
                .collect();
            let mut stmt = tx.prepare(&detail_sql)?;
            let mut detail_rows = stmt.query(rusqlite::params_from_iter(detail_params))?;
            while let Some(row) = detail_rows.next()? {
                let id: i64 = row.get(0)?;
                let scope: String = row.get(1)?;
                let indexed: String = row.get(2)?;
                let mut text: String = indexed.chars().take(PLAIN_EXCERPT_CHARS).collect();
                if text.len() < indexed.len() {
                    text.push('…');
                }
                details.insert(id, (vec![text], scope, indexed));
            }
        }
    }

    // The page within the response limit: a page that would not fit stops
    // at the last result it holds, and the cursor resumes after that one.
    let budget = crate::history::MAX_RESPONSE_JSON_BYTES
        .saturating_sub(serde_json::to_vec(&json!({"results": [], "cursor": i64::MAX, "indexing": false, "server_time_ms": now_ms, "retention_secs": retention}))?.len())
        .saturating_sub(256);
    let mut used = 0;
    let mut results = Vec::with_capacity(hits.len());
    let mut files = tx.prepare_cached(
        "SELECT filename, content_type, inline_image FROM history_attachments
         WHERE message_id = ?1 ORDER BY position",
    )?;
    for hit in hits {
        let Some((hit_snippet, hit_scope, hit_indexed)) = details.remove(&hit.id) else {
            continue;
        };
        let attached: Vec<(String, String, bool)> = files
            .query_map([hit.id], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)))?
            .collect::<rusqlite::Result<_>>()?;
        let attached: Vec<Attached<'_>> = attached
            .iter()
            .map(|(filename, content_type, inline)| Attached {
                filename,
                content_type,
                inline: *inline,
            })
            .collect();
        // Where the excerpt's first mark is in the indexed text: the window
        // FTS5 chose for the snippet, worked out in Rust on folded token
        // positions without any per-result re-MATCH queries.
        let mark = snippet::first_mark(&hit_indexed, &phrases, &hit_snippet, EXCERPT_TOKENS as usize)
            .map(snippet::Found::at);
        let summary = summary_of(&crate::mentions::visible(&hit.body), mark, &attached);
        let excerpt = clip_excerpt(hit_snippet);
        let has: Vec<&str> = [("hcode", "code"), ("hlink", "link"), ("himage", "image"), ("hfile", "file")]
            .into_iter()
            .filter(|(t, _)| hit_scope.split(' ').any(|s| s == *t))
            .map(|(_, name)| name)
            .collect();
        let mut result = json!({
            "message_id": hit.id,
            "channel_id": hit.channel,
            "seq": hit.seq,
            "author_id": hit.author,
            "created_at_ms": hit.created,
            "edited_at_ms": hit.edited,
            "excerpt": excerpt,
            "has": has,
            "summary": summary,
        });
        // A thread reply (WP6) names its root, so the result can open its
        // thread; main-feed results leave the field out, as message records do.
        if let Some(root) = hit.root {
            result["thread_root_seq"] = root.into();
        }
        // Measured whole, summary included: the first result past the
        // budget was summarized above only to learn its size, and is left
        // out (the next page starts with it).
        let size = serde_json::to_vec(&result)?.len() + 1;
        if used + size > budget {
            cursor = results
                .last()
                .and_then(|r: &Value| r["message_id"].as_i64())
                .or(cursor);
            break;
        }
        used += size;
        results.push(result);
    }
    drop(files);
    tx.commit()?;
    Ok(json!({"results": results, "cursor": cursor, "indexing": indexing, "server_time_ms": now_ms, "retention_secs": retention}))
}
