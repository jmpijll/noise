use super::*;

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
    let issued_at = now();
    prune_expired_member_sessions(&tx, member, issued_at)?;
    let expires_at = remember_device.then(|| issued_at.saturating_add(REMEMBERED_SESSION_TTL));
    insert_session_at(&tx, &token, member, issued_at, expires_at)?;
    let mut value = member_json(&tx, member)?;
    value["token"] = json!(token);
    if let Some(expires_at) = expires_at {
        value["expires_at"] = json!(expires_at);
    }
    tx.commit()?;
    Ok(value)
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
    insert_session(tx, &token, member)?;
    let mut value = member_json(tx, member)?;
    value["token"] = json!(token);
    value["recovery_code"] = json!(recovery);
    value["sessions_revoked"] = json!(true);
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

/// Maximum number of expired remembered sessions deleted per periodic
/// maintenance pass so cleanup stays bounded under heavy churn.
pub const EXPIRED_SESSION_PRUNE_BATCH: usize = 256;

/// Delete up to [`EXPIRED_SESSION_PRUNE_BATCH`] expired remembered sessions
/// (cascading to `session_expiries`, `workspace_presence`, and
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

pub(super) fn insert_session(tx: &Transaction, token: &str, member: i64) -> Result<()> {
    insert_session_at(tx, token, member, now(), None)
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
    fn non_remembered_sessions_have_no_expiry_at_far_future_clock() {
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

        let far_future = now() + 365 * 24 * 3600;
        for token in [&owner_sess, &default_token, &false_token] {
            assert_eq!(authenticate_at(&db, token, far_future).unwrap(), owner_id);
        }
        let expiry_rows: i64 = db
            .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(expiry_rows, 0);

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
        assert!(recovered.get("expires_at").is_none());
        let recovered_token = recovered["token"].as_str().unwrap();
        assert_eq!(authenticate_at(&db, recovered_token, far_future).unwrap(), owner_id);
        let expiry_rows_after: i64 = db
            .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(expiry_rows_after, 0);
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
        assert_eq!(remaining_expiries, 3);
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
        assert_eq!(final_expiries, 1);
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
}
