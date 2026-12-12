use std::{collections::HashSet, time::Duration};

use anyhow::Result;
use rusqlite::{Connection, Transaction};

const SCHEMA: &str = "
-- read_since_ms: when this host started keeping read markers (0 on a host
-- that always did); what was posted before counts as read for members
-- without a marker. threads_since_ms: same baseline floor for thread reads.
CREATE TABLE IF NOT EXISTS history_config (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    max_file_bytes INTEGER NOT NULL,
    max_total_bytes INTEGER NOT NULL,
    retention_secs INTEGER,
    upload_ttl_secs INTEGER NOT NULL,
    warning_threshold_percent INTEGER NOT NULL,
    policy_version INTEGER NOT NULL,
    read_since_ms INTEGER NOT NULL DEFAULT 0,
    threads_since_ms INTEGER NOT NULL DEFAULT 0
);

INSERT OR IGNORE INTO history_config (
    id,
    max_file_bytes,
    max_total_bytes,
    retention_secs,
    upload_ttl_secs,
    warning_threshold_percent,
    policy_version
) VALUES (1, 67108864, 1073741824, NULL, 900, 80, 1);

-- Invariant: `ChannelReadSnapshot` in `events.wait` fan-out is cached per
-- channel keyed solely by `(next_seq - 1, next_change_seq)` from `read_cursors`.
-- Every mutation that inserts, edits, deletes, or expires rows in
-- `history_messages` or modifies `history_threads` for a channel MUST advance
-- `next_seq` or `next_change_seq` here in the same transaction; otherwise cached
-- snapshots would serve stale unread/thread state. `history_config.read_since_ms`
-- is immutable after startup migration.
CREATE TABLE IF NOT EXISTS history_channel_state (
    channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
    next_seq INTEGER NOT NULL DEFAULT 1,
    next_change_seq INTEGER NOT NULL DEFAULT 1,
    compacted_change_seq INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS history_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    author_id INTEGER REFERENCES members(id) ON DELETE SET NULL,
    client_message_id TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    body TEXT NOT NULL,
    body_bytes INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    edited_at_ms INTEGER,
    reply_to_seq INTEGER,
    kind TEXT,
    meta TEXT,
    changed_seq INTEGER,
    thread_root_seq INTEGER,
    UNIQUE (channel_id, seq),
    UNIQUE (channel_id, author_id, client_message_id)
);

CREATE INDEX IF NOT EXISTS idx_history_messages_channel_created
    ON history_messages (channel_id, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_history_messages_created
    ON history_messages (created_at_ms);

CREATE INDEX IF NOT EXISTS idx_history_messages_changed
    ON history_messages (channel_id, changed_seq) WHERE changed_seq IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_history_messages_thread
    ON history_messages (channel_id, thread_root_seq, seq) WHERE thread_root_seq IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_history_messages_main_seq
    ON history_messages (channel_id, seq) WHERE thread_root_seq IS NULL;

CREATE INDEX IF NOT EXISTS idx_history_messages_main_author_seq
    ON history_messages (channel_id, author_id, seq) WHERE thread_root_seq IS NULL;

CREATE INDEX IF NOT EXISTS idx_history_messages_thread_author
    ON history_messages (channel_id, thread_root_seq, author_id, seq)
    WHERE thread_root_seq IS NOT NULL;

CREATE TABLE IF NOT EXISTS history_receipts (
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    author_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    client_message_id TEXT NOT NULL,
    message_id INTEGER NOT NULL,
    message_seq INTEGER NOT NULL,
    payload_hash TEXT NOT NULL,
    deleted_reason TEXT CHECK (deleted_reason IS NULL OR deleted_reason IN ('deleted', 'expired')),
    deleted_at_ms INTEGER,
    thread_root_seq INTEGER,
    PRIMARY KEY (channel_id, author_id, client_message_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_history_receipts_message
    ON history_receipts (channel_id, message_id);

CREATE INDEX IF NOT EXISTS idx_history_receipts_channel_seq
    ON history_receipts (channel_id, message_seq);

CREATE TABLE IF NOT EXISTS history_uploads (
    id TEXT PRIMARY KEY,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    member_id INTEGER REFERENCES members(id) ON DELETE SET NULL,
    client_upload_id TEXT,
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    received_bytes INTEGER NOT NULL DEFAULT 0,
    expected_sha256 TEXT,
    inline_image INTEGER NOT NULL DEFAULT 0,
    width INTEGER,
    height INTEGER,
    state TEXT NOT NULL CHECK (state IN ('staging', 'committed')),
    committed_message_id INTEGER REFERENCES history_messages(id) ON DELETE CASCADE,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_history_uploads_client_id
    ON history_uploads (channel_id, member_id, client_upload_id)
    WHERE client_upload_id IS NOT NULL AND state = 'staging';

CREATE INDEX IF NOT EXISTS idx_history_uploads_staging_expires
    ON history_uploads (state, expires_at_ms);

CREATE INDEX IF NOT EXISTS idx_history_uploads_staging_member
    ON history_uploads (state, member_id);

CREATE TABLE IF NOT EXISTS history_chunks (
    upload_id TEXT NOT NULL REFERENCES history_uploads(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    byte_offset INTEGER NOT NULL,
    byte_len INTEGER NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY (upload_id, chunk_index),
    UNIQUE (upload_id, byte_offset)
);

CREATE TABLE IF NOT EXISTS history_attachments (
    id TEXT PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES history_messages(id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    upload_id TEXT NOT NULL UNIQUE REFERENCES history_uploads(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    inline_image INTEGER NOT NULL DEFAULT 0,
    width INTEGER,
    height INTEGER,
    UNIQUE (message_id, position)
);

CREATE INDEX IF NOT EXISTS idx_history_attachments_channel_id
    ON history_attachments (channel_id, id);

CREATE TABLE IF NOT EXISTS history_deletions (
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    change_seq INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    message_seq INTEGER NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('deleted', 'expired')),
    deleted_at_ms INTEGER NOT NULL,
    commit_change_seq INTEGER,
    PRIMARY KEY (channel_id, change_seq)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS history_usage (
    id INTEGER PRIMARY KEY CHECK (id=1),
    committed INTEGER NOT NULL CHECK (committed>=0),
    reserved INTEGER NOT NULL CHECK (reserved>=0)
);
INSERT INTO history_usage(id, committed, reserved)
SELECT 1, (SELECT COALESCE(SUM(body_bytes),0) FROM history_messages)
        + (SELECT COALESCE(SUM(size_bytes),0) FROM history_attachments),
          (SELECT COALESCE(SUM(size_bytes),0) FROM history_uploads WHERE state='staging')
WHERE NOT EXISTS (SELECT 1 FROM history_usage WHERE id=1);

CREATE TRIGGER IF NOT EXISTS history_message_bytes_added AFTER INSERT ON history_messages
BEGIN UPDATE history_usage SET committed=committed+NEW.body_bytes WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS history_message_bytes_updated AFTER UPDATE OF body_bytes ON history_messages
BEGIN UPDATE history_usage SET committed=committed+NEW.body_bytes-OLD.body_bytes WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS history_message_bytes_removed AFTER DELETE ON history_messages
BEGIN UPDATE history_usage SET committed=committed-OLD.body_bytes WHERE id=1; END;
CREATE TABLE IF NOT EXISTS history_reactions (
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL REFERENCES history_messages(id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    emoji TEXT NOT NULL,
    PRIMARY KEY (message_id, member_id, emoji)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_history_reactions_message ON history_reactions (message_id);
-- The last go-live row per member and room. Deleting or purging the row
-- itself leaves this in place, so the quiet window still holds.
CREATE TABLE IF NOT EXISTS history_live_announcements (
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    room_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    announced_at_ms INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    PRIMARY KEY (member_id, room_id)
) WITHOUT ROWID;
-- Read markers and notification settings per member and channel (UX work
-- package 4): how far the member has read (never moves back), the
-- notification level (NULL: the default, all messages) and the end of a mute
-- (NULL: not muted; MUTE_FOREVER_MS: until turned back on). A member without
-- a row has read up to the baseline (`read_baseline`). The product host
-- drops a member's rows when they lose access to the channel or are removed
-- (src/product/read_state.sql). version: the member's read clock when the
-- row was last written.
CREATE TABLE IF NOT EXISTS history_read_state (
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    last_read_seq INTEGER NOT NULL CHECK (last_read_seq >= 0),
    level TEXT CHECK (level IS NULL OR level IN ('all', 'mentions', 'nothing')),
    muted_until_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    version INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (member_id, channel_id)
) WITHOUT ROWID;
-- Each member's read clock, so a client can order the read states it gets
-- (`read_state`'s version): clock moves on every write of one of the
-- member's rows, and when rows are dropped (access lost) both move, so a
-- channel without a row (version: reset) never goes back. Only the
-- member's own writes and access move it, never another member's.
CREATE TABLE IF NOT EXISTS history_read_clock (
    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
    clock INTEGER NOT NULL DEFAULT 0,
    reset INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_history_read_state_channel ON history_read_state (channel_id);
-- Per-member thread read markers (UX work package 6).
CREATE TABLE IF NOT EXISTS history_thread_read (
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    root_seq INTEGER NOT NULL,
    last_read_seq INTEGER NOT NULL CHECK (last_read_seq >= 0),
    -- The thread's newest reply, and its newest not by this member (kept by
    -- the history_thread_reply_* triggers): a row is unread exactly when
    -- other_latest_seq > last_read_seq (idx_history_thread_read_unread).
    root_latest_seq INTEGER NOT NULL DEFAULT 0,
    other_latest_seq INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (member_id, channel_id, root_seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_history_thread_read_channel_root
    ON history_thread_read (channel_id, root_seq);
CREATE INDEX IF NOT EXISTS idx_history_thread_read_unread
    ON history_thread_read (member_id, channel_id, root_latest_seq, root_seq)
    WHERE other_latest_seq > last_read_seq;
CREATE TABLE IF NOT EXISTS history_threads (
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    root_seq INTEGER NOT NULL,
    latest_seq INTEGER,
    PRIMARY KEY (channel_id, root_seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_history_threads_latest
    ON history_threads (channel_id, latest_seq, root_seq);
-- Every thread active up to through_seq has a marker row for the
-- member (mark_thread_read writes them): unmarked candidates are
-- only the threads active since.
CREATE TABLE IF NOT EXISTS history_thread_scan (
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    through_seq INTEGER NOT NULL,
    PRIMARY KEY (member_id, channel_id)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS history_thread_reply_added AFTER INSERT ON history_messages
WHEN NEW.thread_root_seq IS NOT NULL
BEGIN
    INSERT INTO history_threads (channel_id, root_seq, latest_seq)
    VALUES (NEW.channel_id, NEW.thread_root_seq, NEW.seq)
    ON CONFLICT (channel_id, root_seq) DO UPDATE SET
        latest_seq = MAX(COALESCE(latest_seq, 0), excluded.latest_seq);
    UPDATE history_thread_read SET
        root_latest_seq = MAX(root_latest_seq, NEW.seq),
        other_latest_seq = CASE WHEN member_id IS NEW.author_id
            THEN other_latest_seq ELSE MAX(other_latest_seq, NEW.seq) END
    WHERE channel_id = NEW.channel_id AND root_seq = NEW.thread_root_seq;
END;
-- Only the removal of a thread's newest reply (or a member's newest
-- from others) costs a lookup: one step down an index.
CREATE TRIGGER IF NOT EXISTS history_thread_reply_removed AFTER DELETE ON history_messages
WHEN OLD.thread_root_seq IS NOT NULL
BEGIN
    UPDATE history_threads SET latest_seq = (
        SELECT seq FROM history_messages
        WHERE channel_id = OLD.channel_id AND thread_root_seq = OLD.thread_root_seq
        ORDER BY seq DESC LIMIT 1)
    WHERE channel_id = OLD.channel_id AND root_seq = OLD.thread_root_seq
      AND latest_seq = OLD.seq;
    DELETE FROM history_threads
    WHERE channel_id = OLD.channel_id AND root_seq = OLD.thread_root_seq
      AND latest_seq IS NULL;
    UPDATE history_thread_read SET root_latest_seq = COALESCE((
        SELECT latest_seq FROM history_threads
        WHERE channel_id = OLD.channel_id AND root_seq = OLD.thread_root_seq), 0)
    WHERE channel_id = OLD.channel_id AND root_seq = OLD.thread_root_seq
      AND root_latest_seq = OLD.seq;
    UPDATE history_thread_read SET other_latest_seq = COALESCE((
        SELECT m.seq FROM history_messages AS m
        WHERE m.channel_id = OLD.channel_id AND m.thread_root_seq = OLD.thread_root_seq
          AND m.author_id IS NOT history_thread_read.member_id
        ORDER BY m.seq DESC LIMIT 1), 0)
    WHERE channel_id = OLD.channel_id AND root_seq = OLD.thread_root_seq
      AND other_latest_seq = OLD.seq;
END;
-- Pinned ordinary main-feed messages per channel (at most 50 per channel).
-- Cascade delete removes the pin automatically when the message is deleted or expired.
CREATE TABLE IF NOT EXISTS history_pins (
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL PRIMARY KEY REFERENCES history_messages(id) ON DELETE CASCADE,
    pinned_by INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    pinned_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_pins_channel_order
    ON history_pins (channel_id, pinned_at_ms DESC, message_id DESC);
-- Members a stored message mentions (found by the host, `index_mentions`),
-- other than its author and only those who could read the channel. Rows go
-- with their message (delete, retention) and are rebuilt on edit.
CREATE TABLE IF NOT EXISTS history_mentions (
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    message_id INTEGER NOT NULL REFERENCES history_messages(id) ON DELETE CASCADE,
    thread_root_seq INTEGER,
    PRIMARY KEY (member_id, channel_id, seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_history_mentions_message ON history_mentions (message_id);
CREATE INDEX IF NOT EXISTS idx_history_mentions_main
    ON history_mentions (member_id, channel_id, seq) WHERE thread_root_seq IS NULL;
CREATE INDEX IF NOT EXISTS idx_history_mentions_thread
    ON history_mentions (member_id, channel_id, thread_root_seq, seq)
    WHERE thread_root_seq IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS history_file_bytes_added AFTER INSERT ON history_attachments
BEGIN UPDATE history_usage SET committed=committed+NEW.size_bytes WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS history_file_bytes_removed AFTER DELETE ON history_attachments
BEGIN UPDATE history_usage SET committed=committed-OLD.size_bytes WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS history_reserve_added AFTER INSERT ON history_uploads WHEN NEW.state='staging'
BEGIN UPDATE history_usage SET reserved=reserved+NEW.size_bytes WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS history_reserve_removed AFTER DELETE ON history_uploads WHEN OLD.state='staging'
BEGIN UPDATE history_usage SET reserved=reserved-OLD.size_bytes WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS history_reserve_committed AFTER UPDATE OF state ON history_uploads
WHEN OLD.state='staging' AND NEW.state='committed'
BEGIN UPDATE history_usage SET reserved=reserved-OLD.size_bytes WHERE id=1; END;
";

/// Create history tables and indexes (idempotent) and ensure connection pragmas are active.
/// Assumes `members(id INTEGER PRIMARY KEY)` and `channels(id INTEGER PRIMARY KEY)` already exist.
///
/// On a freshly initialized database (`page_count == 0`), this also enables
/// `PRAGMA auto_vacuum = INCREMENTAL` so [`maintain`] can return freed pages to the OS without
/// running a blocking full `VACUUM`. On an existing database where tables were already created
/// with `auto_vacuum = NONE`, SQLite reuses freed pages for future inserts and callers may run
/// `VACUUM` offline if physical file shrinkage is needed.
pub fn schema(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "foreign_keys", true)?;
    let page_count: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    if page_count == 0 {
        let _ = db.pragma_update(None, "auto_vacuum", "INCREMENTAL");
    }
    let tx = db.unchecked_transaction()?;
    verify_existing_schema(&tx)?;
    tx.execute_batch(SCHEMA)?;
    crate::search::schema(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Refuse pre-rc.5 history databases before running any DDL so an old store is
/// never half-migrated or left with an empty `history_threads` index.
fn verify_existing_schema(tx: &Transaction<'_>) -> Result<()> {
    const REQUIRED_COLUMNS: &[(&str, &str)] = &[
        ("history_config", "read_since_ms"),
        ("history_config", "threads_since_ms"),
        ("history_messages", "edited_at_ms"),
        ("history_messages", "reply_to_seq"),
        ("history_messages", "kind"),
        ("history_messages", "meta"),
        ("history_messages", "changed_seq"),
        ("history_messages", "thread_root_seq"),
        ("history_receipts", "thread_root_seq"),
        ("history_deletions", "commit_change_seq"),
        ("history_mentions", "thread_root_seq"),
        ("history_thread_read", "root_latest_seq"),
        ("history_thread_read", "other_latest_seq"),
    ];
    let mut tables = HashSet::new();
    let mut cols = HashSet::new();
    {
        let mut stmt = tx.prepare(
            "SELECT m.name, c.name
             FROM sqlite_master m, pragma_table_info(m.name) c
             WHERE m.type = 'table'
               AND m.name IN (
                   'history_config', 'history_messages', 'history_receipts',
                   'history_deletions', 'history_mentions', 'history_thread_read',
                   'history_threads', 'history_thread_scan'
               )",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let table: String = row.get(0)?;
            let col: String = row.get(1)?;
            tables.insert(table.clone());
            cols.insert((table, col));
        }
    }
    if tables.is_empty() {
        return Ok(());
    }
    for &(table, col) in REQUIRED_COLUMNS {
        if tables.contains(table) && !cols.contains(&(table.to_owned(), col.to_owned())) {
            anyhow::bail!(
                "unsupported pre-rc.5 Noise history database: missing column {table}.{col} (upgrade through rc.5/rc.6 or start a fresh store)"
            );
        }
    }
    if tables.contains("history_messages") {
        for required_table in ["history_threads", "history_thread_scan"] {
            anyhow::ensure!(
                tables.contains(required_table),
                "unsupported pre-rc.5 Noise history database: missing table {required_table} (upgrade through rc.5/rc.6 or start a fresh store)"
            );
        }
    }
    Ok(())
}
