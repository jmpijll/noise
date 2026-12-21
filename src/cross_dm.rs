//! Cryptographic cross-server identity binding and canonical direct-message
//! routing primitives.
//!
//! Independent Noise hosts share no global directory, account authority, or
//! server-to-server transport. Matching `display_name`, `username`, or
//! `member_id` across two hosts is untrusted and must never link or merge
//! conversations.
//!
//! Protocol guarantees:
//!
//! 1. **Origin-bound, self-certifying per-host identity binding**
//!    (`member_identities`):
//!    A member opts in on a host by requesting a short-lived, single-use
//!    challenge over the web transport (`identity_challenge`) and signing a
//!    domain-separated payload that binds this host's SPKI `server_pin`, the
//!    server-validated normalized web `origin`, the local `member_id`, the
//!    `public_key`, the `challenge`, and `issued_at`.
//!    - Binding is permitted only over web requests carrying a policy-approved
//!      `Origin` header (verified against `NOISE_WEB_ORIGINS` or literal
//!      loopback/IP `Host`); native QUIC and headerless HTTP requests cannot
//!      bypass origin verification.
//!    - Because the full proof is stored and served only to self or authorized
//!      active DM peers, clients independently verify peer proofs without
//!      trusting any host's database, and relayed challenges for a different
//!      origin/server are rejected by both the signer and the target host.
//! 2. **Deterministic cryptographic pair derivation** (`derive_pair_id`):
//!    Two verified Ed25519 public keys yield an identical 32-byte `pair_id` on
//!    every host where both people have bound their keys, regardless of local
//!    member IDs or independent local display names.
//! 3. **Home-proposed, mutually co-signed canonical DM routing** (`dm_routes`,
//!    `dm_route_proposals`, `dm_pair_epochs`):
//!    - Proposals (`propose_route` / `accept_route`) are permitted **only** on
//!      the chosen canonical home host (`canonical_server_pin == local_pin` and
//!      `canonical_channel_id == channel_id`), ensuring both participants are
//!      actually active, verified members of that exact DM pair on the home
//!      host before co-signing.
//!    - The resulting co-signed [`SignedDmRoute`] token binds `pair_id`,
//!      `canonical_server_pin`, `canonical_channel_id`, and a strictly
//!      monotonic `epoch >= 1`, and can be applied onto secondary hosts via
//!      `apply_route` (storing only opaque `server_pin` and channel ID — never
//!      remote URLs, hostnames, IPs, or remote history).
//!    - Active secondary redirects block *new* ordinary client sends via
//!      [`check_dm_send_allowed`] (after idempotent receipt lookup, so retries
//!      of already-committed sends succeed), while never blocking reads,
//!      search, legacy read markers, edits/deletes, or voice invites, and
//!      never reading or migrating existing content.
//!    - Per-pair epoch high-water marks (`dm_pair_epochs`) survive account
//!      removal/recreation, key rotation, unbinding, and break-glass clears so
//!      recreated accounts are never silently relinked and old route tokens
//!      cannot be replayed.

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest::{Context as Sha256Context, SHA256, digest},
    rand::{SecureRandom, SystemRandom},
    signature::{ED25519, UnparsedPublicKey},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::identity::Fingerprint;

/// Lifetime of a single-use identity-binding challenge (5 minutes).
pub const CHALLENGE_TTL_SECS: i64 = 300;
/// Maximum allowed difference between a client-signed `issued_at` timestamp
/// and the host's clock when binding an identity (5 minutes).
pub const MAX_CLOCK_SKEW_SECS: i64 = 300;
/// Maximum live unconsumed challenges retained per member.
pub const MAX_PENDING_CHALLENGES_PER_MEMBER: usize = 8;
/// Lifetime of a pending one-sided canonical DM route proposal (7 days).
pub const PROPOSAL_TTL_SECS: i64 = 7 * 86_400;
/// Maximum normalized origin byte length accepted in identity bindings.
pub const MAX_ORIGIN_BYTES: usize = 256;
/// Maximum JS-safe integer accepted for `epoch` and channel IDs.
pub const MAX_SAFE_INTEGER: i64 = (1i64 << 53) - 1;

/// A new signature may catch up with independent hosts, but one request must
/// never consume the entire revision space. This allows over 17 years of ten
/// changes a day. Already co-signed agreements can still sync across any gap.
pub fn plausible_route_epoch(last: i64, requested: i64) -> bool {
    requested <= last.saturating_add(65_536)
}
/// Default per-member mutating `cross_dm` rate limit: 30 writes per 60 seconds.
pub const DEFAULT_RATE_LIMIT_MAX: usize = 30;
pub const DEFAULT_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const MAX_TRACKED_RATE_LIMIT_MEMBERS: usize = 4096;

const IDENTITY_KEY_DOMAIN: &[u8] = b"noise/identity-key/v1\0";
const IDENTITY_BIND_DOMAIN: &[u8] = b"noise/identity-bind/v2\0";
const DM_PAIR_DOMAIN: &[u8] = b"noise/dm-pair/v1\0";
const DM_ROUTE_DOMAIN: &[u8] = b"noise/dm-route/v1\0";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS identity_challenges (
    challenge BLOB PRIMARY KEY CHECK (length(challenge) = 32),
    member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    origin TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_identity_challenges_member
    ON identity_challenges (member_id, expires_at);

CREATE TABLE IF NOT EXISTS member_identities (
    member_id INTEGER PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
    public_key BLOB NOT NULL UNIQUE CHECK (length(public_key) = 32),
    fingerprint TEXT NOT NULL UNIQUE,
    server_pin BLOB NOT NULL CHECK (length(server_pin) = 32),
    origin TEXT NOT NULL,
    challenge BLOB NOT NULL CHECK (length(challenge) = 32),
    issued_at INTEGER NOT NULL,
    signature BLOB NOT NULL CHECK (length(signature) = 64),
    bound_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS dm_pair_epochs (
    pair_id BLOB PRIMARY KEY CHECK (length(pair_id) = 32),
    max_epoch INTEGER NOT NULL CHECK (max_epoch >= 1),
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS dm_reciprocal_contacts (
    channel_id INTEGER PRIMARY KEY REFERENCES dm_channels(channel_id) ON DELETE CASCADE,
    a_sent_at INTEGER,
    b_sent_at INTEGER,
    qualified_at INTEGER
);

CREATE TABLE IF NOT EXISTS dm_routes (
    channel_id INTEGER PRIMARY KEY REFERENCES dm_channels(channel_id) ON DELETE CASCADE,
    pair_id BLOB NOT NULL CHECK (length(pair_id) = 32),
    key_lo BLOB NOT NULL CHECK (length(key_lo) = 32),
    key_hi BLOB NOT NULL CHECK (length(key_hi) = 32),
    canonical_server_pin BLOB CHECK (canonical_server_pin IS NULL OR length(canonical_server_pin) = 32),
    canonical_channel_id INTEGER CHECK (canonical_channel_id IS NULL OR canonical_channel_id >= 1),
    epoch INTEGER NOT NULL CHECK (epoch >= 1),
    state TEXT NOT NULL CHECK (state IN ('active', 'cleared')),
    sig_lo BLOB CHECK (sig_lo IS NULL OR length(sig_lo) = 64),
    sig_hi BLOB CHECK (sig_hi IS NULL OR length(sig_hi) = 64),
    updated_at INTEGER NOT NULL,
    updated_by INTEGER REFERENCES members(id) ON DELETE SET NULL
);
CREATE INDEX IF NOT EXISTS idx_dm_routes_pair ON dm_routes (pair_id);

CREATE TABLE IF NOT EXISTS dm_route_proposals (
    channel_id INTEGER PRIMARY KEY REFERENCES dm_channels(channel_id) ON DELETE CASCADE,
    pair_id BLOB NOT NULL CHECK (length(pair_id) = 32),
    proposer_member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    proposer_public_key BLOB NOT NULL CHECK (length(proposer_public_key) = 32),
    canonical_server_pin BLOB NOT NULL CHECK (length(canonical_server_pin) = 32),
    canonical_channel_id INTEGER NOT NULL CHECK (canonical_channel_id >= 1),
    epoch INTEGER NOT NULL CHECK (epoch >= 1),
    proposer_signature BLOB NOT NULL CHECK (length(proposer_signature) = 64),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
";

/// Stable domain errors returned by cross-server DM identity and routing calls.
/// Display strings never echo untrusted user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denied {
    Unauthenticated,
    Forbidden,
    NotFound,
    InvalidInput(&'static str),
    Conflict(&'static str),
    /// New ordinary sends to this DM channel are blocked on this host because
    /// both participants mutually routed active messages to
    /// `(canonical_server_pin, canonical_channel_id)`.
    DmRedirected {
        canonical_server_pin: String,
        canonical_channel_id: i64,
        epoch: i64,
        pair_id: String,
    },
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("unauthenticated"),
            Self::Forbidden => f.write_str("forbidden"),
            Self::NotFound => f.write_str("not_found"),
            Self::InvalidInput(field) => write!(f, "invalid_input:{field}"),
            Self::Conflict(reason) => write!(f, "conflict:{reason}"),
            Self::DmRedirected { .. } => f.write_str("conflict:dm_redirected"),
        }
    }
}

impl std::error::Error for Denied {}

/// Per-member rate-limit denial for mutating `cross_dm` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimited {
    pub retry_after_ms: u64,
}

impl fmt::Display for RateLimited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("rate_limited")
    }
}

impl std::error::Error for RateLimited {}

/// Sliding-window per-member rate limiter for mutating `cross_dm` operations.
pub struct RateLimiter {
    max_ops: usize,
    window: Duration,
    history: HashMap<i64, VecDeque<Instant>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(DEFAULT_RATE_LIMIT_MAX, DEFAULT_RATE_LIMIT_WINDOW)
    }
}

impl RateLimiter {
    pub fn new(max_ops: usize, window: Duration) -> Self {
        Self {
            max_ops: max_ops.max(1),
            window,
            history: HashMap::new(),
        }
    }

    pub fn admit(&mut self, member_id: i64, now: Instant) -> Result<()> {
        if self.history.len() >= MAX_TRACKED_RATE_LIMIT_MEMBERS
            && !self.history.contains_key(&member_id)
        {
            self.history.retain(|_, q| {
                while q
                    .front()
                    .is_some_and(|t| now.saturating_duration_since(*t) >= self.window)
                {
                    q.pop_front();
                }
                !q.is_empty()
            });
            if self.history.len() >= MAX_TRACKED_RATE_LIMIT_MEMBERS
                && let Some(evict) = self
                    .history
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied())
                    .map(|(k, _)| *k)
            {
                self.history.remove(&evict);
            }
        }
        let q = self.history.entry(member_id).or_default();
        while q
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= self.window)
        {
            q.pop_front();
        }
        if q.len() >= self.max_ops {
            let retry_after_ms = q
                .front()
                .map(|oldest| {
                    self.window
                        .saturating_sub(now.saturating_duration_since(*oldest))
                        .as_millis() as u64
                })
                .unwrap_or(1_000)
                .max(1);
            return Err(RateLimited { retry_after_ms }.into());
        }
        q.push_back(now);
        Ok(())
    }
}

fn deny<T>(denied: Denied) -> Result<T> {
    Err(denied.into())
}

/// Wire commands dispatched under `area: "cross_dm"`.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Request a short-lived single-use challenge bound to this host's SPKI
    /// pin, validated web origin, and caller member ID.
    /// Permitted only on web requests with a policy-approved `Origin` header.
    IdentityChallenge,
    /// Bind a user-held Ed25519 public key to the caller's membership using
    /// the signed origin-bound challenge proof.
    /// Permitted only on web requests whose policy-approved `Origin` header
    /// matches both `origin` and the issued challenge's `origin`.
    BindIdentity {
        public_key: String,
        origin: String,
        challenge: String,
        issued_at: i64,
        signature: String,
        #[serde(default)]
        replace: bool,
    },
    /// Remove the caller's portable identity binding on this host and clear
    /// active DM routes tied to it (preserving epochs against replay).
    UnbindIdentity,
    /// Read the caller's own portable identity binding status on this host.
    IdentityStatus,
    /// Read the DM peer's self-certifying identity proof ONLY for an existing
    /// authorized DM channel where both participants are active.
    PeerIdentity { channel_id: i64 },
    /// Propose this host (and this DM channel) as the canonical home for the
    /// verified DM pair at `epoch`. Rejected unless `canonical_server_pin`
    /// matches this host and `canonical_channel_id == channel_id`.
    ProposeRoute {
        channel_id: i64,
        canonical_server_pin: String,
        canonical_channel_id: i64,
        epoch: i64,
        signature: String,
    },
    /// Counter-sign the peer's pending home proposal on this host, activating
    /// the co-signed route and returning the portable [`SignedDmRoute`].
    AcceptRoute { channel_id: i64, signature: String },
    /// Decline or cancel a pending route proposal on this DM channel.
    DeclineRoute { channel_id: i64 },
    /// Apply a complete mutually co-signed [`SignedDmRoute`] token onto an
    /// authorized DM channel (typically on a secondary host, idempotently).
    ApplyRoute {
        channel_id: i64,
        route: SignedDmRoute,
    },
    /// Break-glass local decoupling: clear any active route and pending
    /// proposal on this DM channel while retaining the epoch high-water mark.
    ClearRoute { channel_id: i64 },
    /// Query current routing state and pending proposal for one DM channel.
    GetRoute { channel_id: i64 },
    /// List routing state for all of the caller's DMs that have an active
    /// route, cleared epoch history, or pending proposal.
    ListRoutes,
}

/// Commands that only read from SQLite and can run on the host's WAL read pool.
pub fn is_read_only(command: &Command) -> bool {
    matches!(
        command,
        Command::IdentityStatus
            | Command::PeerIdentity { .. }
            | Command::GetRoute { .. }
            | Command::ListRoutes
    )
}

/// Result of executing a `cross_dm::Command`, including any DM channels whose
/// routing state changed (so the host can emit DM-scoped `dm_route` events).
pub struct ExecutionOutcome {
    pub value: Value,
    pub changed_channels: Vec<i64>,
}

/// A short-lived, single-use Proof-of-Possession challenge issued by a host
/// for a specific authenticated member and policy-approved web origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityChallenge {
    /// 32-byte random challenge encoded as unpadded base64url.
    pub challenge: String,
    /// This host's 64-character lowercase hex SPKI fingerprint.
    pub server_pin: String,
    /// Normalized web origin (`scheme://host[:port]`) approved by web policy.
    pub origin: String,
    /// Caller's host-local member ID bound into the signature payload.
    pub member_id: i64,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Self-certifying Ed25519 proof binding a portable public key to one
/// `(server_pin, origin, member_id)` tuple.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityProof {
    /// 32-byte Ed25519 public key (unpadded base64url).
    pub public_key: String,
    /// Domain-separated SHA-256 fingerprint of `public_key` (64 lowercase hex).
    pub fingerprint: String,
    /// Host SPKI pin (64 lowercase hex) bound into the signature.
    pub server_pin: String,
    /// Normalized web origin (`scheme://host[:port]`) bound into the signature.
    pub origin: String,
    /// Host-local member ID bound into the signature.
    pub member_id: i64,
    /// 32-byte server challenge (unpadded base64url) bound into the signature.
    pub challenge: String,
    /// Unix timestamp (seconds) signed by the client.
    pub issued_at: i64,
    /// 64-byte Ed25519 signature (unpadded base64url).
    pub signature: String,
}

/// Result of cryptographically verifying that two member proofs from two
/// distinct hosts belong to the same Ed25519 identity key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossServerPeerMatch {
    pub public_key: String,
    pub fingerprint: String,
    pub member_a: i64,
    pub member_b: i64,
}

/// Effective routing role of a DM channel on the queried host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteRole {
    /// No active cross-server route; the DM operates independently on this host.
    Local,
    /// This host is the mutually agreed canonical write host for the pair.
    Canonical,
    /// Another host `(canonical_server_pin, canonical_channel_id)` is the
    /// mutually agreed canonical write host; new ordinary sends on this host
    /// are blocked while existing history stays readable here.
    Redirect,
}

/// Portable, host-independent co-signed canonical DM route token.
///
/// Keys and signatures are ordered lexicographically by raw 32-byte public key
/// (`key_lo < key_hi`), so the exact same object verifies identically on every
/// host and client regardless of host-local member IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedDmRoute {
    /// 64-character lowercase hex pair ID derived from `(key_lo, key_hi)`.
    pub pair_id: String,
    /// Lexicographically smaller 32-byte Ed25519 public key (base64url).
    pub key_lo: String,
    /// Lexicographically larger 32-byte Ed25519 public key (base64url).
    pub key_hi: String,
    /// Opaque 64-character lowercase hex SPKI pin of the chosen canonical host.
    pub canonical_server_pin: String,
    /// DM channel ID of this verified pair on the canonical home host.
    pub canonical_channel_id: i64,
    /// Strictly monotonic route epoch (`>= 1`).
    pub epoch: i64,
    /// 64-byte Ed25519 signature by `key_lo` (base64url).
    pub sig_lo: String,
    /// 64-byte Ed25519 signature by `key_hi` (base64url).
    pub sig_hi: String,
}

/// Pending one-sided route proposal waiting for the DM peer's counter-signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteProposal {
    pub channel_id: i64,
    pub pair_id: String,
    pub proposer_member_id: i64,
    pub proposer_public_key: String,
    pub canonical_server_pin: String,
    pub canonical_channel_id: i64,
    pub epoch: i64,
    pub proposer_signature: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Current canonical routing state of one DM channel on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmRouteStatus {
    pub channel_id: i64,
    /// True only once both DM participants have sent each other at least one
    /// real ordinary DM message (`kind IS NULL`) on this server. Persists
    /// even if message history later expires or is deleted.
    pub reciprocal_contact: bool,
    pub role: RouteRole,
    pub active_route: Option<SignedDmRoute>,
    pub last_epoch: i64,
    pub pending_proposal: Option<RouteProposal>,
    pub deduplicated: bool,
}

/// Create cross-server DM identity and routing tables (idempotent) and
/// backfill `dm_reciprocal_contacts` for any existing DMs with genuine two-way
/// ordinary message history.
/// Assumes `accounts::schema(db)` has already created `members` and `dm_channels`.
pub fn schema(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(SCHEMA)?;
    // Upgrade tolerance if an intermediate dev DB created tables prior to
    // adding `origin` or `canonical_channel_id`.
    if !column_exists(&tx, "identity_challenges", "origin")? {
        tx.execute_batch("ALTER TABLE identity_challenges ADD COLUMN origin TEXT NOT NULL DEFAULT '';")?;
    }
    if !column_exists(&tx, "member_identities", "origin")? {
        tx.execute_batch("ALTER TABLE member_identities ADD COLUMN origin TEXT NOT NULL DEFAULT '';")?;
    }
    if !column_exists(&tx, "dm_routes", "canonical_channel_id")? {
        tx.execute_batch(
            "ALTER TABLE dm_routes ADD COLUMN canonical_channel_id INTEGER
                 CHECK (canonical_channel_id IS NULL OR canonical_channel_id >= 1);",
        )?;
    }
    if !column_exists(&tx, "dm_route_proposals", "canonical_channel_id")? {
        tx.execute_batch(
            "ALTER TABLE dm_route_proposals ADD COLUMN canonical_channel_id INTEGER
                 NOT NULL DEFAULT 1 CHECK (canonical_channel_id >= 1);",
        )?;
    }
    // Backfill reciprocal DM contact qualification from existing ordinary
    // DM history (`kind IS NULL`, excluding voice invites and system rows).
    if table_exists(&tx, "history_messages")? {
        tx.execute_batch(
            "INSERT INTO dm_reciprocal_contacts (channel_id, a_sent_at, b_sent_at, qualified_at)
             SELECT
                 d.channel_id,
                 MIN(CASE WHEN m.author_id = d.member_a THEN m.created_at_ms / 1000 END),
                 MIN(CASE WHEN m.author_id = d.member_b THEN m.created_at_ms / 1000 END),
                 CASE
                     WHEN MIN(CASE WHEN m.author_id = d.member_a THEN m.created_at_ms / 1000 END) IS NOT NULL
                      AND MIN(CASE WHEN m.author_id = d.member_b THEN m.created_at_ms / 1000 END) IS NOT NULL
                     THEN MAX(
                         MIN(CASE WHEN m.author_id = d.member_a THEN m.created_at_ms / 1000 END),
                         MIN(CASE WHEN m.author_id = d.member_b THEN m.created_at_ms / 1000 END)
                     )
                     ELSE NULL
                 END
             FROM dm_channels d
             JOIN history_messages m
               ON m.channel_id = d.channel_id
              AND m.kind IS NULL
              AND m.author_id IN (d.member_a, d.member_b)
             GROUP BY d.channel_id, d.member_a, d.member_b
             ON CONFLICT(channel_id) DO UPDATE SET
                 a_sent_at = COALESCE(dm_reciprocal_contacts.a_sent_at, excluded.a_sent_at),
                 b_sent_at = COALESCE(dm_reciprocal_contacts.b_sent_at, excluded.b_sent_at),
                 qualified_at = COALESCE(
                     dm_reciprocal_contacts.qualified_at,
                     CASE
                         WHEN COALESCE(dm_reciprocal_contacts.a_sent_at, excluded.a_sent_at) IS NOT NULL
                          AND COALESCE(dm_reciprocal_contacts.b_sent_at, excluded.b_sent_at) IS NOT NULL
                         THEN MAX(
                             COALESCE(dm_reciprocal_contacts.a_sent_at, excluded.a_sent_at),
                             COALESCE(dm_reciprocal_contacts.b_sent_at, excluded.b_sent_at)
                         )
                         ELSE NULL
                     END
                 );",
        )?;
    }
    tx.commit()?;
    Ok(())
}

// ------------------------------------------------------------------ crypto --

/// Normalize a web origin (`scheme://host[:port]`, lowercase, default `:80` /
/// `:443` stripped, no path/slash/credentials, bounded to [`MAX_ORIGIN_BYTES`]).
/// Uses the exact same rules as [`crate::web::normalize_origin`].
pub fn normalize_origin(value: &str) -> Option<String> {
    let norm = crate::web::normalize_origin(value)?;
    (norm.len() <= MAX_ORIGIN_BYTES).then_some(norm)
}

fn require_normalized_origin(value: &str) -> Result<String> {
    let Some(norm) = normalize_origin(value) else {
        return deny(Denied::InvalidInput("origin"));
    };
    if norm != value {
        return deny(Denied::InvalidInput("origin"));
    }
    Ok(norm)
}

/// Encode bytes as unpadded base64url.
pub fn encode_b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decode an unpadded base64url string of exact decoded length 32.
pub fn decode_b64_32(input: &str, field: &'static str) -> Result<[u8; 32]> {
    let raw = URL_SAFE_NO_PAD
        .decode(input)
        .map_err(|_| anyhow::Error::from(Denied::InvalidInput(field)))?;
    raw.try_into()
        .map_err(|_| anyhow::Error::from(Denied::InvalidInput(field)))
}

/// Decode an unpadded base64url string of exact decoded length 64.
pub fn decode_b64_64(input: &str, field: &'static str) -> Result<[u8; 64]> {
    let raw = URL_SAFE_NO_PAD
        .decode(input)
        .map_err(|_| anyhow::Error::from(Denied::InvalidInput(field)))?;
    raw.try_into()
        .map_err(|_| anyhow::Error::from(Denied::InvalidInput(field)))
}

fn parse_pin_field(pin: &str, field: &'static str) -> Result<Fingerprint> {
    crate::invite::parse_pin(pin).map_err(|_| anyhow::Error::from(Denied::InvalidInput(field)))
}

fn validate_positive_safe_int(value: i64, field: &'static str) -> Result<i64> {
    if !(1..=MAX_SAFE_INTEGER).contains(&value) {
        return deny(Denied::InvalidInput(field));
    }
    Ok(value)
}

/// Domain-separated SHA-256 fingerprint of an Ed25519 identity public key.
pub fn identity_fingerprint(public_key: &[u8; 32]) -> Fingerprint {
    let mut ctx = Sha256Context::new(&SHA256);
    ctx.update(IDENTITY_KEY_DOMAIN);
    ctx.update(public_key);
    let out = ctx.finish();
    let mut fp = [0u8; 32];
    fp.copy_from_slice(out.as_ref());
    fp
}

/// Lowercase 64-hex string form of [`identity_fingerprint`].
pub fn identity_fingerprint_hex(public_key: &[u8; 32]) -> String {
    crate::hex_lower(&identity_fingerprint(public_key))
}

/// Canonical byte string signed by a user's Ed25519 identity key to bind
/// `public_key` to `(server_pin, origin, member_id)` using `challenge`.
///
/// Exact byte layout (`139 + origin.len()` bytes):
/// - `"noise/identity-bind/v2\0"` (23 bytes)
/// - `server_pin` (32 bytes, raw SHA-256 SPKI fingerprint)
/// - `(origin.len() as u32).to_be_bytes()` (4 bytes)
/// - `origin.as_bytes()` (`origin.len()` UTF-8 bytes; normalized `scheme://host[:port]`)
/// - `member_id.to_be_bytes()` (8 bytes, `i64` big-endian)
/// - `public_key` (32 bytes, raw Ed25519 public key)
/// - `challenge` (32 bytes, raw server nonce)
/// - `issued_at.to_be_bytes()` (8 bytes, `i64` big-endian Unix seconds)
pub fn binding_signing_bytes(
    server_pin: &Fingerprint,
    origin: &str,
    member_id: i64,
    public_key: &[u8; 32],
    challenge: &[u8; 32],
    issued_at: i64,
) -> Vec<u8> {
    let origin_bytes = origin.as_bytes();
    let origin_len = u32::try_from(origin_bytes.len()).expect("origin length fits in u32");
    let mut msg =
        Vec::with_capacity(IDENTITY_BIND_DOMAIN.len() + 32 + 4 + origin_bytes.len() + 8 + 32 + 32 + 8);
    msg.extend_from_slice(IDENTITY_BIND_DOMAIN);
    msg.extend_from_slice(server_pin);
    msg.extend_from_slice(&origin_len.to_be_bytes());
    msg.extend_from_slice(origin_bytes);
    msg.extend_from_slice(&member_id.to_be_bytes());
    msg.extend_from_slice(public_key);
    msg.extend_from_slice(challenge);
    msg.extend_from_slice(&issued_at.to_be_bytes());
    msg
}

/// Verify a self-certifying [`IdentityProof`] against an expected host
/// `server_pin`, optional expected normalized `origin`, and local `member_id`.
///
/// When `expected_origin` is `Some(orig)`, `proof.origin` must exactly equal
/// the normalized `orig`. When `None`, `proof.origin` must still be a valid
/// normalized `http(s)://...` origin signed under `expected_server_pin`.
pub fn verify_binding_proof(
    proof: &IdentityProof,
    expected_server_pin: &Fingerprint,
    expected_origin: Option<&str>,
    expected_member_id: i64,
) -> Result<()> {
    let pubkey = decode_b64_32(&proof.public_key, "public_key")?;
    let challenge = decode_b64_32(&proof.challenge, "challenge")?;
    let sig = decode_b64_64(&proof.signature, "signature")?;
    let proof_pin = parse_pin_field(&proof.server_pin, "server_pin")?;
    let proof_origin = require_normalized_origin(&proof.origin)?;

    if !bool::from(proof_pin.ct_eq(expected_server_pin)) {
        return deny(Denied::InvalidInput("server_pin"));
    }
    if let Some(exp_orig) = expected_origin {
        let Some(norm_exp) = normalize_origin(exp_orig) else {
            return deny(Denied::InvalidInput("origin"));
        };
        if proof_origin != norm_exp {
            return deny(Denied::InvalidInput("origin"));
        }
    }
    if proof.member_id != expected_member_id {
        return deny(Denied::InvalidInput("member_id"));
    }
    let expected_fp = identity_fingerprint_hex(&pubkey);
    if proof.fingerprint != expected_fp {
        return deny(Denied::InvalidInput("fingerprint"));
    }

    let msg = binding_signing_bytes(
        expected_server_pin,
        &proof_origin,
        expected_member_id,
        &pubkey,
        &challenge,
        proof.issued_at,
    );
    UnparsedPublicKey::new(&ED25519, &pubkey)
        .verify(&msg, &sig)
        .map_err(|_| anyhow::Error::from(Denied::InvalidInput("signature")))
}

/// Derive the canonical 32-byte `pair_id` and lexicographically ordered keys
/// `(key_lo, key_hi)` for two distinct Ed25519 identity public keys.
pub fn derive_pair_id(
    key_a: &[u8; 32],
    key_b: &[u8; 32],
) -> Result<([u8; 32], [u8; 32], [u8; 32])> {
    if bool::from(key_a.ct_eq(key_b)) {
        return deny(Denied::InvalidInput("public_key"));
    }
    let (key_lo, key_hi) = if key_a < key_b {
        (*key_a, *key_b)
    } else {
        (*key_b, *key_a)
    };
    let mut ctx = Sha256Context::new(&SHA256);
    ctx.update(DM_PAIR_DOMAIN);
    ctx.update(&key_lo);
    ctx.update(&key_hi);
    let out = ctx.finish();
    let mut pair_id = [0u8; 32];
    pair_id.copy_from_slice(out.as_ref());
    Ok((pair_id, key_lo, key_hi))
}

/// Canonical fixed-length byte string (98 bytes) signed by both participants'
/// Ed25519 identity keys to agree on a canonical DM home host and channel at
/// `epoch`:
///
/// `"noise/dm-route/v1\0" (18) || pair_id (32) || canonical_server_pin (32) || canonical_channel_id_be64 (8) || epoch_be64 (8)`
pub fn route_signing_bytes(
    pair_id: &[u8; 32],
    canonical_server_pin: &Fingerprint,
    canonical_channel_id: i64,
    epoch: i64,
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(DM_ROUTE_DOMAIN.len() + 32 + 32 + 8 + 8);
    msg.extend_from_slice(DM_ROUTE_DOMAIN);
    msg.extend_from_slice(pair_id);
    msg.extend_from_slice(canonical_server_pin);
    msg.extend_from_slice(&canonical_channel_id.to_be_bytes());
    msg.extend_from_slice(&epoch.to_be_bytes());
    msg
}

/// Verify one participant's Ed25519 signature over a DM route payload.
pub fn verify_route_signature(
    public_key: &[u8; 32],
    pair_id: &[u8; 32],
    canonical_server_pin: &Fingerprint,
    canonical_channel_id: i64,
    epoch: i64,
    signature: &[u8; 64],
) -> Result<()> {
    validate_positive_safe_int(canonical_channel_id, "canonical_channel_id")?;
    validate_positive_safe_int(epoch, "epoch")?;
    let msg = route_signing_bytes(pair_id, canonical_server_pin, canonical_channel_id, epoch);
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&msg, signature)
        .map_err(|_| anyhow::Error::from(Denied::InvalidInput("signature")))
}

/// Verify a complete co-signed [`SignedDmRoute`] token offline (both Ed25519
/// signatures, canonical key ordering, positive IDs/epoch, and derived
/// `pair_id`).
pub fn verify_signed_route(route: &SignedDmRoute) -> Result<()> {
    validate_positive_safe_int(route.canonical_channel_id, "canonical_channel_id")?;
    validate_positive_safe_int(route.epoch, "epoch")?;
    let key_lo = decode_b64_32(&route.key_lo, "key_lo")?;
    let key_hi = decode_b64_32(&route.key_hi, "key_hi")?;
    if key_lo >= key_hi {
        return deny(Denied::InvalidInput("key_order"));
    }
    let sig_lo = decode_b64_64(&route.sig_lo, "sig_lo")?;
    let sig_hi = decode_b64_64(&route.sig_hi, "sig_hi")?;
    let canonical_pin = parse_pin_field(&route.canonical_server_pin, "canonical_server_pin")?;
    let claimed_pair = parse_pin_field(&route.pair_id, "pair_id")?;

    let (expected_pair, _, _) = derive_pair_id(&key_lo, &key_hi)?;
    if !bool::from(claimed_pair.ct_eq(&expected_pair)) {
        return deny(Denied::InvalidInput("pair_id"));
    }

    verify_route_signature(
        &key_lo,
        &expected_pair,
        &canonical_pin,
        route.canonical_channel_id,
        route.epoch,
        &sig_lo,
    )?;
    verify_route_signature(
        &key_hi,
        &expected_pair,
        &canonical_pin,
        route.canonical_channel_id,
        route.epoch,
        &sig_hi,
    )?;
    Ok(())
}

/// Verify that two self-certifying member proofs obtained from two distinct
/// pinned hosts prove control of the exact same Ed25519 identity key.
///
/// Ignores display names, usernames, and member IDs completely.
pub fn verify_cross_server_match(
    proof_a: &IdentityProof,
    expected_pin_a: &Fingerprint,
    expected_origin_a: Option<&str>,
    proof_b: &IdentityProof,
    expected_pin_b: &Fingerprint,
    expected_origin_b: Option<&str>,
) -> Result<CrossServerPeerMatch> {
    if bool::from(expected_pin_a.ct_eq(expected_pin_b)) {
        return deny(Denied::InvalidInput("same_server"));
    }
    verify_binding_proof(proof_a, expected_pin_a, expected_origin_a, proof_a.member_id)?;
    verify_binding_proof(proof_b, expected_pin_b, expected_origin_b, proof_b.member_id)?;
    let key_a = decode_b64_32(&proof_a.public_key, "public_key")?;
    let key_b = decode_b64_32(&proof_b.public_key, "public_key")?;
    if !bool::from(key_a.ct_eq(&key_b)) {
        return deny(Denied::Conflict("identity_mismatch"));
    }
    Ok(CrossServerPeerMatch {
        public_key: proof_a.public_key.clone(),
        fingerprint: proof_a.fingerprint.clone(),
        member_a: proof_a.member_id,
        member_b: proof_b.member_id,
    })
}

/// Compute a deterministic per-message deduplication key from
/// `(author_public_key, client_message_id)`.
pub fn cross_server_message_dedupe_key(
    author_public_key: &[u8; 32],
    client_message_id: &str,
) -> String {
    let mut input = Vec::with_capacity(24 + 32 + client_message_id.len());
    input.extend_from_slice(b"noise/dm-msg-dedupe/v1\0");
    input.extend_from_slice(author_public_key);
    input.extend_from_slice(client_message_id.as_bytes());
    crate::hex_lower(digest(&SHA256, &input).as_ref())
}

// ------------------------------------------------------------------ command --

/// Execute one authenticated `cross_dm::Command` against `db`.
/// `approved_origin` must be `Some(normalized_origin)` captured from the web
/// policy after validating `Origin` against configured `NOISE_WEB_ORIGINS` (or
/// literal loopback/IP `Host`); native QUIC and headerless HTTP requests pass
/// `None` and are refused for `IdentityChallenge` and `BindIdentity`.
pub fn execute(
    db: &mut Connection,
    session: Option<&str>,
    local_server_pin: &Fingerprint,
    approved_origin: Option<&str>,
    command: Command,
) -> Result<ExecutionOutcome> {
    execute_at(
        db,
        session,
        local_server_pin,
        approved_origin,
        command,
        now_secs(),
    )
}

/// Deterministic-clock version of [`execute`].
pub fn execute_at(
    db: &mut Connection,
    session: Option<&str>,
    local_server_pin: &Fingerprint,
    approved_origin: Option<&str>,
    command: Command,
    now: i64,
) -> Result<ExecutionOutcome> {
    let token =
        session.ok_or_else(|| anyhow::Error::from(crate::accounts::Denied::Unauthenticated))?;
    match command {
        Command::IdentityStatus => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let member_id = crate::accounts::authenticate(&tx, token)?;
            let identity = get_member_identity(&tx, member_id)?;
            Ok(ExecutionOutcome {
                value: json!({
                    "bound": identity.is_some(),
                    "server_pin": crate::invite::format_pin(local_server_pin),
                    "member_id": member_id,
                    "identity": identity,
                }),
                changed_channels: Vec::new(),
            })
        }
        Command::PeerIdentity { channel_id } => {
            validate_positive_safe_int(channel_id, "channel_id")?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let actor = crate::accounts::authenticate(&tx, token)?;
            let (_, _, peer_id) = require_dm_participant(&tx, actor, channel_id)?;
            if !member_is_active(&tx, peer_id)? {
                return deny(Denied::NotFound);
            }
            if !is_reciprocal_dm_contact(&tx, channel_id)? {
                // Identical response regardless of whether peer has bound an identity.
                return Ok(ExecutionOutcome {
                    value: json!({
                        "channel_id": channel_id,
                        "peer_id": peer_id,
                        "server_pin": crate::invite::format_pin(local_server_pin),
                        "reciprocal_contact": false,
                        "identity": Value::Null,
                        "pair_id": Value::Null,
                    }),
                    changed_channels: Vec::new(),
                });
            }
            let peer_identity = get_member_identity(&tx, peer_id)?;
            let pair_id = match (
                load_member_public_key(&tx, actor)?,
                load_member_public_key(&tx, peer_id)?,
            ) {
                (Some(a), Some(b)) => derive_pair_id(&a, &b)
                    .ok()
                    .map(|(p, _, _)| crate::hex_lower(&p)),
                _ => None,
            };
            Ok(ExecutionOutcome {
                value: json!({
                    "channel_id": channel_id,
                    "peer_id": peer_id,
                    "server_pin": crate::invite::format_pin(local_server_pin),
                    "reciprocal_contact": true,
                    "identity": peer_identity,
                    "pair_id": pair_id,
                }),
                changed_channels: Vec::new(),
            })
        }
        Command::GetRoute { channel_id } => {
            validate_positive_safe_int(channel_id, "channel_id")?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let actor = crate::accounts::authenticate(&tx, token)?;
            let status = get_dm_route_at(&tx, actor, channel_id, local_server_pin, now)?;
            Ok(ExecutionOutcome {
                value: serde_json::to_value(status)?,
                changed_channels: Vec::new(),
            })
        }
        Command::ListRoutes => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let actor = crate::accounts::authenticate(&tx, token)?;
            let routes = list_dm_routes_at(&tx, actor, local_server_pin, now)?;
            Ok(ExecutionOutcome {
                value: json!({ "routes": routes }),
                changed_channels: Vec::new(),
            })
        }
        Command::IdentityChallenge => {
            let actor = crate::accounts::authenticate(db, token)?;
            let Some(web_origin) = approved_origin else {
                return deny(Denied::Conflict("web_origin_required"));
            };
            let chal = issue_challenge_at(db, actor, local_server_pin, web_origin, now)?;
            Ok(ExecutionOutcome {
                value: serde_json::to_value(chal)?,
                changed_channels: Vec::new(),
            })
        }
        Command::BindIdentity {
            public_key,
            origin,
            challenge,
            issued_at,
            signature,
            replace,
        } => {
            let actor = crate::accounts::authenticate(db, token)?;
            let Some(web_origin) = approved_origin else {
                return deny(Denied::Conflict("web_origin_required"));
            };
            let claimed_origin = require_normalized_origin(&origin)?;
            let approved_norm = require_normalized_origin(web_origin)?;
            if claimed_origin != approved_norm {
                return deny(Denied::InvalidInput("origin"));
            }
            let (proof, changed_channels) = bind_identity_inner(
                db,
                actor,
                local_server_pin,
                &approved_norm,
                &public_key,
                &challenge,
                issued_at,
                &signature,
                replace,
                now,
            )?;
            Ok(ExecutionOutcome {
                value: serde_json::to_value(proof)?,
                changed_channels,
            })
        }
        Command::UnbindIdentity => {
            let actor = crate::accounts::authenticate(db, token)?;
            let (unbound, changed_channels) = unbind_identity_inner(db, actor, now)?;
            Ok(ExecutionOutcome {
                value: json!({ "unbound": unbound }),
                changed_channels,
            })
        }
        Command::ProposeRoute {
            channel_id,
            canonical_server_pin,
            canonical_channel_id,
            epoch,
            signature,
        } => {
            validate_positive_safe_int(channel_id, "channel_id")?;
            let actor = crate::accounts::authenticate(db, token)?;
            let prop = propose_route_at(
                db,
                actor,
                channel_id,
                local_server_pin,
                &canonical_server_pin,
                canonical_channel_id,
                epoch,
                &signature,
                now,
            )?;
            Ok(ExecutionOutcome {
                value: serde_json::to_value(prop)?,
                changed_channels: vec![channel_id],
            })
        }
        Command::AcceptRoute {
            channel_id,
            signature,
        } => {
            validate_positive_safe_int(channel_id, "channel_id")?;
            let actor = crate::accounts::authenticate(db, token)?;
            let status =
                accept_route_at(db, actor, channel_id, local_server_pin, &signature, now)?;
            Ok(ExecutionOutcome {
                value: serde_json::to_value(status)?,
                changed_channels: vec![channel_id],
            })
        }
        Command::DeclineRoute { channel_id } => {
            validate_positive_safe_int(channel_id, "channel_id")?;
            let actor = crate::accounts::authenticate(db, token)?;
            let declined = decline_route_proposal(db, actor, channel_id)?;
            Ok(ExecutionOutcome {
                value: json!({ "channel_id": channel_id, "declined": declined }),
                changed_channels: if declined { vec![channel_id] } else { Vec::new() },
            })
        }
        Command::ApplyRoute { channel_id, route } => {
            validate_positive_safe_int(channel_id, "channel_id")?;
            let actor = crate::accounts::authenticate(db, token)?;
            let status =
                apply_signed_route_at(db, actor, channel_id, local_server_pin, &route, now)?;
            let changed_channels = if status.deduplicated {
                Vec::new()
            } else {
                vec![channel_id]
            };
            Ok(ExecutionOutcome {
                value: serde_json::to_value(status)?,
                changed_channels,
            })
        }
        Command::ClearRoute { channel_id } => {
            validate_positive_safe_int(channel_id, "channel_id")?;
            let actor = crate::accounts::authenticate(db, token)?;
            let (status, changed) = clear_route_inner(db, actor, channel_id, now)?;
            Ok(ExecutionOutcome {
                value: serde_json::to_value(status)?,
                changed_channels: if changed { vec![channel_id] } else { Vec::new() },
            })
        }
    }
}

// ------------------------------------------------------------------ storage --

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn random_32() -> Result<[u8; 32]> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("OS random number generator unavailable"))?;
    Ok(bytes)
}

fn vec_to_array<const N: usize>(bytes: Vec<u8>, label: &'static str) -> Result<[u8; N]> {
    bytes
        .try_into()
        .map_err(|_| anyhow!("corrupt {label} length in store"))
}

fn table_exists(db: &Connection, table: &str) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        )?
        .query_row([table], |r| r.get(0))?)
}

fn column_exists(db: &Connection, table: &str, column: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        params![table, column],
        |r| r.get(0),
    )?)
}

fn member_is_active(db: &Connection, member_id: i64) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM members WHERE id = ?1 AND removed_at IS NULL)",
        )?
        .query_row([member_id], |r| r.get(0))?)
}

fn require_active_member(db: &Connection, member_id: i64) -> Result<()> {
    if !member_is_active(db, member_id)? {
        return deny(Denied::Unauthenticated);
    }
    Ok(())
}

/// Verify `actor_member_id` is an active participant in DM `channel_id`,
/// returning `(member_a, member_b, peer_id)`.
fn require_dm_participant(
    db: &Connection,
    actor_member_id: i64,
    channel_id: i64,
) -> Result<(i64, i64, i64)> {
    require_active_member(db, actor_member_id)?;
    let Some((member_a, member_b)) = db
        .prepare_cached("SELECT member_a, member_b FROM dm_channels WHERE channel_id = ?1")?
        .query_row([channel_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .optional()?
    else {
        return deny(Denied::NotFound);
    };
    if actor_member_id == member_a {
        Ok((member_a, member_b, member_b))
    } else if actor_member_id == member_b {
        Ok((member_a, member_b, member_a))
    } else {
        deny(Denied::NotFound)
    }
}

fn load_member_public_key(db: &Connection, member_id: i64) -> Result<Option<[u8; 32]>> {
    if !table_exists(db, "member_identities")? {
        return Ok(None);
    }
    let row: Option<Vec<u8>> = db
        .prepare_cached(
            "SELECT i.public_key
             FROM member_identities i
             JOIN members m ON m.id = i.member_id
             WHERE i.member_id = ?1 AND m.removed_at IS NULL",
        )?
        .query_row([member_id], |r| r.get(0))
        .optional()?;
    row.map(|b| vec_to_array::<32>(b, "public_key")).transpose()
}

/// Issue a short-lived, single-use identity binding challenge for `member_id`
/// bound to `server_pin` and normalized `origin`.
pub fn issue_challenge(
    db: &mut Connection,
    member_id: i64,
    server_pin: &Fingerprint,
    origin: &str,
) -> Result<IdentityChallenge> {
    issue_challenge_at(db, member_id, server_pin, origin, now_secs())
}

/// Deterministic-clock version of [`issue_challenge`].
pub fn issue_challenge_at(
    db: &mut Connection,
    member_id: i64,
    server_pin: &Fingerprint,
    origin: &str,
    now: i64,
) -> Result<IdentityChallenge> {
    let origin = require_normalized_origin(origin)?;
    let challenge = random_32()?;
    let expires_at = now.saturating_add(CHALLENGE_TTL_SECS);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_active_member(&tx, member_id)?;
    tx.execute(
        "DELETE FROM identity_challenges WHERE member_id = ?1 AND expires_at <= ?2",
        params![member_id, now],
    )?;
    let keep = i64::try_from(MAX_PENDING_CHALLENGES_PER_MEMBER.saturating_sub(1)).unwrap_or(0);
    tx.execute(
        "DELETE FROM identity_challenges
         WHERE member_id = ?1
           AND challenge NOT IN (
               SELECT challenge FROM identity_challenges
               WHERE member_id = ?1
               ORDER BY created_at DESC, expires_at DESC
               LIMIT ?2
           )",
        params![member_id, keep],
    )?;
    tx.execute(
        "INSERT INTO identity_challenges (challenge, member_id, origin, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![&challenge[..], member_id, &origin, now, expires_at],
    )?;
    tx.commit()?;
    Ok(IdentityChallenge {
        challenge: encode_b64(&challenge),
        server_pin: crate::invite::format_pin(server_pin),
        origin,
        member_id,
        created_at: now,
        expires_at,
    })
}

/// Verify and store an origin-bound Ed25519 identity binding for `member_id`,
/// consuming the single-use challenge atomically.
#[allow(clippy::too_many_arguments)]
pub fn bind_identity(
    db: &mut Connection,
    member_id: i64,
    server_pin: &Fingerprint,
    origin: &str,
    public_key_b64: &str,
    challenge_b64: &str,
    issued_at: i64,
    signature_b64: &str,
    replace: bool,
) -> Result<IdentityProof> {
    bind_identity_at(
        db,
        member_id,
        server_pin,
        origin,
        public_key_b64,
        challenge_b64,
        issued_at,
        signature_b64,
        replace,
        now_secs(),
    )
}

/// Deterministic-clock version of [`bind_identity`].
#[allow(clippy::too_many_arguments)]
pub fn bind_identity_at(
    db: &mut Connection,
    member_id: i64,
    server_pin: &Fingerprint,
    origin: &str,
    public_key_b64: &str,
    challenge_b64: &str,
    issued_at: i64,
    signature_b64: &str,
    replace: bool,
    now: i64,
) -> Result<IdentityProof> {
    bind_identity_inner(
        db,
        member_id,
        server_pin,
        origin,
        public_key_b64,
        challenge_b64,
        issued_at,
        signature_b64,
        replace,
        now,
    )
    .map(|(proof, _)| proof)
}

#[allow(clippy::too_many_arguments)]
fn bind_identity_inner(
    db: &mut Connection,
    member_id: i64,
    server_pin: &Fingerprint,
    origin: &str,
    public_key_b64: &str,
    challenge_b64: &str,
    issued_at: i64,
    signature_b64: &str,
    replace: bool,
    now: i64,
) -> Result<(IdentityProof, Vec<i64>)> {
    let origin = require_normalized_origin(origin)?;
    let pubkey = decode_b64_32(public_key_b64, "public_key")?;
    let challenge = decode_b64_32(challenge_b64, "challenge")?;
    let signature = decode_b64_64(signature_b64, "signature")?;
    let fingerprint = identity_fingerprint_hex(&pubkey);

    if (now.saturating_sub(issued_at)).abs() > MAX_CLOCK_SKEW_SECS {
        return deny(Denied::InvalidInput("issued_at"));
    }

    let proof = IdentityProof {
        public_key: encode_b64(&pubkey),
        fingerprint: fingerprint.clone(),
        server_pin: crate::invite::format_pin(server_pin),
        origin: origin.clone(),
        member_id,
        challenge: encode_b64(&challenge),
        issued_at,
        signature: encode_b64(&signature),
    };
    verify_binding_proof(&proof, server_pin, Some(&origin), member_id)?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_active_member(&tx, member_id)?;

    let stored_challenge: Option<(String, i64, i64)> = tx
        .query_row(
            "SELECT origin, created_at, expires_at FROM identity_challenges
             WHERE challenge = ?1 AND member_id = ?2",
            params![&challenge[..], member_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((chal_origin, created_at, expires_at)) = stored_challenge else {
        return deny(Denied::InvalidInput("challenge"));
    };
    if expires_at <= now {
        tx.execute(
            "DELETE FROM identity_challenges WHERE challenge = ?1",
            [&challenge[..]],
        )?;
        tx.commit()?;
        return deny(Denied::InvalidInput("challenge"));
    }
    if chal_origin != origin {
        return deny(Denied::InvalidInput("origin"));
    }
    if issued_at < created_at.saturating_sub(MAX_CLOCK_SKEW_SECS) {
        return deny(Denied::InvalidInput("issued_at"));
    }

    let other_holder: Option<(i64, bool)> = tx
        .query_row(
            "SELECT i.member_id, m.removed_at IS NULL
             FROM member_identities i
             JOIN members m ON m.id = i.member_id
             WHERE i.public_key = ?1",
            [&pubkey[..]],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut cleared_channels = Vec::new();
    match other_holder {
        Some((holder_id, true)) if holder_id != member_id => {
            return deny(Denied::Conflict("identity_key_in_use"));
        }
        Some((holder_id, false)) if holder_id != member_id => {
            tx.execute(
                "DELETE FROM member_identities WHERE member_id = ?1",
                [holder_id],
            )?;
            cleared_channels.extend(clear_member_routes_in_tx(&tx, holder_id, now)?);
        }
        _ => {}
    }

    let existing_key: Option<[u8; 32]> = tx
        .query_row(
            "SELECT public_key FROM member_identities WHERE member_id = ?1",
            [member_id],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .map(|b| vec_to_array::<32>(b, "public_key"))
        .transpose()?;

    let key_changed = match existing_key {
        Some(prev) if !bool::from(prev.ct_eq(&pubkey)) => {
            if !replace {
                return deny(Denied::Conflict("identity_already_bound"));
            }
            true
        }
        _ => false,
    };

    tx.execute(
        "DELETE FROM identity_challenges WHERE challenge = ?1",
        [&challenge[..]],
    )?;

    if key_changed {
        cleared_channels.extend(clear_member_routes_in_tx(&tx, member_id, now)?);
    }

    tx.execute(
        "INSERT INTO member_identities (
             member_id, public_key, fingerprint, server_pin, origin, challenge,
             issued_at, signature, bound_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(member_id) DO UPDATE SET
             public_key = excluded.public_key,
             fingerprint = excluded.fingerprint,
             server_pin = excluded.server_pin,
             origin = excluded.origin,
             challenge = excluded.challenge,
             issued_at = excluded.issued_at,
             signature = excluded.signature,
             bound_at = excluded.bound_at",
        params![
            member_id,
            &pubkey[..],
            &fingerprint,
            &server_pin[..],
            &origin,
            &challenge[..],
            issued_at,
            &signature[..],
            now,
        ],
    )?;

    tx.commit()?;
    cleared_channels.sort_unstable();
    cleared_channels.dedup();
    Ok((proof, cleared_channels))
}

/// Remove `member_id`'s portable identity binding on this host and clear any
/// active DM routes tied to it (preserving committed epochs against replay).
pub fn unbind_identity(db: &mut Connection, member_id: i64) -> Result<bool> {
    unbind_identity_at(db, member_id, now_secs())
}

/// Deterministic-clock version of [`unbind_identity`].
pub fn unbind_identity_at(db: &mut Connection, member_id: i64, now: i64) -> Result<bool> {
    unbind_identity_inner(db, member_id, now).map(|(removed, _)| removed)
}

fn unbind_identity_inner(
    db: &mut Connection,
    member_id: i64,
    now: i64,
) -> Result<(bool, Vec<i64>)> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_active_member(&tx, member_id)?;
    let removed = tx.execute(
        "DELETE FROM member_identities WHERE member_id = ?1",
        [member_id],
    )? > 0;
    tx.execute(
        "DELETE FROM identity_challenges WHERE member_id = ?1",
        [member_id],
    )?;
    let cleared = clear_member_routes_in_tx(&tx, member_id, now)?;
    tx.commit()?;
    Ok((removed, cleared))
}

/// Transactional cleanup hook run inside member removal / kick / ban
/// transactions so removed members never keep active bindings or routes,
/// while retaining per-pair epoch high-water marks against stale replay.
pub fn revoke_member_identity_in_tx(
    tx: &Transaction<'_>,
    member_id: i64,
    now: i64,
) -> Result<Vec<i64>> {
    if !table_exists(tx, "member_identities")? {
        return Ok(Vec::new());
    }
    tx.execute(
        "DELETE FROM member_identities WHERE member_id = ?1",
        [member_id],
    )?;
    tx.execute(
        "DELETE FROM identity_challenges WHERE member_id = ?1",
        [member_id],
    )?;
    clear_member_routes_in_tx(tx, member_id, now)
}

fn record_pair_epoch_in_tx(
    tx: &Transaction<'_>,
    pair_id: &[u8; 32],
    epoch: i64,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO dm_pair_epochs (pair_id, max_epoch, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(pair_id) DO UPDATE SET
             max_epoch = MAX(max_epoch, excluded.max_epoch),
             updated_at = excluded.updated_at",
        params![&pair_id[..], epoch, now],
    )?;
    Ok(())
}

/// Transition all active DM routes involving `member_id` to `'cleared'`
/// (retaining both channel and pair-level epochs to prevent replay of old
/// tokens) and drop any pending proposals on those DM channels.
fn clear_member_routes_in_tx(
    tx: &Transaction<'_>,
    member_id: i64,
    now: i64,
) -> Result<Vec<i64>> {
    let mut changed = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT channel_id, pair_id, epoch FROM dm_routes
             WHERE state = 'active'
               AND channel_id IN (
                   SELECT channel_id FROM dm_channels
                   WHERE member_a = ?1 OR member_b = ?1
               )",
        )?;
        let rows = stmt
            .query_map([member_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (cid, pair_vec, epoch) in rows {
            if let Ok(pair_id) = vec_to_array::<32>(pair_vec, "pair_id") {
                record_pair_epoch_in_tx(tx, &pair_id, epoch, now)?;
            }
            changed.push(cid);
        }
    }
    tx.execute(
        "UPDATE dm_routes
         SET state = 'cleared',
             canonical_server_pin = NULL,
             canonical_channel_id = NULL,
             sig_lo = NULL,
             sig_hi = NULL,
             updated_at = ?2,
             updated_by = ?1
         WHERE state = 'active'
           AND channel_id IN (
               SELECT channel_id FROM dm_channels
               WHERE member_a = ?1 OR member_b = ?1
           )",
        params![member_id, now],
    )?;
    {
        let mut stmt = tx.prepare(
            "SELECT channel_id FROM dm_route_proposals
             WHERE proposer_member_id = ?1
                OR channel_id IN (
                    SELECT channel_id FROM dm_channels
                    WHERE member_a = ?1 OR member_b = ?1
                )",
        )?;
        let prop_channels = stmt
            .query_map([member_id], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        changed.extend(prop_channels);
    }
    tx.execute(
        "DELETE FROM dm_route_proposals
         WHERE proposer_member_id = ?1
            OR channel_id IN (
                SELECT channel_id FROM dm_channels
                WHERE member_a = ?1 OR member_b = ?1
            )",
        [member_id],
    )?;
    changed.sort_unstable();
    changed.dedup();
    Ok(changed)
}

/// Read the stored self-certifying [`IdentityProof`] for an active member.
pub fn get_member_identity(db: &Connection, member_id: i64) -> Result<Option<IdentityProof>> {
    if !table_exists(db, "member_identities")? {
        return Ok(None);
    }
    let row = db
        .prepare_cached(
            "SELECT i.public_key, i.fingerprint, i.server_pin, i.origin,
                    i.challenge, i.issued_at, i.signature
             FROM member_identities i
             JOIN members m ON m.id = i.member_id
             WHERE i.member_id = ?1 AND m.removed_at IS NULL",
        )?
        .query_row([member_id], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Vec<u8>>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Vec<u8>>(6)?,
            ))
        })
        .optional()?;
    let Some((pk, fp, pin, origin, chal, issued_at, sig)) = row else {
        return Ok(None);
    };
    let pk = vec_to_array::<32>(pk, "public_key")?;
    let pin = vec_to_array::<32>(pin, "server_pin")?;
    let chal = vec_to_array::<32>(chal, "challenge")?;
    let sig = vec_to_array::<64>(sig, "signature")?;
    Ok(Some(IdentityProof {
        public_key: encode_b64(&pk),
        fingerprint: fp,
        server_pin: crate::invite::format_pin(&pin),
        origin,
        member_id,
        challenge: encode_b64(&chal),
        issued_at,
        signature: encode_b64(&sig),
    }))
}

/// Record that `author_id` sent a genuine ordinary DM message (`kind IS NULL`)
/// in `channel_id`. Once both `member_a` and `member_b` have sent at least one
/// ordinary message on this server, `qualified_at` is set permanently for this
/// `channel_id` and survives message deletion or retention expiry.
///
/// Returns `Ok(true)` ONLY on the exact transition where `qualified_at` moves
/// from `NULL` to non-`NULL` (so the host can emit a DM-scoped `dm_route`
/// event on first reciprocal qualification). No-op (`Ok(false)`) for non-DM
/// channels or databases without `dm_reciprocal_contacts`.
pub fn record_ordinary_dm_send_in_tx(
    tx: &Transaction<'_>,
    channel_id: i64,
    author_id: i64,
    sent_at_secs: i64,
) -> Result<bool> {
    if !table_exists(tx, "dm_reciprocal_contacts")? {
        return Ok(false);
    }
    let Some((member_a, member_b)) = tx
        .prepare_cached("SELECT member_a, member_b FROM dm_channels WHERE channel_id = ?1")?
        .query_row([channel_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .optional()?
    else {
        return Ok(false);
    };
    let already_qualified: bool = tx
        .prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM dm_reciprocal_contacts
                 WHERE channel_id = ?1 AND qualified_at IS NOT NULL
             )",
        )?
        .query_row([channel_id], |r| r.get(0))?;
    if author_id == member_a {
        tx.prepare_cached(
            "INSERT INTO dm_reciprocal_contacts (channel_id, a_sent_at, b_sent_at, qualified_at)
             VALUES (?1, ?2, NULL, NULL)
             ON CONFLICT(channel_id) DO UPDATE SET
                 a_sent_at = COALESCE(a_sent_at, excluded.a_sent_at),
                 qualified_at = COALESCE(
                     qualified_at,
                     CASE WHEN b_sent_at IS NOT NULL THEN ?2 ELSE NULL END
                 )",
        )?
        .execute(params![channel_id, sent_at_secs])?;
    } else if author_id == member_b {
        tx.prepare_cached(
            "INSERT INTO dm_reciprocal_contacts (channel_id, a_sent_at, b_sent_at, qualified_at)
             VALUES (?1, NULL, ?2, NULL)
             ON CONFLICT(channel_id) DO UPDATE SET
                 b_sent_at = COALESCE(b_sent_at, excluded.b_sent_at),
                 qualified_at = COALESCE(
                     qualified_at,
                     CASE WHEN a_sent_at IS NOT NULL THEN ?2 ELSE NULL END
                 )",
        )?
        .execute(params![channel_id, sent_at_secs])?;
    }
    if already_qualified {
        return Ok(false);
    }
    let now_qualified: bool = tx
        .prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM dm_reciprocal_contacts
                 WHERE channel_id = ?1 AND qualified_at IS NOT NULL
             )",
        )?
        .query_row([channel_id], |r| r.get(0))?;
    Ok(now_qualified)
}

/// Whether both participants of DM `channel_id` have sent each other at least
/// one real ordinary DM message (`kind IS NULL`) on this server.
pub fn is_reciprocal_dm_contact(db: &Connection, channel_id: i64) -> Result<bool> {
    if !table_exists(db, "dm_reciprocal_contacts")? {
        return Ok(false);
    }
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM dm_reciprocal_contacts
                 WHERE channel_id = ?1 AND qualified_at IS NOT NULL
             )",
        )?
        .query_row([channel_id], |r| r.get(0))?)
}

/// Load both DM participants' active bound keys and derive
/// `(pair_id, key_lo, key_hi, actor_key, peer_key)`.
///
/// Enforces reciprocal ordinary DM contact BEFORE reading either participant's
/// identity so unqualified DMs cannot side-channel whether a peer linked an ID.
fn require_verified_dm_pair(
    db: &Connection,
    actor_member_id: i64,
    channel_id: i64,
) -> Result<([u8; 32], [u8; 32], [u8; 32], [u8; 32], [u8; 32])> {
    let (_, _, peer_id) = require_dm_participant(db, actor_member_id, channel_id)?;
    if !member_is_active(db, peer_id)? {
        return deny(Denied::NotFound);
    }
    if !is_reciprocal_dm_contact(db, channel_id)? {
        return deny(Denied::Conflict("reciprocal_contact_required"));
    }
    let Some(actor_key) = load_member_public_key(db, actor_member_id)? else {
        return deny(Denied::Conflict("identity_required"));
    };
    let Some(peer_key) = load_member_public_key(db, peer_id)? else {
        return deny(Denied::Conflict("peer_identity_required"));
    };
    let (pair_id, key_lo, key_hi) = derive_pair_id(&actor_key, &peer_key)?;
    Ok((pair_id, key_lo, key_hi, actor_key, peer_key))
}

fn current_channel_epoch(db: &Connection, channel_id: i64) -> Result<i64> {
    Ok(db
        .prepare_cached("SELECT epoch FROM dm_routes WHERE channel_id = ?1")?
        .query_row([channel_id], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

fn current_pair_epoch(db: &Connection, pair_id: &[u8; 32]) -> Result<i64> {
    if !table_exists(db, "dm_pair_epochs")? {
        return Ok(0);
    }
    Ok(db
        .prepare_cached("SELECT max_epoch FROM dm_pair_epochs WHERE pair_id = ?1")?
        .query_row([&pair_id[..]], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

fn effective_last_epoch(
    db: &Connection,
    channel_id: i64,
    pair_id: Option<&[u8; 32]>,
) -> Result<i64> {
    let ch = current_channel_epoch(db, channel_id)?;
    let pair = match pair_id {
        Some(p) => current_pair_epoch(db, p)?,
        None => 0,
    };
    Ok(ch.max(pair))
}

/// Step 1 of home-server mutual agreement: propose **this** host and DM
/// channel as the canonical home for the verified DM pair at `epoch`, signed
/// by `actor_member_id`'s bound Ed25519 key.
///
/// Proposals are accepted ONLY on the chosen canonical home server
/// (`canonical_server_pin == local_server_pin` and
/// `canonical_channel_id == channel_id`).
#[allow(clippy::too_many_arguments)]
pub fn propose_route(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
    canonical_server_pin_hex: &str,
    canonical_channel_id: i64,
    epoch: i64,
    proposer_signature_b64: &str,
) -> Result<RouteProposal> {
    propose_route_at(
        db,
        actor_member_id,
        channel_id,
        local_server_pin,
        canonical_server_pin_hex,
        canonical_channel_id,
        epoch,
        proposer_signature_b64,
        now_secs(),
    )
}

/// Deterministic-clock version of [`propose_route`].
#[allow(clippy::too_many_arguments)]
pub fn propose_route_at(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
    canonical_server_pin_hex: &str,
    canonical_channel_id: i64,
    epoch: i64,
    proposer_signature_b64: &str,
    now: i64,
) -> Result<RouteProposal> {
    validate_positive_safe_int(channel_id, "channel_id")?;
    validate_positive_safe_int(canonical_channel_id, "canonical_channel_id")?;
    validate_positive_safe_int(epoch, "epoch")?;
    let canonical_pin = parse_pin_field(canonical_server_pin_hex, "canonical_server_pin")?;
    let proposer_sig = decode_b64_64(proposer_signature_b64, "signature")?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (pair_id, _, _, actor_key, _) = require_verified_dm_pair(&tx, actor_member_id, channel_id)?;
    if !bool::from(canonical_pin.ct_eq(local_server_pin)) {
        return deny(Denied::Conflict("proposal_must_be_on_home"));
    }
    if canonical_channel_id != channel_id {
        return deny(Denied::InvalidInput("canonical_channel_id"));
    }
    let last_epoch = effective_last_epoch(&tx, channel_id, Some(&pair_id))?;
    if epoch <= last_epoch {
        return deny(Denied::Conflict("stale_route_epoch"));
    }
    if !plausible_route_epoch(last_epoch, epoch) {
        return deny(Denied::InvalidInput("epoch"));
    }
    verify_route_signature(
        &actor_key,
        &pair_id,
        &canonical_pin,
        canonical_channel_id,
        epoch,
        &proposer_sig,
    )?;

    tx.execute(
        "DELETE FROM dm_route_proposals WHERE channel_id = ?1 AND expires_at <= ?2",
        params![channel_id, now],
    )?;

    let expires_at = now.saturating_add(PROPOSAL_TTL_SECS);
    tx.execute(
        "INSERT INTO dm_route_proposals (
             channel_id, pair_id, proposer_member_id, proposer_public_key,
             canonical_server_pin, canonical_channel_id, epoch, proposer_signature,
             created_at, expires_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(channel_id) DO UPDATE SET
             pair_id = excluded.pair_id,
             proposer_member_id = excluded.proposer_member_id,
             proposer_public_key = excluded.proposer_public_key,
             canonical_server_pin = excluded.canonical_server_pin,
             canonical_channel_id = excluded.canonical_channel_id,
             epoch = excluded.epoch,
             proposer_signature = excluded.proposer_signature,
             created_at = excluded.created_at,
             expires_at = excluded.expires_at",
        params![
            channel_id,
            &pair_id[..],
            actor_member_id,
            &actor_key[..],
            &canonical_pin[..],
            canonical_channel_id,
            epoch,
            &proposer_sig[..],
            now,
            expires_at,
        ],
    )?;
    tx.commit()?;

    Ok(RouteProposal {
        channel_id,
        pair_id: crate::hex_lower(&pair_id),
        proposer_member_id: actor_member_id,
        proposer_public_key: encode_b64(&actor_key),
        canonical_server_pin: crate::invite::format_pin(&canonical_pin),
        canonical_channel_id,
        epoch,
        proposer_signature: encode_b64(&proposer_sig),
        created_at: now,
        expires_at,
    })
}

/// Step 2 of home-server mutual agreement: the DM peer counter-signs the
/// pending proposal for `channel_id`, atomically activating the co-signed
/// route and recording the pair's epoch high-water mark.
pub fn accept_route(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
    acceptor_signature_b64: &str,
) -> Result<DmRouteStatus> {
    accept_route_at(
        db,
        actor_member_id,
        channel_id,
        local_server_pin,
        acceptor_signature_b64,
        now_secs(),
    )
}

/// Deterministic-clock version of [`accept_route`].
pub fn accept_route_at(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
    acceptor_signature_b64: &str,
    now: i64,
) -> Result<DmRouteStatus> {
    validate_positive_safe_int(channel_id, "channel_id")?;
    let acceptor_sig = decode_b64_64(acceptor_signature_b64, "signature")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (pair_id, key_lo, key_hi, actor_key, peer_key) =
        require_verified_dm_pair(&tx, actor_member_id, channel_id)?;

    let row = tx
        .query_row(
            "SELECT pair_id, proposer_member_id, proposer_public_key,
                    canonical_server_pin, canonical_channel_id, epoch,
                    proposer_signature, expires_at
             FROM dm_route_proposals
             WHERE channel_id = ?1",
            [channel_id],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Vec<u8>>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((
        prop_pair,
        proposer_member_id,
        prop_pk,
        canonical_pin_vec,
        canonical_channel_id,
        epoch,
        proposer_sig_vec,
        expires_at,
    )) = row
    else {
        return deny(Denied::NotFound);
    };

    if expires_at <= now {
        tx.execute(
            "DELETE FROM dm_route_proposals WHERE channel_id = ?1",
            [channel_id],
        )?;
        tx.commit()?;
        return deny(Denied::NotFound);
    }
    if proposer_member_id == actor_member_id {
        return deny(Denied::Conflict("cannot_self_accept"));
    }

    let prop_pair = vec_to_array::<32>(prop_pair, "pair_id")?;
    let prop_pk = vec_to_array::<32>(prop_pk, "proposer_public_key")?;
    let canonical_pin = vec_to_array::<32>(canonical_pin_vec, "canonical_server_pin")?;
    let proposer_sig = vec_to_array::<64>(proposer_sig_vec, "proposer_signature")?;

    if !bool::from(canonical_pin.ct_eq(local_server_pin)) || canonical_channel_id != channel_id {
        return deny(Denied::Conflict("proposal_must_be_on_home"));
    }
    if !bool::from(prop_pair.ct_eq(&pair_id)) || !bool::from(prop_pk.ct_eq(&peer_key)) {
        return deny(Denied::Conflict("identity_mismatch"));
    }
    let last_epoch = effective_last_epoch(&tx, channel_id, Some(&pair_id))?;
    if epoch <= last_epoch {
        return deny(Denied::Conflict("stale_route_epoch"));
    }
    if !plausible_route_epoch(last_epoch, epoch) {
        return deny(Denied::InvalidInput("epoch"));
    }

    verify_route_signature(
        &peer_key,
        &pair_id,
        &canonical_pin,
        canonical_channel_id,
        epoch,
        &proposer_sig,
    )?;
    verify_route_signature(
        &actor_key,
        &pair_id,
        &canonical_pin,
        canonical_channel_id,
        epoch,
        &acceptor_sig,
    )?;

    let (sig_lo, sig_hi) = if bool::from(actor_key.ct_eq(&key_lo)) {
        (acceptor_sig, proposer_sig)
    } else {
        (proposer_sig, acceptor_sig)
    };

    tx.execute(
        "INSERT INTO dm_routes (
             channel_id, pair_id, key_lo, key_hi, canonical_server_pin,
             canonical_channel_id, epoch, state, sig_lo, sig_hi, updated_at, updated_by
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, ?9, ?10, ?11)
         ON CONFLICT(channel_id) DO UPDATE SET
             pair_id = excluded.pair_id,
             key_lo = excluded.key_lo,
             key_hi = excluded.key_hi,
             canonical_server_pin = excluded.canonical_server_pin,
             canonical_channel_id = excluded.canonical_channel_id,
             epoch = excluded.epoch,
             state = 'active',
             sig_lo = excluded.sig_lo,
             sig_hi = excluded.sig_hi,
             updated_at = excluded.updated_at,
             updated_by = excluded.updated_by",
        params![
            channel_id,
            &pair_id[..],
            &key_lo[..],
            &key_hi[..],
            &canonical_pin[..],
            canonical_channel_id,
            epoch,
            &sig_lo[..],
            &sig_hi[..],
            now,
            actor_member_id,
        ],
    )?;
    record_pair_epoch_in_tx(&tx, &pair_id, epoch, now)?;
    tx.execute(
        "DELETE FROM dm_route_proposals WHERE channel_id = ?1",
        [channel_id],
    )?;
    tx.commit()?;

    let active_route = SignedDmRoute {
        pair_id: crate::hex_lower(&pair_id),
        key_lo: encode_b64(&key_lo),
        key_hi: encode_b64(&key_hi),
        canonical_server_pin: crate::invite::format_pin(&canonical_pin),
        canonical_channel_id,
        epoch,
        sig_lo: encode_b64(&sig_lo),
        sig_hi: encode_b64(&sig_hi),
    };
    Ok(DmRouteStatus {
        channel_id,
        reciprocal_contact: true,
        role: RouteRole::Canonical,
        active_route: Some(active_route),
        last_epoch: epoch,
        pending_proposal: None,
        deduplicated: false,
    })
}

/// Cancel or decline any pending route proposal on DM `channel_id`.
/// Callable by either active DM participant of a qualified reciprocal DM.
pub fn decline_route_proposal(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
) -> Result<bool> {
    validate_positive_safe_int(channel_id, "channel_id")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (_, _, peer_id) = require_dm_participant(&tx, actor_member_id, channel_id)?;
    if !member_is_active(&tx, peer_id)? {
        return deny(Denied::NotFound);
    }
    if !is_reciprocal_dm_contact(&tx, channel_id)? {
        return deny(Denied::Conflict("reciprocal_contact_required"));
    }
    let deleted = tx.execute(
        "DELETE FROM dm_route_proposals WHERE channel_id = ?1",
        [channel_id],
    )? > 0;
    tx.commit()?;
    Ok(deleted)
}

/// Install an already co-signed [`SignedDmRoute`] token onto DM `channel_id`.
pub fn apply_signed_route(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
    route: &SignedDmRoute,
) -> Result<DmRouteStatus> {
    apply_signed_route_at(
        db,
        actor_member_id,
        channel_id,
        local_server_pin,
        route,
        now_secs(),
    )
}

/// Deterministic-clock version of [`apply_signed_route`].
pub fn apply_signed_route_at(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
    route: &SignedDmRoute,
    now: i64,
) -> Result<DmRouteStatus> {
    validate_positive_safe_int(channel_id, "channel_id")?;
    verify_signed_route(route)?;
    let route_pair = parse_pin_field(&route.pair_id, "pair_id")?;
    let route_lo = decode_b64_32(&route.key_lo, "key_lo")?;
    let route_hi = decode_b64_32(&route.key_hi, "key_hi")?;
    let canonical_pin = parse_pin_field(&route.canonical_server_pin, "canonical_server_pin")?;
    let sig_lo = decode_b64_64(&route.sig_lo, "sig_lo")?;
    let sig_hi = decode_b64_64(&route.sig_hi, "sig_hi")?;

    let is_home = bool::from(canonical_pin.ct_eq(local_server_pin));

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (pair_id, key_lo, key_hi, _, _) =
        require_verified_dm_pair(&tx, actor_member_id, channel_id)?;
    if is_home && route.canonical_channel_id != channel_id {
        return deny(Denied::Conflict("canonical_channel_mismatch"));
    }
    if !bool::from(route_pair.ct_eq(&pair_id))
        || !bool::from(route_lo.ct_eq(&key_lo))
        || !bool::from(route_hi.ct_eq(&key_hi))
    {
        return deny(Denied::Conflict("identity_mismatch"));
    }

    let existing = tx
        .query_row(
            "SELECT pair_id, key_lo, key_hi, canonical_server_pin, canonical_channel_id,
                    epoch, state, sig_lo, sig_hi
             FROM dm_routes
             WHERE channel_id = ?1",
            [channel_id],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, Option<Vec<u8>>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<Vec<u8>>>(7)?,
                    r.get::<_, Option<Vec<u8>>>(8)?,
                ))
            },
        )
        .optional()?;

    let pair_max_epoch = current_pair_epoch(&tx, &pair_id)?;

    if let Some((
        ex_pair,
        ex_lo,
        ex_hi,
        ex_pin,
        ex_canon_ch,
        ex_epoch,
        ex_state,
        ex_sig_lo,
        ex_sig_hi,
    )) = existing
    {
        let same_active = ex_state == "active"
            && ex_epoch == route.epoch
            && ex_epoch >= pair_max_epoch
            && ex_pair.as_slice() == pair_id.as_slice()
            && ex_lo.as_slice() == key_lo.as_slice()
            && ex_hi.as_slice() == key_hi.as_slice()
            && ex_pin.as_deref() == Some(canonical_pin.as_slice())
            && ex_canon_ch == Some(route.canonical_channel_id);
        if same_active {
            let stored_sig_lo = vec_to_array::<64>(
                ex_sig_lo.ok_or_else(|| anyhow!("missing sig_lo on active route"))?,
                "sig_lo",
            )?;
            let stored_sig_hi = vec_to_array::<64>(
                ex_sig_hi.ok_or_else(|| anyhow!("missing sig_hi on active route"))?,
                "sig_hi",
            )?;
            let role = if is_home {
                RouteRole::Canonical
            } else {
                RouteRole::Redirect
            };
            return Ok(DmRouteStatus {
                channel_id,
                reciprocal_contact: true,
                role,
                active_route: Some(SignedDmRoute {
                    pair_id: crate::hex_lower(&pair_id),
                    key_lo: encode_b64(&key_lo),
                    key_hi: encode_b64(&key_hi),
                    canonical_server_pin: crate::invite::format_pin(&canonical_pin),
                    canonical_channel_id: route.canonical_channel_id,
                    epoch: ex_epoch,
                    sig_lo: encode_b64(&stored_sig_lo),
                    sig_hi: encode_b64(&stored_sig_hi),
                }),
                last_epoch: ex_epoch,
                pending_proposal: None,
                deduplicated: true,
            });
        }
        if route.epoch <= ex_epoch.max(pair_max_epoch) {
            return deny(Denied::Conflict("stale_route_epoch"));
        }
    } else if route.epoch <= pair_max_epoch {
        return deny(Denied::Conflict("stale_route_epoch"));
    }

    tx.execute(
        "INSERT INTO dm_routes (
             channel_id, pair_id, key_lo, key_hi, canonical_server_pin,
             canonical_channel_id, epoch, state, sig_lo, sig_hi, updated_at, updated_by
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, ?9, ?10, ?11)
         ON CONFLICT(channel_id) DO UPDATE SET
             pair_id = excluded.pair_id,
             key_lo = excluded.key_lo,
             key_hi = excluded.key_hi,
             canonical_server_pin = excluded.canonical_server_pin,
             canonical_channel_id = excluded.canonical_channel_id,
             epoch = excluded.epoch,
             state = 'active',
             sig_lo = excluded.sig_lo,
             sig_hi = excluded.sig_hi,
             updated_at = excluded.updated_at,
             updated_by = excluded.updated_by",
        params![
            channel_id,
            &pair_id[..],
            &key_lo[..],
            &key_hi[..],
            &canonical_pin[..],
            route.canonical_channel_id,
            route.epoch,
            &sig_lo[..],
            &sig_hi[..],
            now,
            actor_member_id,
        ],
    )?;
    record_pair_epoch_in_tx(&tx, &pair_id, route.epoch, now)?;
    tx.execute(
        "DELETE FROM dm_route_proposals WHERE channel_id = ?1 AND epoch <= ?2",
        params![channel_id, route.epoch],
    )?;
    tx.commit()?;

    let role = if is_home {
        RouteRole::Canonical
    } else {
        RouteRole::Redirect
    };
    Ok(DmRouteStatus {
        channel_id,
        reciprocal_contact: true,
        role,
        active_route: Some(SignedDmRoute {
            pair_id: crate::hex_lower(&pair_id),
            key_lo: encode_b64(&key_lo),
            key_hi: encode_b64(&key_hi),
            canonical_server_pin: crate::invite::format_pin(&canonical_pin),
            canonical_channel_id: route.canonical_channel_id,
            epoch: route.epoch,
            sig_lo: encode_b64(&sig_lo),
            sig_hi: encode_b64(&sig_hi),
        }),
        last_epoch: route.epoch,
        pending_proposal: None,
        deduplicated: false,
    })
}

/// Break-glass local decoupling: clear an active DM route on this host so the
/// DM resumes independent local sends, while preserving both channel and
/// pair-level epochs so older co-signed tokens cannot be replayed.
pub fn clear_route(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
) -> Result<DmRouteStatus> {
    clear_route_at(db, actor_member_id, channel_id, now_secs())
}

/// Deterministic-clock version of [`clear_route`].
pub fn clear_route_at(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    now: i64,
) -> Result<DmRouteStatus> {
    clear_route_inner(db, actor_member_id, channel_id, now).map(|(status, _)| status)
}

fn clear_route_inner(
    db: &mut Connection,
    actor_member_id: i64,
    channel_id: i64,
    now: i64,
) -> Result<(DmRouteStatus, bool)> {
    validate_positive_safe_int(channel_id, "channel_id")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (member_a, member_b, _) = require_dm_participant(&tx, actor_member_id, channel_id)?;
    let reciprocal = is_reciprocal_dm_contact(&tx, channel_id)?;
    if !reciprocal {
        return Ok((
            DmRouteStatus {
                channel_id,
                reciprocal_contact: false,
                role: RouteRole::Local,
                active_route: None,
                last_epoch: 0,
                pending_proposal: None,
                deduplicated: false,
            },
            false,
        ));
    }

    let active_pair: Option<(Vec<u8>, i64)> = tx
        .query_row(
            "SELECT pair_id, epoch FROM dm_routes WHERE channel_id = ?1 AND state = 'active'",
            [channel_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((pair_vec, epoch)) = active_pair
        && let Ok(pair_id) = vec_to_array::<32>(pair_vec, "pair_id")
    {
        record_pair_epoch_in_tx(&tx, &pair_id, epoch, now)?;
    }

    let updated_route = tx.execute(
        "UPDATE dm_routes
         SET state = 'cleared',
             canonical_server_pin = NULL,
             canonical_channel_id = NULL,
             sig_lo = NULL,
             sig_hi = NULL,
             updated_at = ?2,
             updated_by = ?3
         WHERE channel_id = ?1 AND state = 'active'",
        params![channel_id, now, actor_member_id],
    )?;
    let deleted_prop = tx.execute(
        "DELETE FROM dm_route_proposals WHERE channel_id = ?1",
        [channel_id],
    )?;

    let live_pair = match (
        load_member_public_key(&tx, member_a)?,
        load_member_public_key(&tx, member_b)?,
    ) {
        (Some(ka), Some(kb)) => derive_pair_id(&ka, &kb).ok().map(|(p, _, _)| p),
        _ => None,
    };
    let last_epoch = effective_last_epoch(&tx, channel_id, live_pair.as_ref())?;
    tx.commit()?;
    Ok((
        DmRouteStatus {
            channel_id,
            reciprocal_contact: true,
            role: RouteRole::Local,
            active_route: None,
            last_epoch,
            pending_proposal: None,
            deduplicated: false,
        },
        updated_route > 0 || deleted_prop > 0,
    ))
}

/// Query the live cross-server DM routing status of `channel_id` for one of
/// its two participants.
pub fn get_dm_route(
    db: &Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
) -> Result<DmRouteStatus> {
    get_dm_route_at(db, actor_member_id, channel_id, local_server_pin, now_secs())
}

/// Deterministic-clock version of [`get_dm_route`].
pub fn get_dm_route_at(
    db: &Connection,
    actor_member_id: i64,
    channel_id: i64,
    local_server_pin: &Fingerprint,
    now: i64,
) -> Result<DmRouteStatus> {
    validate_positive_safe_int(channel_id, "channel_id")?;
    let (member_a, member_b, _) = require_dm_participant(db, actor_member_id, channel_id)?;
    load_dm_route_status(db, channel_id, member_a, member_b, local_server_pin, now)
}

/// List routing statuses for all of `actor_member_id`'s DMs that currently
/// have a route record or live proposal.
pub fn list_dm_routes_at(
    db: &Connection,
    actor_member_id: i64,
    local_server_pin: &Fingerprint,
    now: i64,
) -> Result<Vec<DmRouteStatus>> {
    require_active_member(db, actor_member_id)?;
    if !table_exists(db, "dm_routes")? || !table_exists(db, "dm_reciprocal_contacts")? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(
        "SELECT d.channel_id, d.member_a, d.member_b
         FROM dm_channels d
         JOIN dm_reciprocal_contacts rc
           ON rc.channel_id = d.channel_id AND rc.qualified_at IS NOT NULL
         WHERE (d.member_a = ?1 OR d.member_b = ?1)
           AND (
               EXISTS (SELECT 1 FROM dm_routes r WHERE r.channel_id = d.channel_id)
               OR EXISTS (
                   SELECT 1 FROM dm_route_proposals p
                   WHERE p.channel_id = d.channel_id AND p.expires_at > ?2
               )
           )
         ORDER BY d.channel_id DESC",
    )?;
    let channels: Vec<(i64, i64, i64)> = stmt
        .query_map(params![actor_member_id, now], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(channels.len());
    for (channel_id, member_a, member_b) in channels {
        out.push(load_dm_route_status(
            db,
            channel_id,
            member_a,
            member_b,
            local_server_pin,
            now,
        )?);
    }
    Ok(out)
}

fn load_dm_route_status(
    db: &Connection,
    channel_id: i64,
    member_a: i64,
    member_b: i64,
    local_server_pin: &Fingerprint,
    now: i64,
) -> Result<DmRouteStatus> {
    if !is_reciprocal_dm_contact(db, channel_id)? {
        // Zero side-channel: never query peer identities, routes, or pair epochs
        // until both participants have exchanged real ordinary DM messages here.
        return Ok(DmRouteStatus {
            channel_id,
            reciprocal_contact: false,
            role: RouteRole::Local,
            active_route: None,
            last_epoch: 0,
            pending_proposal: None,
            deduplicated: false,
        });
    }
    let both_active = member_is_active(db, member_a)? && member_is_active(db, member_b)?;
    let live_pair = if both_active {
        match (
            load_member_public_key(db, member_a)?,
            load_member_public_key(db, member_b)?,
        ) {
            (Some(ka), Some(kb)) => derive_pair_id(&ka, &kb).ok(),
            _ => None,
        }
    } else {
        None
    };

    let route_row = if table_exists(db, "dm_routes")? {
        db.prepare_cached(
            "SELECT pair_id, key_lo, key_hi, canonical_server_pin, canonical_channel_id,
                    epoch, state, sig_lo, sig_hi
             FROM dm_routes
             WHERE channel_id = ?1",
        )?
        .query_row([channel_id], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, Option<Vec<u8>>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<Vec<u8>>>(7)?,
                r.get::<_, Option<Vec<u8>>>(8)?,
            ))
        })
        .optional()?
    } else {
        None
    };

    let mut last_epoch = match live_pair {
        Some((ref p, _, _)) => current_pair_epoch(db, p)?,
        None => 0,
    };
    let mut role = RouteRole::Local;
    let mut active_route = None;

    if let Some((
        pair_vec,
        lo_vec,
        hi_vec,
        pin_opt,
        canon_ch_opt,
        epoch,
        state,
        sig_lo_opt,
        sig_hi_opt,
    )) = route_row
    {
        last_epoch = last_epoch.max(epoch);
        if state == "active"
            && let (
                Some((live_pair_id, live_lo, live_hi)),
                Some(pin_vec),
                Some(canon_ch),
                Some(slo),
                Some(shi),
            ) = (live_pair, pin_opt, canon_ch_opt, sig_lo_opt, sig_hi_opt)
        {
            let pair_id = vec_to_array::<32>(pair_vec, "pair_id")?;
            let key_lo = vec_to_array::<32>(lo_vec, "key_lo")?;
            let key_hi = vec_to_array::<32>(hi_vec, "key_hi")?;
            let canonical_pin = vec_to_array::<32>(pin_vec, "canonical_server_pin")?;
            let sig_lo = vec_to_array::<64>(slo, "sig_lo")?;
            let sig_hi = vec_to_array::<64>(shi, "sig_hi")?;
            let is_home = bool::from(canonical_pin.ct_eq(local_server_pin));
            let home_ch_ok = !is_home || canon_ch == channel_id;
            if home_ch_ok
                && bool::from(pair_id.ct_eq(&live_pair_id))
                && bool::from(key_lo.ct_eq(&live_lo))
                && bool::from(key_hi.ct_eq(&live_hi))
            {
                role = if is_home {
                    RouteRole::Canonical
                } else {
                    RouteRole::Redirect
                };
                active_route = Some(SignedDmRoute {
                    pair_id: crate::hex_lower(&pair_id),
                    key_lo: encode_b64(&key_lo),
                    key_hi: encode_b64(&key_hi),
                    canonical_server_pin: crate::invite::format_pin(&canonical_pin),
                    canonical_channel_id: canon_ch,
                    epoch,
                    sig_lo: encode_b64(&sig_lo),
                    sig_hi: encode_b64(&sig_hi),
                });
            }
        }
    }

    let pending_proposal = if table_exists(db, "dm_route_proposals")? {
        db.prepare_cached(
            "SELECT pair_id, proposer_member_id, proposer_public_key,
                    canonical_server_pin, canonical_channel_id, epoch,
                    proposer_signature, created_at, expires_at
             FROM dm_route_proposals
             WHERE channel_id = ?1 AND expires_at > ?2",
        )?
        .query_row(params![channel_id, now], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, Vec<u8>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Vec<u8>>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })
        .optional()?
        .and_then(
            |(
                pair_vec,
                proposer_id,
                pk_vec,
                pin_vec,
                canon_ch,
                epoch,
                sig_vec,
                created_at,
                expires_at,
            )| {
                let (live_pair_id, live_lo, live_hi) = live_pair?;
                let pair_id = vec_to_array::<32>(pair_vec, "pair_id").ok()?;
                let pk = vec_to_array::<32>(pk_vec, "proposer_public_key").ok()?;
                let pin = vec_to_array::<32>(pin_vec, "canonical_server_pin").ok()?;
                let sig = vec_to_array::<64>(sig_vec, "proposer_signature").ok()?;
                let key_matches =
                    bool::from(pk.ct_eq(&live_lo)) || bool::from(pk.ct_eq(&live_hi));
                if !bool::from(pair_id.ct_eq(&live_pair_id))
                    || !key_matches
                    || epoch <= last_epoch
                    || !bool::from(pin.ct_eq(local_server_pin))
                    || canon_ch != channel_id
                {
                    return None;
                }
                Some(RouteProposal {
                    channel_id,
                    pair_id: crate::hex_lower(&pair_id),
                    proposer_member_id: proposer_id,
                    proposer_public_key: encode_b64(&pk),
                    canonical_server_pin: crate::invite::format_pin(&pin),
                    canonical_channel_id: canon_ch,
                    epoch,
                    proposer_signature: encode_b64(&sig),
                    created_at,
                    expires_at,
                })
            },
        )
    } else {
        None
    };

    Ok(DmRouteStatus {
        channel_id,
        reciprocal_contact: true,
        role,
        active_route,
        last_epoch,
        pending_proposal,
        deduplicated: false,
    })
}

/// Write-guard helper called by `history::exec_send_message` AFTER idempotent
/// receipt matching and BEFORE creating any new ordinary message:
/// - Returns `Ok(())` for all non-DM channels, unrouted local DMs, and
///   canonical home DMs.
/// - Returns [`Denied::DmRedirected`] when `channel_id` is a qualified
///   reciprocal DM actively redirected to another host's
///   `(canonical_server_pin, canonical_channel_id)`.
/// - Tolerates databases where `dm_routes` / `dm_reciprocal_contacts` do not
///   exist yet (rollback safety).
pub fn check_dm_send_allowed(
    db: &Connection,
    channel_id: i64,
    local_server_pin: &Fingerprint,
) -> Result<()> {
    if !table_exists(db, "dm_routes")? || !table_exists(db, "dm_reciprocal_contacts")? {
        return Ok(());
    }
    let row = db
        .prepare_cached(
            "SELECT r.pair_id, r.key_lo, r.key_hi, r.canonical_server_pin,
                    r.canonical_channel_id, r.epoch, ia.public_key, ib.public_key
             FROM dm_routes r
             JOIN dm_channels d ON d.channel_id = r.channel_id
             JOIN dm_reciprocal_contacts rc
               ON rc.channel_id = r.channel_id AND rc.qualified_at IS NOT NULL
             JOIN members ma ON ma.id = d.member_a AND ma.removed_at IS NULL
             JOIN members mb ON mb.id = d.member_b AND mb.removed_at IS NULL
             JOIN member_identities ia ON ia.member_id = d.member_a
             JOIN member_identities ib ON ib.member_id = d.member_b
             WHERE r.channel_id = ?1 AND r.state = 'active'",
        )?
        .query_row([channel_id], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, Option<Vec<u8>>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Vec<u8>>(6)?,
                r.get::<_, Vec<u8>>(7)?,
            ))
        })
        .optional()?;

    let Some((
        pair_vec,
        lo_vec,
        hi_vec,
        Some(pin_vec),
        Some(canonical_channel_id),
        epoch,
        pk_a_vec,
        pk_b_vec,
    )) = row
    else {
        return Ok(());
    };

    let pair_id = vec_to_array::<32>(pair_vec, "pair_id")?;
    let key_lo = vec_to_array::<32>(lo_vec, "key_lo")?;
    let key_hi = vec_to_array::<32>(hi_vec, "key_hi")?;
    let canonical_pin = vec_to_array::<32>(pin_vec, "canonical_server_pin")?;
    let pk_a = vec_to_array::<32>(pk_a_vec, "public_key")?;
    let pk_b = vec_to_array::<32>(pk_b_vec, "public_key")?;

    let (live_pair, live_lo, live_hi) = derive_pair_id(&pk_a, &pk_b)?;
    let keys_still_match = bool::from(pair_id.ct_eq(&live_pair))
        && bool::from(key_lo.ct_eq(&live_lo))
        && bool::from(key_hi.ct_eq(&live_hi));
    if !keys_still_match || bool::from(canonical_pin.ct_eq(local_server_pin)) {
        return Ok(());
    }

    deny(Denied::DmRedirected {
        canonical_server_pin: crate::invite::format_pin(&canonical_pin),
        canonical_channel_id,
        epoch,
        pair_id: crate::hex_lower(&pair_id),
    })
}
