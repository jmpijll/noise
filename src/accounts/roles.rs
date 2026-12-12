use super::*;

/// `Command` arms of the `roles` group, dispatched from [`member_command`].
pub(super) fn roles_command(
    tx: &Transaction,
    actor: i64,
    _session: &str,
    ctx: &MemberCtx,
    command: Command,
) -> Result<Value> {
    Ok(match command {
        Command::CreateRole {
            name,
            color,
            permissions: perm_names,
            position: requested_pos,
        } => {
            ctx.require(PERM_MANAGE_ROLES)?;
            let name = clean_name(&name, NAME_MAX_CHARS, "name")?;
            let color = color
                .as_deref()
                .map(permissions::clean_color)
                .transpose()?
                .flatten();
            let perms = match perm_names {
                Some(names) => {
                    let bits = permissions::parse_permissions(&names, ALL_PERMISSIONS, "permissions")?;
                    if !ctx.is_owner && (bits & !ctx.actor_perms) != 0 {
                        return deny(Denied::Forbidden);
                    }
                    bits
                }
                None => 0,
            };
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM roles WHERE name = ?1)",
                [&name],
                |r| r.get(0),
            )?;
            if taken {
                return deny(Denied::Conflict("role_exists"));
            }
            // Default position is 1 (just above `everyone` at 0, below Moderator
            // and every existing role) unless an explicit position >= 1 is given.
            let max_pos: i64 =
                tx.query_row("SELECT COALESCE(MAX(position), 0) FROM roles", [], |r| {
                    r.get(0)
                })?;
            let position = match requested_pos {
                None => {
                    if !ctx.is_owner {
                        let actor_pos = permissions::highest_assigned_role_position(tx, actor)?;
                        if actor_pos <= 0 {
                            return deny(Denied::Forbidden);
                        }
                    }
                    tx.execute(
                        "UPDATE roles SET position = position + 1 WHERE is_everyone = 0 AND position >= 1",
                        [],
                    )?;
                    1
                }
                Some(req_pos) => {
                    if req_pos < 1 {
                        return deny(Denied::InvalidInput("position"));
                    }
                    if !ctx.is_owner {
                        let actor_pos = permissions::highest_assigned_role_position(tx, actor)?;
                        if actor_pos <= 0 || req_pos >= actor_pos {
                            return deny(Denied::Forbidden);
                        }
                    }
                    let target_pos = req_pos.min(max_pos + 1);
                    tx.execute(
                        "UPDATE roles SET position = position + 1 WHERE is_everyone = 0 AND position >= ?1",
                        [target_pos],
                    )?;
                    target_pos
                }
            };
            tx.execute(
                "INSERT INTO roles(name, color, position, permissions, is_everyone)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![name, color, position, perms as i64],
            )?;
            let role_id = tx.last_insert_rowid();
            json!({
                "role_id": role_id,
                "name": name,
                "color": color,
                "position": position,
                "permissions": permissions::format_permissions(perms),
                "is_everyone": false,
            })
        }
        Command::UpdateRole {
            role_id,
            name,
            color,
            permissions: perm_names,
        } => {
            let (name, color, pos, perms, is_everyone, lost) =
                update_role_fields(tx, actor, ctx, role_id, name, color, perm_names)?;
            json!({
                "role_id": role_id,
                "name": name,
                "color": color,
                "position": pos,
                "permissions": permissions::format_permissions(perms),
                "is_everyone": is_everyone,
                "access_lost": lost,
            })
        }
        Command::SetRolePermissions {
            role_id,
            permissions: perm_names,
        } => {
            let (_, _, _, perms, _, lost) =
                update_role_fields(tx, actor, ctx, role_id, None, None, Some(perm_names))?;
            json!({
                "role_id": role_id,
                "permissions": permissions::format_permissions(perms),
                "access_lost": lost,
            })
        }
        Command::ReorderRoles { role_ids } => {
            ctx.require(PERM_MANAGE_ROLES)?;
            if role_ids.is_empty() {
                return deny(Denied::InvalidInput("role_ids"));
            }
            let mut seen = BTreeSet::new();
            let mut positions = Vec::with_capacity(role_ids.len());
            for &rid in &role_ids {
                if !seen.insert(rid) {
                    return deny(Denied::InvalidInput("role_ids"));
                }
                let Some((pos, is_everyone)) = tx
                    .query_row(
                        "SELECT position, is_everyone FROM roles WHERE id = ?1",
                        [rid],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
                    )
                    .optional()?
                else {
                    return deny(Denied::NotFound);
                };
                if is_everyone {
                    return deny(Denied::InvalidInput("role_ids"));
                }
                if !permissions::can_manage_role_position(tx, actor, pos)? {
                    return deny(Denied::Forbidden);
                }
                positions.push(pos);
            }
            // Reassign the existing slot positions of these roles in descending
            // order matching `role_ids` (highest role first), never disturbing
            // roles at or above the actor's highest role or `everyone` at 0.
            positions.sort_unstable_by(|a, b| b.cmp(a));
            let mut out = Vec::with_capacity(role_ids.len());
            for (&rid, &pos) in role_ids.iter().zip(positions.iter()) {
                tx.execute(
                    "UPDATE roles SET position = ?1 WHERE id = ?2",
                    params![pos, rid],
                )?;
                out.push(json!({"role_id": rid, "position": pos}));
            }
            json!({"roles": out})
        }
        Command::DeleteRole { role_id } => {
            ctx.require(PERM_MANAGE_ROLES)?;
            let Some((pos, is_everyone, builtin)) = tx
                .query_row(
                    "SELECT position, is_everyone, builtin FROM roles WHERE id = ?1",
                    [role_id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<String>>(2)?)),
                )
                .optional()?
            else {
                return deny(Denied::NotFound);
            };
            if is_everyone {
                return deny(Denied::Forbidden);
            }
            if !permissions::can_manage_role_position(tx, actor, pos)? {
                return deny(Denied::Forbidden);
            }
            let members = ids(
                tx,
                "SELECT member_id FROM member_roles WHERE role_id = ?1",
                role_id,
            )?;
            let lost = permissions::access_diff_members(tx, &members, || {
                exec_cached(
                    tx,
                    "DELETE FROM channel_overrides WHERE target_type = 'role' AND target_id = ?1",
                    [role_id],
                )?;
                exec_cached(
                    tx,
                    "DELETE FROM section_overrides WHERE target_type = 'role' AND target_id = ?1",
                    [role_id],
                )?;
                if builtin.as_deref() == Some("moderator") {
                    tx.execute(
                        "UPDATE members SET rank = 'member' WHERE rank = 'moderator' AND id IN (SELECT member_id FROM member_roles WHERE role_id = ?1)",
                        [role_id],
                    )?;
                }
                tx.execute("DELETE FROM roles WHERE id = ?1", [role_id])?;
                Ok(())
            })?;
            json!({"role_id": role_id, "deleted": true, "access_lost": lost})
        }
        Command::AssignRole { role_id, member_id } => {
            ctx.require(PERM_MANAGE_ROLES)?;
            let Some((pos, role_perms, is_everyone, builtin)) = tx
                .query_row(
                    "SELECT position, permissions, is_everyone, builtin FROM roles WHERE id = ?1",
                    [role_id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)? as u64,
                            r.get::<_, bool>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?
            else {
                return deny(Denied::NotFound);
            };
            if is_everyone {
                return deny(Denied::InvalidInput("role_id"));
            }
            if !active(tx, member_id)? {
                return deny(Denied::NotFound);
            }
            if !ctx.is_owner {
                if !permissions::can_manage_role_position(tx, actor, pos)? {
                    return deny(Denied::Forbidden);
                }
                if !permissions::can_act_on(tx, actor, member_id)? {
                    return deny(Denied::Forbidden);
                }
                if (role_perms & !ctx.actor_perms) != 0 {
                    return deny(Denied::Forbidden);
                }
            }
            let lost = permissions::access_diff_members(tx, &[member_id], || {
                exec_cached(
                    tx,
                    "INSERT OR IGNORE INTO member_roles(role_id, member_id) VALUES (?1, ?2)",
                    params![role_id, member_id],
                )?;
                if builtin.as_deref() == Some("moderator") && rank(tx, member_id)? == "member" {
                    tx.execute(
                        "UPDATE members SET rank = 'moderator' WHERE id = ?1",
                        [member_id],
                    )?;
                }
                Ok(())
            })?;
            json!({"role_id": role_id, "member_id": member_id, "assigned": true, "access_lost": lost})
        }
        Command::UnassignRole { role_id, member_id } => {
            ctx.require(PERM_MANAGE_ROLES)?;
            let role_info = tx
                .query_row(
                    "SELECT position, is_everyone, builtin FROM roles WHERE id = ?1",
                    [role_id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<String>>(2)?)),
                )
                .optional()?;
            if let Some((pos, is_everyone, _)) = &role_info {
                if *is_everyone {
                    return deny(Denied::InvalidInput("role_id"));
                }
                if !ctx.is_owner {
                    if !permissions::can_manage_role_position(tx, actor, *pos)? {
                        return deny(Denied::Forbidden);
                    }
                    if active(tx, member_id)? && !permissions::can_act_on(tx, actor, member_id)? {
                        return deny(Denied::Forbidden);
                    }
                }
            } else if !ctx.is_owner {
                return deny(Denied::NotFound);
            }
            let builtin = role_info.and_then(|(_, _, b)| b);
            let lost = permissions::access_diff_members(tx, &[member_id], || {
                exec_cached(
                    tx,
                    "DELETE FROM member_roles WHERE role_id = ?1 AND member_id = ?2",
                    params![role_id, member_id],
                )?;
                if builtin.as_deref() == Some("moderator")
                    && active(tx, member_id)?
                    && rank(tx, member_id)? == "moderator"
                {
                    tx.execute(
                        "UPDATE members SET rank = 'member' WHERE id = ?1",
                        [member_id],
                    )?;
                }
                Ok(())
            })?;
            json!({"role_id": role_id, "member_id": member_id, "assigned": false, "access_lost": lost})
        }
        Command::ListRoles => {
            let resolved = permissions::resolve_all_for_member(tx, actor)?;
            let mut stmt = tx.prepare(
                "SELECT id, name, color, position, permissions, is_everyone, builtin
                 FROM roles ORDER BY position DESC, id ASC",
            )?;
            let roles = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)? as u64,
                        r.get::<_, bool>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut out = Vec::with_capacity(roles.len());
            for (role, name, color, position, perms, is_everyone, builtin) in roles {
                let raw_channels = ids(
                    tx,
                    "SELECT channel_id FROM channel_overrides
                     WHERE target_type = 'role' AND target_id = ?1 AND (allow_bits & 1) != 0
                     ORDER BY channel_id",
                    role,
                )?;
                let channel_ids: Vec<i64> = raw_channels
                    .into_iter()
                    .filter(|cid| resolved.channels.contains_key(cid))
                    .collect();
                out.push(json!({
                    "role_id": role,
                    "name": name,
                    "color": color,
                    "position": position,
                    "permissions": permissions::format_permissions(perms),
                    "is_everyone": is_everyone,
                    "builtin": builtin,
                    "member_ids": ids(tx, "SELECT member_id FROM member_roles WHERE role_id = ?1 ORDER BY member_id", role)?,
                    "channel_ids": channel_ids,
                }));
            }
            json!({"roles": out})
        }
        _ => unreachable!("dispatched by member_command"),
    })
}

#[allow(clippy::type_complexity)]
fn update_role_fields(
    tx: &Transaction<'_>,
    actor: i64,
    ctx: &MemberCtx,
    role_id: i64,
    name: Option<String>,
    color: Option<Option<String>>,
    perm_names: Option<Vec<String>>,
) -> Result<(String, Option<String>, i64, u64, bool, Vec<Value>)> {
    ctx.require(PERM_MANAGE_ROLES)?;
    let Some((cur_name, cur_color, pos, cur_perms, is_everyone)) = tx
        .query_row(
            "SELECT name, color, position, permissions, is_everyone FROM roles WHERE id = ?1",
            [role_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? as u64,
                    r.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?
    else {
        return deny(Denied::NotFound);
    };
    if !permissions::can_manage_role_position(tx, actor, pos)? {
        return deny(Denied::Forbidden);
    }
    let has_meta = name.is_some() || color.is_some();
    if !has_meta && perm_names.is_none() {
        return deny(Denied::InvalidInput("role"));
    }
    let next_name = match name {
        Some(raw) => {
            if is_everyone {
                return deny(Denied::InvalidInput("name"));
            }
            let cleaned = clean_name(&raw, NAME_MAX_CHARS, "name")?;
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM roles WHERE name = ?1 AND id != ?2)",
                params![&cleaned, role_id],
                |r| r.get(0),
            )?;
            if taken {
                return deny(Denied::Conflict("role_exists"));
            }
            cleaned
        }
        None => cur_name,
    };
    let next_color = match color {
        None => cur_color,
        Some(None) => None,
        Some(Some(raw)) => permissions::clean_color(&raw)?,
    };
    let next_perms = match perm_names {
        Some(names) => checked_role_permissions(
            &names,
            cur_perms,
            is_everyone,
            ctx.is_owner,
            ctx.actor_perms,
        )?,
        None => cur_perms,
    };
    // Only losing view_channels, connect_voice or administrator can
    // take access away; other edits skip the access diff.
    let lost = if next_perms != cur_perms {
        let affected = if !permissions::role_edit_can_lose_access(cur_perms, next_perms) {
            Vec::new()
        } else if is_everyone {
            all_active_member_ids(tx)?
        } else {
            ids(
                tx,
                "SELECT member_id FROM member_roles WHERE role_id = ?1",
                role_id,
            )?
        };
        permissions::access_diff_members(tx, &affected, || {
            exec_cached(
                tx,
                "UPDATE roles SET name = ?1, color = ?2, permissions = ?3 WHERE id = ?4",
                params![next_name, next_color, next_perms as i64, role_id],
            )?;
            Ok(())
        })?
    } else {
        if has_meta {
            tx.execute(
                "UPDATE roles SET name = ?1, color = ?2 WHERE id = ?3",
                params![next_name, next_color, role_id],
            )?;
        }
        Vec::new()
    };
    Ok((next_name, next_color, pos, next_perms, is_everyone, lost))
}

/// Parses a role's new permission set and checks it is one `actor` may give:
/// `everyone` never gets `administrator`, and anyone but the owner adds only
/// permissions they hold.
pub(super) fn checked_role_permissions(
    names: &[String],
    cur_perms: u64,
    is_everyone: bool,
    is_owner: bool,
    actor_perms: u64,
) -> Result<u64> {
    let bits = permissions::parse_permissions(names, ALL_PERMISSIONS, "permissions")?;
    if is_everyone && (bits & PERM_ADMINISTRATOR) != 0 {
        return deny(Denied::InvalidInput("permissions"));
    }
    let added = bits & !cur_perms;
    if !is_owner && (added & !actor_perms) != 0 {
        return deny(Denied::Forbidden);
    }
    Ok(bits)
}
