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

mod announcements;
mod messages;
mod read_state;
mod schema;
mod sync;
mod uploads;

pub use announcements::{
    LIVE_EVENT_QUIET_MS, LiveStart, VoiceRow, announce_join, announce_live, announce_live_outside,
    close_open_voice_activity, voice_activity_schema, write_voice_row,
};
pub(crate) use announcements::{
    announce_join_in_tx, announce_live_outside_with_commit, announce_voice_invite_in_tx,
};
pub(crate) use messages::load_message_by_id;
pub use read_state::{
    ChannelReadSnapshot, READ_COUNT_CAP, fit_read_states, read_state, read_state_with_snapshot,
};
pub(crate) use read_state::read_cursors;
pub use schema::schema;
pub use uploads::{AttachmentMeta, open_attachment, read_attachment_batch};

use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use messages::{
    exec_delete_message, exec_edit_message, exec_get_receipt, exec_list_pins,
    exec_message_context, exec_pin_message, exec_send_message, exec_toggle_reaction,
};
use read_state::{
    exec_mark_read, exec_mark_thread_read, exec_read_state, exec_set_notifications,
    exec_thread_state,
};
use sync::{exec_sync, exec_sync_inner, finalize_purge_events, purge_expired_and_stale};
use uploads::{exec_abort_upload, exec_download_chunk, exec_start_upload, exec_upload_chunk};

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

pub(super) const MAX_CHUNK_B64_LEN: usize = MAX_CHUNK_BYTES.div_ceil(3) * 4;
const MAX_MESSAGE_BODY_JSON_BYTES: usize = 64 * 1024;
const MAX_CLIENT_ID_BYTES: usize = 128;
const MAX_OBJECT_ID_BYTES: usize = 64;
pub(super) const MAX_FILENAME_BYTES: usize = 255;
pub(super) const MAX_CONTENT_TYPE_BYTES: usize = 128;
const MAX_UPLOAD_TTL_SECS: u64 = 7 * 86_400;
pub(super) const MAX_DELETIONS_PER_SYNC: usize = 200;
pub(super) const MAX_DELETION_TOMBSTONES_PER_CHANNEL: i64 = 10_000;
pub(super) const MAX_STAGING_UPLOADS_PER_MEMBER: i64 = 32;
pub(super) const MAX_TOTAL_STAGING_UPLOADS: i64 = 512;
const OBJECT_ID_RANDOM_BYTES: usize = 16;
pub(super) const MAX_PINS_PER_CHANNEL: i64 = 50;
/// The body of a pin row: charged to the payload quota like any message.
pub(super) const PIN_ROW_BODY: &str = "pinned a message";
pub(super) const MAX_LISTED_THREADS: usize = 50;
pub(super) const MAX_CONTEXT_BOUND: i64 = 25;
pub(super) const DEFAULT_CONTEXT_BOUND: i64 = 5;
pub(super) const MAX_EXPIRED_SEQS_PER_EVENT: usize = 500;
const MAX_SAFE_INTEGER: i64 = (1i64 << 53) - 1;

/// Safe raster image MIME types permitted for inline rendering.
pub(super) const INLINE_IMAGE_TYPES: &[&str] = &[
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
    ConflictDetail(&'static str, &'static str),
}

impl Denied {
    /// Structured error detail carried beside `error` on the wire (for example
    /// `"deleted"` or `"expired"` on `conflict:thread_root_gone`).
    pub fn detail(&self) -> Option<&'static str> {
        match self {
            Self::ConflictDetail(_, detail) => Some(detail),
            _ => None,
        }
    }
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
            Self::Conflict(reason) | Self::ConflictDetail(reason, _) => {
                write!(f, "conflict:{reason}")
            }
        }
    }
}

impl std::error::Error for Denied {}

pub(super) fn deny<T>(denied: Denied) -> Result<T> {
    Err(denied.into())
}

fn deserialize_some<'de, D>(deserializer: D) -> std::result::Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

/// Client wire commands handled by [`execute`].
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Atomically publish a message (text and/or completed staged uploads).
    /// Idempotent per `(channel_id, author_id, client_message_id)`.
    /// Fields are parsed dynamically so authentication and authorization always
    /// precede argument validation.
    SendMessage {
        #[serde(default)]
        channel_id: Value,
        #[serde(default, deserialize_with = "deserialize_some")]
        client_message_id: Option<Value>,
        #[serde(default, deserialize_with = "deserialize_some")]
        body: Option<Value>,
        #[serde(default, deserialize_with = "deserialize_some")]
        upload_ids: Option<Value>,
        #[serde(default, deserialize_with = "deserialize_some")]
        reply_to_seq: Option<Value>,
        #[serde(default, deserialize_with = "deserialize_some")]
        thread_root_seq: Option<Value>,
    },
    /// Pin or unpin an ordinary main-feed message in a channel.
    PinMessage {
        #[serde(default)]
        channel_id: Value,
        #[serde(default)]
        message_id: Value,
        #[serde(default)]
        pinned: Value,
    },
    /// List surviving pinned messages in a channel, newest pin first, one
    /// response-sized page at a time (`cursor`: the previous page's
    /// `next_cursor`).
    ListPins {
        #[serde(default)]
        channel_id: Value,
        #[serde(default, deserialize_with = "deserialize_some")]
        cursor: Option<Value>,
    },
    /// Advance the caller's read marker for a thread root.
    MarkThreadRead {
        #[serde(default)]
        channel_id: Value,
        #[serde(default)]
        root_seq: Value,
        #[serde(default)]
        seq: Value,
    },
    /// Read one thread's unread/mention state for the caller.
    ThreadState {
        #[serde(default)]
        channel_id: Value,
        #[serde(default)]
        root_seq: Value,
    },
    /// Load a main-feed or system message with surrounding main-feed context.
    MessageContext {
        #[serde(default)]
        channel_id: Value,
        #[serde(default)]
        seq: Value,
        #[serde(default, deserialize_with = "deserialize_some")]
        before: Option<Value>,
        #[serde(default, deserialize_with = "deserialize_some")]
        after: Option<Value>,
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
    /// Move the caller's read marker in a channel forward to `seq` (capped at
    /// the channel's latest message). A lower `seq` changes nothing.
    MarkRead { channel_id: i64, seq: i64 },
    /// The caller's read state (`read_state`) for the given channels, or for
    /// every chat channel they can read. Channels they cannot read are left
    /// out.
    ReadState {
        #[serde(default)]
        channel_ids: Option<Vec<i64>>,
    },
    /// The caller's notification level and mute for a channel.
    SetNotifications {
        channel_id: i64,
        #[serde(default)]
        level: Option<NotifyLevel>,
        #[serde(default)]
        mute: Option<Mute>,
    },
    /// Search the caller's readable history (src/search.rs).
    Search(crate::search::Query),
    /// A bounded window of messages around `seq`, for a search result older
    /// than the client keeps (src/search.rs `exec_context`).
    Context {
        channel_id: i64,
        seq: i64,
        #[serde(default)]
        before: Option<usize>,
        #[serde(default)]
        after: Option<usize>,
    },
}

/// A channel's notification level for one member. `Default` clears the
/// member's choice (the default is all messages).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyLevel {
    All,
    Mentions,
    Nothing,
    Default,
}

/// `"off"`, `"forever"` (until turned back on) or `{"minutes": n}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mute {
    Off,
    Forever,
    Minutes(u32),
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
pub(super) struct StorageSummary {
    used_bytes: u64,
    reserved_bytes: u64,
    max_total_bytes: u64,
    max_file_bytes: u64,
    storage_warning: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct AttachmentRecord {

    pub(super) attachment_id: String,
    pub(super) filename: String,
    pub(super) content_type: String,
    pub(super) size_bytes: u64,
    sha256: String,
    pub(super) inline: bool,
    pub(super) width: Option<u32>,
    pub(super) height: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ReactionSummary {
    pub(super) emoji: String,
    pub(super) count: usize,
    pub(super) member_ids: Vec<i64>,
}

/// Summary of surviving replies attached to a thread root record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadSummary {
    pub reply_count: i64,
    pub last_reply_seq: i64,
    pub last_reply_at_ms: i64,
    pub last_author_id: Option<i64>,
}

/// Pin metadata attached to a pinned message record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PinInfo {
    pub by: i64,
    pub at_ms: i64,
}

/// Post-commit summary change for a surviving thread root whose replies expired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadRootChange {
    pub root_seq: i64,
    pub thread: Option<ThreadSummary>,
}

/// Content-free retention expiry event chunk for one channel commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExpiredEvent {
    pub channel_id: i64,
    pub change_seq: i64,
    pub seqs: Vec<i64>,
    pub pins_removed: Vec<i64>,
    pub thread_roots_changed: Vec<ThreadRootChange>,
}

/// State-changing write notification committed in the same transaction as any
/// request-triggered expiry cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteEvent {
    Chat {
        channel_id: i64,
        change_seq: i64,
        clear_typing_author: Option<i64>,
        dm_route_qualified: bool,
    },
    Read {
        member_id: i64,
        channel_id: i64,
        change_seq: i64,
    },
}

/// Events produced by one committed history transaction, published in order
/// (`expired` chunks first, then `write` if present).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommittedEvents {
    pub expired: Vec<ExpiredEvent>,
    pub write: Option<WriteEvent>,
}

impl CommittedEvents {
    pub fn is_empty(&self) -> bool {
        self.expired.is_empty() && self.write.is_none()
    }
}

/// Optional synchronization hook used only by concurrency tests to pause at
/// well-defined transaction boundaries.
#[doc(hidden)]
pub type HookFn = dyn Fn(&str) + Send + Sync;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct MessageRecord {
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
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_root_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<ThreadSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned: Option<PinInfo>,
    expires_at_ms: Option<i64>,
    attachments: Vec<AttachmentRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reactions: Vec<ReactionSummary>,
    /// System rows the host posts itself (`"live"`, `"pin"`; `"join"`: a
    /// member's first arrival). Absent on ordinary messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    /// Structured detail of a system row (`"live"` or `"pin"`; `"join"`:
    /// `{ "invited_by": <member id> | null }`).
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<Value>,
}

#[derive(Debug, Clone)]
pub(super) struct ConfigRow {
    pub(super) max_file_bytes: u64,
    pub(super) max_total_bytes: u64,
    pub(super) retention_secs: Option<u64>,
    pub(super) upload_ttl_secs: u64,
    pub(super) warning_threshold_percent: u8,
    pub(super) policy_version: i64,
}

pub(super) struct StagedUpload {
    pub(super) id: String,
    pub(super) filename: String,
    pub(super) content_type: String,
    pub(super) size_bytes: u64,
    pub(super) received_bytes: u64,
    expected_sha256: Option<String>,
    pub(super) inline: bool,
    pub(super) width: Option<u32>,
    pub(super) height: Option<u32>,
}

impl StagedUpload {
    pub(super) fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            filename: r.get(1)?,
            content_type: r.get(2)?,
            size_bytes: i64_to_u64(r.get(3)?)?,
            received_bytes: i64_to_u64(r.get(4)?)?,
            expected_sha256: r.get(5)?,
            inline: r.get::<_, i64>(6)? != 0,
            width: r.get::<_, Option<i64>>(7)?.map(i64_to_u32).transpose()?,
            height: r.get::<_, Option<i64>>(8)?.map(i64_to_u32).transpose()?,
        })
    }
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
#[allow(clippy::needless_pass_by_value)] // Public API signature kept stable.
pub fn configure(db: &mut Connection, update: ConfigUpdate) -> Result<Policy> {
    configure_with_commit(db, &update, |tx, _events| {
        tx.commit()?;
        Ok(())
    })
}

/// Like [`configure`], invoking `on_commit` to commit the transaction and
/// publish any resulting retention expiry events atomically in commit order.
pub(crate) fn configure_with_commit(
    db: &mut Connection,
    update: &ConfigUpdate,
    mut on_commit: impl FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Policy> {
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

    let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;
    let expired = finalize_purge_events(&tx, &purge)?;
    let policy = build_policy(&tx, &cfg)?;
    on_commit(tx, CommittedEvents { expired, write: None })?;
    Ok(policy)
}

/// Host-only periodic maintenance helper for idle hosts and startup sweeps.
///
/// Purges age-expired messages/attachments and stale staged uploads even when no clients are
/// actively syncing, then runs `PRAGMA incremental_vacuum` (when `auto_vacuum = INCREMENTAL`)
/// and a non-blocking `PRAGMA wal_checkpoint(PASSIVE)` so freed pages are returned/reused and
/// WAL growth stays bounded. Reports both logical payload usage and physical SQLite page metrics.
pub fn maintain(db: &mut Connection) -> Result<MaintenanceReport> {
    maintain_with_commit(db, |tx, _events| {
        tx.commit()?;
        Ok(())
    })
}

/// Like [`maintain`], invoking `on_commit` to commit the retention sweep and
/// publish any resulting expiry events in commit order.
pub(crate) fn maintain_with_commit(
    db: &mut Connection,
    on_commit: impl FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<MaintenanceReport> {
    maintain_hooked(db, None, on_commit)
}

/// [`maintain_with_commit`] with test hook points around the sweep's write
/// lock: `sweep_lock_attempt` before it asks for it, `sweep_locked` once
/// held.
pub(crate) fn maintain_hooked(
    db: &mut Connection,
    hook: Option<&HookFn>,
    mut on_commit: impl FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<MaintenanceReport> {
    let now_ms = now_unix_ms();
    let (stats, used_bytes, reserved_bytes, storage_warning) = {
        if let Some(h) = hook {
            h("sweep_lock_attempt");
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(h) = hook {
            h("sweep_locked");
        }
        let cfg = load_config(&tx)?;
        let purge = purge_expired_and_stale(&tx, &cfg, now_ms)?;
        let expired = finalize_purge_events(&tx, &purge)?;
        let (used_bytes, reserved_bytes) = storage_usage(&tx)?;
        let storage_warning = compute_storage_warning(
            used_bytes,
            reserved_bytes,
            cfg.max_total_bytes,
            cfg.warning_threshold_percent,
        );
        on_commit(tx, CommittedEvents { expired, write: None })?;
        (purge.stats, used_bytes, reserved_bytes, storage_warning)
    };

    // Incrementally merge FTS5 posting lists so search latency stays flat over time.
    let _ = crate::search::merge_index(db);
    // Reclaim freed pages back to the OS if incremental auto_vacuum is enabled on this DB.
    let auto_vacuum: i64 = db.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if auto_vacuum == 2 {
        db.execute_batch("PRAGMA incremental_vacuum;")?;
    }
    // Non-blocking WAL checkpoint first; if the WAL has grown past 32 MiB
    // (~8192 4 KiB frames) or passive checkpointing is blocked above 16 MiB,
    // escalate to TRUNCATE (falling back to RESTART) so continuous readers
    // cannot starve checkpointing and balloon the WAL indefinitely.
    const WAL_TRUNCATE_FRAMES: i64 = 8_192;
    let passive = db.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    });
    if let Ok((busy, log_frames, _checkpointed)) = passive
        && (log_frames >= WAL_TRUNCATE_FRAMES || (busy != 0 && log_frames >= WAL_TRUNCATE_FRAMES / 2))
    {
        let trunc = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        });
        if matches!(trunc, Ok((busy, _, _)) if busy != 0) {
            let _ = db.query_row("PRAGMA wal_checkpoint(RESTART)", [], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            });
        }
    }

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

/// History commands that never write to SQLite (always use `Deferred` WAL
/// reads). `Command::Sync` is handled separately via [`try_sync_read_only`] so
/// it stays on the read pool unless retention/staging cleanup is due.
pub(crate) fn is_read_only(command: &Command) -> bool {
    matches!(
        command,
        Command::GetReceipt { .. }
            | Command::DownloadChunk { .. }
            | Command::ReadState { .. }
            | Command::GetPolicy { .. }
            // WP6: deferred reads only (no cleanup, no write).
            | Command::ListPins { .. }
            | Command::ThreadState { .. }
            | Command::MessageContext { .. }
            // WP5 (WP14): search and its context window read in a deferred
            // transaction and write nothing.
            | Command::Search(..)
            | Command::Context { .. }
    )
}

/// Attempts `Command::Sync` on a read-only WAL transaction. Returns `Ok(None)`
/// when retention expiry or stale upload cleanup is due so the caller can
/// re-run it on the serialized writer without ever holding a read connection
/// while waiting for SQLite's write lock.
pub(crate) fn try_sync_read_only(
    db: &mut Connection,
    session: Option<&str>,
    command: &Command,
) -> Result<Option<Value>> {
    let token = session.ok_or_else(|| anyhow!(Denied::Unauthenticated))?;
    let Command::Sync {
        channel_id,
        after_seq,
        before_seq,
        after_change_seq,
        limit,
    } = *command
    else {
        return Ok(None);
    };
    exec_sync_inner(
        db,
        token,
        channel_id,
        after_seq,
        before_seq,
        after_change_seq,
        limit,
        now_unix_ms(),
        false,
        None,
        None,
    )
}

/// Execute one authenticated client history/attachment command transactionally.
pub fn execute(db: &mut Connection, session: Option<&str>, command: Command) -> Result<Value> {
    execute_with_commit(db, session, command, None, |tx, _events| {
        tx.commit()?;
        Ok(())
    })
}

/// Execute one client history command, committing and publishing its events
/// through `on_commit` (including committed retention expiry events on error
/// or no-op outcomes).
pub(crate) fn execute_with_commit(
    db: &mut Connection,
    session: Option<&str>,
    command: Command,
    hook: Option<&HookFn>,
    on_commit: impl FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    execute_with_commit_and_pin(db, session, command, None, hook, on_commit)
}

/// Like [`execute_with_commit`], also enforcing active cross-server DM
/// secondary redirects on new ordinary sends using `local_server_pin`.
pub(crate) fn execute_with_commit_and_pin(
    db: &mut Connection,
    session: Option<&str>,
    command: Command,
    local_server_pin: Option<&crate::identity::Fingerprint>,
    hook: Option<&HookFn>,
    mut on_commit: impl FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Value> {
    let token = session.ok_or_else(|| anyhow!(Denied::Unauthenticated))?;
    let now_ms = now_unix_ms();

    match command {
        Command::SendMessage {
            channel_id,
            client_message_id,
            body,
            upload_ids,
            reply_to_seq,
            thread_root_seq,
        } => exec_send_message(
            db,
            token,
            &channel_id,
            client_message_id,
            body,
            upload_ids,
            reply_to_seq.as_ref(),
            thread_root_seq.as_ref(),
            local_server_pin,
            now_ms,
            hook,
            &mut on_commit,
        ),
        Command::PinMessage {
            channel_id,
            message_id,
            pinned,
        } => exec_pin_message(
            db,
            token,
            &channel_id,
            &message_id,
            &pinned,
            now_ms,
            hook,
            &mut on_commit,
        ),
        Command::ListPins { channel_id, cursor } => {
            exec_list_pins(db, token, &channel_id, cursor, now_ms)
        }
        Command::MarkThreadRead {
            channel_id,
            root_seq,
            seq,
        } => exec_mark_thread_read(
            db,
            token,
            &channel_id,
            &root_seq,
            &seq,
            now_ms,
            &mut on_commit,
        ),
        Command::ThreadState {
            channel_id,
            root_seq,
        } => exec_thread_state(db, token, &channel_id, &root_seq, now_ms),
        Command::MessageContext {
            channel_id,
            seq,
            before,
            after,
        } => exec_message_context(db, token, &channel_id, &seq, before, after, now_ms),
        Command::GetReceipt {
            channel_id,
            client_message_id,
        } => exec_get_receipt(db, token, channel_id, &client_message_id),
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
            hook,
            &mut on_commit,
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
            client_upload_id.as_deref(),
            &filename,
            &content_type,
            size_bytes,
            sha256.as_deref(),
            inline,
            width,
            height,
            now_ms,
            &mut on_commit,
        ),
        Command::UploadChunk {
            channel_id,
            upload_id,
            offset,
            data_b64,
        } => exec_upload_chunk(
            db,
            token,
            channel_id,
            &upload_id,
            offset,
            &data_b64,
            now_ms,
            &mut on_commit,
        ),
        Command::AbortUpload {
            channel_id,
            upload_id,
        } => exec_abort_upload(db, token, channel_id, &upload_id, now_ms, &mut on_commit),
        Command::DownloadChunk {
            channel_id,
            attachment_id,
            offset,
            max_bytes,
        } => exec_download_chunk(
            db,
            token,
            channel_id,
            &attachment_id,
            offset,
            max_bytes,
            now_ms,
        ),
        Command::DeleteMessage {
            channel_id,
            message_id,
        } => exec_delete_message(db, token, channel_id, message_id, now_ms, &mut on_commit),
        Command::EditMessage {
            channel_id,
            message_id,
            body,
        } => exec_edit_message(db, token, channel_id, message_id, &body, now_ms, &mut on_commit),
        Command::ToggleReaction {
            channel_id,
            message_id,
            emoji,
        } => exec_toggle_reaction(
            db,
            token,
            channel_id,
            message_id,
            &emoji,
            now_ms,
            &mut on_commit,
        ),
        Command::GetPolicy { channel_id } => exec_get_policy(db, token, channel_id, now_ms),
        Command::MarkRead { channel_id, seq } => {
            exec_mark_read(db, token, channel_id, seq, now_ms, &mut on_commit)
        }
        Command::ReadState { channel_ids } => exec_read_state(db, token, channel_ids, now_ms),
        Command::SetNotifications {
            channel_id,
            level,
            mute,
        } => exec_set_notifications(db, token, channel_id, level, mute, now_ms, &mut on_commit),
        Command::Search(query) => crate::search::exec_search(db, token, query, now_ms),
        Command::Context {
            channel_id,
            seq,
            before,
            after,
        } => crate::search::exec_context(db, token, channel_id, seq, before, after, now_ms),
    }
}

pub(crate) fn authorize_channel(tx: &Transaction<'_>, token: &str, channel_id: i64) -> Result<i64> {
    let member_id = crate::accounts::authenticate(tx, token)?;
    crate::accounts::require_chat_channel(tx, member_id, channel_id)?;
    Ok(member_id)
}

pub(super) fn authorize_send_channel(tx: &Transaction<'_>, token: &str, channel_id: i64) -> Result<i64> {
    let member_id = crate::accounts::authenticate(tx, token)?;
    crate::accounts::require_chat_permission(
        tx,
        member_id,
        channel_id,
        crate::accounts::PERM_SEND_MESSAGES,
    )?;
    Ok(member_id)
}

pub(super) fn authorize_readable_channel(tx: &Transaction<'_>, member_id: i64, channel_id: i64) -> Result<()> {
    let readable = crate::accounts::readable_chat_channels(tx, member_id, &[channel_id])?;
    if !readable.contains(&channel_id) {
        return deny(Denied::NotFound);
    }
    Ok(())
}

pub(super) fn is_dm_channel(tx: &Transaction<'_>, channel_id: i64) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM dm_channels WHERE channel_id = ?1)",
        [channel_id],
        |r| r.get(0),
    )?)
}

pub(super) fn parse_safe_int(value: &Value) -> Option<i64> {
    let n = value.as_number()?;
    if let Some(i) = n.as_i64() {
        (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&i).then_some(i)
    } else if let Some(u) = n.as_u64() {
        (u <= MAX_SAFE_INTEGER as u64).then_some(u as i64)
    } else if let Some(f) = n.as_f64() {
        if f.is_finite()
            && f.fract() == 0.0
            && f >= -(MAX_SAFE_INTEGER as f64)
            && f <= (MAX_SAFE_INTEGER as f64)
        {
            Some(f as i64)
        } else {
            None
        }
    } else {
        None
    }
}

pub(super) fn parse_positive_safe_int(value: &Value) -> Option<i64> {
    parse_safe_int(value).filter(|&i| i >= 1)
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

pub(super) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

pub(super) fn load_config(tx: &Transaction<'_>) -> Result<ConfigRow> {
    tx.prepare_cached(
        "SELECT max_file_bytes, max_total_bytes, retention_secs,
                upload_ttl_secs, warning_threshold_percent, policy_version
         FROM history_config WHERE id = 1",
    )?
    .query_row(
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

pub(super) fn storage_usage(tx: &Transaction<'_>) -> Result<(u64, u64)> {
    let (used, reserved) = tx
        .prepare_cached("SELECT committed,reserved FROM history_usage WHERE id=1")?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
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

pub(super) fn build_policy(tx: &Transaction<'_>, cfg: &ConfigRow) -> Result<Policy> {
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

pub(super) fn build_storage_summary(tx: &Transaction<'_>, cfg: &ConfigRow) -> Result<StorageSummary> {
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

pub(super) fn ensure_channel_state(tx: &Transaction<'_>, channel_id: i64) -> Result<()> {
    tx.prepare_cached(
        "INSERT OR IGNORE INTO history_channel_state (
            channel_id, next_seq, next_change_seq, compacted_change_seq
         ) VALUES (?1, 1, 1, 0)",
    )?
    .execute([channel_id])?;
    Ok(())
}

pub(super) fn allocate_next_seq(tx: &Transaction<'_>, channel_id: i64) -> Result<i64> {
    ensure_channel_state(tx, channel_id)?;
    let seq: i64 = tx
        .prepare_cached("SELECT next_seq FROM history_channel_state WHERE channel_id = ?1")?
        .query_row([channel_id], |r| r.get(0))?;
    tx.prepare_cached(
        "UPDATE history_channel_state SET next_seq = next_seq + 1 WHERE channel_id = ?1",
    )?
    .execute([channel_id])?;
    Ok(seq)
}

pub(super) fn load_channel_cursors(tx: &Transaction<'_>, channel_id: i64) -> Result<(i64, i64, i64)> {
    match tx
        .prepare_cached(
            "SELECT next_seq - 1, next_change_seq - 1, compacted_change_seq
             FROM history_channel_state
             WHERE channel_id = ?1",
        )?
        .query_row(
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

/// The channel's change cursor as committed now. For a `chat` event about a
/// write that committed outside [`CommittedEvents`] (room preview activity
/// rows), read on the writer right after that commit.
// Used by the host only; tests/history.rs compiles this file without it.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn channel_change_seq(db: &Connection, channel_id: i64) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT next_change_seq - 1 FROM history_channel_state WHERE channel_id = ?1",
            [channel_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0))
}

pub(super) fn current_change_seq(tx: &Transaction<'_>, channel_id: i64) -> Result<i64> {
    Ok(load_channel_cursors(tx, channel_id)?.1)
}

struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn json_byte_len<T: serde::Serialize + ?Sized>(value: &T) -> Result<usize> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

pub(super) fn expiry_cutoff_ms(now_ms: i64, retention_secs: u64) -> Option<i64> {
    let retention_ms = (retention_secs as i128).saturating_mul(1000);
    let cutoff = (now_ms as i128).checked_sub(retention_ms)?;
    if cutoff < i64::MIN as i128 {
        None
    } else {
        Some(cutoff.min(i64::MAX as i128) as i64)
    }
}

pub(super) fn message_expires_at(created_at_ms: i64, retention_secs: Option<u64>) -> Option<i64> {
    let secs = retention_secs?;
    let retention_ms = (secs as i128).saturating_mul(1000);
    let exp = (created_at_ms as i128).saturating_add(retention_ms);
    Some(exp.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

pub(super) fn random_hex_id() -> Result<String> {
    let mut bytes = [0u8; OBJECT_ID_RANDOM_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("random generation failed"))?;
    Ok(crate::hex_lower(&bytes))
}

pub(super) fn validate_i64_u64(val: u64, field: &'static str) -> Result<()> {
    if val > i64::MAX as u64 {
        return deny(Denied::InvalidInput(field));
    }
    Ok(())
}

pub(super) fn i64_to_u64(val: i64) -> rusqlite::Result<u64> {
    u64::try_from(val).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, val))
}

pub(super) fn i64_to_u32(val: i64) -> rusqlite::Result<u32> {
    u32::try_from(val).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, val))
}

pub(super) fn validate_client_id(id: &str, field: &'static str) -> Result<()> {
    if id.is_empty()
        || id.len() > MAX_CLIENT_ID_BYTES
        || !id.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return deny(Denied::InvalidInput(field));
    }
    Ok(())
}

pub(super) fn validate_object_id(id: &str, field: &'static str) -> Result<()> {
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

pub(super) fn validate_body(body: &str) -> Result<()> {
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
