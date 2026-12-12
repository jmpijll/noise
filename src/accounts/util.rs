use super::*;

// ---- helpers ----

pub(super) fn clean_reason(reason: &str) -> Result<Option<String>> {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > REASON_MAX_CHARS || trimmed.chars().any(char::is_control) {
        return deny(Denied::InvalidInput("reason"));
    }
    Ok(Some(trimmed.to_owned()))
}

pub(super) fn table_exists(db: &Connection, table: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |r| r.get(0),
    )?)
}

/// Runs a write on a table that carries access triggers through the statement
/// cache: preparing such a statement compiles every trigger program on the
/// table (their views included), which costs far more than running it when
/// no trigger's WHEN clause holds.
pub(super) fn exec_cached<P: rusqlite::Params>(db: &Connection, sql: &str, params: P) -> Result<usize> {
    Ok(db.prepare_cached(sql)?.execute(params)?)
}

pub(super) fn begin(db: &mut Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new(db, TransactionBehavior::Immediate)?)
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub(super) fn random_token() -> Result<String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("OS random number generator unavailable"))?;
    Ok(base64url(&bytes))
}

pub(super) fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Bearer secrets: 43..=128 base64url characters.
pub(super) fn well_formed(secret: &str) -> bool {
    (SECRET_MIN..=SECRET_MAX).contains(&secret.len())
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn valid_device_id(id: &str) -> bool {
    (DEVICE_ID_MIN..=SECRET_MAX).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The stored hash of session `token` (`sessions.token_hash`).
pub(crate) fn session_token_hash(token: &str) -> Vec<u8> {
    hash(SESSION, token)
}

pub(super) fn hash(domain: &[u8], secret: &str) -> Vec<u8> {
    let mut input = Vec::with_capacity(domain.len() + 1 + secret.len());
    input.extend_from_slice(domain);
    input.push(0);
    input.extend_from_slice(secret.as_bytes());
    digest(&SHA256, &input).as_ref().to_vec()
}

pub(super) fn valid_username(name: &str) -> bool {
    (USERNAME_MIN..=USERNAME_MAX).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(super) fn valid_password(password: &str) -> bool {
    password.len() <= PASSWORD_MAX_BYTES && password.chars().count() >= PASSWORD_MIN_CHARS
}

pub(super) fn clean_name(name: &str, max_chars: usize, field: &'static str) -> Result<String> {
    let name = name.trim();
    let count = name.chars().count();
    if count == 0 || count > max_chars || name.chars().any(char::is_control) {
        return deny(Denied::InvalidInput(field));
    }
    Ok(name.to_owned())
}

pub(super) fn clean_bio(bio: &str) -> Result<String> {
    let normalized = bio.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.chars().count() > BIO_MAX_CHARS
        || trimmed.chars().any(|c| c.is_control() && c != '\n')
    {
        return deny(Denied::InvalidInput("bio"));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn active(db: &Connection, member: i64) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM members WHERE id = ?1 AND removed_at IS NULL)",
        [member],
        |r| r.get(0),
    )?)
}

pub(super) fn rank(db: &Connection, member: i64) -> Result<String> {
    Ok(
        db.query_row("SELECT rank FROM members WHERE id = ?1", [member], |r| {
            r.get(0)
        })?,
    )
}

pub(super) fn account(db: &Connection, member: i64) -> Result<Option<(String, String)>> {
    Ok(db
        .query_row(
            "SELECT username, password_hash FROM accounts WHERE member_id = ?1",
            [member],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

pub(super) fn require_row(db: &Connection, table: &str, id: i64) -> Result<()> {
    let exists: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)"),
        [id],
        |r| r.get(0),
    )?;
    if exists {
        Ok(())
    } else {
        deny(Denied::NotFound)
    }
}

pub(super) fn ids(db: &Connection, sql: &str, arg: i64) -> Result<Vec<i64>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt
        .query_map([arg], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(rows)
}

pub(super) fn member_json(db: &Connection, member: i64) -> Result<Value> {
    let (display_name, rank, username, avatar_hash, avatar_image, bio, joined_at, server_muted) = db.query_row(
        "SELECT m.display_name, m.rank, a.username, v.digest, v.image_data IS NOT NULL, p.bio, m.joined_at, m.server_muted FROM members m
         LEFT JOIN accounts a ON a.member_id = m.id
         LEFT JOIN member_avatars v ON v.member_id = m.id
         LEFT JOIN member_profiles p ON p.member_id = m.id WHERE m.id = ?1",
        [member],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, bool>(7)?,
            ))
        },
    )?;
    Ok(json!({
        "member_id": member,
        "display_name": display_name,
        "rank": rank,
        "username": username,
        "avatar_hash": avatar_hash,
        "avatar_image": avatar_image,
        "bio": bio,
        "joined_at": joined_at,
        "server_muted": server_muted,
    }))
}

pub(crate) fn can_manage_messages(db: &Connection, member: i64, channel: i64) -> Result<bool> {
    permissions::has_channel_permission(db, member, channel, PERM_MANAGE_MESSAGES)
}
