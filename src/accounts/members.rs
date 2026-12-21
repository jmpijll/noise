use super::*;

const MAX_ACTIVE_INVITES_PER_MEMBER: i64 = 25;
const MAX_ACTIVE_INVITES_PER_SERVER: i64 = 200;
const INVITE_PRUNE_AGE_SECS: i64 = 30 * 86_400;
const DEFAULT_LIST_INVITES_LIMIT: usize = 100;
const MAX_LIST_INVITES_LIMIT: usize = 200;

/// One private conversation per pair, whether started by OpenDm or an invite.
pub(super) fn open_dm_channel(tx: &Transaction<'_>, actor: i64, member_id: i64) -> Result<i64> {
    if member_id == actor || !active(tx, member_id)? {
        return deny(Denied::InvalidInput("member_id"));
    }
    let (a, b) = (actor.min(member_id), actor.max(member_id));
    if let Some(id) = tx
        .query_row(
            "SELECT channel_id FROM dm_channels WHERE member_a = ?1 AND member_b = ?2",
            params![a, b],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    tx.execute(
        "INSERT INTO channels(name, kind, private) VALUES (?1, 'text', 1)",
        [format!("dm-{a}-{b}")],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO dm_channels(channel_id, member_a, member_b) VALUES (?1, ?2, ?3)",
        params![id, a, b],
    )?;
    Ok(id)
}

/// `Command` arms of the `members` group, dispatched from [`member_command`].
pub(super) fn members_command(
    tx: &Transaction,
    actor: i64,
    session: &str,
    ctx: &MemberCtx,
    command: Command,
) -> Result<Value> {
    Ok(match command {
        Command::SignOut => {
            tx.execute(
                "DELETE FROM sessions WHERE token_hash = ?1",
                [hash(SESSION, session)],
            )?;
            json!({"signed_out": true})
        }
        Command::Whoami => {
            let mut value = member_json(tx, actor)?;
            value["role_ids"] = json!(ids(
                tx,
                "SELECT role_id FROM member_roles WHERE member_id = ?1 ORDER BY role_id",
                actor
            )?);
            value["server"] = server_json(tx)?;
            value
        }
        Command::CreateInvite {
            expires_at,
            max_uses,
        } => {
            ctx.require(PERM_CREATE_INVITES)?;
            if !ctx.is_owner && account(tx, actor)?.is_none() {
                return deny(Denied::Forbidden);
            }
            let now = now();
            if expires_at <= now || expires_at > now.saturating_add(MAX_INVITE_TTL) {
                return deny(Denied::InvalidInput("expires_at"));
            }
            if max_uses.is_some_and(|n| n == 0 || n > MAX_INVITE_USES) {
                return deny(Denied::InvalidInput("max_uses"));
            }
            // Opportunistically prune old unreferenced expired/revoked/exhausted invites.
            let prune_before = now.saturating_sub(INVITE_PRUNE_AGE_SECS);
            tx.execute(
                "DELETE FROM invites
                 WHERE grants_owner = 0
                   AND id NOT IN (SELECT invite_id FROM joins)
                   AND (
                       (revoked_at IS NOT NULL AND revoked_at < ?1)
                       OR expires_at < ?1
                       OR (max_uses IS NOT NULL AND uses >= max_uses AND created_at < ?1)
                   )",
                [prune_before],
            )?;
            let member_active: i64 = tx.query_row(
                "SELECT COUNT(*) FROM invites
                 WHERE grants_owner = 0 AND creator_id = ?1
                   AND revoked_at IS NULL AND expires_at > ?2
                   AND (max_uses IS NULL OR uses < max_uses)",
                params![actor, now],
                |r| r.get(0),
            )?;
            if member_active >= MAX_ACTIVE_INVITES_PER_MEMBER {
                return deny(Denied::Conflict("invite_limit"));
            }
            let server_active: i64 = tx.query_row(
                "SELECT COUNT(*) FROM invites
                 WHERE grants_owner = 0
                   AND revoked_at IS NULL AND expires_at > ?1
                   AND (max_uses IS NULL OR uses < max_uses)",
                [now],
                |r| r.get(0),
            )?;
            if server_active >= MAX_ACTIVE_INVITES_PER_SERVER {
                return deny(Denied::Conflict("invite_limit"));
            }
            let token = random_token()?;
            tx.execute(
                "INSERT INTO invites(token_hash, creator_id, created_at, expires_at, max_uses)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![hash(INVITE, &token), actor, now, expires_at, max_uses],
            )?;
            json!({
                "invite_id": tx.last_insert_rowid(),
                "invite": token,
                "expires_at": expires_at,
                "max_uses": max_uses,
            })
        }
        Command::ListInvites {
            before_id,
            limit,
            include_inactive,
        } => {
            let can_manage = (ctx.actor_perms & PERM_MANAGE_INVITES) != 0;
            let page_limit = limit
                .map(|l| l as usize)
                .unwrap_or(DEFAULT_LIST_INVITES_LIMIT)
                .clamp(1, MAX_LIST_INVITES_LIMIT);
            let include_inactive = include_inactive.unwrap_or(false);
            let now = now();
            let mut stmt = tx.prepare(
                "SELECT id, creator_id, created_at, expires_at, max_uses, uses, revoked_at IS NOT NULL
                 FROM invites
                 WHERE grants_owner = 0
                   AND (?1 OR creator_id = ?2)
                   AND (?3 IS NULL OR id < ?3)
                   AND (?4 OR (revoked_at IS NULL AND expires_at > ?5 AND (max_uses IS NULL OR uses < max_uses)))
                 ORDER BY id DESC
                 LIMIT ?6",
            )?;
            let mut rows = stmt
                .query_map(
                    params![
                        can_manage,
                        actor,
                        before_id,
                        include_inactive,
                        now,
                        (page_limit + 1) as i64
                    ],
                    |r| {
                        Ok(json!({
                            "invite_id": r.get::<_, i64>(0)?,
                            "creator_id": r.get::<_, Option<i64>>(1)?,
                            "created_at": r.get::<_, i64>(2)?,
                            "expires_at": r.get::<_, i64>(3)?,
                            "max_uses": r.get::<_, Option<i64>>(4)?,
                            "uses": r.get::<_, i64>(5)?,
                            "revoked": r.get::<_, bool>(6)?,
                        }))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let has_more = rows.len() > page_limit;
            if has_more {
                rows.truncate(page_limit);
            }
            let next_before_id = if has_more {
                rows.last().and_then(|r| r["invite_id"].as_i64())
            } else {
                None
            };
            json!({
                "invites": rows,
                "has_more": has_more,
                "next_before_id": next_before_id,
            })
        }
        Command::RevokeInvite { invite_id } => {
            let creator: Option<Option<i64>> = tx
                .query_row(
                    "SELECT creator_id FROM invites WHERE id = ?1 AND grants_owner = 0",
                    [invite_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(creator) = creator else {
                return deny(Denied::NotFound);
            };
            let can_manage = (ctx.actor_perms & PERM_MANAGE_INVITES) != 0;
            if !can_manage && creator != Some(actor) {
                return deny(Denied::Forbidden);
            }
            tx.execute(
                "UPDATE invites SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                params![now(), invite_id],
            )?;
            json!({"invite_id": invite_id, "revoked": true})
        }
        Command::OnlineMembers {
            client_id,
            voice_channel,
            takeover,
            voice,
        } => workspace_presence::heartbeat(
            tx, actor, session, &client_id, voice_channel, takeover, voice.as_ref(),
        )?,
        Command::LeaveWorkspace { client_id } => {
            workspace_presence::leave(tx, session, &client_id)?
        }
        Command::ListMembers => {
            let mut role_stmt = tx.prepare(
                "SELECT mr.member_id, r.id, r.name, r.color, r.position FROM member_roles mr
                 JOIN roles r ON r.id = mr.role_id
                 ORDER BY mr.member_id, r.position DESC, r.name COLLATE NOCASE, r.id",
            )?;
            struct MemberRoleSummary {
                names: Vec<String>,
                ids: Vec<i64>,
                color: Option<String>,
                highest_pos: i64,
            }
            let mut member_roles: std::collections::HashMap<i64, MemberRoleSummary> =
                std::collections::HashMap::new();
            let mut role_rows = role_stmt.query([])?;
            while let Some(row) = role_rows.next()? {
                let mid: i64 = row.get(0)?;
                let rid: i64 = row.get(1)?;
                let rname: String = row.get(2)?;
                let rcolor: Option<String> = row.get(3)?;
                let rpos: i64 = row.get(4)?;
                let entry = member_roles.entry(mid).or_insert_with(|| MemberRoleSummary {
                    names: Vec::new(),
                    ids: Vec::new(),
                    color: None,
                    highest_pos: 0,
                });
                entry.names.push(rname);
                entry.ids.push(rid);
                if entry.color.is_none() && rcolor.is_some() {
                    entry.color = rcolor;
                }
                if rpos > entry.highest_pos {
                    entry.highest_pos = rpos;
                }
            }
            let mut stmt = tx.prepare(
                "SELECT m.id, m.display_name, m.rank, a.member_id IS NOT NULL, m.joined_at, v.digest, p.bio,
                        v.image_data IS NOT NULL, m.server_muted
                 FROM members m LEFT JOIN accounts a ON a.member_id = m.id
                 LEFT JOIN member_avatars v ON v.member_id = m.id
                 LEFT JOIN member_profiles p ON p.member_id = m.id
                 WHERE m.removed_at IS NULL ORDER BY m.id",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let id = r.get::<_, i64>(0)?;
                    let (roles, role_ids, color, highest_role_position) = member_roles
                        .get(&id)
                        .map(|s| (s.names.clone(), s.ids.clone(), s.color.clone(), s.highest_pos))
                        .unwrap_or_else(|| (Vec::new(), Vec::new(), None, 0));
                    Ok(json!({
                        "member_id": id,
                        "display_name": r.get::<_, String>(1)?,
                        "rank": r.get::<_, String>(2)?,
                        "account": r.get::<_, bool>(3)?,
                        "joined_at": r.get::<_, i64>(4)?,
                        "avatar_hash": r.get::<_, Option<String>>(5)?,
                        "avatar_image": r.get::<_, bool>(7)?,
                        "bio": r.get::<_, Option<String>>(6)?,
                        "server_muted": r.get::<_, bool>(8)?,
                        "roles": roles,
                        "role_ids": role_ids,
                        "color": color,
                        "highest_role_position": highest_role_position,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            json!({"members": rows})
        }
        Command::SetProfile {
            display_name,
            avatar_rgba,
            avatar_image,
            bio,
        } => {
            let avatar = (avatar_rgba.is_some() || avatar_image.is_some())
                .then_some(move || prepare_member_avatar(avatar_rgba.as_deref(), avatar_image));
            apply_profile_updates(tx, actor, display_name, avatar, bio)?
        }
        Command::GetMemberAvatar { member_id } => {
            if !active(tx, member_id)? {
                return deny(Denied::NotFound);
            }
            read_member_avatar(tx, member_id)?
        }
        Command::OpenDm { member_id } => {
            let channel_id = open_dm_channel(tx, actor, member_id)?;
            let (peer_name, peer_rank, peer_avatar): (String, String, Option<String>) = tx.query_row(
                "SELECT m.display_name, m.rank, v.digest FROM members m
                 LEFT JOIN member_avatars v ON v.member_id = m.id WHERE m.id = ?1",
                [member_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            json!({
                "channel_id": channel_id,
                "peer_id": member_id,
                "peer_name": peer_name,
                "peer_rank": peer_rank,
                "peer_avatar_hash": peer_avatar,
            })
        }
        _ => unreachable!("dispatched by member_command"),
    })
}
