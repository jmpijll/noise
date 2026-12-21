//! Server membership: invites, guest and account sign-in, recovery, moderation,
//! roles, and private channel grants (docs/v1-design.md, "Membership, chat, and
//! privacy").
//!
//! Storage rules:
//! - Every bearer secret (session, invite, recovery code, reset code) is stored
//!   only as a domain-separated SHA-256 hash. Passwords use Argon2id.
//! - Each mutating command runs in one `BEGIN IMMEDIATE` transaction, so SQLite
//!   serializes writers across connections and processes and a membership is
//!   committed together with the invite use it consumes.
//!   Read-only member commands (`reads_only`) take a deferred transaction:
//!   one snapshot, and no write lock to wait for or hold.
//! - Error messages are fixed codes ([`Denied`]); they never echo input secrets.
//!
//! Password hashing and verification are deliberately slow. Call [`execute`]
//! for `sign_in`, `upgrade`, `recover`, and `redeem_reset` from a blocking pool,
//! never from a media or async reactor thread.
//!
//! Call [`schema`] on every new connection: it also sets the per-connection
//! pragmas (`foreign_keys`, `busy_timeout`).
use std::{
    collections::BTreeSet,
    fmt,
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

mod access_hold;
pub mod permissions;
pub(crate) mod workspace_presence;
mod auth;
mod channels;
mod invites;
mod media_assets;
mod members;
mod moderation;
mod roles;
mod storage;
mod util;

pub use self::auth::*;
use self::channels::*;
pub(crate) use self::invites::*;
pub(crate) use self::media_assets::*;
pub(crate) use self::moderation::*;
pub use self::storage::*;
pub(crate) use self::util::*;

pub use permissions::{
    ALL_PERMISSIONS, CHANNEL_SCOPED_MASK, DEFAULT_EVERYONE_PERMISSIONS,
    DEFAULT_MODERATOR_PERMISSIONS, PERM_ADMINISTRATOR, PERM_BAN_MEMBERS, PERM_CONNECT_VOICE,
    PERM_CREATE_EXPRESSIONS, PERM_CREATE_INVITES, PERM_KICK_MEMBERS, PERM_MANAGE_CHANNELS,
    PERM_MANAGE_EXPRESSIONS, PERM_MANAGE_INVITES, PERM_MANAGE_MESSAGES, PERM_MANAGE_ROLES,
    PERM_MANAGE_SERVER, PERM_MOVE_MEMBERS, PERM_MUTE_MEMBERS, PERM_SEND_MESSAGES, PERM_SPEAK,
    PERM_STREAM, PERM_VIEW_CHANNELS,
};

/// Current value of the host's process-monotonic presence lease clock (ms).
pub fn presence_clock_ms() -> i64 {
    workspace_presence::clock_ms()
}

/// Default public text channel.
pub const GENERAL_TEXT: i64 = 1;
/// Default public voice channel.
pub const GENERAL_VOICE: i64 = 2;

const TOKEN_BYTES: usize = 32;
/// Client-generated secrets: at least 256 bits as unpadded base64url.
const SECRET_MIN: usize = 43;
const SECRET_MAX: usize = 128;
const DEVICE_ID_MIN: usize = 16;
const PASSWORD_MIN_CHARS: usize = 8;
const PASSWORD_MAX_BYTES: usize = 256;
const NAME_MAX_CHARS: usize = 32;
const BIO_MAX_CHARS: usize = 160;
const REASON_MAX_CHARS: usize = 256;
const CHANNEL_DELETE_TOKEN_TTL: i64 = 300;
const CHANNEL_NAME_MAX_CHARS: usize = 64;
/// The server's display name, shown to every member (rail, sidebar header).
pub const SERVER_NAME_MAX_CHARS: usize = 40;
/// The server icon is re-encoded by clients to a small square picture; the
/// cap keeps the base64 request well under the 128 KiB request limit.
pub const SERVER_ICON_MAX_BYTES: usize = 64 * 1024;
/// The server icon must decode as a still picture no larger than this on
/// either side, and its decoded RGBA form must fit [`SERVER_ICON_MAX_PIXEL_BYTES`].
pub const SERVER_ICON_MAX_SIDE: u32 = 512;
pub const SERVER_ICON_MAX_PIXEL_BYTES: u64 = 1024 * 1024;
/// Decoder working memory, output buffer included.
const SERVER_ICON_MAX_ALLOC: u64 = 4 * 1024 * 1024;
/// Full-size member avatar: still PNG, JPEG or WebP, or a bounded GIF.
/// Square, 64–512 px, at most 256 KiB after base64 decoding.
pub const AVATAR_IMAGE_MIN_SIDE: u32 = 64;
pub const AVATAR_IMAGE_MAX_SIDE: u32 = 512;
pub const AVATAR_IMAGE_MAX_BYTES: usize = 256 * 1024;
pub const AVATAR_IMAGE_MAX_PIXEL_BYTES: u64 = 1024 * 1024;
const AVATAR_IMAGE_MAX_ALLOC: u64 = 4 * 1024 * 1024;
const AVATAR_GIF_MAX_FRAMES: usize = 100;
const AVATAR_GIF_MAX_PIXELS: usize = 4 * 1024 * 1024;
/// A channel topic, shown under the channel name.
pub const CHANNEL_TOPIC_MAX_CHARS: usize = 120;
const USERNAME_MIN: usize = 3;
const USERNAME_MAX: usize = 32;
const OWNER_INVITE_TTL: i64 = 24 * 3600;
const RESET_TTL: i64 = 24 * 3600;
/// Fixed lifetime for explicit "remember this device" password sign-ins (7 days).
pub const REMEMBERED_SESSION_TTL: i64 = 7 * 24 * 3600;
/// Host-enforced non-sliding maximum lifetime for ordinary (non-remembered)
/// account sign-in and recovery sessions (7 days, matching remembered sessions).
/// Non-remembered browser sign-ins remain tab-only on the client and omit
/// `expires_at` from the wire response; guests and pre-upgrade sessions without
/// a `session_expiries` row are preserved.
pub const ACCOUNT_SESSION_TTL: i64 = REMEMBERED_SESSION_TTL;
/// Maximum number of concurrent live sessions kept per account on `sign_in`.
/// When exceeded after pruning expired sessions, idle oldest sessions are
/// evicted first so active voice and live presence sessions are preserved.
pub const MAX_SESSIONS_PER_ACCOUNT: usize = 20;
/// Maximum lifetime for newly created invites (365 days). Existing stored
/// invites continue to work until their recorded `expires_at` or revocation.
pub const MAX_INVITE_TTL: i64 = 365 * 24 * 3600;
/// Maximum explicit `max_uses` for a bounded invite (`None` stays unlimited).
pub const MAX_INVITE_USES: u32 = 10_000;

// Hash domains keep one kind of secret from being accepted as another.
const SESSION: &[u8] = b"noise/session";
const INVITE: &[u8] = b"noise/invite";
const RECOVERY: &[u8] = b"noise/recovery";
const RESET: &[u8] = b"noise/reset";
const CHANNEL_DELETE: &[u8] = b"noise/channel-delete";
const DEVICE: &[u8] = b"noise/device";

/// A denied request. The `Display` form is a stable wire code; it never
/// contains user input. Anything else returned by this module is an internal
/// error that should be reported to clients as a generic failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    Unauthenticated,
    Removed,
    Banned,
    Forbidden,
    NotFound,
    InviteUnavailable,
    InvalidCredentials,
    InvalidInput(&'static str),
    Conflict(&'static str),
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("unauthenticated"),
            Self::Removed => f.write_str("member_removed"),
            Self::Banned => f.write_str("banned"),
            Self::Forbidden => f.write_str("forbidden"),
            Self::NotFound => f.write_str("not_found"),
            Self::InviteUnavailable => f.write_str("invite_unavailable"),
            Self::InvalidCredentials => f.write_str("invalid_credentials"),
            Self::InvalidInput(field) => write!(f, "invalid_input:{field}"),
            Self::Conflict(reason) => write!(f, "conflict:{reason}"),
        }
    }
}

impl std::error::Error for Denied {}

fn deny<T>(denied: Denied) -> Result<T> {
    Err(denied.into())
}

/// A credential from the wire. `Debug` is redacted, and deserialization errors
/// only describe the expected type, never the value.
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Text,
    Voice,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Voice => "voice",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverrideTarget {
    Role,
    Member,
}

impl OverrideTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Role => "role",
            Self::Member => "member",
        }
    }
}

/// A new join expects an empty slot. A transfer names the specific call
/// seen on the other device. A renewal can only extend its own lease.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceUpdate {
    pub mode: String,
    #[serde(default)]
    pub connecting: bool,
    pub transfer_from: Option<String>,
    pub renew: Option<String>,
}

/// Requests from native or web clients. `session` is the caller's bearer
/// token, carried outside the command. Operations before `sign_out` work
/// without a session.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Inspect a link without consuming a use.
    PreviewInvite {
        invite: Secret,
    },
    /// Redeem an invite. `join_secret` is generated by the client (32 random
    /// bytes, base64url) and becomes this guest's session token. Retrying with
    /// the same secret returns the same membership without another use.
    Join {
        invite: Secret,
        join_secret: Secret,
        display_name: String,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        device_id: Option<Secret>,
    },
    SignIn {
        username: String,
        password: Secret,
        #[serde(default)]
        remember_device: bool,
    },
    /// Set a new password with the personal recovery code. Revokes all sessions.
    Recover {
        username: String,
        recovery_code: Secret,
        new_password: Secret,
    },
    /// Redeem a one-time owner-issued reset. `username` is required only when
    /// the member has no account yet. Revokes all sessions.
    RedeemReset {
        reset_code: Secret,
        new_password: Secret,
        #[serde(default)]
        username: Option<String>,
    },
    SignOut,
    Whoami,
    /// Turn the current guest into an account. Repeating it with the same
    /// credentials issues a fresh recovery code (safe retry, code rotation).
    Upgrade {
        username: String,
        password: Secret,
    },
    /// Change password for a signed-in member with an account. Keeps the
    /// recovery code and current session; revokes all other sessions.
    ChangePassword {
        current_password: Secret,
        new_password: Secret,
    },
    /// Owner-only: issue a 24-hour one-time password reset code for another member.
    IssueReset {
        member_id: i64,
    },
    CreateInvite {
        expires_at: i64,
        #[serde(default)]
        max_uses: Option<u32>,
    },
    ListInvites {
        #[serde(default)]
        before_id: Option<i64>,
        #[serde(default)]
        limit: Option<u32>,
        #[serde(default)]
        include_inactive: Option<bool>,
    },
    RevokeInvite {
        invite_id: i64,
    },
    ListMembers,
    OnlineMembers {
        client_id: String,
        voice_channel: Option<i64>,
        #[serde(default)]
        takeover: Option<bool>,
        voice: Option<VoiceUpdate>,
    },
    LeaveWorkspace {
        client_id: String,
    },
    SetProfile {
        display_name: Option<String>,
        avatar_rgba: Option<String>,
        #[serde(default)]
        avatar_image: Option<AvatarImage>,
        #[serde(default)]
        bio: Option<String>,
    },
    GetMemberAvatar {
        member_id: i64,
    },
    KickMember {
        member_id: i64,
        #[serde(default)]
        reason: Option<String>,
    },
    BanMember {
        member_id: i64,
        #[serde(default)]
        reason: Option<String>,
    },
    UnbanMember {
        member_id: i64,
    },
    ListBans,
    DisconnectVoice {
        member_id: i64,
    },
    MoveVoiceMember {
        member_id: i64,
        channel_id: i64,
    },
    SetServerMute {
        member_id: i64,
        muted: bool,
    },
    InviteToVoice {
        channel_id: i64,
        member_ids: Vec<i64>,
    },
    DeclineVoiceInvite {
        invite_id: u64,
    },
    ListVoiceInvites,
    ListVoiceInviteCandidates {
        channel_id: i64,
    },
    CreateRole {
        name: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        permissions: Option<Vec<String>>,
        #[serde(default)]
        position: Option<i64>,
    },
    UpdateRole {
        role_id: i64,
        #[serde(default)]
        name: Option<String>,
        #[serde(default, deserialize_with = "present")]
        color: Option<Option<String>>,
        #[serde(default)]
        permissions: Option<Vec<String>>,
    },
    SetRolePermissions {
        role_id: i64,
        permissions: Vec<String>,
    },
    ReorderRoles {
        role_ids: Vec<i64>,
    },
    DeleteRole {
        role_id: i64,
    },
    AssignRole {
        role_id: i64,
        member_id: i64,
    },
    UnassignRole {
        role_id: i64,
        member_id: i64,
    },
    GetChannelOverrides {
        channel_id: i64,
    },
    SetChannelOverrides {
        channel_id: i64,
        target_type: OverrideTarget,
        target_id: i64,
        allow: Vec<String>,
        deny: Vec<String>,
    },
    GetSectionOverrides {
        section_id: i64,
    },
    SetSectionOverrides {
        section_id: i64,
        target_type: OverrideTarget,
        target_id: i64,
        allow: Vec<String>,
        deny: Vec<String>,
    },
    MyPermissions,
    CreateChannel {
        name: String,
        kind: ChannelKind,
        private: bool,
        #[serde(default)]
        section_id: Option<i64>,
        #[serde(default)]
        icon_rgba: Option<String>,
        #[serde(default)]
        topic: Option<String>,
    },
    RenameChannel {
        channel_id: i64,
        name: String,
    },
    MoveChannel {
        channel_id: i64,
        #[serde(deserialize_with = "Option::deserialize")]
        section_id: Option<i64>,
        #[serde(default)]
        position: Option<u32>,
    },
    ReorderChannels {
        #[serde(deserialize_with = "Option::deserialize")]
        section_id: Option<i64>,
        channel_ids: Vec<i64>,
    },
    DeleteChannel {
        channel_id: i64,
        #[serde(default)]
        confirm_token: Option<String>,
    },
    CreateSection {
        name: String,
    },
    RenameSection {
        section_id: i64,
        name: String,
    },
    ReorderSections {
        section_ids: Vec<i64>,
    },
    DeleteSection {
        section_id: i64,
    },
    SetChannelSection {
        channel_id: i64,
        #[serde(deserialize_with = "Option::deserialize")]
        section_id: Option<i64>,
    },
    SetChannelIcon {
        channel_id: i64,
        rgba: String,
    },
    GetChannelIcon {
        channel_id: i64,
    },
    ListChannels,
    CheckChannel {
        channel_id: i64,
        kind: ChannelKind,
    },
    ListRoles,
    OpenDm {
        member_id: i64,
    },
    ListEmojis,
    CreateEmoji {
        name: String,
        content_type: String,
        data_b64: String,
    },
    DeleteEmoji {
        emoji_id: i64,
    },
    GetEmoji {
        emoji_id: i64,
    },
    ListSoundboard,
    BeginSoundboardUpload {
        name: String,
        #[serde(default)]
        emoji: Option<String>,
        #[serde(default)]
        volume: Option<u8>,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    UploadSoundboardChunk {
        clip_id: i64,
        chunk_index: u32,
        data_b64: String,
    },
    CommitSoundboardUpload {
        clip_id: i64,
        frame_count: u32,
        duration_ms: u64,
    },
    DeleteSoundboardClip {
        clip_id: i64,
    },
    /// Any member: the icon bytes for the `icon_hash` in `server`.
    GetServerIcon,
    /// Owner / `manage_server`: name and icon in one all-or-nothing change. An
    /// absent field (or `name: null`) is left as it is, a blank `name` clears
    /// it, and `icon: null` removes the icon. A still PNG, JPEG or WebP picture
    /// of at most [`SERVER_ICON_MAX_BYTES`] that fully decodes within
    /// [`SERVER_ICON_MAX_SIDE`] square is accepted for `icon`.
    SetServerProfile {
        #[serde(default)]
        name: Option<String>,
        #[serde(default, deserialize_with = "present")]
        icon: Option<Option<ServerIcon>>,
    },
    /// Owner only, like every other channel setting: private channels
    /// included without a granted role (listings still show a topic only to
    /// those who can open the channel); DMs are not managed channels. A
    /// blank or null topic clears it.
    SetChannelTopic {
        channel_id: i64,
        #[serde(deserialize_with = "Option::deserialize")]
        topic: Option<String>,
    },
}

/// A server icon upload: a still PNG, JPEG or WebP picture whose own
/// signature matches `content_type`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerIcon {
    pub content_type: String,
    pub data_b64: String,
}

/// A full-size member avatar upload: a square still PNG, JPEG or WebP, or GIF
/// (64–512 px, at most [`AVATAR_IMAGE_MAX_BYTES`] decoded) whose signature
/// matches `content_type`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvatarImage {
    pub content_type: String,
    pub data_b64: String,
}

/// Tells an explicit `null` (`Some(None)`) apart from an absent field
/// (`None`, through `#[serde(default)]`).
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Commands for the local, operator-only CLI. Never route these from a network.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdminCommand {
    /// Includes usernames so the operator can match a verified person.
    ListMembers,
    /// One-time reset, valid for 24 hours, replacing any earlier one.
    IssueReset {
        member_id: i64,
    },
    RevokeSessions {
        member_id: i64,
    },
}

/// Local operator CLI commands.
#[allow(clippy::needless_pass_by_value)] // Public API signature kept stable.
pub fn admin(db: &mut Connection, command: AdminCommand) -> Result<Value> {
    let tx = if admin_is_read_only(&command) {
        Transaction::new(db, TransactionBehavior::Deferred)?
    } else {
        begin(db)?
    };
    let value = match command {
        AdminCommand::ListMembers => {
            let mut stmt = tx.prepare(
                "SELECT m.id, m.display_name, m.rank, a.username FROM members m
                 LEFT JOIN accounts a ON a.member_id = m.id
                 WHERE m.removed_at IS NULL ORDER BY m.id",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "member_id": r.get::<_, i64>(0)?,
                        "display_name": r.get::<_, String>(1)?,
                        "rank": r.get::<_, String>(2)?,
                        "username": r.get::<_, Option<String>>(3)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            json!({"members": rows})
        }
        AdminCommand::IssueReset { member_id } => {
            if !active(&tx, member_id)? {
                return deny(Denied::NotFound);
            }
            let code = random_token()?;
            let expires_at = now() + RESET_TTL;
            tx.execute(
                "INSERT OR REPLACE INTO resets(member_id, code_hash, expires_at) VALUES (?1, ?2, ?3)",
                params![member_id, hash(RESET, &code), expires_at],
            )?;
            json!({"member_id": member_id, "reset_code": code, "expires_at": expires_at})
        }
        AdminCommand::RevokeSessions { member_id } => {
            prune_expired_member_sessions(&tx, member_id, now())?;
            let revoked = tx.execute("DELETE FROM sessions WHERE member_id = ?1", [member_id])?;
            json!({"member_id": member_id, "sessions_revoked": revoked})
        }
    };
    tx.commit()?;
    Ok(value)
}

/// Run one client command. Response fields are documented on the wire
/// examples; ids are integers and secrets are returned only once.
pub fn execute(db: &mut Connection, session: Option<&str>, command: Command) -> Result<Value> {
    execute_with_dm_routes(db, session, command).map(|(value, _)| value)
}

/// Like [`execute`], also returning any DM channel IDs whose cross-server DM
/// route or pending proposal was cleared (e.g. by kick/ban) so the host can
/// emit DM-scoped `dm_route` events to the remaining peer.
pub(crate) fn execute_with_dm_routes(
    db: &mut Connection,
    session: Option<&str>,
    command: Command,
) -> Result<(Value, Vec<i64>)> {
    let mut cleared_dm_routes = Vec::new();
    let value = match command {
        Command::PreviewInvite { invite } => {
            preview_invite_at(db, invite.expose(), workspace_presence::clock_ms(), &[])?
        }
        Command::Join {
            invite,
            join_secret,
            display_name,
            username,
            device_id,
        } => join_with_hook_and_username(
            db,
            invite.expose(),
            join_secret.expose(),
            &display_name,
            username.as_deref(),
            device_id.as_ref().map(Secret::expose),
            |_, _, _, _| Ok(()),
        )
        .map(|(value, _)| value)?,
        Command::SignIn {
            username,
            password,
            remember_device,
        } => sign_in(db, &username, password.expose(), remember_device)?,
        Command::Recover {
            username,
            recovery_code,
            new_password,
        } => recover(db, &username, recovery_code.expose(), new_password.expose())?,
        Command::RedeemReset {
            reset_code,
            new_password,
            username,
        } => redeem_reset(
            db,
            reset_code.expose(),
            new_password.expose(),
            username.as_deref(),
        )?,
        Command::Upgrade { username, password } => {
            let session = session.map_or_else(|| deny(Denied::Unauthenticated), Ok)?;
            upgrade(db, session, &username, password.expose())?
        }
        Command::ChangePassword {
            current_password,
            new_password,
        } => {
            let session = session.map_or_else(|| deny(Denied::Unauthenticated), Ok)?;
            change_password(
                db,
                session,
                current_password.expose(),
                new_password.expose(),
            )?
        }
        command => {
            let session = session.map_or_else(|| deny(Denied::Unauthenticated), Ok)?;
            // Reads take no write lock: they never wait on, nor hold up, a
            // writer (a deferred transaction still reads one snapshot).
            let reads = reads_only(&command);
            let tx = if reads {
                Transaction::new(db, TransactionBehavior::Deferred)?
            } else {
                begin(db)?
            };
            let actor = authenticate(&tx, session)?;
            // A command's edits are judged for access loss together, at its
            // end, never one at a time (access_hold.rs).
            let held = !reads && access_hold::hold(&tx)?;
            let value = member_command(&tx, actor, session, command, &mut cleared_dm_routes)?;
            if held {
                access_hold::release(&tx)?;
            }
            tx.commit()?;
            value
        }
    };
    Ok((value, cleared_dm_routes))
}

/// Executes an `OnlineMembers` heartbeat inside an immediate transaction.
///
/// Lock order: acquires SQLite's `BEGIN IMMEDIATE` write lock FIRST (outside
/// any in-process presence lock), authenticates the session, then invokes
/// `on_locked(actor)` which acquires the host's `presence_gate`, samples the
/// monotonic presence clock (`now_ms`, `join_us`) AFTER the write lock is held,
/// and reads the earliest live microphone start for `(actor, voice_channel)`.
/// The guard returned by `on_locked` stays held through `tx.commit()` and is
/// returned so post-commit reconciliation completes before `presence_gate` is
/// released. An error from `on_locked` refuses the heartbeat: nothing of it
/// commits.
pub(crate) fn heartbeat_with_gate<G>(
    db: &mut Connection,
    session: Option<&str>,
    client_id: &str,
    voice_channel: Option<i64>,
    takeover: Option<bool>,
    voice: Option<&VoiceUpdate>,
    on_locked: impl FnOnce(i64) -> Result<(G, i64, i64, Option<i64>)>,
) -> Result<(i64, Value, G)> {
    let session = session.map_or_else(|| deny(Denied::Unauthenticated), Ok)?;
    let tx = begin(db)?;
    let actor = authenticate(&tx, session)?;
    let (gate, now_ms, join_us, mic_start) = on_locked(actor)?;
    let value = workspace_presence::heartbeat_at(
        &tx,
        actor,
        session,
        client_id,
        voice_channel,
        takeover,
        voice,
        now_ms,
        join_us,
        mic_start,
    )?;
    tx.commit()?;
    Ok((actor, value, gate))
}

/// Executes `LeaveWorkspace` inside an immediate transaction, acquiring
/// `BEGIN IMMEDIATE` BEFORE invoking `on_locked()` to take the host's
/// `presence_gate`. Returns the guard after `tx.commit()` so post-commit
/// reconciliation runs before releasing `presence_gate`. Also returns the
/// member who left.
pub(crate) fn leave_workspace_with_gate<G>(
    db: &mut Connection,
    session: Option<&str>,
    client_id: &str,
    on_locked: impl FnOnce() -> G,
) -> Result<(i64, Value, G)> {
    let session = session.map_or_else(|| deny(Denied::Unauthenticated), Ok)?;
    let tx = begin(db)?;
    let actor = authenticate(&tx, session)?;
    let gate = on_locked();
    let value = workspace_presence::leave(&tx, session, client_id)?;
    tx.commit()?;
    Ok((actor, value, gate))
}

/// Operator commands that only read from SQLite (never take a write lock).
pub(crate) fn admin_is_read_only(command: &AdminCommand) -> bool {
    matches!(command, AdminCommand::ListMembers)
}

/// The account commands that write nothing (checked against each handler:
/// no insert, update or delete on their path). Used both to select a deferred
/// WAL transaction and to route reads onto the host's dedicated read pool so
/// waiting writers never starve them.
pub(crate) fn is_read_only(command: &Command) -> bool {
    matches!(command, Command::PreviewInvite { .. }) || reads_only(command)
}

/// The member commands that write nothing (checked against each handler:
/// no insert, update or delete on their path).
fn reads_only(command: &Command) -> bool {
    matches!(
        command,
        Command::Whoami
            | Command::ListInvites { .. }
            | Command::ListMembers
            | Command::ListBans
            | Command::GetMemberAvatar { .. }
            | Command::GetChannelIcon { .. }
            | Command::ListChannels
            | Command::CheckChannel { .. }
            | Command::ListRoles
            | Command::GetChannelOverrides { .. }
            | Command::GetSectionOverrides { .. }
            | Command::MyPermissions
            | Command::ListVoiceInvites
            | Command::ListVoiceInviteCandidates { .. }
            | Command::ListEmojis
            | Command::GetEmoji { .. }
            | Command::ListSoundboard
            | Command::GetServerIcon
    )
}

/// The commands that can change who is in a voice room: a client's heartbeat
/// or leaving, a session ending (sign-out, recovery, reset redemption), a
/// member removed/kicked/banned, voice disconnect/move, or access/channel
/// changes. After committing one of these, the host reconciles its presence
/// announcer.
pub(crate) fn changes_rosters(command: &Command) -> bool {
    matches!(
        command,
        Command::OnlineMembers { .. }
            | Command::LeaveWorkspace { .. }
            | Command::SignOut
            | Command::ChangePassword { .. }
            | Command::Recover { .. }
            | Command::RedeemReset { .. }
            | Command::KickMember { .. }
            | Command::BanMember { .. }
            | Command::DisconnectVoice { .. }
            | Command::MoveVoiceMember { .. }
            | Command::DeleteRole { .. }
            | Command::UpdateRole { .. }
            | Command::SetRolePermissions { .. }
            | Command::AssignRole { .. }
            | Command::UnassignRole { .. }
            | Command::SetChannelOverrides { .. }
            | Command::SetSectionOverrides { .. }
            | Command::SetChannelSection { .. }
            | Command::MoveChannel { .. }
            | Command::ReorderChannels { .. }
            | Command::DeleteChannel { .. }
            | Command::DeleteSection { .. }
    )
}

/// Per-request actor facts shared by the `member_command` groups.
pub(super) struct MemberCtx {
    pub(super) is_owner: bool,
    pub(super) actor_perms: u64,
    pub(super) actor_is_super: bool,
}

impl MemberCtx {
    pub(super) fn require(&self, perm: u64) -> Result<()> {
        if (self.actor_perms & perm) == perm {
            Ok(())
        } else {
            deny(Denied::Forbidden)
        }
    }
}

fn member_command(
    tx: &Transaction,
    actor: i64,
    session: &str,
    command: Command,
    cleared_dm_routes: &mut Vec<i64>,
) -> Result<Value> {
    let actor_rank = rank(tx, actor)?;
    let is_owner = actor_rank == "owner";
    let actor_perms = permissions::resolve_server_permissions(tx, actor)?;
    let actor_is_super = is_owner || (actor_perms & PERM_ADMINISTRATOR) != 0;
    let ctx = MemberCtx {
        is_owner,
        actor_perms,
        actor_is_super,
    };
    match command {
        Command::SignOut | Command::Whoami | Command::CreateInvite { .. } | Command::ListInvites { .. } | Command::RevokeInvite { .. } | Command::OnlineMembers { .. } | Command::LeaveWorkspace { .. } | Command::ListMembers | Command::SetProfile { .. } | Command::GetMemberAvatar { .. } | Command::OpenDm { .. } => members::members_command(tx, actor, session, &ctx, command),
        Command::KickMember { .. } | Command::BanMember { .. } | Command::UnbanMember { .. } | Command::ListBans | Command::DisconnectVoice { .. } | Command::MoveVoiceMember { .. } | Command::SetServerMute { .. } | Command::InviteToVoice { .. } | Command::DeclineVoiceInvite { .. } | Command::ListVoiceInvites | Command::ListVoiceInviteCandidates { .. } | Command::IssueReset { .. } => moderation::moderation_command(tx, actor, session, &ctx, command, cleared_dm_routes),
        Command::CreateRole { .. } | Command::UpdateRole { .. } | Command::SetRolePermissions { .. } | Command::ReorderRoles { .. } | Command::DeleteRole { .. } | Command::AssignRole { .. } | Command::UnassignRole { .. } | Command::ListRoles => roles::roles_command(tx, actor, session, &ctx, command),
        Command::GetChannelOverrides { .. } | Command::SetChannelOverrides { .. } | Command::GetSectionOverrides { .. } | Command::SetSectionOverrides { .. } | Command::MyPermissions | Command::CreateChannel { .. } | Command::RenameChannel { .. } | Command::MoveChannel { .. } | Command::ReorderChannels { .. } | Command::DeleteChannel { .. } | Command::CreateSection { .. } | Command::RenameSection { .. } | Command::ReorderSections { .. } | Command::DeleteSection { .. } | Command::SetChannelSection { .. } | Command::SetChannelIcon { .. } | Command::SetChannelTopic { .. } | Command::GetChannelIcon { .. } | Command::CheckChannel { .. } | Command::ListChannels => channels::channels_command(tx, actor, session, &ctx, command),
        Command::ListEmojis | Command::CreateEmoji { .. } | Command::DeleteEmoji { .. } | Command::GetEmoji { .. } | Command::SetServerProfile { .. } | Command::GetServerIcon | Command::ListSoundboard | Command::BeginSoundboardUpload { .. } | Command::UploadSoundboardChunk { .. } | Command::CommitSoundboardUpload { .. } | Command::DeleteSoundboardClip { .. } => media_assets::media_assets_command(tx, actor, session, &ctx, command),
        Command::PreviewInvite { .. } | Command::Join { .. } | Command::SignIn { .. } | Command::Recover { .. } | Command::RedeemReset { .. } | Command::Upgrade { .. } | Command::ChangePassword { .. } => unreachable!("handled before authentication"),
    }
}
