use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use super::messages::{is_live_ordinary_root, is_live_ordinary_root_at};
use super::sync::{commit_cleanup_and_deny, finalize_purge_events, purge_expired_and_stale};
use super::{
    CommittedEvents, Denied, MAX_LISTED_THREADS, MAX_RESPONSE_JSON_BYTES, Mute, NotifyLevel,
    WriteEvent, authorize_channel, authorize_readable_channel, current_change_seq, deny,
    expiry_cutoff_ms, load_config, parse_safe_int,
};

// ------------------------------------------------------------ read state
//
// UX work package 4: a read marker per member and channel (the last seq
// read, never moved back), unread and mention counts derived from it, and a
// notification level and mute. The host is the one source of truth; every
// reply and event carries whole read states, ordered by three per-channel
// counters that only grow (`version`, `latest_seq`, `change_seq`), so a
// client keeps the newest it has seen of each channel.

/// Unread and mention counts stop here (clients show "99+").
pub const READ_COUNT_CAP: i64 = 100;
/// The most channels one `read_state` request may name.
const MAX_READ_STATE_CHANNELS: usize = 512;
/// The longest timed mute: 30 days.
const MAX_MUTE_MINUTES: u32 = 30 * 24 * 60;
/// `muted_until_ms` of a mute until it is turned back on.
const MUTE_FOREVER_MS: i64 = i64::MAX;
/// At most this many members are recorded as mentioned by one message.
const MAX_MENTION_ROWS: usize = 100;

/// Records who `body` mentions (src/mentions.rs: the client parser's rules,
/// outside code), replacing what an earlier version of the message did.
/// Records who `body` mentions (src/mentions.rs: the client parser's rules,
/// outside code), replacing what an earlier version of the message did.
/// The author never counts, nor does a member who cannot read the channel.
/// `is_edit`: the message had a version before (a new send has no rows to
/// replace).
#[allow(clippy::too_many_arguments)]
pub(super) fn index_mentions(
    tx: &Transaction<'_>,
    channel_id: i64,
    message_id: i64,
    seq: i64,
    author: i64,
    body: &str,
    thread_root_seq: Option<i64>,
    is_edit: bool,
) -> Result<()> {
    // A message the transaction has just inserted has no rows to replace.
    if is_edit {
        tx.prepare_cached("DELETE FROM history_mentions WHERE message_id = ?1")?
            .execute([message_id])?;
    }
    if !body.contains('@') {
        return Ok(());
    }
    let members = crate::accounts::member_names(tx)?;
    let names: Vec<&str> = members.iter().map(|(_, name)| name.as_str()).collect();
    let found: Vec<String> = crate::mentions::mentioned(body, &names)
        .iter()
        .map(|name| name.to_lowercase())
        .collect();
    if found.is_empty() {
        return Ok(());
    }
    // A member is mentioned when their name, lower-cased, is one found. An
    // ASCII name lower-cases to the same length: compare without allocating.
    let is_found = |name: &str| {
        if name.is_ascii() {
            found.iter().any(|f| f.eq_ignore_ascii_case(name))
        } else {
            let lower = name.to_lowercase();
            found.contains(&lower)
        }
    };
    let mut rows = 0;
    for (member, name) in &members {
        if rows >= MAX_MENTION_ROWS {
            break;
        }
        if *member == author
            || !is_found(name)
            || crate::accounts::require_chat_channel(tx, *member, channel_id).is_err()
        {
            continue;
        }
        // An edited reply the member has already read stays read.
        if let Some(root) = thread_root_seq
            && thread_read_row(tx, *member, channel_id, root)?.is_some_and(|read| read >= seq)
        {
            continue;
        }
        rows += tx
            .prepare_cached(
                "INSERT OR IGNORE INTO history_mentions
                     (member_id, channel_id, seq, message_id, thread_root_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![member, channel_id, seq, message_id, thread_root_seq])?;
    }
    Ok(())
}

fn seq_baseline(db: &Connection, member: i64, channel: i64, since_ms: i64) -> Result<i64> {
    let since = since_ms.max(crate::accounts::member_joined_ms(db, member)?);
    // One step down idx_history_messages_channel_created (seq grows with id).
    Ok(db
        .prepare_cached(
            "SELECT seq FROM history_messages
             WHERE channel_id = ?1 AND created_at_ms <= ?2
             ORDER BY created_at_ms DESC, id DESC LIMIT 1",
        )?
        .query_row(params![channel, since], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

fn config_baseline(db: &Connection, member: i64, channel: i64, sql: &str) -> Result<i64> {
    let since: i64 = db.prepare_cached(sql)?.query_row([], |r| r.get(0))?;
    seq_baseline(db, member, channel, since)
}

/// Where `member` has read `channel` up to without a marker of their own:
/// everything posted before they joined, or before this host kept read
/// markers, counts as read.
fn read_baseline(db: &Connection, member: i64, channel: i64) -> Result<i64> {
    config_baseline(db, member, channel, "SELECT read_since_ms FROM history_config WHERE id = 1")
}

/// Thread baseline for a member without a `history_thread_read` row: the newest
/// message posted at or before max(member joined, threads_since_ms).
fn thread_read_baseline(db: &Connection, member: i64, channel: i64) -> Result<i64> {
    config_baseline(db, member, channel, "SELECT threads_since_ms FROM history_config WHERE id = 1")
}

fn thread_read_row(
    db: &Connection,
    member: i64,
    channel: i64,
    root_seq: i64,
) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached(
            "SELECT last_read_seq FROM history_thread_read
             WHERE member_id = ?1 AND channel_id = ?2 AND root_seq = ?3",
        )?
        .query_row(params![member, channel, root_seq], |r| r.get(0))
        .optional()?)
}

fn thread_state_for_root(
    db: &Connection,
    member: i64,
    channel: i64,
    root_seq: i64,
) -> Result<Value> {
    let latest_seq = thread_latest(db, channel, root_seq)?;
    let last_read_seq = match thread_read_row(db, member, channel, root_seq)? {
        Some(marker) => marker,
        None => thread_read_baseline(db, member, channel)?,
    };
    let (unread, mentions) = if latest_seq <= last_read_seq {
        (0, 0)
    } else {
        (
            thread_unread_from_others(db, member, channel, root_seq, last_read_seq)?,
            thread_mentions_after(db, member, channel, root_seq, last_read_seq)?,
        )
    };
    Ok(json!({
        "channel_id": channel,
        "root_seq": root_seq,
        "last_read_seq": last_read_seq,
        "latest_seq": latest_seq,
        "unread": unread,
        "mentions": mentions,
    }))
}

/// A thread's newest reply (0: none), from `history_threads`.
pub(super) fn thread_latest(db: &Connection, channel: i64, root_seq: i64) -> Result<i64> {
    Ok(db
        .prepare_cached(
            "SELECT latest_seq FROM history_threads WHERE channel_id = ?1 AND root_seq = ?2",
        )?
        .query_row(params![channel, root_seq], |r| r.get::<_, Option<i64>>(0))
        .optional()?
        .flatten()
        .unwrap_or(0))
}

/// Distinct repliers of a thread in id order, one index step each over
/// `idx_history_messages_thread_author`, never the replies themselves.
fn thread_next_author(db: &Connection, channel: i64, root_seq: i64, after: i64) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached(
            "SELECT author_id FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq = ?2 AND author_id > ?3
             ORDER BY author_id LIMIT 1",
        )?
        .query_row(params![channel, root_seq, after], |r| r.get(0))
        .optional()?)
}

/// The thread's newest reply not by `member` (a removed author's counts as
/// another's), per author: a long run of the member's own replies is never
/// walked.
pub(super) fn thread_other_latest(db: &Connection, channel: i64, root_seq: i64, member: i64) -> Result<i64> {
    let mut newest = db.prepare_cached(
        "SELECT max(seq) FROM history_messages
         WHERE channel_id = ?1 AND thread_root_seq = ?2 AND author_id IS ?3",
    )?;
    let mut best = newest
        .query_row(params![channel, root_seq, None::<i64>], |r| r.get::<_, Option<i64>>(0))?
        .unwrap_or(0);
    let mut after = i64::MIN;
    while let Some(author) = thread_next_author(db, channel, root_seq, after)? {
        after = author;
        if author != member {
            best = best.max(
                newest
                    .query_row(params![channel, root_seq, author], |r| r.get::<_, Option<i64>>(0))?
                    .unwrap_or(0),
            );
        }
    }
    Ok(best)
}

/// Replies by others after `last_read`, exact up to [`READ_COUNT_CAP`],
/// counted per author like `from_others`.
fn thread_unread_from_others(
    db: &Connection,
    member: i64,
    channel: i64,
    root_seq: i64,
    last_read: i64,
) -> Result<i64> {
    let mut by_author = db.prepare_cached(
        "SELECT COUNT(*) FROM (SELECT 1 FROM history_messages
         WHERE channel_id = ?1 AND thread_root_seq = ?2 AND author_id IS ?3 AND seq > ?4 LIMIT ?5)",
    )?;
    let mut unread: i64 = by_author.query_row(
        params![channel, root_seq, None::<i64>, last_read, READ_COUNT_CAP],
        |r| r.get(0),
    )?;
    let mut after = i64::MIN;
    while unread < READ_COUNT_CAP {
        let Some(author) = thread_next_author(db, channel, root_seq, after)? else {
            break;
        };
        after = author;
        if author != member {
            unread += by_author.query_row(
                params![channel, root_seq, author, last_read, READ_COUNT_CAP - unread],
                |r| r.get::<_, i64>(0),
            )?;
        }
    }
    Ok(unread)
}

/// Mentions of `member` in a thread after `last_read`. Rows a marker covers
/// are dropped when it moves (`mark_thread_read`), so this counts unread
/// mentions only.
fn thread_mentions_after(
    db: &Connection,
    member: i64,
    channel: i64,
    root_seq: i64,
    last_read: i64,
) -> Result<i64> {
    Ok(db
        .prepare_cached(
            "SELECT COUNT(*) FROM history_mentions
             WHERE member_id = ?1 AND channel_id = ?2 AND thread_root_seq = ?3 AND seq > ?4",
        )?
        .query_row(params![member, channel, root_seq, last_read], |r| r.get(0))?)
}

/// The member's marker row for a thread, made at the baseline (what reading
/// it says without one) if missing. Used for repliers and for threads the
/// scan floor passes, so the row changes no read state by existing.
pub(super) fn ensure_thread_marker(tx: &Connection, member: i64, channel: i64, root_seq: i64) -> Result<()> {
    if thread_read_row(tx, member, channel, root_seq)?.is_some() {
        return Ok(());
    }
    let baseline = thread_read_baseline(tx, member, channel)?;
    tx.prepare_cached(
        "INSERT INTO history_thread_read
             (member_id, channel_id, root_seq, last_read_seq, root_latest_seq, other_latest_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        member,
        channel,
        root_seq,
        baseline,
        thread_latest(tx, channel, root_seq)?,
        thread_other_latest(tx, channel, root_seq, member)?,
    ])?;
    Ok(())
}

/// Through which seq every active thread has a marker row for the member.
fn thread_scan_floor(db: &Connection, member: i64, channel: i64) -> Result<i64> {
    Ok(db
        .prepare_cached(
            "SELECT through_seq FROM history_thread_scan WHERE member_id = ?1 AND channel_id = ?2",
        )?
        .query_row(params![member, channel], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

/// Gives every thread active since the floor a marker row, then moves the
/// floor to the channel's newest reply. Each thread is written once per
/// member, so the work is that of the activity since the last read.
fn advance_thread_scan(tx: &Transaction<'_>, member: i64, channel: i64) -> Result<()> {
    let lower = thread_scan_floor(tx, member, channel)?.max(thread_read_baseline(tx, member, channel)?);
    let (roots, newest): (Vec<i64>, i64) = {
        let mut stmt = tx.prepare_cached(
            "SELECT t.root_seq FROM history_threads AS t
             WHERE t.channel_id = ?1 AND t.latest_seq > ?2
               AND NOT EXISTS (SELECT 1 FROM history_thread_read AS r
                   WHERE r.member_id = ?3 AND r.channel_id = ?1 AND r.root_seq = t.root_seq)",
        )?;
        let roots = stmt
            .query_map(params![channel, lower, member], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let newest: Option<i64> = tx
            .prepare_cached("SELECT MAX(latest_seq) FROM history_threads WHERE channel_id = ?1")?
            .query_row([channel], |r| r.get(0))?;
        (roots, newest.unwrap_or(0))
    };
    for root in roots {
        ensure_thread_marker(tx, member, channel, root)?;
    }
    tx.prepare_cached(
        "INSERT INTO history_thread_scan (member_id, channel_id, through_seq) VALUES (?1, ?2, ?3)
         ON CONFLICT (member_id, channel_id) DO UPDATE SET
             through_seq = MAX(through_seq, excluded.through_seq)",
    )?
    .execute(params![member, channel, newest])?;
    Ok(())
}

/// The member's marker row.
struct ReadRow {
    last_read: i64,
    level: Option<String>,
    muted_until: Option<i64>,
    version: i64,
}

fn read_row(db: &Connection, member: i64, channel: i64) -> Result<Option<ReadRow>> {
    Ok(db
        .prepare_cached(
            "SELECT last_read_seq, level, muted_until_ms, version FROM history_read_state
             WHERE member_id = ?1 AND channel_id = ?2",
        )?
        .query_row(params![member, channel], |r| {
            Ok(ReadRow {
                last_read: r.get(0)?,
                level: r.get(1)?,
                muted_until: r.get(2)?,
                version: r.get(3)?,
            })
        })
        .optional()?)
}

/// `(latest seq, change cursor)` of a channel; zeros for one without history.
///
/// Cache invalidation contract: [`ChannelReadSnapshot`] is shared across
/// concurrent `events.wait` deliveries and validated solely by this tuple.
/// Every write that changes `history_messages` (insert, edit, delete, expiry,
/// or `kind`/`author_id` change) or `history_threads` for `channel` must bump
/// `next_seq` or `next_change_seq` in `history_channel_state`, and
/// `history_config.read_since_ms` must remain constant after startup migration.
pub(crate) fn read_cursors(db: &Connection, channel: i64) -> Result<(i64, i64)> {
    Ok(db
        .prepare_cached(
            "SELECT next_seq - 1, next_change_seq FROM history_channel_state
             WHERE channel_id = ?1",
        )?
        .query_row([channel], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((0, 0)))
}

/// The SQL condition for rows that count towards unread and `last_other_seq`:
/// every kind but the event rows clients hide by default (`join`, work package
/// 11; the `voice_join` / `voice_leave` rows an older host wrote, rc.8; `live`
/// / `stream_end` stream-activity rows, rc.11).
macro_rules! counted_kind {
    () => {
        "IFNULL(kind, '') NOT IN ('join', 'voice_join', 'voice_leave', 'live', 'stream_end')"
    };
}

/// Number of newest main-feed counted `(seq, author_id)` rows cached in
/// [`ChannelReadSnapshot`] so `events.wait` fan-out computes `unread`,
/// `last_other_seq`, and `last_other_is_voice_invite` in memory with zero
/// per-waiter message scans.
const RECENT_MAIN_CACHE: usize = 128;

/// Per-channel state shared across concurrent `read_state` / `events.wait`
/// deliveries at the same `(latest_seq, change_seq)` cursor.
#[derive(Clone, Debug)]
pub struct ChannelReadSnapshot {
    pub latest_seq: i64,
    pub change_seq: i64,
    pub latest_main_seq: i64,
    /// Up to [`RECENT_MAIN_CACHE`] newest main-feed counted `(seq, author_id)`
    /// rows, ordered by `seq DESC`.
    pub recent_main: Vec<(i64, Option<i64>)>,
    /// Parallel to [`Self::recent_main`]: whether each cached row has
    /// `kind = 'voice_invite'`.
    recent_main_voice_invite: Vec<bool>,
    /// Lazily populated newest main-feed counted seq whose
    /// `author_id IS NOT recent_main[0].1` (`Some(0)` if none exists).
    /// Already resolved during [`Self::load`] whenever any of the newest
    /// [`RECENT_MAIN_CACHE`] rows has a different author.
    pub prev_other_seq: Option<i64>,
    /// Parallel to [`Self::prev_other_seq`]: whether that row has
    /// `kind = 'voice_invite'` (`Some(false)` when `prev_other_seq == Some(0)`).
    prev_other_is_voice_invite: Option<bool>,
    /// Whether `history_threads` currently has any rows for this channel.
    pub has_threads: bool,
    /// `history_config.read_since_ms`.
    pub read_since_ms: i64,
}

impl ChannelReadSnapshot {
    pub fn load(db: &Connection, channel: i64) -> Result<Self> {
        let (latest_seq, change_seq) = read_cursors(db, channel)?;
        let read_since_ms: i64 = db
            .prepare_cached("SELECT read_since_ms FROM history_config WHERE id = 1")?
            .query_row([], |r| r.get(0))?;
        if latest_seq == 0 {
            return Ok(Self {
                latest_seq: 0,
                change_seq,
                latest_main_seq: 0,
                recent_main: Vec::new(),
                recent_main_voice_invite: Vec::new(),
                prev_other_seq: Some(0),
                prev_other_is_voice_invite: Some(false),
                has_threads: false,
                read_since_ms,
            });
        }
        let latest_main_seq: i64 = db
            .prepare_cached(
                "SELECT COALESCE(MAX(seq), 0) FROM history_messages
                 WHERE channel_id = ?1 AND thread_root_seq IS NULL",
            )?
            .query_row([channel], |r| r.get(0))?;
        let mut recent_stmt = db.prepare_cached(
            concat!(
                "SELECT seq, author_id, COALESCE(kind = 'voice_invite', 0) FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq IS NULL AND ",
                counted_kind!(),
                " ORDER BY seq DESC LIMIT ?2"
            ),
        )?;
        let mut recent_main: Vec<(i64, Option<i64>)> = Vec::new();
        let mut recent_main_voice_invite: Vec<bool> = Vec::new();
        let recent_rows = recent_stmt.query_map(params![channel, RECENT_MAIN_CACHE as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, bool>(2)?))
        })?;
        for row in recent_rows {
            let (seq, author_id, is_voice_invite) = row?;
            recent_main.push((seq, author_id));
            recent_main_voice_invite.push(is_voice_invite);
        }
        let (prev_other_seq, prev_other_is_voice_invite) = match recent_main.first().copied() {
            None | Some((_, None)) => (Some(0), Some(false)),
            Some((_, Some(top_author))) => {
                if let Some((idx, &(seq, _))) = recent_main
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find(|&(_, &(_, a))| a != Some(top_author))
                {
                    (Some(seq), Some(recent_main_voice_invite[idx]))
                } else if recent_main.len() < RECENT_MAIN_CACHE {
                    (Some(0), Some(false))
                } else {
                    (None, None)
                }
            }
        };
        let has_threads: bool = db
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM history_threads WHERE channel_id = ?1)")?
            .query_row([channel], |r| r.get(0))?;
        Ok(Self {
            latest_seq,
            change_seq,
            latest_main_seq,
            recent_main,
            recent_main_voice_invite,
            prev_other_seq,
            prev_other_is_voice_invite,
            has_threads,
            read_since_ms,
        })
    }

    /// Returns whether all DB-derived fields match a freshly loaded snapshot at
    /// the same `(latest_seq, change_seq)` cursor (used in debug assertions to
    /// catch any mutation that forgot to advance `history_channel_state`).
    #[cfg(debug_assertions)]
    #[allow(dead_code)]
    pub(crate) fn matches_fresh(&self, fresh: &Self) -> bool {
        self.latest_seq == fresh.latest_seq
            && self.change_seq == fresh.change_seq
            && self.latest_main_seq == fresh.latest_main_seq
            && self.recent_main == fresh.recent_main
            && self.recent_main_voice_invite == fresh.recent_main_voice_invite
            && self.has_threads == fresh.has_threads
            && self.read_since_ms == fresh.read_since_ms
    }
}

#[derive(Serialize)]
struct ThreadReadSummary {
    root_seq: i64,
    last_read_seq: i64,
    latest_seq: i64,
    unread: i64,
    mentions: i64,
}

struct ThreadReadTotals {
    threads: Vec<ThreadReadSummary>,
    threads_more: bool,
    thread_unread_total: i64,
    thread_mentions_total: i64,
    last_thread_mention_seq: i64,
}

/// The member's unread threads, newest activity first, and their totals.
/// Walks unread threads only: marked ones through
/// `idx_history_thread_read_unread`, unmarked ones newer than the scan
/// floor, merged by newest reply; it stops once the list has more than it
/// shows and the unread total reached its cap. Read archives and the
/// member's own replies are never walked.
fn thread_read_totals(db: &Connection, member: i64, channel: i64) -> Result<ThreadReadTotals> {
    let baseline = thread_read_baseline(db, member, channel)?;
    let lower = thread_scan_floor(db, member, channel)?.max(baseline);
    let mut marked_stmt = db.prepare_cached(
        "SELECT root_seq, root_latest_seq, last_read_seq FROM history_thread_read
         WHERE member_id = ?1 AND channel_id = ?2 AND other_latest_seq > last_read_seq
         ORDER BY root_latest_seq DESC, root_seq DESC",
    )?;
    let mut unmarked_stmt = db.prepare_cached(
        "SELECT t.root_seq, t.latest_seq FROM history_threads AS t
         WHERE t.channel_id = ?1 AND t.latest_seq > ?2
           AND NOT EXISTS (SELECT 1 FROM history_thread_read AS r
               WHERE r.member_id = ?3 AND r.channel_id = ?1 AND r.root_seq = t.root_seq)
         ORDER BY t.latest_seq DESC, t.root_seq DESC",
    )?;
    let mut marked = marked_stmt.query(params![member, channel])?;
    let mut unmarked = unmarked_stmt.query(params![channel, lower, member])?;
    // (root, latest, marker)
    let next_marked = |rows: &mut rusqlite::Rows<'_>| -> Result<Option<(i64, i64, i64)>> {
        Ok(match rows.next()? {
            Some(r) => Some((r.get(0)?, r.get(1)?, r.get(2)?)),
            None => None,
        })
    };
    let next_unmarked = |rows: &mut rusqlite::Rows<'_>| -> Result<Option<(i64, i64, i64)>> {
        Ok(match rows.next()? {
            Some(r) => Some((r.get(0)?, r.get(1)?, baseline)),
            None => None,
        })
    };
    let mut a = next_marked(&mut marked)?;
    let mut b = next_unmarked(&mut unmarked)?;
    let mut threads: Vec<ThreadReadSummary> = Vec::new();
    let mut thread_unread_total: i64 = 0;
    loop {
        let take_a = match (a, b) {
            (None, None) => break,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some((ra, la, _)), Some((rb, lb, _))) => (la, ra) >= (lb, rb),
        };
        let (root_seq, latest_seq, marker) = if take_a {
            let item = a.expect("a marked thread");
            a = next_marked(&mut marked)?;
            item
        } else {
            let item = b.expect("an unmarked thread");
            b = next_unmarked(&mut unmarked)?;
            item
        };
        let unread = thread_unread_from_others(db, member, channel, root_seq, marker)?;
        let mentions = thread_mentions_after(db, member, channel, root_seq, marker)?;
        if unread == 0 && mentions == 0 {
            continue;
        }
        thread_unread_total = (thread_unread_total + unread).min(READ_COUNT_CAP);
        threads.push(ThreadReadSummary {
            root_seq,
            last_read_seq: marker,
            latest_seq,
            unread,
            mentions,
        });
        if threads.len() > MAX_LISTED_THREADS && thread_unread_total >= READ_COUNT_CAP {
            break;
        }
    }
    let threads_more = threads.len() > MAX_LISTED_THREADS;
    threads.truncate(MAX_LISTED_THREADS);

    // Unread mentions across every thread: the rows left after markers
    // moved, each checked against its thread's marker (the baseline
    // without one).
    let (thread_mentions_total, last_thread_mention_seq): (i64, Option<i64>) = db
        .prepare_cached(
            "SELECT COUNT(*), MAX(m.seq) FROM history_mentions AS m
             WHERE m.member_id = ?1 AND m.channel_id = ?2 AND m.thread_root_seq IS NOT NULL
               AND m.seq > COALESCE((SELECT r.last_read_seq FROM history_thread_read AS r
                   WHERE r.member_id = ?1 AND r.channel_id = ?2 AND r.root_seq = m.thread_root_seq), ?3)",
        )?
        .query_row(params![member, channel, baseline], |r| Ok((r.get(0)?, r.get(1)?)))?;

    Ok(ThreadReadTotals {
        threads,
        threads_more,
        thread_unread_total,
        thread_mentions_total,
        last_thread_mention_seq: last_thread_mention_seq.unwrap_or(0),
    })
}

/// One channel's read state for `member` (who must be able to read it).
pub fn read_state(db: &Connection, member: i64, channel: i64, now_ms: i64) -> Result<Value> {
    let mut snapshot = ChannelReadSnapshot::load(db, channel)?;
    read_state_with_snapshot(db, member, channel, now_ms, &mut snapshot)
}

/// Like [`read_state`], reusing a preloaded [`ChannelReadSnapshot`] validated
/// against the channel's current `(latest_seq, change_seq)` cursor.
pub fn read_state_with_snapshot(
    db: &Connection,
    member: i64,
    channel: i64,
    now_ms: i64,
    snapshot: &mut ChannelReadSnapshot,
) -> Result<Value> {
    let row = read_row(db, member, channel)?;
    let (last_read, version) = match &row {
        Some(row) => (row.last_read, row.version),
        None => (
            if snapshot.latest_seq == 0 {
                0
            } else {
                seq_baseline(db, member, channel, snapshot.read_since_ms)?
            },
            db.prepare_cached("SELECT reset FROM history_read_clock WHERE member_id = ?1")?
                .query_row([member], |r| r.get(0))
                .optional()?
                .unwrap_or(0),
        ),
    };
    // Both counts stop at READ_COUNT_CAP and cover main-feed rows only (replies excluded).
    let (unread, last_other, last_other_is_voice_invite) =
        from_others_with_snapshot(db, member, channel, last_read, snapshot)?;
    let last_mention: i64 = db
        .prepare_cached(
            "SELECT max(seq) FROM history_mentions
             WHERE member_id = ?1 AND channel_id = ?2 AND thread_root_seq IS NULL",
        )?
        .query_row(params![member, channel], |r| r.get::<_, Option<i64>>(0))?
        .unwrap_or(0);
    let mentions: i64 = if last_mention <= last_read {
        0
    } else {
        db.prepare_cached(
            "SELECT COUNT(*) FROM (SELECT 1 FROM history_mentions
             WHERE member_id = ?1 AND channel_id = ?2 AND thread_root_seq IS NULL
               AND seq > ?3 LIMIT ?4)",
        )?
        .query_row(params![member, channel, last_read, READ_COUNT_CAP], |r| {
            r.get(0)
        })?
    };
    let thread_totals = if snapshot.has_threads {
        thread_read_totals(db, member, channel)?
    } else {
        ThreadReadTotals {
            threads: Vec::new(),
            threads_more: false,
            thread_unread_total: 0,
            thread_mentions_total: 0,
            last_thread_mention_seq: 0,
        }
    };
    let (level, muted_until) = row.map(|r| (r.level, r.muted_until)).unwrap_or_default();
    let muted = muted_until.is_some_and(|until| until > now_ms);
    let left = muted_until
        .filter(|&until| muted && until != MUTE_FOREVER_MS)
        .map(|until| until - now_ms);
    let mut out = json!({
        "channel_id": channel,
        "last_read_seq": last_read,
        "latest_seq": snapshot.latest_seq,
        "latest_main_seq": snapshot.latest_main_seq,
        "unread": unread,
        "mentions": mentions,
        "threads": thread_totals.threads,
        "threads_more": thread_totals.threads_more,
        "thread_unread_total": thread_totals.thread_unread_total,
        "thread_mentions_total": thread_totals.thread_mentions_total,
        "last_thread_mention_seq": thread_totals.last_thread_mention_seq,
        "level": level,
        "muted": muted,
        "mute_left_ms": left,
        "version": version,
        "change_seq": snapshot.change_seq,
        "last_other_seq": last_other,
        "last_mention_seq": last_mention,
        "sampled_ms": now_ms,
        "muted_until_ms": muted_until.filter(|&until| muted && until != MUTE_FOREVER_MS),
    });
    if last_other > 0 && last_other_is_voice_invite {
        out["last_other_is_voice_invite"] = json!(true);
    }
    Ok(out)
}

/// Next distinct non-null main-feed `author_id > after` in `channel`, using
/// `idx_history_messages_main_author_seq` so long runs of one author are
/// skipped in a single B-tree jump.
fn main_next_author(db: &Connection, channel: i64, after: i64) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached(
            "SELECT author_id FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq IS NULL AND author_id > ?2
             ORDER BY author_id ASC LIMIT 1",
        )?
        .query_row(params![channel, after], |r| r.get(0))
        .optional()?)
}

/// Slow-path `(last_other_seq, last_other_is_voice_invite)` when all
/// `RECENT_MAIN_CACHE` newest messages share `exclude_author`: walks distinct
/// authors on `idx_history_messages_main_author_seq` so a huge own-message tail
/// is never scanned.
fn main_prev_other_by_author(
    db: &Connection,
    channel: i64,
    exclude_author: i64,
) -> Result<(i64, bool)> {
    let mut best: (i64, bool) = db
        .prepare_cached(
            concat!(
                "SELECT seq, COALESCE(kind = 'voice_invite', 0) FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq IS NULL
               AND author_id IS NULL AND ",
                counted_kind!(),
                " ORDER BY seq DESC LIMIT 1"
            ),
        )?
        .query_row([channel], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((0, false));
    let mut newest_for = db.prepare_cached(
        concat!(
            "SELECT seq, COALESCE(kind = 'voice_invite', 0) FROM history_messages
         WHERE channel_id = ?1 AND thread_root_seq IS NULL
           AND author_id = ?2 AND ",
            counted_kind!(),
            " ORDER BY seq DESC LIMIT 1"
        ),
    )?;
    let mut after = i64::MIN;
    while let Some(author) = main_next_author(db, channel, after)? {
        after = author;
        if author != exclude_author
            && let Some((seq, is_voice_invite)) = newest_for
                .query_row(params![channel, author], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?))
                })
                .optional()?
            && seq > best.0
        {
            best = (seq, is_voice_invite);
        }
    }
    Ok(best)
}

/// Slow-path unread count for messages strictly in `(last_read, before_seq)`
/// when `recent_main` did not reach `last_read` or `READ_COUNT_CAP`: walks
/// distinct authors on `idx_history_messages_main_author_seq` so long runs of
/// `member`'s own messages are skipped completely.
fn count_others_by_author_before(
    db: &Connection,
    channel: i64,
    member: i64,
    last_read: i64,
    before_seq: i64,
    remaining: i64,
) -> Result<i64> {
    if remaining <= 0 || last_read + 1 >= before_seq {
        return Ok(0);
    }
    let mut count: i64 = db
        .prepare_cached(
            concat!(
                "SELECT COUNT(*) FROM (SELECT 1 FROM history_messages
             WHERE channel_id = ?1 AND thread_root_seq IS NULL
               AND author_id IS NULL AND seq > ?2 AND seq < ?3
               AND ",
                counted_kind!(),
                " LIMIT ?4)"
            ),
        )?
        .query_row(params![channel, last_read, before_seq, remaining], |r| {
            r.get(0)
        })?;
    let mut by_author = db.prepare_cached(
        concat!(
            "SELECT COUNT(*) FROM (SELECT 1 FROM history_messages
         WHERE channel_id = ?1 AND thread_root_seq IS NULL
           AND author_id = ?2 AND seq > ?3 AND seq < ?4
           AND ",
            counted_kind!(),
            " LIMIT ?5)"
        ),
    )?;
    let mut after = i64::MIN;
    while count < remaining {
        let Some(author) = main_next_author(db, channel, after)? else {
            break;
        };
        after = author;
        if author != member {
            count += by_author.query_row(
                params![channel, author, last_read, before_seq, remaining - count],
                |r| r.get::<_, i64>(0),
            )?;
        }
    }
    Ok(count)
}

/// Main-feed messages from others after `last_read`, exact up to [`READ_COUNT_CAP`],
/// the newest main-feed message from others (0: none), and whether that newest
/// row is a `'voice_invite'` system row. Hidden event rows (`counted_kind!`:
/// arrivals, old voice joins and leaves, stream-activity `live`/`stream_end`)
/// are excluded so they never raise unread counts or notifications.
///
/// Resolves `last_other`, `last_other_is_voice_invite`, and `unread` directly
/// in memory from the shared [`ChannelReadSnapshot::recent_main`] window with
/// zero SQLite queries in the common case, and falls back to
/// `idx_history_messages_main_author_seq` author stepping only when a long run
/// of the member's own messages spans beyond the cached window.
fn from_others_with_snapshot(
    db: &Connection,
    member: i64,
    channel: i64,
    last_read: i64,
    snapshot: &mut ChannelReadSnapshot,
) -> Result<(i64, i64, bool)> {
    let (last_other, last_other_is_voice_invite) = match snapshot.recent_main.first().copied() {
        None => (0, false),
        Some((seq, author)) if author != Some(member) => (
            seq,
            snapshot
                .recent_main_voice_invite
                .first()
                .copied()
                .unwrap_or(false),
        ),
        Some((_, Some(author))) => match (
            snapshot.prev_other_seq,
            snapshot.prev_other_is_voice_invite,
        ) {
            (Some(0), _) => (0, false),
            (Some(prev), Some(is_vi)) => (prev, is_vi),
            _ => {
                let (prev, is_vi) = main_prev_other_by_author(db, channel, author)?;
                snapshot.prev_other_seq = Some(prev);
                snapshot.prev_other_is_voice_invite = Some(is_vi);
                (prev, is_vi)
            }
        },
        Some((seq, None)) => (
            seq,
            snapshot
                .recent_main_voice_invite
                .first()
                .copied()
                .unwrap_or(false),
        ),
    };
    if last_other <= last_read {
        return Ok((0, last_other, last_other_is_voice_invite));
    }
    let mut unread = 0i64;
    let mut oldest_seen = None;
    for &(seq, author) in &snapshot.recent_main {
        if seq <= last_read {
            return Ok((unread, last_other, last_other_is_voice_invite));
        }
        oldest_seen = Some(seq);
        if author != Some(member) {
            unread += 1;
            if unread >= READ_COUNT_CAP {
                return Ok((READ_COUNT_CAP, last_other, last_other_is_voice_invite));
            }
        }
    }
    if snapshot.recent_main.len() < RECENT_MAIN_CACHE {
        return Ok((unread, last_other, last_other_is_voice_invite));
    }
    let before_seq = oldest_seen.unwrap_or(last_other + 1);
    unread += count_others_by_author_before(
        db,
        channel,
        member,
        last_read,
        before_seq,
        READ_COUNT_CAP - unread,
    )?;
    Ok((unread.min(READ_COUNT_CAP), last_other, last_other_is_voice_invite))
}

/// The member's next read clock value, for a row being written.
fn tick_read_clock(tx: &Transaction<'_>, member_id: i64) -> Result<i64> {
    Ok(tx.query_row(
        "INSERT INTO history_read_clock (member_id, clock) VALUES (?1, 1)
         ON CONFLICT (member_id) DO UPDATE SET clock = clock + 1
         RETURNING clock",
        [member_id],
        |r| r.get(0),
    )?)
}

pub(super) fn exec_mark_read(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    seq: i64,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    if seq < 0 {
        return deny(Denied::InvalidInput("seq"));
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    let (latest, _) = read_cursors(&tx, channel_id)?;
    let target = seq.min(latest);
    let current = match read_row(&tx, member_id, channel_id)? {
        Some(row) => row.last_read,
        None => read_baseline(&tx, member_id, channel_id)?,
    };
    let moved = target > current;
    if moved {
        let version = tick_read_clock(&tx, member_id)?;
        tx.execute(
            "INSERT INTO history_read_state
                 (member_id, channel_id, last_read_seq, updated_at_ms, version)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (member_id, channel_id) DO UPDATE SET
                 last_read_seq = MAX(last_read_seq, excluded.last_read_seq),
                 updated_at_ms = excluded.updated_at_ms,
                 version = excluded.version",
            params![member_id, channel_id, target, now_ms, version],
        )?;
    }
    let read = read_state(&tx, member_id, channel_id, now_ms)?;
    if moved {
        commit_read_event(tx, member_id, channel_id, on_commit)?;
    } else {
        tx.commit()?;
    }
    Ok(json!({"member_id": member_id, "moved": moved, "read": read}))
}

fn commit_read_event(
    tx: Transaction<'_>,
    member_id: i64,
    channel_id: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<()> {
    let change_seq = current_change_seq(&tx, channel_id)?;
    on_commit(
        tx,
        CommittedEvents {
            expired: Vec::new(),
            write: Some(WriteEvent::Read {
                member_id,
                channel_id,
                change_seq,
            }),
        },
    )
}

pub(super) fn exec_read_state(
    db: &mut Connection,
    token: &str,
    channel_ids: Option<Vec<i64>>,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let member_id = crate::accounts::authenticate(&tx, token)?;
    let channels = match channel_ids {
        Some(mut ids) => {
            if ids.len() > MAX_READ_STATE_CHANNELS {
                return deny(Denied::InvalidInput("channel_ids"));
            }
            ids.sort_unstable();
            ids.dedup();
            let readable = crate::accounts::readable_chat_channels(&tx, member_id, &ids)?;
            ids.retain(|id| readable.contains(id));
            ids
        }
        None => crate::accounts::readable_chat_channel_ids(&tx, member_id)?,
    };
    let mut read = channels
        .iter()
        .map(|&channel| read_state(&tx, member_id, channel, now_ms))
        .collect::<Result<Vec<_>>>()?;
    tx.commit()?;
    fit_read_states(&mut read, MAX_RESPONSE_JSON_BYTES - 1024);
    Ok(json!({"member_id": member_id, "read": read}))
}

/// Keeps a bulk read-state reply within `budget` bytes by dropping the
/// per-thread entries of the channels that hold the most, largest first.
/// A trimmed state keeps its exact totals and says `threads_trimmed: true`
/// (with `threads_more`): the reader asks `read_state` for that channel
/// alone, or `thread_state` per root, for the entries. Channel counts
/// and markers are never dropped.
pub fn fit_read_states(states: &mut [Value], budget: usize) {
    let len = |v: &Value| serde_json::to_vec(v).map(|b| b.len()).unwrap_or(0);
    let mut total: usize = states.iter().map(|s| len(s) + 1).sum();
    if total <= budget {
        return;
    }
    let mut by_size: Vec<(usize, usize)> = states
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let threads = s.get("threads")?;
            (threads.as_array().is_some_and(|a| !a.is_empty())).then(|| (len(threads), i))
        })
        .collect();
    by_size.sort_unstable_by(|a, b| b.cmp(a));
    for (_, i) in by_size {
        if total <= budget {
            break;
        }
        let state = &mut states[i];
        let before = len(state);
        state["threads"] = json!([]);
        state["threads_more"] = json!(true);
        state["threads_trimmed"] = json!(true);
        total = total - before + len(state);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_set_notifications(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    level: Option<NotifyLevel>,
    mute: Option<Mute>,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    if level.is_none() && mute.is_none() {
        return deny(Denied::InvalidInput("notifications"));
    }
    if let Some(Mute::Minutes(m)) = mute
        && (m == 0 || m > MAX_MUTE_MINUTES)
    {
        return deny(Denied::InvalidInput("mute"));
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    let (last_read, old_level, old_mute) = match read_row(&tx, member_id, channel_id)? {
        Some(row) => (row.last_read, row.level, row.muted_until),
        None => (read_baseline(&tx, member_id, channel_id)?, None, None),
    };
    let level = match level {
        None => old_level,
        Some(NotifyLevel::Default) => None,
        Some(NotifyLevel::All) => Some("all".to_owned()),
        Some(NotifyLevel::Mentions) => Some("mentions".to_owned()),
        Some(NotifyLevel::Nothing) => Some("nothing".to_owned()),
    };
    let muted_until = match mute {
        None => old_mute,
        Some(Mute::Off) => None,
        Some(Mute::Forever) => Some(MUTE_FOREVER_MS),
        Some(Mute::Minutes(m)) => Some(now_ms.saturating_add(i64::from(m) * 60_000)),
    };
    let version = tick_read_clock(&tx, member_id)?;
    tx.execute(
        "INSERT INTO history_read_state
             (member_id, channel_id, last_read_seq, level, muted_until_ms, updated_at_ms, version)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (member_id, channel_id) DO UPDATE SET
             level = excluded.level,
             muted_until_ms = excluded.muted_until_ms,
             updated_at_ms = excluded.updated_at_ms,
             version = excluded.version",
        params![member_id, channel_id, last_read, level, muted_until, now_ms, version],
    )?;
    let read = read_state(&tx, member_id, channel_id, now_ms)?;
    commit_read_event(tx, member_id, channel_id, on_commit)?;
    Ok(json!({"member_id": member_id, "read": read}))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_mark_thread_read(
    db: &mut Connection,
    token: &str,
    channel_id_val: &Value,
    root_seq_val: &Value,
    seq_val: &Value,
    now_ms: i64,
    on_commit: &mut dyn FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 1. Authenticate first.
    let member_id = crate::accounts::authenticate(&tx, token)?;
    // 2. Identify integer channel ID and authorize read access (not_found otherwise).
    let channel_id = match parse_safe_int(channel_id_val) {
        Some(id) => id,
        None => return deny(Denied::InvalidInput("seq")),
    };
    authorize_readable_channel(&tx, member_id, channel_id)?;

    // 4. Run request-triggered retention cleanup.
    let cfg = load_config(&tx)?;
    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;

    // 5. Validate against post-cleanup state.
    let (Some(root_seq), Some(seq)) = (parse_safe_int(root_seq_val), parse_safe_int(seq_val))
    else {
        return commit_cleanup_and_deny(tx, &purge, Denied::InvalidInput("seq"), on_commit);
    };
    if !is_live_ordinary_root(&tx, channel_id, root_seq)? {
        return commit_cleanup_and_deny(tx, &purge, Denied::NotFound, on_commit);
    }

    let latest_reply_seq = thread_latest(&tx, channel_id, root_seq)?;
    let target = seq.min(latest_reply_seq);
    let current = match thread_read_row(&tx, member_id, channel_id, root_seq)? {
        Some(marker) => marker,
        None => thread_read_baseline(&tx, member_id, channel_id)?,
    };
    let moved = target > current;

    // 6. Apply mutation only when advancing; no-op still commits cleanup if needed.
    if moved {
        ensure_thread_marker(&tx, member_id, channel_id, root_seq)?;
        tx.execute(
            "UPDATE history_thread_read SET last_read_seq = MAX(last_read_seq, ?4)
             WHERE member_id = ?1 AND channel_id = ?2 AND root_seq = ?3",
            params![member_id, channel_id, root_seq, target],
        )?;
        // Mentions the marker now covers are read for good: dropped, so
        // read state never walks them again (an edit does not bring them
        // back: index_mentions).
        tx.execute(
            "DELETE FROM history_mentions
             WHERE member_id = ?1 AND channel_id = ?2 AND thread_root_seq = ?3 AND seq <= ?4",
            params![member_id, channel_id, root_seq, target],
        )?;
        advance_thread_scan(&tx, member_id, channel_id)?;
        let version = tick_read_clock(&tx, member_id)?;
        let channel_baseline = match read_row(&tx, member_id, channel_id)? {
            Some(row) => row.last_read,
            None => read_baseline(&tx, member_id, channel_id)?,
        };
        tx.execute(
            "INSERT INTO history_read_state
                 (member_id, channel_id, last_read_seq, updated_at_ms, version)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (member_id, channel_id) DO UPDATE SET
                 updated_at_ms = excluded.updated_at_ms,
                 version = excluded.version",
            params![member_id, channel_id, channel_baseline, now_ms, version],
        )?;
    }

    let read = read_state(&tx, member_id, channel_id, now_ms)?;
    let thread = thread_state_for_root(&tx, member_id, channel_id, root_seq)?;

    if moved || purge.has_changes() {
        let expired = finalize_purge_events(&tx, &purge)?;
        let write = if moved {
            let channel_change_seq = current_change_seq(&tx, channel_id)?;
            Some(WriteEvent::Read {
                member_id,
                channel_id,
                change_seq: channel_change_seq,
            })
        } else {
            None
        };
        on_commit(tx, CommittedEvents { expired, write })?;
    }

    Ok(json!({
        "member_id": member_id,
        "read": read,
        "thread": thread,
    }))
}

pub(super) fn exec_thread_state(
    db: &mut Connection,
    token: &str,
    channel_id_val: &Value,
    root_seq_val: &Value,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let member_id = crate::accounts::authenticate(&tx, token)?;
    let channel_id = match parse_safe_int(channel_id_val) {
        Some(id) => id,
        None => return deny(Denied::InvalidInput("seq")),
    };
    authorize_readable_channel(&tx, member_id, channel_id)?;
    let root_seq = match parse_safe_int(root_seq_val) {
        Some(seq) => seq,
        None => return deny(Denied::InvalidInput("seq")),
    };
    let cfg = load_config(&tx)?;
    let cutoff = cfg.retention_secs.and_then(|s| expiry_cutoff_ms(now_ms, s));
    if !is_live_ordinary_root_at(&tx, channel_id, root_seq, cutoff)? {
        return deny(Denied::NotFound);
    }
    thread_state_for_root(&tx, member_id, channel_id, root_seq)
}
