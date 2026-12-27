use super::*;

/// Unauthenticated read-only preview of an invite link.
///
/// Privacy rule:
/// - Unknown or malformed tokens return only `{"status":"unknown"}`.
/// - Dead links (`expired`, `exhausted`, `revoked`) return only `status`,
///   `expires_at`, `remaining_uses`, and `max_uses` — nothing about the server.
/// - Valid links return what a new guest would see on arrival: `server.name`,
///   `inviter` (current profile with default `portrait` derived from the id,
///   never exposing any id), `counts` (`online` from live presence leases,
///   active `members`, and `live_streams` in public voice rooms only),
///   `version`, and `grants_owner`.
pub(crate) fn preview_invite_at(
    db: &mut Connection,
    invite: &str,
    now_ms: i64,
    live_video_by_channel: &[(i64, usize)],
) -> Result<Value> {
    if !well_formed(invite) {
        return Ok(json!({"status": "unknown"}));
    }
    let tx = Transaction::new(db, TransactionBehavior::Deferred)?;
    let row = tx
        .query_row(
            "SELECT creator_id, expires_at, max_uses, uses, revoked_at IS NOT NULL, grants_owner
             FROM invites WHERE token_hash = ?1",
            [hash(INVITE, invite)],
            |r| {
                Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, bool>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((creator_id, expires_at, max_uses, uses, revoked, grants_owner)) = row else {
        return Ok(json!({"status": "unknown"}));
    };
    let status = if revoked {
        "revoked"
    } else if expires_at <= now() {
        "expired"
    } else if max_uses.is_some_and(|m| uses >= m) {
        "exhausted"
    } else {
        "valid"
    };
    let remaining_uses = max_uses.map(|m| (m - uses).max(0));
    if status != "valid" {
        return Ok(json!({
            "status": status,
            "expires_at": expires_at,
            "remaining_uses": remaining_uses,
            "max_uses": max_uses,
        }));
    }
    let server_name: Option<String> = tx
        .query_row("SELECT name FROM server_profile WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    let inviter: Option<Value> = match creator_id {
        Some(cid) => tx
            .query_row(
                "SELECT m.display_name, v.rgba
                 FROM members m
                 LEFT JOIN member_avatars v ON v.member_id = m.id
                 WHERE m.id = ?1 AND m.removed_at IS NULL",
                [cid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)),
            )
            .optional()?
            .map(|(display_name, rgba)| {
                let portrait = (cid - 1).rem_euclid(4);
                let avatar_rgba = rgba.map(|bytes| BASE64.encode(bytes));
                json!({
                    "display_name": display_name,
                    "portrait": portrait,
                    "avatar_rgba": avatar_rgba,
                })
            }),
        None => None,
    };
    let cutoff = workspace_presence::cutoff_at(now_ms);
    let online: i64 = tx.query_row(
        "SELECT COUNT(DISTINCT s.member_id)
         FROM workspace_presence p
         JOIN sessions s USING(token_hash)
         JOIN members m ON m.id = s.member_id
         WHERE p.seen_at > ?1 AND m.removed_at IS NULL",
        [cutoff],
        |r| r.get(0),
    )?;
    let members: i64 = tx.query_row(
        "SELECT COUNT(*) FROM members WHERE removed_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let mut live_streams: usize = 0;
    if !live_video_by_channel.is_empty() {
        let mut stmt = tx.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM channels WHERE id = ?1 AND kind = 'voice')",
        )?;
        for &(channel_id, count) in live_video_by_channel {
            if count > 0
                && stmt.query_row([channel_id], |r| r.get::<_, bool>(0))?
                && permissions::everyone_can_view_channel(&tx, channel_id)?
            {
                live_streams += count;
            }
        }
    }
    Ok(json!({
        "status": status,
        "expires_at": expires_at,
        "remaining_uses": remaining_uses,
        "max_uses": max_uses,
        "grants_owner": grants_owner,
        "server": { "name": server_name },
        "inviter": inviter,
        "counts": {
            "online": online,
            "members": members,
            "live_streams": live_streams,
        },
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// Redeems an invite inside one `BEGIN IMMEDIATE` transaction.
///
/// For a first (non-retried) join, `on_first_join` runs inside the same SQLite
/// transaction after the membership, session, join receipt, and invite use are
/// written, receiving `(tx, new_member_id, invited_by, now_ms)` where
/// `invited_by` is the creator's member id when active or `None` for the
/// bootstrap owner invite or a removed creator. Any error from `on_first_join`
/// rolls back the whole join atomically.
///
/// For an idempotent retry of an already-committed live join, `on_first_join`
/// is not called and the second tuple element is `None`.
pub(crate) fn join_with_hook_and_username<T>(
    db: &mut Connection,
    invite: &str,
    secret: &str,
    display_name: &str,
    username: Option<&str>,
    device_id: Option<&str>,
    on_first_join: impl FnOnce(&Transaction<'_>, i64, Option<i64>, i64) -> Result<T>,
) -> Result<(Value, Option<T>)> {
    let display_name = clean_name(display_name, NAME_MAX_CHARS, "display_name")?;
    if !well_formed(secret) {
        return deny(Denied::InvalidInput("join_secret"));
    }
    if !well_formed(invite) {
        return deny(Denied::InviteUnavailable);
    }
    let device_hash = match device_id {
        Some(dev) => {
            if !valid_device_id(dev) {
                return deny(Denied::InvalidInput("device_id"));
            }
            Some(hash(DEVICE, dev))
        }
        None => None,
    };
    let secret_hash = hash(SESSION, secret);
    let invite_hash = hash(INVITE, invite);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let now = now_ms / 1000;
    let tx = begin(db)?;

    // Block banned accounts/devices from rejoining through invites until unbanned.
    if let Some(uname) = username {
        let banned_name: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bans WHERE username = ?1 COLLATE NOCASE)",
            [uname.trim()],
            |r| r.get(0),
        )?;
        if banned_name {
            return deny(Denied::Banned);
        }
    }
    if let Some(ref dh) = device_hash {
        let banned_device: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM ban_devices WHERE device_hash = ?1)",
            [dh],
            |r| r.get(0),
        )?;
        if banned_device {
            return deny(Denied::Banned);
        }
    }
    let banned_secret: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM joins j JOIN bans b ON b.member_id = j.member_id WHERE j.secret_hash = ?1
         ) OR EXISTS(
             SELECT 1 FROM removed_sessions rs JOIN bans b ON b.member_id = rs.member_id WHERE rs.token_hash = ?1
         )",
        [&secret_hash],
        |r| r.get(0),
    )?;
    if banned_secret {
        return deny(Denied::Banned);
    }

    // A retry with the same secret returns the original membership, provided
    // that membership and its session are still live.
    let prior = tx
        .query_row(
            "SELECT j.member_id, i.token_hash = ?2 FROM joins j JOIN invites i ON i.id = j.invite_id
             WHERE j.secret_hash = ?1",
            params![secret_hash, invite_hash],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?;
    if let Some((member, same_invite)) = prior {
        let live: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sessions s
                 JOIN members m ON m.id = s.member_id
                 LEFT JOIN session_expiries se ON se.token_hash = s.token_hash
                 WHERE s.token_hash = ?1
                   AND m.removed_at IS NULL
                   AND (se.expires_at IS NULL OR se.expires_at > ?2)
             )",
            params![&secret_hash, now],
            |r| r.get(0),
        )?;
        if !same_invite || !live {
            return deny(Denied::Conflict("join_secret_used"));
        }
        let mut value = member_json(&tx, member)?;
        value["retried"] = json!(true);
        return Ok((value, None));
    }
    let taken: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE token_hash = ?1)",
        [&secret_hash],
        |r| r.get(0),
    )?;
    if taken {
        return deny(Denied::Conflict("join_secret_used"));
    }

    let Some((invite_id, creator_id, expires_at, max_uses, uses, revoked, owner)) = tx
        .query_row(
            "SELECT id, creator_id, expires_at, max_uses, uses, revoked_at IS NOT NULL, grants_owner
             FROM invites WHERE token_hash = ?1",
            [&invite_hash],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, bool>(5)?,
                    r.get::<_, bool>(6)?,
                ))
            },
        )
        .optional()?
    else {
        return deny(Denied::InviteUnavailable);
    };
    if revoked || expires_at <= now || max_uses.is_some_and(|m| uses >= m) {
        return deny(Denied::InviteUnavailable);
    }
    let rank = if owner {
        let has_owner: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM members WHERE rank = 'owner')",
            [],
            |r| r.get(0),
        )?;
        if has_owner {
            return deny(Denied::InviteUnavailable);
        }
        "owner"
    } else {
        "member"
    };
    let invited_by = match creator_id {
        Some(cid) if active(&tx, cid)? => Some(cid),
        _ => None,
    };
    tx.execute(
        "INSERT INTO members(display_name, rank, joined_at) VALUES (?1, ?2, ?3)",
        params![display_name, rank, now],
    )?;
    let member = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO sessions(token_hash, member_id, created_at) VALUES (?1, ?2, ?3)",
        params![secret_hash, member, now],
    )?;
    tx.execute(
        "INSERT INTO joins(secret_hash, invite_id, member_id, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![secret_hash, invite_id, member, now],
    )?;
    if let Some(ref dh) = device_hash {
        tx.execute(
            "INSERT OR IGNORE INTO member_devices(member_id, device_hash) VALUES (?1, ?2)",
            params![member, dh],
        )?;
    }
    let consumed = tx.execute(
        "UPDATE invites SET uses = uses + 1
         WHERE id = ?1 AND revoked_at IS NULL AND (max_uses IS NULL OR uses < max_uses)",
        [invite_id],
    )?;
    if consumed != 1 {
        return deny(Denied::InviteUnavailable);
    }
    let mut value = member_json(&tx, member)?;
    value["retried"] = json!(false);
    let hooked = on_first_join(&tx, member, invited_by, now_ms)?;
    if owner {
        crate::product::setup::seal(&tx)?;
    }
    tx.commit()?;
    Ok((value, Some(hooked)))
}
