//! Message search (UX work package 5).
//!
//! - **Index.** One SQLite FTS5 table, `history_search`, holds per message
//!   (rowid = the message id) what the message shows before any spoiler is
//!   revealed (`body`: [`crate::mentions::visible`], the client parser's
//!   rules, so a spoiler's payload is never indexed) and a few scope tokens
//!   (`scope`: `all`, `c<channel>`, `a<author>`, `hcode`, `hlink`, `himage`,
//!   `hfile`) that the filters match on. Host-posted rows (go-live events)
//!   are not indexed. The index follows the message: [`index`] runs in the
//!   transaction that sends or edits it, and a trigger removes the row with
//!   its message (delete, retention, a deleted channel).
//! - **Migration.** A host with history from before keeps a cursor
//!   (`history_search_backfill.below_id`): [`backfill`] indexes the next
//!   [`BACKFILL_BATCH`] older messages per call in its own short write
//!   transaction, newest first, so recent history is searchable first and a
//!   restart resumes where it stopped. Replies say `indexing` until done.
//! - **Access.** [`exec_search`] reads in one transaction: the session, the
//!   channels the member can read now (`accounts::readable_chat_channel_ids`:
//!   public channels, private ones through a granted role, DMs they are in)
//!   and the matches. The channel restriction is part of the index query
//!   itself (`scope : "c<id>"` for each readable channel, or, selecting the
//!   same rows, none when every channel holding messages is readable or a
//!   `NOT` of the few that are not: [`channel_restricted`]), so a message in a
//!   channel the caller cannot read is never a candidate: it never counts
//!   toward the scan budget and never becomes a cursor, and a search whose
//!   only matches are unreadable answers exactly as one with no match. An
//!   `in_channel` the caller cannot read returns nothing (no existence
//!   oracle). Excerpts come from the indexed visible text only, clipped to
//!   [`EXCERPT_MAX_BYTES`].
//! - **Summary.** Each returned result carries [`summary`] of its message as
//!   it is when searched (same transaction): its visible code blocks and
//!   their lines, images and files (a name when there is one of the kind),
//!   visible links (a host when there is one) and whether the excerpt's
//!   first mark is in a fenced code block, all read with
//!   [`crate::mentions::visible`]. It counts toward the response limit:
//!   a result is built whole (excerpt and summary) to measure its size
//!   before it is kept, so the first result past the limit is summarized
//!   and then left out; the next page starts with it. At most one summary
//!   per request is computed and not returned.
//! - **Cost.** Candidates come from the index newest (or oldest) first by
//!   rowid; each costs one primary-key lookup. A request examines at most
//!   [`SCAN_CAP`] candidates (all in readable channels) and returns at most
//!   [`MAX_LIMIT`] results within the response size, with a cursor (always
//!   a readable message's id) to continue from. Time filters are checked on
//!   every candidate, so a host clock that stepped back loses nothing.
//! - **Context.** [`exec_context`] (`context` op) returns a bounded window
//!   of messages around a seq, with sync's access rule, for a result older
//!   than the client keeps. It reads only; the client shows it and never
//!   stores it.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::history::Denied;

mod snippet;
// The rc.4 search, for the equivalence tests in tests/history.rs.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod legacy;

/// Results per request when `limit` is not given, and the most allowed.
pub const DEFAULT_LIMIT: usize = 25;
pub const MAX_LIMIT: usize = 50;
/// Index candidates one request examines at most before it returns what it
/// found with a cursor (access, time and retention are checked per row).
pub const SCAN_CAP: usize = 2_000;
/// Messages [`backfill`] indexes per call.
pub const BACKFILL_BATCH: usize = 200;
/// The longest query text, in bytes, and the most words in it.
const MAX_QUERY_BYTES: usize = 256;
const MAX_TERMS: usize = 16;
/// Characters of visible text in an excerpt without a matched word.
const PLAIN_EXCERPT_CHARS: usize = 160;
/// Tokens around the match in an excerpt (FTS5 `snippet`).
const EXCERPT_TOKENS: i64 = 24;
/// The most bytes of text in one excerpt (a single token can be a whole
/// 32 KiB message), and of one matched word or plain run within it.
pub const EXCERPT_MAX_BYTES: usize = 480;
const EXCERPT_PART_BYTES: usize = 160;
/// Messages a `context` window holds on each side of its seq, by default
/// and at most.
const CONTEXT_DEFAULT: usize = 15;
const CONTEXT_MAX: usize = 25;
/// Marks around matched words inside FTS5 snippets. They never occur in the
/// indexed text ([`index`] replaces them).
const MARK_OPEN: char = '\u{1}';
const MARK_CLOSE: char = '\u{2}';
/// The most bytes of an attachment's name in a summary (`image_name`,
/// `file_name`).
pub const SUMMARY_NAME_MAX_BYTES: usize = 255;

const SCHEMA: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS history_search USING fts5(
    body,
    scope,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);
-- Messages with an id below below_id may not be indexed yet (0: done).
CREATE TABLE IF NOT EXISTS history_search_backfill (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    below_id INTEGER NOT NULL,
    text_version INTEGER NOT NULL DEFAULT 2
);
INSERT OR IGNORE INTO history_search_backfill (id, below_id)
    SELECT 1, COALESCE(MAX(id) + 1, 0) FROM history_messages;
CREATE TRIGGER IF NOT EXISTS history_search_removed AFTER DELETE ON history_messages
BEGIN DELETE FROM history_search WHERE rowid = OLD.id; END;
";

/// Create the index, its backfill cursor and its trigger (idempotent). On a
/// host with history the cursor starts above the newest message, so
/// everything already stored is indexed by [`backfill`].
pub(crate) fn schema(tx: &Connection) -> Result<()> {
    tx.execute_batch(SCHEMA)?;
    // Older indexes include markup and may contain text now concealed by
    // the message parser. In the history schema transaction, discard only
    // those derived rows and restart the regular, bounded backfill.
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('history_search_backfill') WHERE name = 'text_version')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE history_search_backfill ADD COLUMN text_version INTEGER NOT NULL DEFAULT 2;
             DELETE FROM history_search;
             UPDATE history_search_backfill SET below_id = (SELECT COALESCE(MAX(id) + 1, 0) FROM history_messages), text_version = 2;",
        )?;
    } else if tx
        .query_row(
            "SELECT COALESCE(MAX(text_version), 0) FROM history_search_backfill",
            [],
            |r| r.get::<_, i64>(0),
        )?
        < 2
    {
        tx.execute_batch(
            "DELETE FROM history_search;
             UPDATE history_search_backfill SET below_id = (SELECT COALESCE(MAX(id) + 1, 0) FROM history_messages), text_version = 2;",
        )?;
    }
    Ok(())
}

#[test]
fn legacy_text_is_reindexed_once() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE history_messages (id INTEGER PRIMARY KEY);
         INSERT INTO history_messages VALUES (7);
         CREATE TABLE history_search_backfill (id INTEGER PRIMARY KEY, below_id INTEGER NOT NULL);
         INSERT INTO history_search_backfill VALUES (1, 0);",
    )?;
    db.execute_batch(SCHEMA)?;
    db.execute("INSERT INTO history_search(rowid, body) VALUES (7, 'old')", [])?;
    schema(&db)?;
    let state = || db.query_row(
        "SELECT below_id, (SELECT count(*) FROM history_search) FROM history_search_backfill",
        [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    );
    assert_eq!(state()?, (8, 0));
    db.execute("INSERT INTO history_search(rowid, body) VALUES (7, 'new')", [])?;
    schema(&db)?;
    assert_eq!(state()?, (8, 1));
    // Upgrading from text_version 1 reindexes once to version 2.
    db.execute("UPDATE history_search_backfill SET below_id = 0, text_version = 1", [])?;
    schema(&db)?;
    assert_eq!(state()?, (8, 0));
    db.execute("INSERT INTO history_search(rowid, body) VALUES (7, 'v2')", [])?;
    schema(&db)?;
    assert_eq!(state()?, (8, 1));
    Ok(())
}

/// Index message `message_id` as it is stored now, replacing what an
/// earlier version put there. Call it in the transaction that writes the
/// message, after its attachments.
pub(crate) fn index(tx: &Connection, message_id: i64) -> Result<()> {
    tx.prepare_cached("DELETE FROM history_search WHERE rowid = ?1")?
        .execute([message_id])?;
    let Some((channel, author, body, kind)) = tx
        .prepare_cached(
            "SELECT channel_id, author_id, body, kind FROM history_messages WHERE id = ?1",
        )?
        .query_row([message_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .optional()?
    else {
        return Ok(());
    };
    if kind.is_some() {
        return Ok(());
    }
    let (images, files) = attachment_kinds(tx, message_id)?;
    insert_row(tx, message_id, channel, author, &body, images > 0, files > 0)
}

/// [`index`] for a message the same transaction has just inserted (never
/// indexed before, not host-posted), from what the sender already holds:
/// the same row [`index`] writes, without removing an earlier one or
/// reading the message and its attachments back. `has_image`, `has_file`:
/// it has an attachment of the kind (an `image/*` type or inline; any
/// other).
pub(crate) fn index_new(
    tx: &Connection,
    message_id: i64,
    channel_id: i64,
    author_id: Option<i64>,
    body: &str,
    has_image: bool,
    has_file: bool,
) -> Result<()> {
    insert_row(tx, message_id, channel_id, author_id, body, has_image, has_file)
}

fn insert_row(
    tx: &Connection,
    message_id: i64,
    channel: i64,
    author: Option<i64>,
    body: &str,
    has_image: bool,
    has_file: bool,
) -> Result<()> {
    use std::fmt::Write as _;
    // The index reads the text and its code and link flags only (WP14).
    let shown = crate::mentions::visible_for_index(body);
    let mut scope = format!("all c{channel}");
    if let Some(author) = author {
        let _ = write!(scope, " a{author}");
    }
    for (on, token) in [
        (shown.code, " hcode"),
        (shown.link, " hlink"),
        (has_image, " himage"),
        (has_file, " hfile"),
    ] {
        if on {
            scope.push_str(token);
        }
    }
    tx.prepare_cached("INSERT INTO history_search (rowid, body, scope) VALUES (?1, ?2, ?3)")?
        .execute(params![message_id, indexed_text(&shown).as_ref(), scope])?;
    Ok(())
}

/// The indexed body of a message: its visible text with the snippet marks
/// replaced by spaces (one byte each, so offsets into it are offsets into
/// [`crate::mentions::Visible::text`]).
fn indexed_text(shown: &crate::mentions::Visible) -> std::borrow::Cow<'_, str> {
    if !shown.text.contains([MARK_OPEN, MARK_CLOSE]) {
        return std::borrow::Cow::Borrowed(&shown.text);
    }
    std::borrow::Cow::Owned(
        shown
            .text
            .chars()
            .map(|c| if c == MARK_OPEN || c == MARK_CLOSE { ' ' } else { c })
            .collect(),
    )
}

/// An attachment as [`summary`] reads it.
#[derive(Debug, Clone, Copy)]
pub struct Attached<'a> {
    pub filename: &'a str,
    pub content_type: &'a str,
    pub inline: bool,
}

/// A result's `summary` (the WP5 host contract): of the message `body` and
/// its `attachments` as they are now, and of `first_mark`, where the
/// result's excerpt's first mark starts in the indexed text (bytes; `None`
/// without a mark).
///
/// `code_blocks`, `code_lines`: the fenced code blocks that show and their
/// lines (trailing line breaks left out, an empty block 1). `images` (an
/// `image/*` type or inline), `files` (the others), with `image_name` and
/// `file_name` when there is exactly one of the kind. `links`, `link_host`:
/// the links that show (not in code, not in a spoiler) and the host of the
/// one when there is exactly one (its whole host, with the port when it is
/// not the scheme's default). Attachment names are cut to
/// [`SUMMARY_NAME_MAX_BYTES`] on a character boundary.
/// `first_mark_in_code`: whether the first mark starts inside a fenced code
/// block of the visible text (false without a mark).
pub fn summary(body: &str, first_mark: Option<usize>, attachments: &[Attached<'_>]) -> Value {
    summary_of(&crate::mentions::visible(body), first_mark, attachments)
}

fn summary_of(shown: &crate::mentions::Visible, first_mark: Option<usize>, attachments: &[Attached<'_>]) -> Value {
    let code_lines: usize = shown.blocks.iter().map(|b| b.lines).sum();
    let image = |a: &Attached<'_>| a.inline || a.content_type.starts_with("image/");
    let images: Vec<&Attached<'_>> = attachments.iter().filter(|a| image(a)).collect();
    let files: Vec<&Attached<'_>> = attachments.iter().filter(|a| !image(a)).collect();
    fn only<'a>(list: &[&Attached<'a>]) -> Option<&'a str> {
        match list {
            [one] => Some(cut(one.filename, SUMMARY_NAME_MAX_BYTES)),
            _ => None,
        }
    }
    let link_host = match shown.links.as_slice() {
        [one] => url::Url::parse(one).ok().and_then(|u| {
            let host = u.host_str()?.to_owned();
            let host = match u.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            };
            // Whole, however long: only attachment names are cut.
            (!host.is_empty()).then_some(host)
        }),
        _ => None,
    };
    let in_code = first_mark.is_some_and(|at| shown.blocks.iter().any(|b| b.start <= at && at < b.end));
    json!({
        "code_blocks": shown.blocks.len(),
        "code_lines": code_lines,
        "images": images.len(),
        "image_name": only(&images),
        "files": files.len(),
        "file_name": only(&files),
        "links": shown.links.len(),
        "link_host": link_host,
        "first_mark_in_code": in_code,
    })
}

/// `s` in at most `max` bytes, cut on a character boundary.
fn cut(s: &str, max: usize) -> &str {
    let mut at = s.len().min(max);
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    &s[..at]
}

/// A message's attachments: (images, other files).
fn attachment_kinds(tx: &Connection, message_id: i64) -> Result<(usize, usize)> {
    let mut stmt = tx.prepare_cached(
        "SELECT inline_image, content_type FROM history_attachments WHERE message_id = ?1",
    )?;
    let mut rows = stmt.query([message_id])?;
    let (mut images, mut files) = (0, 0);
    while let Some(r) = rows.next()? {
        let inline: i64 = r.get(0)?;
        let content_type: String = r.get(1)?;
        if inline != 0 || content_type.starts_with("image/") {
            images += 1;
        } else {
            files += 1;
        }
    }
    Ok((images, files))
}

/// Index the next [`BACKFILL_BATCH`] (or `batch`) messages stored before the
/// index existed, newest first, in one short write transaction. Returns
/// whether more remain. Safe to run alongside sends and edits (they index
/// their own messages; indexing one twice gives the same row).
pub fn backfill(db: &mut Connection, batch: usize) -> Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let below: i64 = tx
        .query_row(
            "SELECT below_id FROM history_search_backfill WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    if below <= 0 {
        return Ok(false);
    }
    let ids: Vec<i64> = tx
        .prepare_cached("SELECT id FROM history_messages WHERE id < ?1 ORDER BY id DESC LIMIT ?2")?
        .query_map(params![below, batch.max(1) as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for &id in &ids {
        index(&tx, id)?;
    }
    let next = match ids.last() {
        Some(&last) if ids.len() >= batch.max(1) => last,
        _ => 0,
    };
    tx.execute(
        "UPDATE history_search_backfill SET below_id = ?1 WHERE id = 1",
        [next],
    )?;
    tx.commit()?;
    Ok(next > 0)
}

/// What a result has (the `has:` filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Has {
    Code,
    Link,
    Image,
    File,
}

impl Has {
    fn token(self) -> &'static str {
        match self {
            Has::Code => "hcode",
            Has::Link => "hlink",
            Has::Image => "himage",
            Has::File => "hfile",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    Newest,
    Oldest,
}

/// The `search` op (area `history`). Every field is optional, but a query
/// needs words or at least one filter.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    /// Words; each must occur (the last also as a prefix).
    #[serde(default)]
    pub text: String,
    /// `from:` a member id.
    #[serde(default)]
    pub from_member: Option<i64>,
    /// `in:` a channel id.
    #[serde(default)]
    pub in_channel: Option<i64>,
    /// `has:` each must hold.
    #[serde(default)]
    pub has: Vec<Has>,
    /// `during:` messages posted at or after this time (Unix ms) ...
    #[serde(default)]
    pub after_ms: Option<i64>,
    /// ... and before this one.
    #[serde(default)]
    pub before_ms: Option<i64>,
    #[serde(default)]
    pub order: Order,
    /// From the previous page's reply: continue past this message id.
    #[serde(default)]
    pub cursor: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// The FTS5 expression for `q` (without the channel restriction): quoted
/// words in `body`, scope tokens for the filters; empty for a time-only
/// search. User text never reaches FTS5 syntax unquoted. `terms`: the text
/// has a word.
fn match_expr(q: &Query) -> Result<(String, Vec<snippet::Phrase>)> {
    if q.text.len() > MAX_QUERY_BYTES || q.text.contains('\0') {
        return Err(Denied::InvalidInput("text").into());
    }
    let words: Vec<&str> = q
        .text
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric) && !snippet::tokens(w).is_empty())
        .collect();
    if words.len() > MAX_TERMS {
        return Err(Denied::InvalidInput("text").into());
    }
    let open_end = !q.text.ends_with(char::is_whitespace);
    let phrases: Vec<snippet::Phrase> = words
        .iter()
        .enumerate()
        .map(|(i, word)| snippet::Phrase::new(word, open_end && i + 1 == words.len() && word.chars().count() >= 2))
        .collect();
    let mut parts: Vec<String> = phrases.iter().map(|p| p.expr.clone()).collect();
    if let Some(c) = q.in_channel {
        parts.push(format!("scope : \"c{c}\""));
    }
    if let Some(a) = q.from_member {
        parts.push(format!("scope : \"a{a}\""));
    }
    let mut seen = HashSet::new();
    for h in &q.has {
        if seen.insert(*h) {
            parts.push(format!("scope : \"{}\"", h.token()));
        }
    }
    if parts.is_empty() && q.after_ms.is_none() && q.before_ms.is_none() {
        return Err(Denied::InvalidInput("query").into());
    }
    Ok((parts.join(" AND "), phrases))
}

/// The most unreadable channels [`channel_restricted`] excludes with `NOT`
/// before it lists the readable ones instead.
const MAX_EXCLUDED_CHANNELS: usize = 16;

/// `user_expr` restricted to the rows of `channels` (sorted, all readable),
/// as the index query's `MATCH` expression. Every form selects exactly the
/// same rows, so the candidates, the scan budget and the cursor never
/// change; only how FTS5 gets them does:
///
/// - the readable channels listed (`AND (scope : "c1" OR ...)`), for `in:`,
///   a filter-only query, and whenever the forms below do not apply;
/// - nothing to restrict when every channel holding messages is readable;
/// - the few unreadable ones excluded (`NOT (scope : "cX" OR ...)`) when
///   there are at most [`MAX_EXCLUDED_CHANNELS`], fewer than the readable
///   ones, and they hold no more messages than the readable ones (FTS5 still
///   steps over their matches, so the work stays within that of the
///   caller's own channels).
///
/// The channels holding messages are found with one index step per channel
/// (`history_messages` is the index's source: each indexed row carries its
/// message's channel, and the row goes with the message).
fn channel_restricted(
    tx: &Connection,
    user_expr: &str,
    channels: &[i64],
    readable: &HashSet<i64>,
    in_channel: bool,
) -> Result<String> {
    let listed = |list: &[i64]| {
        list.iter()
            .map(|c| format!("scope : \"c{c}\""))
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    let allowed = || {
        let allowed = listed(channels);
        if user_expr.is_empty() {
            allowed
        } else {
            format!("{user_expr} AND ({allowed})")
        }
    };
    if in_channel || user_expr.is_empty() {
        return Ok(allowed());
    }
    let mut stmt = tx.prepare_cached(
        "WITH RECURSIVE ch(id) AS (
             SELECT (SELECT min(channel_id) FROM history_messages)
             UNION ALL
             SELECT (SELECT min(channel_id) FROM history_messages WHERE channel_id > ch.id)
             FROM ch WHERE ch.id IS NOT NULL
         )
         SELECT id, (SELECT max(seq) FROM history_messages WHERE channel_id = ch.id)
         FROM ch WHERE id IS NOT NULL",
    )?;
    let mut rows = stmt.query([])?;
    let (mut unreadable, mut unreadable_size, mut readable_size) = (Vec::new(), 0i64, 0i64);
    while let Some(row) = rows.next()? {
        let channel: i64 = row.get(0)?;
        let size = row.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0);
        if readable.contains(&channel) {
            readable_size = readable_size.saturating_add(size);
        } else {
            unreadable.push(channel);
            unreadable_size = unreadable_size.saturating_add(size);
            if unreadable.len() > MAX_EXCLUDED_CHANNELS {
                return Ok(allowed());
            }
        }
    }
    if unreadable.is_empty() {
        return Ok(user_expr.to_owned());
    }
    if unreadable.len() < channels.len() && unreadable_size <= readable_size {
        return Ok(format!("({user_expr}) NOT ({})", listed(&unreadable)));
    }
    Ok(allowed())
}

/// The caller's matches, newest (or oldest) first, from channels they can
/// read now: `{results, cursor, indexing}`. `cursor` (null: nothing more)
/// continues the search; `indexing` says older history is still being
/// indexed. Each result: `{message_id, channel_id, seq, author_id,
/// created_at_ms, edited_at_ms, excerpt, has}`; `excerpt` alternates plain
/// text and matched words, starting with plain text.
#[allow(clippy::needless_pass_by_value)] // Public API signature kept stable (used by bench_rc5).
pub fn exec_search(db: &mut Connection, token: &str, q: Query, now_ms: i64) -> Result<Value> {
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
    // The query's own words and filters, without the channel restriction:
    // the excerpt query below runs on verified readable hits only.
    let user_expr = expr;
    let expr = channel_restricted(&tx, &user_expr, &channels, &readable, q.in_channel.is_some())?;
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
        let lo_ms = eff_after.unwrap_or(i64::MIN);
        let hi_ms = match eff_before {
            Some(i64::MIN) => {
                tx.commit()?;
                return Ok(empty);
            }
            Some(b) => b - 1,
            None => i64::MAX,
        };
        if lo_ms > hi_ms {
            tx.commit()?;
            return Ok(empty);
        }
        let (mut range_min, mut range_max): (Option<i64>, Option<i64>) = (None, None);
        {
            let mut stmt = tx.prepare_cached(
                "SELECT MIN(id), MAX(id) FROM history_messages
                 WHERE channel_id = ?1 AND created_at_ms >= ?2 AND created_at_ms <= ?3",
            )?;
            for &ch in &channels {
                let (rlo, rhi): (Option<i64>, Option<i64>) =
                    stmt.query_row(params![ch, lo_ms, hi_ms], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if let Some(rlo) = rlo {
                    range_min = Some(range_min.map_or(rlo, |cur| cur.min(rlo)));
                }
                if let Some(rhi) = rhi {
                    range_max = Some(range_max.map_or(rhi, |cur| cur.max(rhi)));
                }
            }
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
            // The hits are verified readable already: the query's own words
            // and filters mark the same words without the channel list
            // (scope phrases never match in `body`, the snippet's column).
            detail_params.push(rusqlite::types::Value::Text(user_expr));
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
        .saturating_sub(crate::history::json_byte_len(&json!({"results": [], "cursor": i64::MAX, "indexing": false, "server_time_ms": now_ms, "retention_secs": retention}))?)
        .saturating_sub(256);
    let mut used = 0;
    let mut results = Vec::with_capacity(hits.len());
    // The page's attachments in one query (in position order per message).
    let mut attachments: HashMap<i64, Vec<(String, String, bool)>> = HashMap::new();
    if !hits.is_empty() {
        let placeholders = (0..hits.len())
            .map(|i| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let mut files = tx.prepare(&format!(
            "SELECT message_id, filename, content_type, inline_image FROM history_attachments
             WHERE message_id IN ({placeholders}) ORDER BY message_id, position"
        ))?;
        let mut rows = files.query(rusqlite::params_from_iter(hits.iter().map(|h| h.id)))?;
        while let Some(r) = rows.next()? {
            attachments
                .entry(r.get(0)?)
                .or_default()
                .push((r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0));
        }
    }
    for hit in hits {
        let Some((hit_snippet, hit_scope, hit_indexed)) = details.remove(&hit.id) else {
            continue;
        };
        let attached = attachments.remove(&hit.id).unwrap_or_default();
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
        let size = crate::history::json_byte_len(&result)? + 1;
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
    tx.commit()?;
    Ok(json!({"results": results, "cursor": cursor, "indexing": indexing, "server_time_ms": now_ms, "retention_secs": retention}))
}

/// The `context` op: up to `before` messages before `seq` in `channel_id`,
/// the message at `seq` (if it is still there) and up to `after` after it,
/// oldest first, as `sync` returns them and with its access rule (the
/// caller can read the channel now; expired messages are left out). Within
/// the response limit, nearest first. Reads only: no read marker moves.
/// With the host's clock and retention, as `sync` pages carry them.
///
/// The neighbours come from the conversation `seq` is in (WP6): for a
/// main-feed message (or a seq no longer there) the main feed only, never
/// a thread reply; for a thread reply its thread, its root first, so a
/// search result in a thread opens there.
pub fn exec_context(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    seq: i64,
    before: Option<usize>,
    after: Option<usize>,
    now_ms: i64,
) -> Result<Value> {
    if seq <= 0 {
        return Err(Denied::InvalidInput("seq").into());
    }
    let side = |n: Option<usize>, field: &'static str| match n {
        None => Ok(CONTEXT_DEFAULT),
        Some(n) if n <= CONTEXT_MAX => Ok(n),
        Some(_) => Err(Denied::InvalidInput(field)),
    };
    let (before, after) = (side(before, "before")?, side(after, "after")?);
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    crate::history::authorize_channel(&tx, token, channel_id)?;
    let retention: Option<u64> = tx
        .query_row(
            "SELECT retention_secs FROM history_config WHERE id = 1",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )?
        .and_then(|s| u64::try_from(s).ok());
    let expired_at = retention.map(|s| now_ms.saturating_sub((s as i64).saturating_mul(1000)));
    let ids = |sql: &str, n: usize| -> Result<Vec<i64>> {
        Ok(tx
            .prepare_cached(sql)?
            .query_map(params![channel_id, seq, n as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?)
    };
    let at: Option<(i64, Option<i64>)> = tx
        .prepare_cached("SELECT id, thread_root_seq FROM history_messages WHERE channel_id = ?1 AND seq = ?2")?
        .query_row(params![channel_id, seq], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let root = at.and_then(|(_, root)| root);
    let (older, newer) = match root {
        None => (
            ids(
                "SELECT id FROM history_messages WHERE channel_id = ?1 AND thread_root_seq IS NULL
                 AND seq < ?2 ORDER BY seq DESC LIMIT ?3",
                before,
            )?,
            ids(
                "SELECT id FROM history_messages WHERE channel_id = ?1 AND thread_root_seq IS NULL
                 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
                after,
            )?,
        ),
        Some(root) => {
            let thread = |sql: &str, n: usize| -> Result<Vec<i64>> {
                Ok(tx
                    .prepare_cached(sql)?
                    .query_map(params![channel_id, seq, n as i64, root], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?)
            };
            (
                thread(
                    "SELECT id FROM history_messages WHERE channel_id = ?1 AND thread_root_seq = ?4
                     AND seq < ?2 ORDER BY seq DESC LIMIT ?3",
                    before,
                )?,
                thread(
                    "SELECT id FROM history_messages WHERE channel_id = ?1 AND thread_root_seq = ?4
                     AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
                    after,
                )?,
            )
        }
    };
    // Nearest first, so the response limit trims the far ends (a reply's
    // root right after it: the thread opens from its root).
    let mut order: Vec<i64> = at.map(|(id, _)| id).into_iter().collect();
    if let Some(root) = root {
        let root_id: Option<i64> = tx
            .prepare_cached(
                "SELECT id FROM history_messages WHERE channel_id = ?1 AND seq = ?2 AND thread_root_seq IS NULL",
            )?
            .query_row(params![channel_id, root], |r| r.get(0))
            .optional()?;
        order.extend(root_id);
    }
    for i in 0..older.len().max(newer.len()) {
        order.extend(older.get(i));
        order.extend(newer.get(i));
    }
    let budget = crate::history::MAX_RESPONSE_JSON_BYTES.saturating_sub(256);
    let mut used = 0;
    let mut messages = Vec::with_capacity(order.len());
    for id in order {
        let Some(msg) = crate::history::load_message_by_id(&tx, id, retention)? else {
            continue;
        };
        let item = serde_json::to_value(&msg)?;
        let created = item["created_at_ms"].as_i64().unwrap_or(i64::MIN);
        if expired_at.is_some_and(|cut| created <= cut) {
            continue;
        }
        let size = serde_json::to_vec(&item)?.len() + 1;
        if used + size > budget {
            break;
        }
        used += size;
        messages.push((item["seq"].as_i64().unwrap_or(0), item));
    }
    messages.sort_by_key(|(s, _)| *s);
    tx.commit()?;
    let messages: Vec<Value> = messages.into_iter().map(|(_, m)| m).collect();
    Ok(json!({"channel_id": channel_id, "seq": seq, "messages": messages, "server_time_ms": now_ms, "retention_secs": retention}))
}

/// Incremental FTS5 index merge (`merge`, -8 pages per call) called during
/// periodic host maintenance to keep posting lists compact as messages arrive.
pub(crate) fn merge_index(db: &Connection) -> Result<()> {
    db.execute(
        "INSERT INTO history_search(history_search, rank) VALUES('merge', -8)",
        [],
    )?;
    Ok(())
}

/// An excerpt within [`EXCERPT_MAX_BYTES`]: each part to at most
/// [`EXCERPT_PART_BYTES`] (the run before the first match keeps its end,
/// next to the match; the others, and an excerpt without a match, their
/// start), cut on character
/// boundaries with `…`, and parts past the budget left out. Parts keep
/// alternating plain and matched, so the marks stay paired.
pub fn clip_excerpt(parts: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let mut used = 0;
    let marked = parts.len() > 1;
    for (i, part) in parts.into_iter().enumerate() {
        let room = EXCERPT_PART_BYTES.min(EXCERPT_MAX_BYTES.saturating_sub(used));
        if room < 8 && i > 0 {
            if i % 2 == 1 {
                // A match must not be left without its text: drop it, and
                // end on the plain run before it.
                break;
            }
            out.push("…".to_owned());
            break;
        }
        let clipped = if part.len() <= room {
            part
        } else if i == 0 && marked {
            let mut at = part.len() - (room - '…'.len_utf8());
            while !part.is_char_boundary(at) {
                at += 1;
            }
            format!("…{}", &part[at..])
        } else {
            let mut at = room - '…'.len_utf8();
            while !part.is_char_boundary(at) {
                at -= 1;
            }
            format!("{}…", &part[..at])
        };
        used += clipped.len();
        out.push(clipped);
    }
    out
}
