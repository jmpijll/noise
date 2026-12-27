use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
    sync::Mutex,
    time::Instant,
};

use super::*;

/// Rate-limit refusal from per-account sign-in throttling (mapped to HTTP 429
/// `rate_limited` with `retry_after_ms` / `Retry-After`).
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

/// Consecutive sign-in failures tolerated per `(username, origin)` before
/// scoped retry backoff begins (failures 1..4 are immediate; the 5th starts
/// the first cooldown).
pub const SIGN_IN_THROTTLE_GRACE_FAILURES: u32 = 5;
/// Initial scoped `(username, origin)` retry cooldown once the grace threshold
/// is reached.
pub const SIGN_IN_THROTTLE_BASE_BACKOFF: Duration = Duration::from_secs(2);
/// Upper cap on scoped `(username, origin)` retry cooldown.
pub const SIGN_IN_THROTTLE_MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Quiet window after which recorded sign-in failure state resets.
pub const SIGN_IN_THROTTLE_RESET_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Maximum number of distinct `(username, origin)` entries tracked in memory at once.
pub const SIGN_IN_THROTTLE_MAX_SCOPED_ENTRIES: usize = 4096;
/// Maximum number of distinct normalized usernames tracked for distributed
/// retry throttling in memory at once.
pub const SIGN_IN_THROTTLE_MAX_ACCOUNTS: usize = 4096;
/// Minimum number of distinct failing origin buckets (`IPv4` / `IPv6 /64`)
/// within [`SIGN_IN_THROTTLE_RESET_WINDOW`] required before the username-wide
/// distributed bound can arm, preventing a single IP (or pair) from holding
/// another user's account in cooldown.
pub const SIGN_IN_THROTTLE_DISTRIBUTED_MIN_ORIGINS: usize = 3;
/// Total bounded failure contributions across distinct origins before the
/// permissive username-wide distributed retry cooldown arms.
pub const SIGN_IN_THROTTLE_DISTRIBUTED_GRACE_FAILURES: u32 = 15;
/// Initial username-wide distributed retry cooldown once both the distinct-origin
/// and failure thresholds are met.
pub const SIGN_IN_THROTTLE_DISTRIBUTED_BASE_BACKOFF: Duration = Duration::from_secs(2);
/// Short upper cap on username-wide distributed retry cooldown so distributed
/// wrong-password traffic is slowed without causing a prolonged lockout.
pub const SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF: Duration = Duration::from_secs(10);

/// Buckets IPv4 peers by address (normalizing IPv4-mapped IPv6) and IPv6 peers
/// by `/64` prefix so rotating IPv6 interface IDs cannot bypass scoped sign-in
/// throttling or inflate distinct-origin counts.
pub fn normalize_sign_in_origin(origin: IpAddr) -> IpAddr {
    match origin.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            let masked = u128::from(v6) & (!0u128 << 64);
            IpAddr::V6(Ipv6Addr::from(masked))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignInThrottleConfig {
    pub grace_failures: u32,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    pub reset_window: Duration,
    pub max_scoped_entries: usize,
    pub max_accounts: usize,
    pub distributed_min_origins: usize,
    pub distributed_grace_failures: u32,
    pub distributed_base_backoff: Duration,
    pub distributed_max_backoff: Duration,
}

impl Default for SignInThrottleConfig {
    fn default() -> Self {
        Self {
            grace_failures: SIGN_IN_THROTTLE_GRACE_FAILURES,
            base_backoff: SIGN_IN_THROTTLE_BASE_BACKOFF,
            max_backoff: SIGN_IN_THROTTLE_MAX_BACKOFF,
            reset_window: SIGN_IN_THROTTLE_RESET_WINDOW,
            max_scoped_entries: SIGN_IN_THROTTLE_MAX_SCOPED_ENTRIES,
            max_accounts: SIGN_IN_THROTTLE_MAX_ACCOUNTS,
            distributed_min_origins: SIGN_IN_THROTTLE_DISTRIBUTED_MIN_ORIGINS,
            distributed_grace_failures: SIGN_IN_THROTTLE_DISTRIBUTED_GRACE_FAILURES,
            distributed_base_backoff: SIGN_IN_THROTTLE_DISTRIBUTED_BASE_BACKOFF,
            distributed_max_backoff: SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ThrottleEntry {
    failures: u32,
    last_failure: Instant,
    blocked_until: Option<Instant>,
}

#[derive(Debug, Clone)]
struct AccountThrottleEntry {
    failures: u32,
    last_failure: Instant,
    blocked_until: Option<Instant>,
    recent_origins: Vec<(IpAddr, Instant)>,
}

#[derive(Debug, Default)]
struct ThrottleState {
    scoped: HashMap<(String, IpAddr), ThrottleEntry>,
    accounts: HashMap<String, AccountThrottleEntry>,
}

fn backoff_duration(
    failures: u32,
    grace_failures: u32,
    base_backoff: Duration,
    max_backoff: Duration,
) -> Option<Duration> {
    if failures < grace_failures || max_backoff.is_zero() {
        return None;
    }
    let shift = (failures - grace_failures).min(16);
    let mult = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
    Some(base_backoff.saturating_mul(mult).min(max_backoff))
}

/// Bounded, non-enumerating retry throttle for `account.sign_in`.
///
/// Primary cooldowns are scoped by `(normalized_username, origin_bucket)` (where
/// usernames are ASCII-lowercased to match SQLite's `COLLATE NOCASE` uniqueness,
/// IPv4-mapped IPv6 is canonicalized to IPv4, and IPv6 addresses are bucketed by
/// `/64`), so one IP cannot hold another user's account in perpetual cooldown.
/// A secondary, more permissive username-wide bound engages only after failures
/// arrive from at least [`SIGN_IN_THROTTLE_DISTRIBUTED_MIN_ORIGINS`] distinct
/// origin buckets (with each origin's contribution capped at `grace_failures`),
/// slowing distributed wrong-password traffic without causing a long lockout.
///
/// Existing accounts, banned accounts, and unknown usernames behave identically.
/// Attempts arriving during an active cooldown are rejected immediately without
/// extending the deadline.
#[derive(Debug)]
pub struct SignInThrottle {
    config: SignInThrottleConfig,
    state: Mutex<ThrottleState>,
}

impl Default for SignInThrottle {
    fn default() -> Self {
        Self::new()
    }
}

impl SignInThrottle {
    pub fn new() -> Self {
        Self::with_config(SignInThrottleConfig::default())
    }

    pub fn with_config(mut config: SignInThrottleConfig) -> Self {
        config.grace_failures = config.grace_failures.max(1);
        config.max_backoff = config.max_backoff.max(config.base_backoff);
        config.max_scoped_entries = config.max_scoped_entries.max(1);
        config.max_accounts = config.max_accounts.max(1);
        config.distributed_min_origins = config.distributed_min_origins.max(1);
        config.distributed_grace_failures = config.distributed_grace_failures.max(1);
        config.distributed_max_backoff = config
            .distributed_max_backoff
            .max(config.distributed_base_backoff);
        Self {
            config,
            state: Mutex::new(ThrottleState::default()),
        }
    }

    fn normalize_key(username: &str) -> Option<String> {
        valid_username(username).then(|| username.to_ascii_lowercase())
    }

    /// Rejects `(username, origin)` with [`RateLimited`] if either its scoped
    /// `(username, origin)` cooldown or the username-wide distributed cooldown
    /// is currently active. Never extends a cooldown or increments failure counts.
    pub fn check(&self, username: &str, origin: IpAddr, now: Instant) -> Result<()> {
        let Some(user_key) = Self::normalize_key(username) else {
            return Ok(());
        };
        let origin_key = normalize_sign_in_origin(origin);
        let scoped_key = (user_key.clone(), origin_key);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut max_remaining: Option<Duration> = None;

        if let Some(entry) = state.scoped.get(&scoped_key).copied() {
            if let Some(until) = entry.blocked_until
                && now < until
            {
                let rem = until.saturating_duration_since(now);
                max_remaining = Some(max_remaining.map_or(rem, |prev| prev.max(rem)));
            } else if now.saturating_duration_since(entry.last_failure) >= self.config.reset_window
            {
                state.scoped.remove(&scoped_key);
            }
        }

        if let Some((blocked_until, last_failure)) = state
            .accounts
            .get(&user_key)
            .map(|entry| (entry.blocked_until, entry.last_failure))
        {
            if let Some(until) = blocked_until
                && now < until
            {
                let rem = until.saturating_duration_since(now);
                max_remaining = Some(max_remaining.map_or(rem, |prev| prev.max(rem)));
            } else if now.saturating_duration_since(last_failure) >= self.config.reset_window {
                state.accounts.remove(&user_key);
            }
        }

        if let Some(remaining) = max_remaining {
            let retry_after_ms = u64::try_from(remaining.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            return Err(RateLimited { retry_after_ms }.into());
        }
        Ok(())
    }

    /// Records one failed sign-in attempt for `(username, origin)` (whether
    /// active, banned, or unknown). Arms a bounded scoped cooldown once the
    /// per-origin grace count is reached, and contributes up to `grace_failures`
    /// per origin toward the permissive username-wide distributed bound.
    pub fn record_failure(&self, username: &str, origin: IpAddr, now: Instant) {
        let Some(user_key) = Self::normalize_key(username) else {
            return;
        };
        let origin_key = normalize_sign_in_origin(origin);
        let scoped_key = (user_key.clone(), origin_key);
        let reset_window = self.config.reset_window;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 1. Update scoped `(username, origin)` entry (bounded).
        if !state.scoped.contains_key(&scoped_key)
            && state.scoped.len() >= self.config.max_scoped_entries
        {
            state.scoped.retain(|_, entry| {
                entry.blocked_until.is_some_and(|until| now < until)
                    || now.saturating_duration_since(entry.last_failure) < reset_window
            });
            if state.scoped.len() >= self.config.max_scoped_entries
                && let Some(evict) = state
                    .scoped
                    .iter()
                    .min_by_key(|(_, entry)| {
                        (
                            entry.blocked_until.is_some_and(|until| now < until),
                            entry.failures,
                            entry.last_failure,
                        )
                    })
                    .map(|(k, _)| k.clone())
            {
                state.scoped.remove(&evict);
            }
        }
        let scoped_entry = state.scoped.entry(scoped_key).or_insert(ThrottleEntry {
            failures: 0,
            last_failure: now,
            blocked_until: None,
        });
        if scoped_entry.failures > 0
            && now.saturating_duration_since(scoped_entry.last_failure) >= reset_window
            && scoped_entry.blocked_until.is_none_or(|until| now >= until)
        {
            scoped_entry.failures = 0;
            scoped_entry.blocked_until = None;
        }
        scoped_entry.failures = scoped_entry.failures.saturating_add(1);
        scoped_entry.last_failure = now;
        if let Some(d) = backoff_duration(
            scoped_entry.failures,
            self.config.grace_failures,
            self.config.base_backoff,
            self.config.max_backoff,
        ) {
            let candidate = now + d;
            scoped_entry.blocked_until = Some(
                scoped_entry
                    .blocked_until
                    .map_or(candidate, |existing| existing.max(candidate)),
            );
        }
        let contributes_to_distributed = scoped_entry.failures <= self.config.grace_failures;

        // 2. Update username-wide distributed entry (bounded), capping each
        //    origin's contribution so one IP cannot trigger or sustain an
        //    account-wide cooldown.
        if !contributes_to_distributed {
            return;
        }
        if !state.accounts.contains_key(&user_key)
            && state.accounts.len() >= self.config.max_accounts
        {
            state.accounts.retain(|_, entry| {
                entry.blocked_until.is_some_and(|until| now < until)
                    || now.saturating_duration_since(entry.last_failure) < reset_window
            });
            if state.accounts.len() >= self.config.max_accounts
                && let Some(evict) = state
                    .accounts
                    .iter()
                    .min_by_key(|(_, entry)| {
                        (
                            entry.blocked_until.is_some_and(|until| now < until),
                            entry.recent_origins.len(),
                            entry.failures,
                            entry.last_failure,
                        )
                    })
                    .map(|(k, _)| k.clone())
            {
                state.accounts.remove(&evict);
            }
        }
        let account_entry =
            state
                .accounts
                .entry(user_key)
                .or_insert_with(|| AccountThrottleEntry {
                    failures: 0,
                    last_failure: now,
                    blocked_until: None,
                    recent_origins: Vec::new(),
                });
        if account_entry.failures > 0
            && now.saturating_duration_since(account_entry.last_failure) >= reset_window
            && account_entry.blocked_until.is_none_or(|until| now >= until)
        {
            account_entry.failures = 0;
            account_entry.blocked_until = None;
            account_entry.recent_origins.clear();
        }
        account_entry
            .recent_origins
            .retain(|(_, ts)| now.saturating_duration_since(*ts) < reset_window);
        if let Some(idx) = account_entry
            .recent_origins
            .iter()
            .position(|(ip, _)| *ip == origin_key)
        {
            account_entry.recent_origins[idx].1 = now;
        } else if account_entry.recent_origins.len() < self.config.distributed_min_origins {
            account_entry.recent_origins.push((origin_key, now));
        } else if let Some(oldest) = account_entry
            .recent_origins
            .iter_mut()
            .min_by_key(|(_, ts)| *ts)
        {
            *oldest = (origin_key, now);
        }
        account_entry.failures = account_entry.failures.saturating_add(1);
        account_entry.last_failure = now;
        if account_entry.recent_origins.len() >= self.config.distributed_min_origins
            && let Some(d) = backoff_duration(
                account_entry.failures,
                self.config.distributed_grace_failures,
                self.config.distributed_base_backoff,
                self.config.distributed_max_backoff,
            )
        {
            let candidate = now + d;
            account_entry.blocked_until = Some(
                account_entry
                    .blocked_until
                    .map_or(candidate, |existing| existing.max(candidate)),
            );
        }
    }

    /// Clears scoped retry backoff state for `(username, origin)` and resets
    /// username-wide distributed failure state after a successful sign-in.
    /// Other origins' scoped cooldowns remain intact.
    pub fn record_success(&self, username: &str, origin: IpAddr) {
        let Some(user_key) = Self::normalize_key(username) else {
            return;
        };
        let origin_key = normalize_sign_in_origin(origin);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.scoped.remove(&(user_key.clone(), origin_key));
        state.accounts.remove(&user_key);
    }
}

/// Resolve a bearer session to an active member.
pub fn authenticate(db: &Connection, session: &str) -> Result<i64> {
    authenticate_at(db, session, now())
}

pub(crate) fn authenticate_at(db: &Connection, session: &str, now_secs: i64) -> Result<i64> {
    if !well_formed(session) {
        return deny(Denied::Unauthenticated);
    }
    let digest = hash(SESSION, session);
    let member = db
        .prepare_cached(
            "SELECT s.member_id
             FROM sessions s
             JOIN members m ON m.id = s.member_id
             LEFT JOIN session_expiries se ON se.token_hash = s.token_hash
             WHERE s.token_hash = ?1
               AND m.removed_at IS NULL
               AND (se.expires_at IS NULL OR se.expires_at > ?2)",
        )?
        .query_row(params![&digest, now_secs], |r| r.get(0))
        .optional()?;
    if let Some(id) = member {
        AUTH_OBSERVED.with(|cell| {
            if let Some(flag) = cell.borrow().as_ref() {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        return Ok(id);
    }
    let removed: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM removed_sessions WHERE token_hash=?1)")?
        .query_row([&digest], |r| r.get(0))?;
    deny(if removed {
        Denied::Removed
    } else {
        Denied::Unauthenticated
    })
}

/// If `session` belongs to a session revoked by kick/ban, returns its former
/// `member_id` so `events.wait` can deliver the single `moderation` reason
/// event before closing out the session. Returns `None` for active, signed-out,
/// or unknown sessions.
pub(crate) fn removed_session_member(db: &Connection, session: &str) -> Result<Option<i64>> {
    if !well_formed(session) {
        return Ok(None);
    }
    let digest = hash(SESSION, session);
    let member_id: Option<i64> = db
        .prepare_cached("SELECT member_id FROM removed_sessions WHERE token_hash = ?1")?
        .query_row([&digest], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(member_id)
}

/// Whether `member` is currently server-muted in voice.
pub fn is_server_muted(db: &Connection, member: i64) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT server_muted FROM members WHERE id = ?1 AND removed_at IS NULL")?
        .query_row([member], |r| r.get::<_, bool>(0))
        .optional()?
        .unwrap_or(false))
}

/// All active members currently server-muted in voice (loaded on host startup).
pub(crate) fn all_server_muted_members(db: &Connection) -> Result<Vec<i64>> {
    let mut stmt =
        db.prepare_cached("SELECT id FROM members WHERE removed_at IS NULL AND server_muted = 1")?;
    let rows = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

thread_local! {
    static AUTH_OBSERVED: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `f` while recording whether [`authenticate`] succeeded on this thread.
/// Used by the web transport to release a connection's pre-auth slot only after
/// real session authentication, never merely because a request carried a
/// `session` field.
pub(crate) fn with_auth_observer<R>(
    flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    f: impl FnOnce() -> R,
) -> R {
    struct Reset(Option<std::sync::Arc<std::sync::atomic::AtomicBool>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            AUTH_OBSERVED.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }
    let prev = AUTH_OBSERVED.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), flag));
    let _reset = Reset(prev);
    f()
}

/// Authorize `member` to view `channel` of `kind` ("text" or "voice"). Call it
/// in the same transaction as the read or write it guards. Uses the full
/// 5-step scoped permission model (and DM membership for DMs).
pub fn require_channel(db: &Connection, member: i64, channel: i64, kind: &str) -> Result<()> {
    if kind != "text" && kind != "voice" {
        return deny(Denied::InvalidInput("kind"));
    }
    require_channel_in(db, member, channel, &[kind], PERM_VIEW_CHANNELS)
}

/// Authorize `member` to connect to voice `channel` (`view_channels` + `connect_voice`).
pub fn require_voice_connect(db: &Connection, member: i64, channel: i64) -> Result<()> {
    require_channel_in(
        db,
        member,
        channel,
        &["voice"],
        PERM_VIEW_CHANNELS | PERM_CONNECT_VOICE,
    )
}

/// Authorize `member` for a specific channel permission set (`perm` mask) on a
/// voice channel (`view_channels` is always required).
pub fn require_voice_permission(
    db: &Connection,
    member: i64,
    channel: i64,
    perm: u64,
) -> Result<()> {
    require_channel_in(db, member, channel, &["voice"], PERM_VIEW_CHANNELS | perm)
}

/// Authorize `member` for chat history or typing inside either a `"text"` or
/// `"voice"` channel (for integrated voice-channel text chat), checking
/// `view_channels` (or DM membership for DMs).
pub fn require_chat_channel(db: &Connection, member: i64, channel: i64) -> Result<()> {
    require_channel_in(db, member, channel, &["text", "voice"], PERM_VIEW_CHANNELS)
}

/// Authorize `member` for a specific channel permission (e.g. `PERM_SEND_MESSAGES`
/// or `PERM_MANAGE_MESSAGES`) in a text or voice channel (or DM).
pub fn require_chat_permission(
    db: &Connection,
    member: i64,
    channel: i64,
    perm: u64,
) -> Result<()> {
    require_channel_in(
        db,
        member,
        channel,
        &["text", "voice"],
        PERM_VIEW_CHANNELS | perm,
    )
}

pub(super) fn require_channel_in(
    db: &Connection,
    member: i64,
    channel: i64,
    allowed: &[&str],
    required_perms: u64,
) -> Result<()> {
    let Some(actual) = db
        .prepare_cached("SELECT kind FROM channels WHERE id = ?1")?
        .query_row([channel], |r| r.get::<_, String>(0))
        .optional()?
    else {
        return deny(Denied::NotFound);
    };
    if !allowed.contains(&actual.as_str()) {
        return deny(Denied::NotFound);
    }
    if !active(db, member)? {
        return deny(Denied::Unauthenticated);
    }
    let resolved = permissions::resolve_channel_permissions(db, member, channel)?;
    if (resolved & required_perms) != required_perms {
        return deny(Denied::Forbidden);
    }
    Ok(())
}

/// The channels among `channels` where `member` may read chat: the rule of
/// `require_chat_channel` for many channels at once.
pub fn readable_chat_channels(
    db: &Connection,
    member: i64,
    channels: &[i64],
) -> Result<std::collections::HashSet<i64>> {
    permissions::filter_viewable_channels(db, member, channels)
}

/// Every chat channel `member` may read now (text and voice channels and their
/// DMs), by id: the rule of `require_chat_channel` in one pass.
pub fn readable_chat_channel_ids(db: &Connection, member: i64) -> Result<Vec<i64>> {
    permissions::all_viewable_chat_channel_ids(db, member)
}

/// Active members and their display names, for finding @mentions.
pub fn member_names(db: &Connection) -> Result<Vec<(i64, String)>> {
    let mut stmt = db.prepare_cached(
        "SELECT id, display_name FROM members WHERE removed_at IS NULL ORDER BY id",
    )?;
    let names = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// When `member` joined, in milliseconds (0 when unknown).
pub fn member_joined_ms(db: &Connection, member: i64) -> Result<i64> {
    let joined: Option<i64> = db
        .query_row("SELECT joined_at FROM members WHERE id = ?1", [member], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(joined.unwrap_or(0).saturating_mul(1000))
}

pub(crate) enum SignInLookup {
    Active { member: i64, password_hash: String },
    Banned { password_hash: String },
    Unknown,
}

pub(crate) fn lookup_sign_in(
    db: &Connection,
    username: &str,
    password: &str,
) -> Result<SignInLookup> {
    if !valid_username(username) || !valid_password(password) {
        return Ok(SignInLookup::Unknown);
    }
    let row = db
        .query_row(
            "SELECT a.member_id, a.password_hash FROM accounts a JOIN members m ON m.id = a.member_id
             WHERE a.username = ?1 AND m.removed_at IS NULL",
            [username],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((member, password_hash)) = row {
        return Ok(SignInLookup::Active {
            member,
            password_hash,
        });
    }
    let banned_hash: Option<String> = db
        .query_row(
            "SELECT password_hash FROM bans WHERE username = ?1 COLLATE NOCASE AND password_hash IS NOT NULL",
            [username],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match banned_hash {
        Some(password_hash) => SignInLookup::Banned { password_hash },
        None => SignInLookup::Unknown,
    })
}

pub(crate) fn verify_sign_in_lookup(lookup: SignInLookup, password: &str) -> Result<(i64, String)> {
    match lookup {
        SignInLookup::Active {
            member,
            password_hash,
        } => {
            if !verify_password(password, &password_hash) {
                return deny(Denied::InvalidCredentials);
            }
            Ok((member, password_hash))
        }
        SignInLookup::Banned { password_hash } => {
            if verify_password(password, &password_hash) {
                return deny(Denied::Banned);
            }
            deny(Denied::InvalidCredentials)
        }
        SignInLookup::Unknown => {
            // Same cost as a real attempt.
            verify_password(password, dummy_hash());
            deny(Denied::InvalidCredentials)
        }
    }
}

pub(crate) fn finish_sign_in(
    db: &mut Connection,
    member: i64,
    expected_hash: &str,
    remember_device: bool,
) -> Result<Value> {
    finish_sign_in_with_eviction(db, member, expected_hash, remember_device).map(|(value, _)| value)
}

pub(crate) fn finish_sign_in_with_eviction(
    db: &mut Connection,
    member: i64,
    expected_hash: &str,
    remember_device: bool,
) -> Result<(Value, usize)> {
    finish_sign_in_at(
        db,
        member,
        expected_hash,
        remember_device,
        now(),
        MAX_SESSIONS_PER_ACCOUNT,
        workspace_presence::clock_ms(),
    )
}

fn finish_sign_in_at(
    db: &mut Connection,
    member: i64,
    expected_hash: &str,
    remember_device: bool,
    issued_at: i64,
    max_sessions: usize,
    presence_now_ms: i64,
) -> Result<(Value, usize)> {
    let token = random_token()?;
    let tx = begin(db)?;
    // The password may have been reset while we verified it.
    let current: Option<String> = tx
        .query_row(
            "SELECT a.password_hash FROM accounts a JOIN members m ON m.id = a.member_id
             WHERE a.member_id = ?1 AND m.removed_at IS NULL",
            [member],
            |r| r.get(0),
        )
        .optional()?;
    if current.as_deref() != Some(expected_hash) {
        return deny(Denied::InvalidCredentials);
    }
    prune_expired_member_sessions(&tx, member, issued_at)?;
    let evicted = cap_member_sessions_at(&tx, member, max_sessions, presence_now_ms)?;
    let ttl = if remember_device {
        REMEMBERED_SESSION_TTL
    } else {
        ACCOUNT_SESSION_TTL
    };
    let expires_at = issued_at.saturating_add(ttl);
    insert_session_at(&tx, &token, member, issued_at, Some(expires_at))?;
    let mut value = member_json(&tx, member)?;
    value["token"] = json!(token);
    if remember_device {
        value["expires_at"] = json!(expires_at);
    }
    tx.commit()?;
    Ok((value, evicted))
}

/// Keeps at most `max_sessions - 1` existing live sessions for `member` so
/// inserting a newly signed-in session stays within `max_sessions`.
///
/// Eviction order is defensive and graceful: idle expiring sign-in tokens
/// (`session_expiries` present) are evicted oldest-first ahead of idle
/// legacy/guest sessions (no `session_expiries` row), while live workspace
/// sessions and especially active voice sessions are preserved whenever
/// possible. All sessions remain subject to `max_sessions` with no unbounded
/// exception.
fn cap_member_sessions_at(
    tx: &Transaction,
    member: i64,
    max_sessions: usize,
    presence_now_ms: i64,
) -> Result<usize> {
    let keep = max_sessions.saturating_sub(1);
    let current: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sessions WHERE member_id = ?1",
        [member],
        |r| r.get(0),
    )?;
    let current = usize::try_from(current.max(0)).unwrap_or(0);
    if current <= keep {
        return Ok(0);
    }
    let excess = i64::try_from(current - keep).unwrap_or(i64::MAX);
    let presence_cutoff = workspace_presence::cutoff_at(presence_now_ms);
    let evicted = tx.execute(
        "DELETE FROM sessions
         WHERE token_hash IN (
             SELECT s.token_hash
             FROM sessions s
             LEFT JOIN active_member_clients a
               ON a.member_id = s.member_id
              AND a.token_hash = s.token_hash
              AND a.updated_at > ?2
             LEFT JOIN session_expiries se
               ON se.token_hash = s.token_hash
             WHERE s.member_id = ?1
             ORDER BY
                 (a.token_hash IS NOT NULL OR EXISTS(
                     SELECT 1 FROM workspace_presence wp
                     WHERE wp.token_hash = s.token_hash
                       AND wp.seen_at > ?2
                       AND wp.voice_channel IS NOT NULL
                 )) ASC,
                 EXISTS(
                     SELECT 1 FROM workspace_presence wp
                     WHERE wp.token_hash = s.token_hash
                       AND wp.seen_at > ?2
                 ) ASC,
                 (se.token_hash IS NULL) ASC,
                 COALESCE((
                     SELECT MAX(wp.seen_at) FROM workspace_presence wp
                     WHERE wp.token_hash = s.token_hash AND wp.seen_at > ?2
                 ), 0) ASC,
                 s.created_at ASC,
                 s.token_hash ASC
             LIMIT ?3
         )",
        params![member, presence_cutoff, excess],
    )?;
    Ok(evicted)
}

pub(super) fn sign_in(
    db: &mut Connection,
    username: &str,
    password: &str,
    remember_device: bool,
) -> Result<Value> {
    let lookup = lookup_sign_in(db, username, password)?;
    let (member, stored) = verify_sign_in_lookup(lookup, password)?;
    finish_sign_in(db, member, &stored, remember_device)
}

pub(crate) struct UpgradeLookup {
    pub actor: i64,
    pub existing: Option<(String, String)>,
}

pub(crate) enum PreparedUpgrade {
    Rotate {
        actor: i64,
        expected_hash: String,
    },
    Create {
        actor: i64,
        username: String,
        password_hash: String,
    },
}

pub(crate) fn lookup_upgrade(
    db: &Connection,
    session: &str,
    username: &str,
    password: &str,
) -> Result<UpgradeLookup> {
    if !valid_username(username) {
        return deny(Denied::InvalidInput("username"));
    }
    if !valid_password(password) {
        return deny(Denied::InvalidInput("password"));
    }
    let actor = authenticate(db, session)?;
    let existing = account(db, actor)?;
    Ok(UpgradeLookup { actor, existing })
}

pub(crate) fn prepare_upgrade(
    lookup: UpgradeLookup,
    username: String,
    password: &str,
) -> Result<PreparedUpgrade> {
    match lookup.existing {
        Some((name, stored)) => {
            if !name.eq_ignore_ascii_case(&username) || !verify_password(password, &stored) {
                return deny(Denied::Conflict("account_exists"));
            }
            Ok(PreparedUpgrade::Rotate {
                actor: lookup.actor,
                expected_hash: stored,
            })
        }
        None => Ok(PreparedUpgrade::Create {
            actor: lookup.actor,
            username,
            password_hash: hash_password(password)?,
        }),
    }
}

pub(crate) fn finish_upgrade(
    db: &mut Connection,
    session: &str,
    prepared: PreparedUpgrade,
) -> Result<Value> {
    let recovery = random_token()?;
    let tx = begin(db)?;
    let actor = match &prepared {
        PreparedUpgrade::Rotate { actor, .. } | PreparedUpgrade::Create { actor, .. } => *actor,
    };
    if authenticate(&tx, session)? != actor {
        return deny(Denied::Unauthenticated);
    }
    match (prepared, account(&tx, actor)?) {
        (PreparedUpgrade::Rotate { expected_hash, .. }, Some((_, now_stored)))
            if expected_hash == now_stored =>
        {
            tx.execute(
                "UPDATE accounts SET recovery_hash = ?1 WHERE member_id = ?2",
                params![hash(RECOVERY, &recovery), actor],
            )?;
        }
        (
            PreparedUpgrade::Create {
                username,
                password_hash,
                ..
            },
            None,
        ) => {
            let banned_name: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM bans WHERE username = ?1 COLLATE NOCASE)",
                [username.as_str()],
                |r| r.get(0),
            )?;
            if banned_name {
                return deny(Denied::Banned);
            }
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE username = ?1)",
                [username.as_str()],
                |r| r.get(0),
            )?;
            if taken {
                return deny(Denied::Conflict("username_taken"));
            }
            tx.execute(
                "INSERT INTO accounts(member_id, username, password_hash, recovery_hash)
                 VALUES (?1, ?2, ?3, ?4)",
                params![actor, username, password_hash, hash(RECOVERY, &recovery)],
            )?;
        }
        _ => return deny(Denied::Conflict("account_exists")),
    }
    let mut value = member_json(&tx, actor)?;
    value["recovery_code"] = json!(recovery);
    tx.commit()?;
    Ok(value)
}

pub(super) fn upgrade(
    db: &mut Connection,
    session: &str,
    username: &str,
    password: &str,
) -> Result<Value> {
    let lookup = lookup_upgrade(db, session, username, password)?;
    let prepared = prepare_upgrade(lookup, username.to_owned(), password)?;
    finish_upgrade(db, session, prepared)
}

pub(crate) fn prepare_recover(username: &str, code: &str, new_password: &str) -> Result<String> {
    if !valid_password(new_password) {
        return deny(Denied::InvalidInput("new_password"));
    }
    if !valid_username(username) || !well_formed(code) {
        return deny(Denied::InvalidCredentials);
    }
    hash_password(new_password)
}

pub(crate) fn finish_recover(
    db: &mut Connection,
    username: &str,
    code: &str,
    password_hash: &str,
) -> Result<Value> {
    let tx = begin(db)?;
    let row = tx
        .query_row(
            "SELECT a.member_id, a.recovery_hash FROM accounts a JOIN members m ON m.id = a.member_id
             WHERE a.username = ?1 AND m.removed_at IS NULL",
            [username],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let presented = hash(RECOVERY, code);
    let Some((member, _)) = row.filter(|(_, stored)| bool::from(stored.ct_eq(&presented))) else {
        let banned_rec: Option<Vec<u8>> = tx
            .query_row(
                "SELECT recovery_hash FROM bans WHERE username = ?1 COLLATE NOCASE AND recovery_hash IS NOT NULL",
                [username],
                |r| r.get(0),
            )
            .optional()?;
        if banned_rec.is_some_and(|stored| bool::from(stored.ct_eq(&presented))) {
            return deny(Denied::Banned);
        }
        return deny(Denied::InvalidCredentials);
    };
    let value = reset_account(&tx, member, None, password_hash)?;
    tx.commit()?;
    Ok(value)
}

pub(super) fn recover(
    db: &mut Connection,
    username: &str,
    code: &str,
    new_password: &str,
) -> Result<Value> {
    let password_hash = prepare_recover(username, code, new_password)?;
    finish_recover(db, username, code, &password_hash)
}

pub(crate) fn prepare_redeem_reset(code: &str, new_password: &str) -> Result<String> {
    if !valid_password(new_password) {
        return deny(Denied::InvalidInput("new_password"));
    }
    if !well_formed(code) {
        return deny(Denied::InvalidCredentials);
    }
    hash_password(new_password)
}

pub(crate) fn finish_redeem_reset(
    db: &mut Connection,
    code: &str,
    password_hash: &str,
    username: Option<&str>,
) -> Result<Value> {
    let tx = begin(db)?;
    let row = tx
        .query_row(
            "SELECT r.member_id, r.expires_at FROM resets r JOIN members m ON m.id = r.member_id
             WHERE r.code_hash = ?1 AND m.removed_at IS NULL",
            [hash(RESET, code)],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    let Some((member, _)) = row.filter(|(_, expires_at)| *expires_at > now()) else {
        return deny(Denied::InvalidCredentials);
    };
    let new_username = match (account(&tx, member)?, username) {
        (Some((name, _)), Some(given)) if !name.eq_ignore_ascii_case(given) => {
            return deny(Denied::InvalidCredentials);
        }
        (Some(_), _) => None,
        (None, None) => return deny(Denied::InvalidInput("username")),
        (None, Some(given)) => {
            if !valid_username(given) {
                return deny(Denied::InvalidInput("username"));
            }
            let banned_name: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM bans WHERE username = ?1 COLLATE NOCASE)",
                [given],
                |r| r.get(0),
            )?;
            if banned_name {
                return deny(Denied::Banned);
            }
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE username = ?1)",
                [given],
                |r| r.get(0),
            )?;
            if taken {
                return deny(Denied::Conflict("username_taken"));
            }
            Some(given)
        }
    };
    let value = reset_account(&tx, member, new_username, password_hash)?;
    tx.commit()?;
    Ok(value)
}

pub(super) fn redeem_reset(
    db: &mut Connection,
    code: &str,
    new_password: &str,
    username: Option<&str>,
) -> Result<Value> {
    let password_hash = prepare_redeem_reset(code, new_password)?;
    finish_redeem_reset(db, code, &password_hash, username)
}

pub(crate) struct ChangePasswordLookup {
    pub actor: i64,
    pub current_hash: String,
}

pub(crate) struct PreparedChangePassword {
    pub actor: i64,
    pub expected_hash: String,
    pub new_hash: String,
}

pub(crate) fn lookup_change_password(
    db: &Connection,
    session: &str,
    new_password: &str,
) -> Result<ChangePasswordLookup> {
    if !valid_password(new_password) {
        return deny(Denied::InvalidInput("new_password"));
    }
    let actor = authenticate(db, session)?;
    let Some((_, current_hash)) = account(db, actor)? else {
        return deny(Denied::Conflict("no_account"));
    };
    Ok(ChangePasswordLookup {
        actor,
        current_hash,
    })
}

pub(crate) fn prepare_change_password(
    lookup: ChangePasswordLookup,
    current_password: &str,
    new_password: &str,
) -> Result<PreparedChangePassword> {
    if !valid_password(current_password) || !verify_password(current_password, &lookup.current_hash)
    {
        return deny(Denied::InvalidCredentials);
    }
    let new_hash = hash_password(new_password)?;
    Ok(PreparedChangePassword {
        actor: lookup.actor,
        expected_hash: lookup.current_hash,
        new_hash,
    })
}

pub(crate) fn finish_change_password(
    db: &mut Connection,
    session: &str,
    prepared: PreparedChangePassword,
) -> Result<Value> {
    let tx = begin(db)?;
    let ts = now();
    if authenticate_at(&tx, session, ts)? != prepared.actor {
        return deny(Denied::Unauthenticated);
    }
    let Some((_, current_hash)) = account(&tx, prepared.actor)? else {
        return deny(Denied::Conflict("no_account"));
    };
    if current_hash != prepared.expected_hash {
        return deny(Denied::InvalidCredentials);
    }
    // Keep the existing recovery_hash unchanged; only update password_hash.
    tx.execute(
        "UPDATE accounts SET password_hash = ?1 WHERE member_id = ?2",
        params![prepared.new_hash, prepared.actor],
    )?;
    // Revoke all OTHER active sessions while keeping the caller's current session.
    prune_expired_member_sessions(&tx, prepared.actor, ts)?;
    let current_session_hash = hash(SESSION, session);
    let revoked = tx.execute(
        "DELETE FROM sessions WHERE member_id = ?1 AND token_hash != ?2",
        params![prepared.actor, current_session_hash],
    )?;
    tx.execute("DELETE FROM resets WHERE member_id = ?1", [prepared.actor])?;
    tx.commit()?;
    Ok(json!({
        "changed": true,
        "sessions_revoked": revoked,
        "recovery_code_unchanged": true,
    }))
}

pub(super) fn change_password(
    db: &mut Connection,
    session: &str,
    current_password: &str,
    new_password: &str,
) -> Result<Value> {
    let lookup = lookup_change_password(db, session, new_password)?;
    let prepared = prepare_change_password(lookup, current_password, new_password)?;
    finish_change_password(db, session, prepared)
}

/// Shared tail of both recovery paths: new password, fresh recovery code, all
/// prior sessions and pending resets revoked, one new session.
pub(super) fn reset_account(
    tx: &Transaction,
    member: i64,
    create_username: Option<&str>,
    password_hash: &str,
) -> Result<Value> {
    let recovery = random_token()?;
    let token = random_token()?;
    match create_username {
        Some(username) => tx.execute(
            "INSERT INTO accounts(member_id, username, password_hash, recovery_hash) VALUES (?1, ?2, ?3, ?4)",
            params![member, username, password_hash, hash(RECOVERY, &recovery)],
        )?,
        None => tx.execute(
            "UPDATE accounts SET password_hash = ?1, recovery_hash = ?2 WHERE member_id = ?3",
            params![password_hash, hash(RECOVERY, &recovery), member],
        )?,
    };
    // Every session goes, and with them the member's clients in any voice
    // room (workspace_presence cascades); the host's presence announcer
    // reconciles after commit.
    tx.execute("DELETE FROM sessions WHERE member_id = ?1", [member])?;
    tx.execute("DELETE FROM resets WHERE member_id = ?1", [member])?;
    let issued_at = now();
    let expires_at = issued_at.saturating_add(ACCOUNT_SESSION_TTL);
    insert_session_at(tx, &token, member, issued_at, Some(expires_at))?;
    let mut value = member_json(tx, member)?;
    value["token"] = json!(token);
    value["recovery_code"] = json!(recovery);
    value["sessions_revoked"] = json!(true);
    value["expires_at"] = json!(expires_at);
    Ok(value)
}

pub(super) fn hash_password(password: &str) -> Result<String> {
    let mut salt = [0u8; 16];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| anyhow!("OS random number generator unavailable"))?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| anyhow!("salt encoding failed"))?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| anyhow!("password hashing failed"))?
        .to_string())
}

pub(super) fn verify_password(password: &str, stored: &str) -> bool {
    PasswordHash::new(stored).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// Equalizes the cost of unknown-username sign-ins.
pub(super) fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| hash_password("noise-dummy-password").unwrap_or_default())
}

/// Maximum number of expired account sessions deleted per periodic
/// maintenance pass so cleanup stays bounded under heavy churn.
pub const EXPIRED_SESSION_PRUNE_BATCH: usize = 256;

/// Delete up to [`EXPIRED_SESSION_PRUNE_BATCH`] expired account sessions
/// (both remembered and ordinary non-remembered sign-in/recovery sessions,
/// cascading to `session_expiries`, `workspace_presence`, and
/// `active_member_clients`).
///
/// Uses a read-only indexed check before taking a write transaction so normal
/// maintenance ticks with nothing expired take no write lock, and returns `0`
/// without error if `session_expiries` is absent (e.g., on an unmigrated or
/// rolled-back RC16 database).
pub fn prune_expired_sessions(db: &mut Connection) -> Result<usize> {
    prune_expired_sessions_at(db, now(), EXPIRED_SESSION_PRUNE_BATCH)
}

/// Like [`prune_expired_sessions`], with explicit clock (`now_secs`) and batch
/// `limit` for deterministic tests.
pub fn prune_expired_sessions_at(
    db: &mut Connection,
    now_secs: i64,
    limit: usize,
) -> Result<usize> {
    if limit == 0 || !table_exists(db, "session_expiries")? {
        return Ok(0);
    }
    let has_expired: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM session_expiries WHERE expires_at <= ?1)")?
        .query_row([now_secs], |r| r.get(0))?;
    if !has_expired {
        return Ok(0);
    }
    let tx = begin(db)?;
    let deleted = tx.execute(
        "DELETE FROM sessions
         WHERE token_hash IN (
             SELECT token_hash
             FROM session_expiries
             WHERE expires_at <= ?1
             ORDER BY expires_at ASC
             LIMIT ?2
         )",
        params![now_secs, i64::try_from(limit).unwrap_or(i64::MAX)],
    )?;
    tx.commit()?;
    Ok(deleted)
}

pub(super) fn prune_expired_member_sessions(
    tx: &Transaction,
    member: i64,
    now_secs: i64,
) -> Result<()> {
    tx.execute(
        "DELETE FROM sessions
         WHERE member_id = ?1
           AND token_hash IN (SELECT token_hash FROM session_expiries WHERE expires_at <= ?2)",
        params![member, now_secs],
    )?;
    Ok(())
}

fn insert_session_at(
    tx: &Transaction,
    token: &str,
    member: i64,
    created_at: i64,
    expires_at: Option<i64>,
) -> Result<()> {
    let digest = hash(SESSION, token);
    tx.execute(
        "INSERT INTO sessions(token_hash, member_id, created_at) VALUES (?1, ?2, ?3)",
        params![&digest, member, created_at],
    )?;
    if let Some(expires_at) = expires_at {
        tx.execute(
            "INSERT INTO session_expiries(token_hash, expires_at) VALUES (?1, ?2)",
            params![&digest, expires_at],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn test_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        schema(&db).unwrap();
        db
    }

    fn run_cmd(db: &mut Connection, session: Option<&str>, cmd: Value) -> Result<Value> {
        let command: Command = serde_json::from_value(cmd)?;
        execute(db, session, command)
    }

    fn test_secret(tag: &str) -> String {
        format!("{tag:-<12}{}", "s".repeat(40))
    }

    #[test]
    fn remembered_session_cutoff_is_exact_and_non_sliding() {
        let mut db = test_db();
        let boot = bootstrap(&mut db).unwrap();
        let owner_sess = test_secret("owner");
        let joined = run_cmd(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": owner_sess,
                "display_name": "Host",
            }),
        )
        .unwrap();
        let owner_id = joined["member_id"].as_i64().unwrap();
        run_cmd(
            &mut db,
            Some(&owner_sess),
            json!({"op": "upgrade", "username": "host", "password": "correct horse"}),
        )
        .unwrap();

        let signed = run_cmd(
            &mut db,
            None,
            json!({
                "op": "sign_in",
                "username": "host",
                "password": "correct horse",
                "remember_device": true,
            }),
        )
        .unwrap();
        let token = signed["token"].as_str().unwrap().to_owned();
        let expires_at = signed["expires_at"].as_i64().unwrap();
        let digest = hash(SESSION, &token);
        let (created_at, stored_expires): (i64, i64) = db
            .query_row(
                "SELECT s.created_at, se.expires_at
                 FROM sessions s
                 JOIN session_expiries se ON se.token_hash = s.token_hash
                 WHERE s.token_hash = ?1",
                [&digest],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(stored_expires, expires_at);
        assert_eq!(expires_at - created_at, REMEMBERED_SESSION_TTL);

        // One second before the cutoff succeeds and marks auth observed.
        let observed = Arc::new(AtomicBool::new(false));
        let authed = with_auth_observer(Some(observed.clone()), || {
            authenticate_at(&db, &token, expires_at - 1)
        })
        .unwrap();
        assert_eq!(authed, owner_id);
        assert!(observed.load(Ordering::Acquire));

        // Repeated authentication never slides/extends expires_at.
        let after_use: i64 = db
            .query_row(
                "SELECT expires_at FROM session_expiries WHERE token_hash = ?1",
                [&digest],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after_use, expires_at);

        // Exact cutoff (now == expires_at) and past cutoff are refused without observing auth.
        for cutoff in [expires_at, expires_at + 1] {
            let expired_obs = Arc::new(AtomicBool::new(false));
            let err = with_auth_observer(Some(expired_obs.clone()), || {
                authenticate_at(&db, &token, cutoff)
            })
            .expect_err("remembered session must expire at cutoff");
            assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::Unauthenticated));
            assert!(!expired_obs.load(Ordering::Acquire));
        }
    }

    #[test]
    fn ordinary_and_recovery_account_sessions_are_host_bounded_while_guests_stay_unbounded() {
        let mut db = test_db();
        let boot = bootstrap(&mut db).unwrap();
        let owner_sess = test_secret("owner");
        let joined = run_cmd(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": owner_sess,
                "display_name": "Host",
            }),
        )
        .unwrap();
        let owner_id = joined["member_id"].as_i64().unwrap();
        let upgraded = run_cmd(
            &mut db,
            Some(&owner_sess),
            json!({"op": "upgrade", "username": "host", "password": "correct horse"}),
        )
        .unwrap();
        let recovery_code = upgraded["recovery_code"].as_str().unwrap().to_owned();

        let default_sign_in = run_cmd(
            &mut db,
            None,
            json!({"op": "sign_in", "username": "host", "password": "correct horse"}),
        )
        .unwrap();
        assert!(default_sign_in.get("expires_at").is_none());
        let default_token = default_sign_in["token"].as_str().unwrap().to_owned();

        let explicit_false = run_cmd(
            &mut db,
            None,
            json!({
                "op": "sign_in",
                "username": "host",
                "password": "correct horse",
                "remember_device": false,
            }),
        )
        .unwrap();
        assert!(explicit_false.get("expires_at").is_none());
        let false_token = explicit_false["token"].as_str().unwrap().to_owned();

        // Guest / initial join session keeps no expiry row and survives far into the future.
        let far_future = now() + 365 * 24 * 3600;
        assert_eq!(
            authenticate_at(&db, &owner_sess, far_future).unwrap(),
            owner_id
        );

        // Ordinary non-remembered account sessions carry a non-sliding 7-day host expiry.
        for token in [&default_token, &false_token] {
            let digest = hash(SESSION, token);
            let (created_at, stored_expires): (i64, i64) = db
                .query_row(
                    "SELECT s.created_at, se.expires_at
                     FROM sessions s
                     JOIN session_expiries se ON se.token_hash = s.token_hash
                     WHERE s.token_hash = ?1",
                    [&digest],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(stored_expires - created_at, ACCOUNT_SESSION_TTL);
            assert_eq!(
                authenticate_at(&db, token, stored_expires - 1).unwrap(),
                owner_id
            );
            // Non-sliding: authenticating never extends expires_at.
            let after_use: i64 = db
                .query_row(
                    "SELECT expires_at FROM session_expiries WHERE token_hash = ?1",
                    [&digest],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(after_use, stored_expires);
            let err = authenticate_at(&db, token, stored_expires)
                .expect_err("ordinary account session must expire at cutoff");
            assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::Unauthenticated));
        }
        let expiry_rows: i64 = db
            .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(expiry_rows, 2);

        let recovered = run_cmd(
            &mut db,
            None,
            json!({
                "op": "recover",
                "username": "host",
                "recovery_code": recovery_code,
                "new_password": "new password 2",
            }),
        )
        .unwrap();
        let recovered_expiry = recovered["expires_at"].as_i64().unwrap();
        let recovered_token = recovered["token"].as_str().unwrap();
        let rec_digest = hash(SESSION, recovered_token);
        let (rec_created, rec_expires): (i64, i64) = db
            .query_row(
                "SELECT s.created_at, se.expires_at
                 FROM sessions s
                 JOIN session_expiries se ON se.token_hash = s.token_hash
                 WHERE s.token_hash = ?1",
                [&rec_digest],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(recovered_expiry, rec_expires);
        assert_eq!(rec_expires - rec_created, ACCOUNT_SESSION_TTL);
        assert_eq!(
            authenticate_at(&db, recovered_token, rec_expires - 1).unwrap(),
            owner_id
        );
        assert_eq!(
            authenticate_at(&db, recovered_token, rec_expires)
                .expect_err("recovery session must expire at cutoff")
                .downcast_ref::<Denied>(),
            Some(&Denied::Unauthenticated)
        );
        let expiry_rows_after: i64 = db
            .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(expiry_rows_after, 1);
    }

    #[test]
    fn prune_expired_sessions_is_bounded_cascades_presence_and_survives_rollback() {
        let mut db = test_db();
        let boot = bootstrap(&mut db).unwrap();
        let owner_sess = test_secret("owner");
        let joined = run_cmd(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": owner_sess,
                "display_name": "Host",
            }),
        )
        .unwrap();
        let owner_id = joined["member_id"].as_i64().unwrap();
        run_cmd(
            &mut db,
            Some(&owner_sess),
            json!({"op": "upgrade", "username": "host", "password": "correct horse"}),
        )
        .unwrap();

        let plain_tok = run_cmd(
            &mut db,
            None,
            json!({"op": "sign_in", "username": "host", "password": "correct horse"}),
        )
        .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned();

        let mut remembered_tokens = Vec::new();
        for _ in 0..5 {
            let tok = run_cmd(
                &mut db,
                None,
                json!({
                    "op": "sign_in",
                    "username": "host",
                    "password": "correct horse",
                    "remember_device": true,
                }),
            )
            .unwrap()["token"]
                .as_str()
                .unwrap()
                .to_owned();
            remembered_tokens.push(tok);
        }

        let cutoff = now();
        // Expire the first 4 with staggered timestamps (oldest first); leave the 5th active.
        for (idx, tok) in remembered_tokens[..4].iter().enumerate() {
            let digest = hash(SESSION, tok);
            let exp = cutoff - (40 - (idx as i64) * 10);
            db.execute(
                "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
                params![exp, &digest],
            )
            .unwrap();
            db.execute(
                "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
                 VALUES (?1, ?2, ?3, 2, ?4)",
                params![&digest, format!("client-{idx}"), cutoff * 1000, idx as i64 + 1],
            )
            .unwrap();
        }
        // Attach active_member_clients to the newest of the 4 expired sessions.
        let fourth_digest = hash(SESSION, &remembered_tokens[3]);
        db.execute(
            "INSERT INTO active_member_clients(member_id, token_hash, client_id, updated_at)
             VALUES (?1, ?2, 'client-3', ?3)",
            params![owner_id, &fourth_digest, cutoff * 1000],
        )
        .unwrap();

        // First bounded pass deletes only the 2 oldest expired sessions and cascades their presence.
        assert_eq!(prune_expired_sessions_at(&mut db, cutoff, 2).unwrap(), 2);
        let remaining_expiries: i64 = db
            .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_expiries, 4);
        let remaining_presence: i64 = db
            .query_row("SELECT COUNT(*) FROM workspace_presence", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_presence, 2);
        for deleted_tok in &remembered_tokens[..2] {
            let still_present: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE token_hash = ?1)",
                    [hash(SESSION, deleted_tok)],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!still_present);
        }

        // Second bounded pass deletes the remaining 2 expired sessions and cascades presence + active_member_clients.
        assert_eq!(prune_expired_sessions_at(&mut db, cutoff, 2).unwrap(), 2);
        let final_expiries: i64 = db
            .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(final_expiries, 2);
        let final_presence: i64 = db
            .query_row("SELECT COUNT(*) FROM workspace_presence", [], |r| r.get(0))
            .unwrap();
        assert_eq!(final_presence, 0);
        let final_active_clients: i64 = db
            .query_row("SELECT COUNT(*) FROM active_member_clients", [], |r| r.get(0))
            .unwrap();
        assert_eq!(final_active_clients, 0);

        // Third pass is a no-op.
        assert_eq!(prune_expired_sessions_at(&mut db, cutoff, 2).unwrap(), 0);

        // Unexpired remembered session, plain sign-in, and initial session are untouched.
        for live_tok in [&owner_sess, &plain_tok, &remembered_tokens[4]] {
            assert_eq!(authenticate_at(&db, live_tok, cutoff).unwrap(), owner_id);
        }

        // Rollback safety: if `session_expiries` is absent, pruning returns 0 cleanly without crashing.
        db.execute_batch("DROP TABLE session_expiries;").unwrap();
        assert_eq!(prune_expired_sessions(&mut db).unwrap(), 0);
    }

    #[test]
    fn sign_in_session_cap_evicts_idle_oldest_first_and_preserves_active_sessions() {
        let mut db = test_db();
        let boot = bootstrap(&mut db).unwrap();
        let owner_sess = test_secret("owner");
        let joined = run_cmd(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": owner_sess,
                "display_name": "Host",
            }),
        )
        .unwrap();
        let owner_id = joined["member_id"].as_i64().unwrap();
        run_cmd(
            &mut db,
            Some(&owner_sess),
            json!({"op": "upgrade", "username": "host", "password": "correct horse"}),
        )
        .unwrap();
        let stored_hash: String = db
            .query_row(
                "SELECT password_hash FROM accounts WHERE member_id = ?1",
                [owner_id],
                |r| r.get(0),
            )
            .unwrap();

        let base_ts = 1_800_000_000i64;
        let presence_now = workspace_presence::clock_ms();

        // Mark the oldest session (`owner_sess`) as holding an active voice call.
        let owner_hash = hash(SESSION, &owner_sess);
        db.execute(
            "UPDATE sessions SET created_at = ?1 WHERE token_hash = ?2",
            params![base_ts - 100, &owner_hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
             VALUES (?1, 'voice-cli', ?2, 2, 1)",
            params![&owner_hash, presence_now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO active_member_clients(member_id, token_hash, client_id, updated_at, voice_id, voice_mode)
             VALUES (?1, ?2, 'voice-cli', ?3, 'v1', 'mic')",
            params![owner_id, &owner_hash, presence_now],
        )
        .unwrap();

        // Create 3 more sessions under cap = 4:
        // s1 (live workspace presence, non-voice), s2 (idle older), s3 (idle newer).
        let (v1, ev1) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 1,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev1, 0);
        let s1 = v1["token"].as_str().unwrap().to_owned();
        db.execute(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
             VALUES (?1, 'active-tab', ?2, NULL, NULL)",
            params![hash(SESSION, &s1), presence_now],
        )
        .unwrap();

        let (v2, ev2) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 2,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev2, 0);
        let s2 = v2["token"].as_str().unwrap().to_owned();

        let (v3, ev3) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            true,
            base_ts + 3,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev3, 0);
        let s3 = v3["token"].as_str().unwrap().to_owned();

        // Next sign-in exceeds cap = 4 -> must evict oldest IDLE session (s2),
        // preserving active voice (`owner_sess`), live presence (`s1`), newer idle (`s3`), and new (`s4`).
        let (v4, ev4) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 4,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev4, 1);
        let s4 = v4["token"].as_str().unwrap().to_owned();

        assert_eq!(
            authenticate_at(&db, &s2, base_ts + 4)
                .expect_err("oldest idle session should be evicted")
                .downcast_ref::<Denied>(),
            Some(&Denied::Unauthenticated)
        );
        for kept in [&owner_sess, &s1, &s3, &s4] {
            assert_eq!(authenticate_at(&db, kept, base_ts + 4).unwrap(), owner_id);
        }

        // Next sign-in evicts remaining idle session (s3) before touching live presence or voice.
        let (v5, ev5) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 5,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev5, 1);
        let s5 = v5["token"].as_str().unwrap().to_owned();
        assert_eq!(
            authenticate_at(&db, &s3, base_ts + 5)
                .expect_err("next idle session should be evicted")
                .downcast_ref::<Denied>(),
            Some(&Denied::Unauthenticated)
        );
        for kept in [&owner_sess, &s1, &s4, &s5] {
            assert_eq!(authenticate_at(&db, kept, base_ts + 5).unwrap(), owner_id);
        }

        let total_sessions: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE member_id = ?1",
                [owner_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total_sessions, 4);
    }

    #[test]
    fn sign_in_session_cap_prioritizes_idle_legacy_session_over_idle_expiring_tokens() {
        let mut db = test_db();
        let boot = bootstrap(&mut db).unwrap();
        let legacy_sess = test_secret("legacy");
        let joined = run_cmd(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": legacy_sess,
                "display_name": "Host",
            }),
        )
        .unwrap();
        let owner_id = joined["member_id"].as_i64().unwrap();
        run_cmd(
            &mut db,
            Some(&legacy_sess),
            json!({"op": "upgrade", "username": "host", "password": "correct horse"}),
        )
        .unwrap();
        let stored_hash: String = db
            .query_row(
                "SELECT password_hash FROM accounts WHERE member_id = ?1",
                [owner_id],
                |r| r.get(0),
            )
            .unwrap();

        let base_ts = 1_800_000_000i64;
        let presence_now = workspace_presence::clock_ms();
        let stale_seen_at = workspace_presence::cutoff_at(presence_now) - 1_000;

        // Make `legacy_sess` the oldest session and completely idle (no presence row,
        // no `session_expiries` row).
        db.execute(
            "UPDATE sessions SET created_at = ?1 WHERE token_hash = ?2",
            params![base_ts - 100, hash(SESSION, &legacy_sess)],
        )
        .unwrap();

        // Add two newer idle non-remembered sign-in tokens (`s1`, `s2`, both with
        // `session_expiries`) and one live-presence sign-in token (`s3`). Give `s1`
        // a stale expired presence row to confirm legacy retention still beats stale presence.
        let (v1, _) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 1,
            4,
            presence_now,
        )
        .unwrap();
        let s1 = v1["token"].as_str().unwrap().to_owned();
        db.execute(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
             VALUES (?1, 'stale-tab', ?2, NULL, NULL)",
            params![hash(SESSION, &s1), stale_seen_at],
        )
        .unwrap();

        let (v2, _) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 2,
            4,
            presence_now,
        )
        .unwrap();
        let s2 = v2["token"].as_str().unwrap().to_owned();

        let (v3, _) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 3,
            4,
            presence_now,
        )
        .unwrap();
        let s3 = v3["token"].as_str().unwrap().to_owned();
        db.execute(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
             VALUES (?1, 'live-tab', ?2, NULL, NULL)",
            params![hash(SESSION, &s3), presence_now],
        )
        .unwrap();

        // Expired leases must not promote a session over a newer idle token.
        // This order must be independent of the presence cleanup schedule.
        let (v4, ev4) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 4,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev4, 1);
        let s4 = v4["token"].as_str().unwrap().to_owned();
        assert_eq!(
            authenticate_at(&db, &s1, base_ts + 4)
                .expect_err("oldest idle expiring token with stale presence should go first")
                .downcast_ref::<Denied>(),
            Some(&Denied::Unauthenticated)
        );
        for kept in [&legacy_sess, &s2, &s3, &s4] {
            assert_eq!(authenticate_at(&db, kept, base_ts + 4).unwrap(), owner_id);
        }

        // Next sign-in evicts s2, continuing to preserve the legacy session.
        let (v5, ev5) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 5,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev5, 1);
        let s5 = v5["token"].as_str().unwrap().to_owned();
        assert_eq!(
            authenticate_at(&db, &s2, base_ts + 5)
                .expect_err("idle expiring token should be evicted before legacy session")
                .downcast_ref::<Denied>(),
            Some(&Denied::Unauthenticated)
        );
        for kept in [&legacy_sess, &s3, &s4, &s5] {
            assert_eq!(authenticate_at(&db, kept, base_ts + 5).unwrap(), owner_id);
        }

        // If all other sessions are live, the cap still applies to `legacy_sess`
        // (no unbounded exception).
        for (idx, tok) in [&s4, &s5].iter().enumerate() {
            db.execute(
                "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
                 VALUES (?1, ?2, ?3, NULL, NULL)",
                params![hash(SESSION, tok), format!("live-{idx}"), presence_now],
            )
            .unwrap();
        }
        let (v6, ev6) = finish_sign_in_at(
            &mut db,
            owner_id,
            &stored_hash,
            false,
            base_ts + 6,
            4,
            presence_now,
        )
        .unwrap();
        assert_eq!(ev6, 1);
        let s6 = v6["token"].as_str().unwrap().to_owned();
        assert_eq!(
            authenticate_at(&db, &legacy_sess, base_ts + 6)
                .expect_err(
                    "idle legacy session is evicted before live sessions when cap requires it"
                )
                .downcast_ref::<Denied>(),
            Some(&Denied::Unauthenticated)
        );
        for kept in [&s3, &s4, &s5, &s6] {
            assert_eq!(authenticate_at(&db, kept, base_ts + 6).unwrap(), owner_id);
        }
    }

    #[test]
    fn sign_in_throttle_is_scoped_non_enumerating_and_isolates_single_ip_attackers() {
        let throttle = SignInThrottle::new();
        let t0 = Instant::now();
        let attacker_v4: IpAddr = "198.51.100.10".parse().unwrap();
        let attacker_mapped: IpAddr = "::ffff:198.51.100.10".parse().unwrap();
        let legit_v4: IpAddr = "203.0.113.5".parse().unwrap();
        let v6_a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let v6_b: IpAddr = "2001:db8:1:2::dead:beef".parse().unwrap();
        let v6_other_net: IpAddr = "2001:db8:1:3::1".parse().unwrap();

        // Grace allowance: first 4 failures incur no cooldown; 5th arms 2s cooldown.
        // Case-insensitive normalization and IPv4/IPv4-mapped canonicalization treat
        // "Alice" and "ghost_user" identically.
        for user in ["Alice", "ghost_user"] {
            for i in 0..(SIGN_IN_THROTTLE_GRACE_FAILURES - 1) {
                let origin = if i % 2 == 0 {
                    attacker_v4
                } else {
                    attacker_mapped
                };
                throttle.check(user, origin, t0).unwrap();
                let variant = if i % 2 == 0 {
                    user.to_ascii_uppercase()
                } else {
                    user.to_ascii_lowercase()
                };
                throttle.record_failure(&variant, origin, t0);
            }
            throttle.check(user, attacker_v4, t0).unwrap();
            throttle.record_failure(user, attacker_mapped, t0);

            let err = throttle
                .check(user, attacker_v4, t0 + Duration::from_millis(500))
                .expect_err("5th failure arms initial scoped backoff");
            let rl = err
                .downcast_ref::<RateLimited>()
                .expect("RateLimited error");
            assert!(rl.retry_after_ms >= 1000 && rl.retry_after_ms <= 2000);
        }

        // Attempts during cooldown MUST NOT extend the deadline.
        for step_ms in [100u64, 500, 1000, 1500, 1900] {
            assert!(
                throttle
                    .check("alice", attacker_v4, t0 + Duration::from_millis(step_ms))
                    .is_err()
            );
        }
        // Legitimate user on another IP is completely unaffected while attacker is blocked.
        throttle
            .check("alice", legit_v4, t0 + Duration::from_millis(500))
            .unwrap();

        // Immediately after the 2s cooldown expires, attacker can attempt again and escalates
        // up to SIGN_IN_THROTTLE_MAX_BACKOFF (30s) — yet STILL never blocks `legit_v4`!
        throttle
            .check("alice", attacker_v4, t0 + SIGN_IN_THROTTLE_BASE_BACKOFF)
            .unwrap();
        let mut cursor = t0 + SIGN_IN_THROTTLE_BASE_BACKOFF;
        for _ in 0..10 {
            throttle.check("alice", attacker_v4, cursor).unwrap();
            throttle.record_failure("alice", attacker_v4, cursor);
            let err = throttle.check("alice", attacker_v4, cursor).unwrap_err();
            let rl = err.downcast_ref::<RateLimited>().unwrap();
            assert!(
                rl.retry_after_ms <= SIGN_IN_THROTTLE_MAX_BACKOFF.as_millis() as u64,
                "backoff {} ms must never exceed max {} ms",
                rl.retry_after_ms,
                SIGN_IN_THROTTLE_MAX_BACKOFF.as_millis()
            );
            // Single attacker IP cannot hold `"alice"` in cooldown for another IP.
            throttle.check("alice", legit_v4, cursor).unwrap();
            cursor += SIGN_IN_THROTTLE_MAX_BACKOFF;
        }
        throttle.check("alice", attacker_v4, cursor).unwrap();

        // Re-arm attacker's cooldown, then verify legitimate sign-in from `legit_v4`
        // does NOT clear `attacker_v4`'s scoped cooldown.
        throttle.record_failure("alice", attacker_v4, cursor);
        assert!(throttle.check("alice", attacker_v4, cursor).is_err());
        throttle.record_success("ALICE", legit_v4);
        throttle.check("alice", legit_v4, cursor).unwrap();
        assert!(
            throttle.check("alice", attacker_v4, cursor).is_err(),
            "legitimate sign-in from another IP must keep attacker's scoped cooldown intact"
        );

        // Successful sign-in from `attacker_v4` clears its own scoped entry.
        throttle.record_success("ALICE", attacker_v4);
        throttle.check("alice", attacker_v4, cursor).unwrap();
        throttle.record_failure("alice", attacker_v4, cursor);
        throttle.check("alice", attacker_v4, cursor).unwrap();

        // IPv6 addresses within the same /64 share a scoped bucket; another /64 is isolated.
        for i in 0..SIGN_IN_THROTTLE_GRACE_FAILURES {
            let ip = if i % 2 == 0 { v6_a } else { v6_b };
            throttle.check("carol", ip, t0).unwrap();
            throttle.record_failure("carol", ip, t0);
        }
        assert!(throttle.check("carol", v6_a, t0).is_err());
        assert!(throttle.check("carol", v6_b, t0).is_err());
        throttle.check("carol", v6_other_net, t0).unwrap();

        // Quiet window resets accumulated failures without needing a successful sign-in.
        let after_quiet = t0 + SIGN_IN_THROTTLE_RESET_WINDOW + Duration::from_secs(1);
        throttle
            .check("ghost_user", attacker_v4, after_quiet)
            .unwrap();
        throttle.record_failure("ghost_user", attacker_v4, after_quiet);
        throttle
            .check("ghost_user", attacker_v4, after_quiet)
            .unwrap();

        // Unrelated account from the same IP is never affected.
        throttle.check("bob", attacker_v4, t0).unwrap();
    }

    #[test]
    fn sign_in_throttle_distributed_bound_slows_multi_origin_retries_without_long_lockout() {
        let throttle = SignInThrottle::new();
        let t0 = Instant::now();

        // Two distinct IPs failing heavily (past grace) cannot trigger the username-wide
        // distributed bound for a third IP because < DISTRIBUTED_MIN_ORIGINS (3) and each
        // origin's contribution is capped at SIGN_IN_THROTTLE_GRACE_FAILURES.
        let ip1: IpAddr = "198.51.100.1".parse().unwrap();
        let ip2: IpAddr = "198.51.100.2".parse().unwrap();
        let ip3: IpAddr = "203.0.113.3".parse().unwrap();
        for _ in 0..20 {
            throttle.record_failure("alice", ip1, t0);
            throttle.record_failure("alice", ip2, t0);
        }
        throttle.check("alice", ip3, t0).unwrap();

        // Distributed spray from many distinct IPs (1 failure per IP) hits the permissive
        // username-wide bound identically for existing and non-existent usernames.
        for user in ["TargetUser", "ghost_target"] {
            for i in 0..SIGN_IN_THROTTLE_DISTRIBUTED_GRACE_FAILURES {
                let ip = IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 20 + i as u8));
                throttle.check(user, ip, t0).unwrap();
                throttle.record_failure(user, ip, t0);
            }
            let fresh_ip: IpAddr = "203.0.113.200".parse().unwrap();
            let err = throttle
                .check(&user.to_ascii_lowercase(), fresh_ip, t0)
                .expect_err("distributed threshold must arm short username-wide cooldown");
            let rl = err.downcast_ref::<RateLimited>().unwrap();
            assert_eq!(
                rl.retry_after_ms,
                SIGN_IN_THROTTLE_DISTRIBUTED_BASE_BACKOFF.as_millis() as u64
            );
            // Retrying during the cooldown must not extend it.
            assert!(
                throttle
                    .check(user, fresh_ip, t0 + Duration::from_millis(500))
                    .is_err()
            );
            throttle
                .check(
                    user,
                    fresh_ip,
                    t0 + SIGN_IN_THROTTLE_DISTRIBUTED_BASE_BACKOFF,
                )
                .unwrap();
        }

        // Further distributed failures from rotating IPs cap strictly at
        // SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF (10s), avoiding long lockout.
        let mut cursor = t0 + SIGN_IN_THROTTLE_DISTRIBUTED_BASE_BACKOFF;
        for step in 0..8u8 {
            let bot_ip = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 50 + step));
            throttle.check("targetuser", bot_ip, cursor).unwrap();
            throttle.record_failure("targetuser", bot_ip, cursor);
            let next_ip = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 150 + step));
            let err = throttle.check("targetuser", next_ip, cursor).unwrap_err();
            let rl = err.downcast_ref::<RateLimited>().unwrap();
            assert!(
                rl.retry_after_ms <= SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF.as_millis() as u64,
                "distributed backoff {} ms exceeded cap {} ms",
                rl.retry_after_ms,
                SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF.as_millis()
            );
            cursor += SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF;
        }
        let legit: IpAddr = "203.0.113.250".parse().unwrap();
        throttle.check("targetuser", legit, cursor).unwrap();
        throttle.record_success("targetuser", legit);
        throttle.record_failure("targetuser", legit, cursor);
        throttle.check("targetuser", legit, cursor).unwrap();
    }

    #[test]
    fn sign_in_throttle_bounds_memory_without_evicting_actively_throttled_targets() {
        let throttle = SignInThrottle::with_config(SignInThrottleConfig {
            grace_failures: 2,
            base_backoff: Duration::from_secs(2),
            max_backoff: Duration::from_secs(30),
            reset_window: Duration::from_secs(600),
            max_scoped_entries: 4,
            max_accounts: 4,
            distributed_min_origins: 2,
            distributed_grace_failures: 4,
            distributed_base_backoff: Duration::from_secs(2),
            distributed_max_backoff: Duration::from_secs(10),
        });
        let t0 = Instant::now();
        let attacker: IpAddr = "198.51.100.1".parse().unwrap();
        // Put `(victim, attacker)` into active scoped cooldown with 2 failures.
        throttle.record_failure("victim", attacker, t0);
        throttle.record_failure("victim", attacker, t0);
        assert!(throttle.check("victim", attacker, t0).is_err());

        // Spray many 1-failure random `(username, ip)` pairs beyond capacity.
        for i in 0..20u64 {
            let name = format!("spray_{i:03}");
            let ip = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, (i + 1) as u8));
            throttle.record_failure(&name, ip, t0 + Duration::from_millis(i));
        }

        // Both maps remain bounded and `(victim, attacker)` stays throttled.
        {
            let state = throttle.state.lock().unwrap();
            assert!(
                state.scoped.len() <= 4,
                "tracked scoped entries {} exceeded cap 4",
                state.scoped.len()
            );
            assert!(
                state.accounts.len() <= 4,
                "tracked accounts {} exceeded cap 4",
                state.accounts.len()
            );
        }
        assert!(
            throttle
                .check("victim", attacker, t0 + Duration::from_millis(500))
                .is_err()
        );

        // Invalid usernames never consume throttle table entries.
        throttle.record_failure("bad user name!", attacker, t0);
        throttle.check("bad user name!", attacker, t0).unwrap();
    }
}
