//! Persistent text chat history and general/inline-image attachment storage
//! (docs/v1-design.md, "Membership, chat, and privacy" and "Offline history and queued sends").
//!
//! Storage & protocol guarantees:
//! - Every client [`Command`] authenticates its bearer session and verifies live `"text"` channel
//!   access via `crate::accounts::authenticate` and `crate::accounts::require_channel` inside its
//!   SQLite transaction.
//! - Per-request and per-response wire JSON payloads are capped at [`MAX_WIRE_JSON_BYTES`]
//!   (128 KiB), reserving [`OUTER_ENVELOPE_RESERVE_BYTES`] (64 bytes) on responses such as `sync`
//!   for the transport/endpoint's outer JSON wrapper, including base64-encoded attachment chunks
//!   (up to [`MAX_CHUNK_BYTES`] = 64 KiB raw).
//! - Whole files are never loaded into memory: uploads, commit SHA-256 verification, and range
//!   downloads stream one chunk at a time from SQLite.
//! - Text sends and attachment commits execute atomically in a single `BEGIN IMMEDIATE`
//!   transaction, with server-assigned monotonic per-channel `seq` and durable idempotent replay
//!   keyed by `(channel_id, author_id, client_message_id)` stored in `history_receipts` so old
//!   retries never resurrect deleted or expired content even after `history_deletions` tombstones
//!   are compacted/pruned.
//! - Host-configurable per-file and total payload limits preserve existing history when lowered,
//!   enforce reservations across concurrent uploads, and release space from aborted, stale, or
//!   expired items.
//! - Retention defaults to indefinite (`None`). Optional age-based retention deletes expired
//!   messages and attachments on `sync`, writes, `configure`, and host-scheduled [`maintain`]
//!   sweeps (for idle hosts), recording deletion tombstones for syncing clients and reclaiming
//!   freed SQLite pages via incremental vacuum + passive WAL checkpoint.

use std::{
    collections::HashSet,
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::{
    digest::{Context as DigestContext, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Strict ceiling on any single wire JSON request or response payload (128 KiB).
pub const MAX_WIRE_JSON_BYTES: usize = 128 * 1024;
/// Bytes reserved out of [`MAX_WIRE_JSON_BYTES`] for the caller's outer JSON envelope
/// (e.g. `{"ok":true,"result":...}`) when sizing responses such as `sync`.
pub const OUTER_ENVELOPE_RESERVE_BYTES: usize = 64;
/// Maximum serialized JSON byte length emitted by [`execute`] responses.
pub const MAX_RESPONSE_JSON_BYTES: usize = MAX_WIRE_JSON_BYTES - OUTER_ENVELOPE_RESERVE_BYTES;
/// Maximum raw byte length of a single upload or download chunk (64 KiB -> 87,384 bytes base64).
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum UTF-8 byte length of a message body (32 KiB).
pub const MAX_MESSAGE_BODY_BYTES: usize = 32 * 1024;
/// Maximum number of attachments committed on a single message.
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 16;
/// Default page size for `sync` when `limit` is omitted.
pub const DEFAULT_SYNC_LIMIT: usize = 50;
/// Maximum page size for `sync` (further bounded dynamically by [`MAX_RESPONSE_JSON_BYTES`]).
pub const MAX_SYNC_LIMIT: usize = 100;

/// Default host per-file attachment limit (64 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Default host total logical payload limit across retained history and active staging (1 GiB).
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
/// Default inactivity timeout for uncommitted staged uploads (15 minutes).
pub const DEFAULT_UPLOAD_TTL_SECS: u64 = 900;
/// Default storage warning threshold percentage of `max_total_bytes`.
pub const DEFAULT_WARNING_THRESHOLD_PERCENT: u8 = 80;

const MAX_CHUNK_B64_LEN: usize = MAX_CHUNK_BYTES.div_ceil(3) * 4;
const MAX_MESSAGE_BODY_JSON_BYTES: usize = 64 * 1024;
const MAX_CLIENT_ID_BYTES: usize = 128;
const MAX_OBJECT_ID_BYTES: usize = 64;
const MAX_FILENAME_BYTES: usize = 255;
const MAX_CONTENT_TYPE_BYTES: usize = 128;
const MAX_UPLOAD_TTL_SECS: u64 = 7 * 86_400;
const MAX_DELETIONS_PER_SYNC: usize = 200;
const MAX_DELETION_TOMBSTONES_PER_CHANNEL: i64 = 10_000;
const MAX_STAGING_UPLOADS_PER_MEMBER: i64 = 32;
const MAX_TOTAL_STAGING_UPLOADS: i64 = 512;
const OBJECT_ID_RANDOM_BYTES: usize = 16;

/// Safe raster image MIME types permitted for inline rendering.
const INLINE_IMAGE_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/avif",
];

/// Stable wire error codes returned by [`execute`] and [`configure`].
/// Never echoes untrusted input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    Unauthenticated,
    Forbidden,
    NotFound,
    Expired,
    FileTooLarge,
    InsufficientSpace,
    PayloadTooLarge,
    InvalidInput(&'static str),
    Conflict(&'static str),
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("unauthenticated"),
            Self::Forbidden => f.write_str("forbidden"),
            Self::NotFound => f.write_str("not_found"),
            Self::Expired => f.write_str("expired"),
            Self::FileTooLarge => f.write_str("file_too_large"),
            Self::InsufficientSpace => f.write_str("insufficient_space"),
            Self::PayloadTooLarge => f.write_str("payload_too_large"),
            Self::InvalidInput(field) => write!(f, "invalid_input:{field}"),
            Self::Conflict(reason) => write!(f, "conflict:{reason}"),
        }
    }
}

impl std::error::Error for Denied {}

fn deny<T>(denied: Denied) -> Result<T> {
    Err(denied.into())
}

/// Client wire commands handled by [`execute`].
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Atomically publish a message (text and/or completed staged uploads).
    /// Idempotent per `(channel_id, author_id, client_message_id)`.
    SendMessage {
        channel_id: i64,
        client_message_id: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        upload_ids: Vec<String>,
        #[serde(default)]
        reply_to_seq: Option<i64>,
    },
    /// Look up delivery receipt for a caller-authored `client_message_id`.
    GetReceipt {
        channel_id: i64,
        client_message_id: String,
    },
    /// Bounded paginated history sync (retained messages + deletion log + policy).
    /// Runs age-based expiry and stale upload cleanup atomically.
    Sync {
        channel_id: i64,
        #[serde(default)]
        after_seq: Option<i64>,
        #[serde(default)]
        before_seq: Option<i64>,
        #[serde(default)]
        after_change_seq: Option<i64>,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Start a bounded chunked upload scoped to `(caller, channel_id)` and reserve quota.
    StartUpload {
        channel_id: i64,
        #[serde(default)]
        client_upload_id: Option<String>,
        filename: String,
        content_type: String,
        size_bytes: u64,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        inline: bool,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
    },
    /// Append one sequential chunk (`<= 64 KiB` raw, standard base64) to a staged upload.
    /// Retrying an already-uploaded chunk with identical bytes is idempotent.
    UploadChunk {
        channel_id: i64,
        upload_id: String,
        offset: u64,
        data_b64: String,
    },
    /// Abort a staged upload and immediately release its reserved space and stored chunks.
    AbortUpload { channel_id: i64, upload_id: String },
    /// Download one bounded chunk (`<= 64 KiB` raw, standard base64) of a committed attachment.
    /// Reauthorizes caller and channel access and enforces retention expiry on every call.
    DownloadChunk {
        channel_id: i64,
        attachment_id: String,
        #[serde(default)]
        offset: u64,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    /// Delete a committed message authored by the caller (or any message for moderators/owners) and free its attachment storage.
    DeleteMessage { channel_id: i64, message_id: i64 },
    /// Edit a committed message authored by the caller.
    EditMessage {
        channel_id: i64,
        message_id: i64,
        body: String,
    },
    /// Toggle an emoji reaction on a committed message.
    ToggleReaction {
        channel_id: i64,
        message_id: i64,
        emoji: String,
    },
    /// Query current host-configured limits, retention policy, and storage usage.
    GetPolicy { channel_id: i64 },
}

/// Host-only policy update passed to [`configure`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConfigUpdate {
    /// Maximum size in bytes of any single attachment.
    pub max_file_bytes: Option<u64>,
    /// Maximum total logical retained + staged payload bytes across the server.
    /// Lowering this limit preserves existing committed history.
    pub max_total_bytes: Option<u64>,
    /// Optional age-based retention policy:
    /// - `None`: leave unchanged
    /// - `Some(None)`: indefinite retention (no age-based expiry)
    /// - `Some(Some(secs))`: expire messages and attachments older than `secs` seconds (`>= 1`)
    pub retention_secs: Option<Option<u64>>,
    /// Inactivity timeout in seconds before uncommitted staged uploads are reclaimed (`1..=604800`).
    pub upload_ttl_secs: Option<u64>,
    /// Percentage (`1..=100`) of `max_total_bytes` at which `storage_warning` becomes true.
    pub warning_threshold_percent: Option<u8>,
}

/// Active host-configured limits, retention policy, and live logical storage usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Policy {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_chunk_bytes: usize,
    pub max_message_body_bytes: usize,
    pub max_attachments_per_message: usize,
    pub retention_secs: Option<u64>,
    pub upload_ttl_secs: u64,
    pub warning_threshold_percent: u8,
    pub policy_version: i64,
    pub used_bytes: u64,
    pub reserved_bytes: u64,
    pub storage_warning: bool,
}

/// Result of a host-side [`maintain`] sweep (for idle-host retention expiry, stale upload
/// reclamation, and physical SQLite page reclamation / monitoring).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaintenanceReport {
    pub expired_messages: u64,
    pub reclaimed_uploads: u64,
    pub freed_payload_bytes: u64,
    pub used_bytes: u64,
    pub reserved_bytes: u64,
    pub db_allocated_bytes: u64,
    pub db_freelist_bytes: u64,
    pub storage_warning: bool,
}

#[derive(Debug, Clone, Serialize)]
struct StorageSummary {
    used_bytes: u64,
    reserved_bytes: u64,
    max_total_bytes: u64,
    max_file_bytes: u64,
    storage_warning: bool,
}

#[derive(Debug, Clone, Serialize)]
struct AttachmentRecord {
    attachment_id: String,
    filename: String,
    content_type: String,
    size_bytes: u64,
    sha256: String,
    inline: bool,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
struct ReactionSummary {
    emoji: String,
    count: usize,
    member_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize)]
struct MessageRecord {
    message_id: i64,
    channel_id: i64,
    seq: i64,
    author_id: Option<i64>,
    client_message_id: String,
    body: String,
    created_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    edited_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to_seq: Option<i64>,
    expires_at_ms: Option<i64>,
    attachments: Vec<AttachmentRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reactions: Vec<ReactionSummary>,
}

#[derive(Debug, Clone, Serialize)]
struct DeletionRecord {
    change_seq: i64,
    message_id: i64,
    seq: i64,
    reason: String,
    deleted_at_ms: i64,
}

#[derive(Debug, Clone)]
struct ConfigRow {
    max_file_bytes: u64,
    max_total_bytes: u64,
    retention_secs: Option<u64>,
    upload_ttl_secs: u64,
    warning_threshold_percent: u8,
    policy_version: i64,
}

struct StagedUpload {
    id: String,
    filename: String,
    content_type: String,
    size_bytes: u64,
    received_bytes: u64,
    expected_sha256: Option<String>,
    inline: bool,
    width: Option<u32>,
    height: Option<u32>,
}

struct PurgeStats {
    expired_messages: u64,
    reclaimed_uploads: u64,
    freed_payload_bytes: u64,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS history_config (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    max_file_bytes INTEGER NOT NULL,
    max_total_bytes INTEGER NOT NULL,
    retention_secs INTEGER,
    upload_ttl_secs INTEGER NOT NULL,
    warning_threshold_percent INTEGER NOT NULL,
    policy_version INTEGER NOT NULL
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
    UNIQUE (channel_id, seq),
    UNIQUE (channel_id, author_id, client_message_id)
);

CREATE INDEX IF NOT EXISTS idx_history_messages_channel_created
    ON history_messages (channel_id, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_history_messages_created
    ON history_messages (created_at_ms);

CREATE TABLE IF NOT EXISTS history_receipts (
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    author_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    client_message_id TEXT NOT NULL,
    message_id INTEGER NOT NULL,
    message_seq INTEGER NOT NULL,
    payload_hash TEXT NOT NULL,
    deleted_reason TEXT CHECK (deleted_reason IS NULL OR deleted_reason IN ('deleted', 'expired')),
    deleted_at_ms INTEGER,
    PRIMARY KEY (channel_id, author_id, client_message_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_history_receipts_message
    ON history_receipts (channel_id, message_id);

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
    tx.execute_batch(SCHEMA)?;
    // Idempotent column migrations for databases created prior to v1.3.0.
    let mut existing_cols = HashSet::new();
    {
        let mut stmt = tx.prepare("PRAGMA table_info(history_messages)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            existing_cols.insert(row.get::<_, String>(1)?);
        }
    }
    if !existing_cols.contains("edited_at_ms") {
        tx.execute("ALTER TABLE history_messages ADD COLUMN edited_at_ms INTEGER", [])?;
    }
    if !existing_cols.contains("reply_to_seq") {
        tx.execute("ALTER TABLE history_messages ADD COLUMN reply_to_seq INTEGER", [])?;
    }
    tx.commit()?;
    Ok(())
}

/// Read current quota and usage for the local operator without changing retention or staging.
pub(crate) fn operator_policy(db: &mut Connection) -> Result<Policy> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    build_policy(&tx, &load_config(&tx)?)
}

/// Host-only local administration: update per-file/total payload limits, retention policy,
/// upload TTL, or storage warning threshold.
///
/// Lowering `max_file_bytes` or `max_total_bytes` preserves all existing committed history.
/// Enabling or shortening `retention_secs` immediately purges newly expired messages/attachments,
/// marks their durable receipts as expired, and records sync deletion tombstones.
pub fn configure(db: &mut Connection, update: ConfigUpdate) -> Result<Policy> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_ms = now_unix_ms();
    let mut cfg = load_config(&tx)?;
    let mut changed = false;

    if let Some(max_file_bytes) = update.max_file_bytes {
        validate_i64_u64(max_file_bytes, "max_file_bytes")?;
        if cfg.max_file_bytes != max_file_bytes {
            cfg.max_file_bytes = max_file_bytes;
            changed = true;
        }
    }

    if let Some(max_total_bytes) = update.max_total_bytes {
        validate_i64_u64(max_total_bytes, "max_total_bytes")?;
        if cfg.max_total_bytes != max_total_bytes {
            cfg.max_total_bytes = max_total_bytes;
            changed = true;
        }
    }

    if let Some(retention_secs) = update.retention_secs {
        if let Some(secs) = retention_secs
            && (secs == 0 || secs > i64::MAX as u64)
        {
            return deny(Denied::InvalidInput("retention_secs"));
        }
        if cfg.retention_secs != retention_secs {
            cfg.retention_secs = retention_secs;
            changed = true;
        }
    }

    if let Some(upload_ttl_secs) = update.upload_ttl_secs {
        if upload_ttl_secs == 0 || upload_ttl_secs > MAX_UPLOAD_TTL_SECS {
            return deny(Denied::InvalidInput("upload_ttl_secs"));
        }
        if cfg.upload_ttl_secs != upload_ttl_secs {
            cfg.upload_ttl_secs = upload_ttl_secs;
            changed = true;
        }
    }

    if let Some(pct) = update.warning_threshold_percent {
        if pct == 0 || pct > 100 {
            return deny(Denied::InvalidInput("warning_threshold_percent"));
        }
        if cfg.warning_threshold_percent != pct {
            cfg.warning_threshold_percent = pct;
            changed = true;
        }
    }

    if changed {
        cfg.policy_version = cfg
            .policy_version
            .checked_add(1)
            .ok_or_else(|| anyhow!("policy_version overflow"))?;
        tx.execute(
            "UPDATE history_config
             SET max_file_bytes = ?1,
                 max_total_bytes = ?2,
                 retention_secs = ?3,
                 upload_ttl_secs = ?4,
                 warning_threshold_percent = ?5,
                 policy_version = ?6
             WHERE id = 1",
            params![
                cfg.max_file_bytes as i64,
                cfg.max_total_bytes as i64,
                cfg.retention_secs.map(|s| s as i64),
                cfg.upload_ttl_secs as i64,
                i64::from(cfg.warning_threshold_percent),
                cfg.policy_version,
            ],
        )?;
    }

    let _stats = purge_expired_and_stale(&tx, &cfg, now_ms)?;
    let policy = build_policy(&tx, &cfg)?;
    tx.commit()?;
    Ok(policy)
}

/// Host-only periodic maintenance helper for idle hosts and startup sweeps.
///
/// Purges age-expired messages/attachments and stale staged uploads even when no clients are
/// actively syncing, then runs `PRAGMA incremental_vacuum` (when `auto_vacuum = INCREMENTAL`)
/// and a non-blocking `PRAGMA wal_checkpoint(PASSIVE)` so freed pages are returned/reused and
/// WAL growth stays bounded. Reports both logical payload usage and physical SQLite page metrics.
pub fn maintain(db: &mut Connection) -> Result<MaintenanceReport> {
    let now_ms = now_unix_ms();
    let (stats, used_bytes, reserved_bytes, storage_warning) = {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cfg = load_config(&tx)?;
        let stats = purge_expired_and_stale(&tx, &cfg, now_ms)?;
        let (used_bytes, reserved_bytes) = storage_usage(&tx)?;
        let storage_warning = compute_storage_warning(
            used_bytes,
            reserved_bytes,
            cfg.max_total_bytes,
            cfg.warning_threshold_percent,
        );
        tx.commit()?;
        (stats, used_bytes, reserved_bytes, storage_warning)
    };

    // Reclaim freed pages back to the OS if incremental auto_vacuum is enabled on this DB.
    let auto_vacuum: i64 = db.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if auto_vacuum == 2 {
        db.execute_batch("PRAGMA incremental_vacuum;")?;
    }
    // Non-blocking WAL checkpoint so idle hosts don't leave deleted pages pinned in the WAL.
    let _ = db.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    });

    let (db_allocated_bytes, db_freelist_bytes) = physical_db_bytes(db)?;

    Ok(MaintenanceReport {
        expired_messages: stats.expired_messages,
        reclaimed_uploads: stats.reclaimed_uploads,
        freed_payload_bytes: stats.freed_payload_bytes,
        used_bytes,
        reserved_bytes,
        db_allocated_bytes,
        db_freelist_bytes,
        storage_warning,
    })
}

/// Execute one authenticated client history/attachment command transactionally.
pub fn execute(db: &mut Connection, session: Option<&str>, command: Command) -> Result<Value> {
    let token = session.ok_or_else(|| anyhow!(Denied::Unauthenticated))?;
    let now_ms = now_unix_ms();

    match command {
        Command::SendMessage {
            channel_id,
            client_message_id,
            body,
            upload_ids,
            reply_to_seq,
        } => exec_send_message(
            db,
            token,
            channel_id,
            client_message_id,
            body,
            upload_ids,
            reply_to_seq,
            now_ms,
        ),
        Command::GetReceipt {
            channel_id,
            client_message_id,
        } => exec_get_receipt(db, token, channel_id, client_message_id, now_ms),
        Command::Sync {
            channel_id,
            after_seq,
            before_seq,
            after_change_seq,
            limit,
        } => exec_sync(
            db,
            token,
            channel_id,
            after_seq,
            before_seq,
            after_change_seq,
            limit,
            now_ms,
        ),
        Command::StartUpload {
            channel_id,
            client_upload_id,
            filename,
            content_type,
            size_bytes,
            sha256,
            inline,
            width,
            height,
        } => exec_start_upload(
            db,
            token,
            channel_id,
            client_upload_id,
            filename,
            content_type,
            size_bytes,
            sha256,
            inline,
            width,
            height,
            now_ms,
        ),
        Command::UploadChunk {
            channel_id,
            upload_id,
            offset,
            data_b64,
        } => exec_upload_chunk(db, token, channel_id, upload_id, offset, data_b64, now_ms),
        Command::AbortUpload {
            channel_id,
            upload_id,
        } => exec_abort_upload(db, token, channel_id, upload_id, now_ms),
        Command::DownloadChunk {
            channel_id,
            attachment_id,
            offset,
            max_bytes,
        } => exec_download_chunk(
            db,
            token,
            channel_id,
            attachment_id,
            offset,
            max_bytes,
            now_ms,
        ),
        Command::DeleteMessage {
            channel_id,
            message_id,
        } => exec_delete_message(db, token, channel_id, message_id, now_ms),
        Command::EditMessage {
            channel_id,
            message_id,
            body,
        } => exec_edit_message(db, token, channel_id, message_id, body, now_ms),
        Command::ToggleReaction {
            channel_id,
            message_id,
            emoji,
        } => exec_toggle_reaction(db, token, channel_id, message_id, emoji, now_ms),
        Command::GetPolicy { channel_id } => exec_get_policy(db, token, channel_id, now_ms),
    }
}

fn authorize_channel(tx: &Transaction<'_>, token: &str, channel_id: i64) -> Result<i64> {
    let member_id = crate::accounts::authenticate(tx, token)?;
    crate::accounts::require_channel(tx, member_id, channel_id, "text")?;
    Ok(member_id)
}

#[allow(clippy::too_many_arguments)]
fn exec_send_message(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    client_message_id: String,
    body: String,
    upload_ids: Vec<String>,
    reply_to_seq: Option<i64>,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;

    validate_client_id(&client_message_id, "client_message_id")?;
    validate_body(&body)?;
    if upload_ids.len() > MAX_ATTACHMENTS_PER_MESSAGE {
        return deny(Denied::InvalidInput("upload_ids"));
    }
    let mut seen_uploads = HashSet::with_capacity(upload_ids.len());
    for upload_id in &upload_ids {
        validate_object_id(upload_id, "upload_ids")?;
        if !seen_uploads.insert(upload_id.as_str()) {
            return deny(Denied::InvalidInput("duplicate_upload_id"));
        }
    }
    if body.is_empty() && upload_ids.is_empty() {
        return deny(Denied::InvalidInput("empty_message"));
    }

    let payload_hash = compute_payload_hash(&body, &upload_ids);
    let cfg = load_config(&tx)?;
    purge_expired_and_stale(&tx, &cfg, now_ms)?;

    // Durable idempotent replay check (survives tombstone pruning in `history_deletions`).
    if let Some((msg_id, seq, existing_hash, deleted_reason, deleted_at_ms)) = tx
        .query_row(
            "SELECT message_id, message_seq, payload_hash, deleted_reason, deleted_at_ms
             FROM history_receipts
             WHERE channel_id = ?1 AND author_id = ?2 AND client_message_id = ?3",
            params![channel_id, member_id, &client_message_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()?
    {
        if existing_hash != payload_hash {
            return deny(Denied::Conflict("client_message_id_mismatch"));
        }
        let storage = build_storage_summary(&tx, &cfg)?;
        if let Some(reason) = deleted_reason {
            tx.commit()?;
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
            tx.commit()?;
            return Ok(json!({
                "message": message,
                "deduplicated": true,
                "storage": storage,
            }));
        }
        tx.commit()?;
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
                |r| {
                    Ok((
                        StagedUpload {
                            id: r.get(0)?,
                            filename: r.get(1)?,
                            content_type: r.get(2)?,
                            size_bytes: i64_to_u64(r.get(3)?)?,
                            received_bytes: i64_to_u64(r.get(4)?)?,
                            expected_sha256: r.get(5)?,
                            inline: r.get::<_, i64>(6)? != 0,
                            width: r.get::<_, Option<i64>>(7)?.map(i64_to_u32).transpose()?,
                            height: r.get::<_, Option<i64>>(8)?.map(i64_to_u32).transpose()?,
                        },
                        r.get::<_, String>(9)?,
                    ))
                },
            )
            .optional()?
        else {
            return deny(Denied::NotFound);
        };

        if state != "staging" {
            return deny(Denied::Conflict("upload_already_committed"));
        }
        if upload.received_bytes != upload.size_bytes {
            return deny(Denied::Conflict("upload_incomplete"));
        }
        if upload.size_bytes > cfg.max_file_bytes {
            return deny(Denied::FileTooLarge);
        }

        let actual_sha256 = verify_and_hash_upload_chunks(&tx, &upload.id, upload.size_bytes)?;
        if let Some(expected) = &upload.expected_sha256
            && expected != &actual_sha256
        {
            // Both the completed bytes and the declared digest are immutable.
            // Release this failed transfer's reservation; the other files
            // remain staged and no message or receipt has been created.
            tx.execute("DELETE FROM history_uploads WHERE id = ?1", [&upload.id])?;
            tx.commit()?;
            return deny(Denied::Conflict("sha256_mismatch"));
        }
        ready_uploads.push((upload, actual_sha256));
    }

    // Staged upload bytes are already accounted in `reserved_bytes`; committing them transfers
    // those bytes from `reserved_bytes` to `used_bytes`, while `body.len()` is newly added.
    let (used_bytes, reserved_bytes) = storage_usage(&tx)?;
    let projected_total = (used_bytes as u128) + (reserved_bytes as u128) + (body.len() as u128);
    if projected_total > cfg.max_total_bytes as u128 {
        return deny(Denied::InsufficientSpace);
    }

    let seq = allocate_next_seq(&tx, channel_id)?;
    let body_bytes = i64::try_from(body.len()).map_err(|_| anyhow!("body size overflow"))?;
    tx.execute(
        "INSERT INTO history_messages (
            channel_id, seq, author_id, client_message_id, payload_hash,
            body, body_bytes, created_at_ms, reply_to_seq
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            channel_id,
            seq,
            member_id,
            &client_message_id,
            &payload_hash,
            &body,
            body_bytes,
            now_ms,
            reply_to_seq.filter(|&s| s > 0),
        ],
    )?;
    let message_id = tx.last_insert_rowid();

    tx.execute(
        "INSERT INTO history_receipts (
            channel_id, author_id, client_message_id, message_id, message_seq,
            payload_hash, deleted_reason, deleted_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL)",
        params![
            channel_id,
            member_id,
            &client_message_id,
            message_id,
            seq,
            &payload_hash,
        ],
    )?;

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

    let message = MessageRecord {
        message_id,
        channel_id,
        seq,
        author_id: Some(member_id),
        client_message_id,
        body,
        created_at_ms: now_ms,
        edited_at_ms: None,
        reply_to_seq: reply_to_seq.filter(|&s| s > 0),
        expires_at_ms: message_expires_at(now_ms, cfg.retention_secs),
        attachments,
        reactions: Vec::new(),
    };
    let storage = build_storage_summary(&tx, &cfg)?;
    tx.commit()?;

    Ok(json!({
        "message": message,
        "deduplicated": false,
        "storage": storage,
    }))
}

fn exec_get_receipt(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    client_message_id: String,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    validate_client_id(&client_message_id, "client_message_id")?;

    let cfg = load_config(&tx)?;
    let cutoff = cfg
        .retention_secs
        .and_then(|secs| expiry_cutoff_ms(now_ms, secs));

    let Some((message_id, seq, deleted_reason, deleted_at_ms)) = tx
        .query_row(
            "SELECT message_id, message_seq, deleted_reason, deleted_at_ms
             FROM history_receipts
             WHERE channel_id = ?1 AND author_id = ?2 AND client_message_id = ?3",
            params![channel_id, member_id, &client_message_id],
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

    if let Some(message) = load_message_by_id(&tx, message_id, cfg.retention_secs)? {
        if let Some(cutoff_ms) = cutoff
            && message.created_at_ms <= cutoff_ms
        {
            let expired_at_ms = message.expires_at_ms.unwrap_or(now_ms);
            return Ok(json!({
                "status": "deleted",
                "channel_id": channel_id,
                "client_message_id": client_message_id,
                "message_id": message_id,
                "seq": message.seq,
                "reason": "expired",
                "deleted_at_ms": expired_at_ms,
            }));
        }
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

#[allow(clippy::too_many_arguments)]
fn exec_sync(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    after_seq: Option<i64>,
    before_seq: Option<i64>,
    after_change_seq: Option<i64>,
    limit: Option<usize>,
    now_ms: i64,
) -> Result<Value> {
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
    let cleanup_due: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM history_messages WHERE created_at_ms <= ?1)
         OR EXISTS (SELECT 1 FROM history_uploads WHERE state='staging' AND expires_at_ms <= ?2)
         OR EXISTS (SELECT 1 FROM history_uploads WHERE state='staging' AND member_id IS NULL)",
        params![cutoff, now_ms],
        |row| row.get(0),
    )?;
    if cleanup_due {
        // Reopen as a writer rather than upgrading a potentially stale WAL
        // snapshot. Reauthorize and reload retention in the new transaction.
        drop(tx);
        tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        authorize_channel(&tx, token, channel_id)?;
        cfg = load_config(&tx)?;
        purge_expired_and_stale(&tx, &cfg, now_ms)?;
    }

    let (latest_seq, current_change_seq, compacted_change_seq) =
        load_channel_cursors(&tx, channel_id)?;
    let policy = build_policy(&tx, &cfg)?;

    let backward = before_seq.is_some() && after_seq.is_none();
    let fetch_limit = (limit + 1) as i64;
    let candidate_ids: Vec<i64> = if backward {
        let b = before_seq.unwrap_or(i64::MAX);
        let mut stmt = tx.prepare(
            "SELECT id FROM history_messages
             WHERE channel_id = ?1 AND seq < ?2
             ORDER BY seq DESC
             LIMIT ?3",
        )?;
        stmt.query_map(params![channel_id, b, fetch_limit], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?
    } else if let Some(b) = before_seq {
        let a = after_seq.unwrap_or(0);
        let mut stmt = tx.prepare(
            "SELECT id FROM history_messages
             WHERE channel_id = ?1 AND seq > ?2 AND seq < ?3
             ORDER BY seq ASC
             LIMIT ?4",
        )?;
        stmt.query_map(params![channel_id, a, b, fetch_limit], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?
    } else {
        let a = after_seq.unwrap_or(0);
        let mut stmt = tx.prepare(
            "SELECT id FROM history_messages
             WHERE channel_id = ?1 AND seq > ?2
             ORDER BY seq ASC
             LIMIT ?3",
        )?;
        stmt.query_map(params![channel_id, a, fetch_limit], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?
    };

    let mut has_more = candidate_ids.len() > limit;
    let selected_ids = &candidate_ids[..candidate_ids.len().min(limit)];

    // Measure exact response envelope overhead against MAX_RESPONSE_JSON_BYTES
    // (128 KiB minus 64-byte reserve for the caller's outer JSON wrapper).
    let skeleton = json!({
        "channel_id": channel_id,
        "server_time_ms": now_ms,
        "latest_seq": latest_seq,
        "current_change_seq": current_change_seq,
        "snapshot_required": false,
        "has_more": true,
        "next_after_seq": latest_seq,
        "next_before_seq": latest_seq,
        "has_more_deletions": true,
        "next_change_seq": current_change_seq,
        "messages": [],
        "deletions": [],
        "policy": &policy,
    });
    let base_len = serde_json::to_vec(&skeleton)?.len();
    let byte_budget = MAX_RESPONSE_JSON_BYTES
        .saturating_sub(base_len)
        .saturating_sub(64);
    let mut used_budget: usize = 0;

    let mut messages: Vec<MessageRecord> = Vec::with_capacity(selected_ids.len());
    for &msg_id in selected_ids {
        let Some(msg) = load_message_by_id(&tx, msg_id, cfg.retention_secs)? else {
            continue;
        };
        let item_len = serde_json::to_vec(&msg)?.len() + 1;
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

    // Build deletion replay if caller supplied `after_change_seq`.
    let mut snapshot_required = false;
    let mut deletions: Vec<DeletionRecord> = Vec::new();
    let mut has_more_deletions = false;

    if let Some(cursor) = after_change_seq {
        if cursor < compacted_change_seq || cursor > current_change_seq {
            snapshot_required = true;
        } else {
            let del_fetch_limit = (MAX_DELETIONS_PER_SYNC + 1) as i64;
            let mut stmt = tx.prepare(
                "SELECT change_seq, message_id, message_seq, reason, deleted_at_ms
                 FROM history_deletions
                 WHERE channel_id = ?1 AND change_seq > ?2
                 ORDER BY change_seq ASC
                 LIMIT ?3",
            )?;
            let candidates = stmt
                .query_map(params![channel_id, cursor, del_fetch_limit], |r| {
                    Ok(DeletionRecord {
                        change_seq: r.get(0)?,
                        message_id: r.get(1)?,
                        seq: r.get(2)?,
                        reason: r.get(3)?,
                        deleted_at_ms: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            has_more_deletions = candidates.len() > MAX_DELETIONS_PER_SYNC;
            for del in candidates.into_iter().take(MAX_DELETIONS_PER_SYNC) {
                let item_len = serde_json::to_vec(&del)?.len() + 1;
                if used_budget + item_len > byte_budget {
                    has_more_deletions = true;
                    break;
                }
                used_budget += item_len;
                deletions.push(del);
            }
        }
    }

    tx.commit()?;

    // Construct final response and enforce exact serialized byte ceiling
    // (`<= MAX_WIRE_JSON_BYTES - 64`) by trimming items if ever needed.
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
            deletions
                .last()
                .map(|d| d.change_seq)
                .or(after_change_seq)
                .unwrap_or(0)
        } else {
            current_change_seq
        };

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
            "policy": &policy,
        });

        let actual_len = serde_json::to_vec(&response)?.len();
        if actual_len <= MAX_RESPONSE_JSON_BYTES {
            return Ok(response);
        }
        if !deletions.is_empty() {
            deletions.pop();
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
            return Ok(response);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_start_upload(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    client_upload_id: Option<String>,
    filename: String,
    content_type: String,
    size_bytes: u64,
    sha256: Option<String>,
    inline: bool,
    width: Option<u32>,
    height: Option<u32>,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;

    if let Some(ref cid) = client_upload_id {
        validate_client_id(cid, "client_upload_id")?;
    }
    validate_filename(&filename)?;
    let normalized_ct = validate_and_normalize_content_type(&content_type, inline)?;
    validate_i64_u64(size_bytes, "size_bytes")?;
    if inline && size_bytes == 0 {
        return deny(Denied::InvalidInput("empty_inline_image"));
    }
    if width == Some(0) || height == Some(0) {
        return deny(Denied::InvalidInput("dimensions"));
    }
    let normalized_sha = match sha256 {
        Some(ref hex) => Some(validate_and_normalize_sha256(hex)?),
        None => None,
    };

    let cfg = load_config(&tx)?;
    purge_expired_and_stale(&tx, &cfg, now_ms)?;

    if size_bytes > cfg.max_file_bytes {
        return deny(Denied::FileTooLarge);
    }

    // Idempotent start_upload if `client_upload_id` matches an active staging upload.
    if let Some(ref cid) = client_upload_id
        && let Some((existing, expires_at_ms)) = tx
            .query_row(
                "SELECT id, filename, content_type, size_bytes, received_bytes,
                        expected_sha256, inline_image, width, height, expires_at_ms
                 FROM history_uploads
                 WHERE channel_id = ?1 AND member_id = ?2
                   AND client_upload_id = ?3 AND state = 'staging'",
                params![channel_id, member_id, cid],
                |r| {
                    Ok((
                        StagedUpload {
                            id: r.get(0)?,
                            filename: r.get(1)?,
                            content_type: r.get(2)?,
                            size_bytes: i64_to_u64(r.get(3)?)?,
                            received_bytes: i64_to_u64(r.get(4)?)?,
                            expected_sha256: r.get(5)?,
                            inline: r.get::<_, i64>(6)? != 0,
                            width: r.get::<_, Option<i64>>(7)?.map(i64_to_u32).transpose()?,
                            height: r.get::<_, Option<i64>>(8)?.map(i64_to_u32).transpose()?,
                        },
                        r.get::<_, i64>(9)?,
                    ))
                },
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
            return deny(Denied::Conflict("client_upload_id_mismatch"));
        }
        let storage = build_storage_summary(&tx, &cfg)?;
        tx.commit()?;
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
        return deny(Denied::Conflict("too_many_staged_uploads"));
    }
    let total_staging: i64 = tx.query_row(
        "SELECT COUNT(*) FROM history_uploads WHERE state = 'staging'",
        [],
        |r| r.get(0),
    )?;
    if total_staging >= MAX_TOTAL_STAGING_UPLOADS {
        return deny(Denied::Conflict("too_many_staged_uploads"));
    }

    // Reserve the full declared `size_bytes` upfront against `max_total_bytes` so concurrent
    // uploads cannot oversubscribe server storage.
    let (used_bytes, reserved_bytes) = storage_usage(&tx)?;
    let projected = (used_bytes as u128) + (reserved_bytes as u128) + (size_bytes as u128);
    if projected > cfg.max_total_bytes as u128 {
        return deny(Denied::InsufficientSpace);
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
    tx.commit()?;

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

fn exec_upload_chunk(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    upload_id: String,
    offset: u64,
    data_b64: String,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;

    validate_object_id(&upload_id, "upload_id")?;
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
    purge_expired_and_stale(&tx, &cfg, now_ms)?;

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
        return deny(Denied::NotFound);
    };

    if state != "staging" {
        return deny(Denied::Conflict("upload_already_committed"));
    }

    let end_offset = offset
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| anyhow!(Denied::InvalidInput("offset")))?;
    if end_offset > size_bytes {
        return deny(Denied::Conflict("exceeds_declared_size"));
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
                tx.commit()?;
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
            _ => return deny(Denied::Conflict("chunk_mismatch")),
        }
    }

    if offset != received_bytes {
        return deny(Denied::Conflict("unexpected_offset"));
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

    tx.commit()?;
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

fn exec_abort_upload(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    upload_id: String,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    validate_object_id(&upload_id, "upload_id")?;

    let cfg = load_config(&tx)?;
    purge_expired_and_stale(&tx, &cfg, now_ms)?;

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
            return deny(Denied::Conflict("upload_already_committed"));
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
    tx.commit()?;
    Ok(json!({
        "upload_id": upload_id,
        "channel_id": channel_id,
        "aborted": aborted,
        "released_bytes": released_bytes,
        "storage": storage,
    }))
}

fn exec_download_chunk(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    attachment_id: String,
    offset: u64,
    max_bytes: Option<usize>,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let _member_id = authorize_channel(&tx, token, channel_id)?;

    validate_object_id(&attachment_id, "attachment_id")?;
    validate_i64_u64(offset, "offset")?;
    let max_bytes = match max_bytes {
        None => MAX_CHUNK_BYTES,
        Some(0) => return deny(Denied::InvalidInput("max_bytes")),
        Some(n) if n > MAX_CHUNK_BYTES => return deny(Denied::PayloadTooLarge),
        Some(n) => n,
    };

    let cfg = load_config(&tx)?;
    let Some((
        upload_id,
        filename,
        content_type,
        size_bytes,
        sha256,
        inline,
        width,
        height,
        created_at_ms,
    )) = tx
        .query_row(
            "SELECT a.upload_id, a.filename, a.content_type, a.size_bytes, a.sha256,
                    a.inline_image, a.width, a.height, m.created_at_ms
             FROM history_attachments a
             JOIN history_messages m ON m.id = a.message_id
             WHERE a.id = ?1 AND a.channel_id = ?2",
            params![&attachment_id, channel_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    i64_to_u64(r.get(3)?)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)? != 0,
                    r.get::<_, Option<i64>>(6)?.map(i64_to_u32).transpose()?,
                    r.get::<_, Option<i64>>(7)?.map(i64_to_u32).transpose()?,
                    r.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()?
    else {
        return deny(Denied::NotFound);
    };

    if let Some(cutoff_ms) = cfg
        .retention_secs
        .and_then(|secs| expiry_cutoff_ms(now_ms, secs))
        && created_at_ms <= cutoff_ms
    {
        return deny(Denied::Expired);
    }

    if offset > size_bytes {
        return deny(Denied::InvalidInput("offset"));
    }

    let remaining = size_bytes - offset;
    let want = (remaining.min(max_bytes as u64)) as usize;
    let mut out = Vec::with_capacity(want);

    if want > 0 {
        let end = offset + want as u64;
        // O(log N) seek to the first chunk covering `offset`.
        let start_chunk_offset: Option<i64> = tx
            .query_row(
                "SELECT byte_offset FROM history_chunks
                 WHERE upload_id = ?1 AND byte_offset <= ?2
                 ORDER BY byte_offset DESC
                 LIMIT 1",
                params![&upload_id, offset as i64],
                |r| r.get(0),
            )
            .optional()?;
        let start_chunk_offset = start_chunk_offset
            .ok_or_else(|| anyhow!("corrupt attachment storage: missing starting chunk"))?;

        let mut stmt = tx.prepare(
            "SELECT byte_offset, data FROM history_chunks
             WHERE upload_id = ?1 AND byte_offset >= ?2 AND byte_offset < ?3
             ORDER BY byte_offset ASC",
        )?;
        let mut rows = stmt.query(params![&upload_id, start_chunk_offset, end as i64])?;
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
    }

    let next_offset = offset + out.len() as u64;
    let eof = next_offset >= size_bytes;
    let data_b64 = BASE64.encode(&out);

    let response = json!({
        "attachment_id": attachment_id,
        "channel_id": channel_id,
        "filename": filename,
        "content_type": content_type,
        "inline": inline,
        "width": width,
        "height": height,
        "sha256": sha256,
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

fn exec_delete_message(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    message_id: i64,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;

    let cfg = load_config(&tx)?;
    purge_expired_and_stale(&tx, &cfg, now_ms)?;

    let Some((seq, author_id, body_bytes)) = tx
        .query_row(
            "SELECT seq, author_id, body_bytes
             FROM history_messages
             WHERE id = ?1 AND channel_id = ?2",
            params![message_id, channel_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    i64_to_u64(r.get(2)?)?,
                ))
            },
        )
        .optional()?
    else {
        return deny(Denied::NotFound);
    };

    if author_id != Some(member_id) && !crate::accounts::is_moderator_or_owner(&tx, member_id)? {
        return deny(Denied::Forbidden);
    }

    let attachment_bytes = delete_message_rows(&tx, message_id)?;
    let freed_bytes = body_bytes.saturating_add(attachment_bytes);

    mark_receipt_deleted(&tx, channel_id, message_id, "deleted", now_ms)?;
    let change_seq = record_deletion(&tx, channel_id, message_id, seq, "deleted", now_ms)?;

    let storage = build_storage_summary(&tx, &cfg)?;
    tx.commit()?;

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

fn exec_edit_message(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    message_id: i64,
    body: String,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    validate_body(&body)?;
    if body.trim().is_empty() {
        return deny(Denied::InvalidInput("empty_message"));
    }
    let cfg = load_config(&tx)?;
    purge_expired_and_stale(&tx, &cfg, now_ms)?;
    let Some(author_id) = tx
        .query_row(
            "SELECT author_id FROM history_messages WHERE id = ?1 AND channel_id = ?2",
            params![message_id, channel_id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
    else {
        return deny(Denied::NotFound);
    };
    if author_id != Some(member_id) {
        return deny(Denied::Forbidden);
    }
    let body_bytes = body.len() as i64;
    tx.execute(
        "UPDATE history_messages SET body = ?1, body_bytes = ?2, edited_at_ms = ?3 WHERE id = ?4",
        params![&body, body_bytes, now_ms, message_id],
    )?;
    let message = load_message_by_id(&tx, message_id, cfg.retention_secs)?
        .ok_or_else(|| anyhow!("edited message missing"))?;
    tx.commit()?;
    Ok(json!({"message": message}))
}

fn exec_toggle_reaction(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    message_id: i64,
    emoji: String,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let member_id = authorize_channel(&tx, token, channel_id)?;
    let clean = emoji.trim();
    if clean.is_empty()
        || clean.len() > 48
        || clean.chars().any(|c| c.is_control())
    {
        return deny(Denied::InvalidInput("emoji"));
    }
    let cfg = load_config(&tx)?;
    purge_expired_and_stale(&tx, &cfg, now_ms)?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM history_messages WHERE id = ?1 AND channel_id = ?2)",
        params![message_id, channel_id],
        |r| r.get(0),
    )?;
    if !exists {
        return deny(Denied::NotFound);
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
            return deny(Denied::Conflict("reaction_limit"));
        }
        tx.execute(
            "INSERT OR IGNORE INTO history_reactions(channel_id, message_id, member_id, emoji)
             VALUES (?1, ?2, ?3, ?4)",
            params![channel_id, message_id, member_id, clean],
        )?;
    }
    let reactions = load_reactions(&tx, message_id)?;
    tx.commit()?;
    Ok(json!({
        "channel_id": channel_id,
        "message_id": message_id,
        "emoji": clean,
        "added": added,
        "reactions": reactions,
    }))
}

fn exec_get_policy(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    now_ms: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let _member_id = authorize_channel(&tx, token, channel_id)?;
    let cfg = load_config(&tx)?;
    let policy = build_policy(&tx, &cfg)?;
    Ok(json!({
        "channel_id": channel_id,
        "server_time_ms": now_ms,
        "policy": policy,
    }))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn load_config(tx: &Transaction<'_>) -> Result<ConfigRow> {
    tx.query_row(
        "SELECT max_file_bytes, max_total_bytes, retention_secs,
                upload_ttl_secs, warning_threshold_percent, policy_version
         FROM history_config WHERE id = 1",
        [],
        |r| {
            let retention: Option<i64> = r.get(2)?;
            let warn_pct: i64 = r.get(4)?;
            Ok(ConfigRow {
                max_file_bytes: i64_to_u64(r.get(0)?)?,
                max_total_bytes: i64_to_u64(r.get(1)?)?,
                retention_secs: retention.map(i64_to_u64).transpose()?,
                upload_ttl_secs: i64_to_u64(r.get(3)?)?,
                warning_threshold_percent: u8::try_from(warn_pct)
                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(4, warn_pct))?,
                policy_version: r.get(5)?,
            })
        },
    )
    .map_err(Into::into)
}

fn storage_usage(tx: &Transaction<'_>) -> Result<(u64, u64)> {
    let (used, reserved) = tx.query_row(
        "SELECT committed,reserved FROM history_usage WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((i64_to_u64(used)?, i64_to_u64(reserved)?))
}

fn physical_db_bytes(db: &Connection) -> Result<(u64, u64)> {
    let page_size = i64_to_u64(db.query_row("PRAGMA page_size", [], |r| r.get(0))?)?;
    let page_count = i64_to_u64(db.query_row("PRAGMA page_count", [], |r| r.get(0))?)?;
    let freelist_count = i64_to_u64(db.query_row("PRAGMA freelist_count", [], |r| r.get(0))?)?;
    Ok((
        page_count.saturating_mul(page_size),
        freelist_count.saturating_mul(page_size),
    ))
}

fn compute_storage_warning(
    used_bytes: u64,
    reserved_bytes: u64,
    max_total_bytes: u64,
    warning_threshold_percent: u8,
) -> bool {
    let total = (used_bytes as u128) + (reserved_bytes as u128);
    if max_total_bytes == 0 {
        return total > 0;
    }
    total * 100 >= (max_total_bytes as u128) * (warning_threshold_percent as u128)
}

fn build_policy(tx: &Transaction<'_>, cfg: &ConfigRow) -> Result<Policy> {
    let (used_bytes, reserved_bytes) = storage_usage(tx)?;
    let storage_warning = compute_storage_warning(
        used_bytes,
        reserved_bytes,
        cfg.max_total_bytes,
        cfg.warning_threshold_percent,
    );
    Ok(Policy {
        max_file_bytes: cfg.max_file_bytes,
        max_total_bytes: cfg.max_total_bytes,
        max_chunk_bytes: MAX_CHUNK_BYTES,
        max_message_body_bytes: MAX_MESSAGE_BODY_BYTES,
        max_attachments_per_message: MAX_ATTACHMENTS_PER_MESSAGE,
        retention_secs: cfg.retention_secs,
        upload_ttl_secs: cfg.upload_ttl_secs,
        warning_threshold_percent: cfg.warning_threshold_percent,
        policy_version: cfg.policy_version,
        used_bytes,
        reserved_bytes,
        storage_warning,
    })
}

fn build_storage_summary(tx: &Transaction<'_>, cfg: &ConfigRow) -> Result<StorageSummary> {
    let (used_bytes, reserved_bytes) = storage_usage(tx)?;
    let storage_warning = compute_storage_warning(
        used_bytes,
        reserved_bytes,
        cfg.max_total_bytes,
        cfg.warning_threshold_percent,
    );
    Ok(StorageSummary {
        used_bytes,
        reserved_bytes,
        max_total_bytes: cfg.max_total_bytes,
        max_file_bytes: cfg.max_file_bytes,
        storage_warning,
    })
}

fn ensure_channel_state(tx: &Transaction<'_>, channel_id: i64) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO history_channel_state (
            channel_id, next_seq, next_change_seq, compacted_change_seq
         ) VALUES (?1, 1, 1, 0)",
        [channel_id],
    )?;
    Ok(())
}

fn allocate_next_seq(tx: &Transaction<'_>, channel_id: i64) -> Result<i64> {
    ensure_channel_state(tx, channel_id)?;
    let seq: i64 = tx.query_row(
        "SELECT next_seq FROM history_channel_state WHERE channel_id = ?1",
        [channel_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE history_channel_state SET next_seq = next_seq + 1 WHERE channel_id = ?1",
        [channel_id],
    )?;
    Ok(seq)
}

fn load_channel_cursors(tx: &Transaction<'_>, channel_id: i64) -> Result<(i64, i64, i64)> {
    match tx
        .query_row(
            "SELECT next_seq - 1, next_change_seq - 1, compacted_change_seq
             FROM history_channel_state
             WHERE channel_id = ?1",
            [channel_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?
    {
        Some(cursors) => Ok(cursors),
        None => Ok((0, 0, 0)),
    }
}

fn load_reactions(tx: &Transaction<'_>, message_id: i64) -> Result<Vec<ReactionSummary>> {
    let mut stmt = tx.prepare(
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

fn load_message_by_id(
    tx: &Transaction<'_>,
    message_id: i64,
    retention_secs: Option<u64>,
) -> Result<Option<MessageRecord>> {
    let Some((
        channel_id,
        seq,
        author_id,
        client_message_id,
        body,
        created_at_ms,
        edited_at_ms,
        reply_to_seq,
    )) = tx
        .query_row(
            "SELECT channel_id, seq, author_id, client_message_id, body, created_at_ms, edited_at_ms, reply_to_seq
             FROM history_messages
             WHERE id = ?1",
            [message_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };

    let mut stmt = tx.prepare(
        "SELECT id, filename, content_type, size_bytes, sha256, inline_image, width, height
         FROM history_attachments
         WHERE message_id = ?1
         ORDER BY position ASC",
    )?;
    let attachments = stmt
        .query_map([message_id], |r| {
            Ok(AttachmentRecord {
                attachment_id: r.get(0)?,
                filename: r.get(1)?,
                content_type: r.get(2)?,
                size_bytes: i64_to_u64(r.get(3)?)?,
                sha256: r.get(4)?,
                inline: r.get::<_, i64>(5)? != 0,
                width: r.get::<_, Option<i64>>(6)?.map(i64_to_u32).transpose()?,
                height: r.get::<_, Option<i64>>(7)?.map(i64_to_u32).transpose()?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let reactions = load_reactions(tx, message_id)?;
    Ok(Some(MessageRecord {
        message_id,
        channel_id,
        seq,
        author_id,
        client_message_id,
        body,
        created_at_ms,
        edited_at_ms,
        reply_to_seq,
        expires_at_ms: message_expires_at(created_at_ms, retention_secs),
        attachments,
        reactions,
    }))
}

/// Delete a message, its attachments, and underlying upload/chunk rows; returns attachment bytes freed.
fn delete_message_rows(tx: &Transaction<'_>, message_id: i64) -> Result<u64> {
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

fn mark_receipt_deleted(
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

fn record_deletion(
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

fn purge_expired_and_stale(
    tx: &Transaction<'_>,
    cfg: &ConfigRow,
    now_ms: i64,
) -> Result<PurgeStats> {
    let mut stats = PurgeStats {
        expired_messages: 0,
        reclaimed_uploads: 0,
        freed_payload_bytes: 0,
    };

    // 1. Reclaim stale or orphaned staging uploads and their chunks.
    let (stale_count, stale_bytes): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0)
         FROM history_uploads
         WHERE state = 'staging' AND (expires_at_ms <= ?1 OR member_id IS NULL)",
        [now_ms],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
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

    // 2. Purge messages expired under the active age-based retention policy (if configured).
    let Some(cutoff_ms) = cfg
        .retention_secs
        .and_then(|secs| expiry_cutoff_ms(now_ms, secs))
    else {
        return Ok(stats);
    };

    loop {
        let expired: Vec<(i64, i64, i64, u64)> = {
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, seq, body_bytes
             FROM history_messages
             WHERE created_at_ms <= ?1
             ORDER BY created_at_ms, id LIMIT 256",
            )?;
            stmt.query_map([cutoff_ms], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, i64_to_u64(r.get(3)?)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };

        if expired.is_empty() {
            break;
        }
        for (msg_id, channel_id, seq, body_bytes) in expired {
            let att_bytes = delete_message_rows(tx, msg_id)?;
            mark_receipt_deleted(tx, channel_id, msg_id, "expired", now_ms)?;
            record_deletion(tx, channel_id, msg_id, seq, "expired", now_ms)?;
            stats.expired_messages = stats.expired_messages.saturating_add(1);
            stats.freed_payload_bytes = stats
                .freed_payload_bytes
                .saturating_add(body_bytes)
                .saturating_add(att_bytes);
        }
    }

    Ok(stats)
}

/// Stream chunks one at a time from SQLite to verify exact contiguous byte coverage and compute
/// SHA-256 without loading the whole file into memory.
fn verify_and_hash_upload_chunks(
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
    Ok(hex_encode(digest.as_ref()))
}

fn expiry_cutoff_ms(now_ms: i64, retention_secs: u64) -> Option<i64> {
    let retention_ms = (retention_secs as i128).saturating_mul(1000);
    let cutoff = (now_ms as i128).checked_sub(retention_ms)?;
    if cutoff < i64::MIN as i128 {
        None
    } else {
        Some(cutoff.min(i64::MAX as i128) as i64)
    }
}

fn message_expires_at(created_at_ms: i64, retention_secs: Option<u64>) -> Option<i64> {
    let secs = retention_secs?;
    let retention_ms = (secs as i128).saturating_mul(1000);
    let exp = (created_at_ms as i128).saturating_add(retention_ms);
    Some(exp.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

fn upload_expires_at(now_ms: i64, upload_ttl_secs: u64) -> i64 {
    let ttl_ms = (upload_ttl_secs as i128).saturating_mul(1000);
    (now_ms as i128)
        .saturating_add(ttl_ms)
        .clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn compute_payload_hash(body: &str, upload_ids: &[String]) -> String {
    let mut ctx = DigestContext::new(&SHA256);
    ctx.update(b"noise/history/msg/v1");
    ctx.update(&(body.len() as u64).to_le_bytes());
    ctx.update(body.as_bytes());
    ctx.update(&(upload_ids.len() as u64).to_le_bytes());
    for id in upload_ids {
        ctx.update(&(id.len() as u64).to_le_bytes());
        ctx.update(id.as_bytes());
    }
    hex_encode(ctx.finish().as_ref())
}

fn random_hex_id() -> Result<String> {
    let mut bytes = [0u8; OBJECT_ID_RANDOM_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("random generation failed"))?;
    Ok(hex_encode(&bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn validate_i64_u64(val: u64, field: &'static str) -> Result<()> {
    if val > i64::MAX as u64 {
        return deny(Denied::InvalidInput(field));
    }
    Ok(())
}

fn i64_to_u64(val: i64) -> rusqlite::Result<u64> {
    u64::try_from(val).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, val))
}

fn i64_to_u32(val: i64) -> rusqlite::Result<u32> {
    u32::try_from(val).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, val))
}

fn validate_client_id(id: &str, field: &'static str) -> Result<()> {
    if id.is_empty()
        || id.len() > MAX_CLIENT_ID_BYTES
        || !id.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return deny(Denied::InvalidInput(field));
    }
    Ok(())
}

fn validate_object_id(id: &str, field: &'static str) -> Result<()> {
    if id.is_empty()
        || id.len() > MAX_OBJECT_ID_BYTES
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return deny(Denied::InvalidInput(field));
    }
    Ok(())
}

fn validate_body(body: &str) -> Result<()> {
    if body.len() > MAX_MESSAGE_BODY_BYTES {
        return deny(Denied::PayloadTooLarge);
    }
    if body.contains('\0') {
        return deny(Denied::InvalidInput("body"));
    }
    let json_len = serde_json::to_string(body)?.len();
    if json_len > MAX_MESSAGE_BODY_JSON_BYTES {
        return deny(Denied::PayloadTooLarge);
    }
    Ok(())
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
