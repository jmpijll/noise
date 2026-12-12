use super::*;

/// `Command` arms of the `channels` group, dispatched from [`member_command`].
pub(super) fn channels_command(
    tx: &Transaction,
    actor: i64,
    _session: &str,
    ctx: &MemberCtx,
    command: Command,
) -> Result<Value> {
    Ok(match command {
        Command::GetChannelOverrides { channel_id } => {
            get_overrides(tx, actor, ctx, OverrideScope::Channel(channel_id))?
        }
        Command::SetChannelOverrides { channel_id, target_type, target_id, allow, deny } => {
            set_override(tx, actor, ctx, OverrideScope::Channel(channel_id), target_type, target_id, &allow, &deny)?
        }
        Command::GetSectionOverrides { section_id } => {
            get_overrides(tx, actor, ctx, OverrideScope::Section(section_id))?
        }
        Command::SetSectionOverrides { section_id, target_type, target_id, allow, deny } => {
            set_override(tx, actor, ctx, OverrideScope::Section(section_id), target_type, target_id, &allow, &deny)?
        }
        Command::MyPermissions => {
            let resolved = permissions::resolve_all_for_member(tx, actor)?;
            let mut channels_obj = serde_json::Map::new();
            for (cid, bits) in resolved.channels {
                channels_obj.insert(
                    cid.to_string(),
                    json!(permissions::format_permissions(bits)),
                );
            }
            json!({
                "member_id": actor,
                "is_owner": resolved.is_owner,
                "highest_role_position": resolved.highest_role_position,
                "server": permissions::format_permissions(resolved.server_perms),
                "channels": Value::Object(channels_obj),
            })
        }
        Command::CreateChannel {
            name,
            kind,
            private,
            section_id,
            icon_rgba,
            topic,
        } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            let name = clean_name(&name, CHANNEL_NAME_MAX_CHARS, "name")?;
            let topic = topic.as_deref().map(clean_topic).transpose()?.flatten();
            if let Some(section) = section_id {
                require_row(tx, "sections", section)?;
                require_section_effective_perms(tx, actor, ctx.actor_is_super, section)?;
            }
            let position = next_channel_position(tx, section_id)?;
            tx.execute(
                "INSERT INTO channels(name, kind, private, topic, position) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![name, kind.as_str(), private, topic, position],
            )?;
            let id = tx.last_insert_rowid();
            // A new channel takes its section's overrides as they are; only
            // moves of existing channels go through the access-gain check.
            if let Some(section) = section_id {
                insert_channel_section(tx, id, section)?;
            }
            if private {
                let everyone_id = permissions::everyone_role_id(tx)?;
                exec_cached(
                    tx,
                    "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
                     VALUES (?1, 'role', ?2, 0, ?3)",
                    params![id, everyone_id, PERM_VIEW_CHANNELS as i64],
                )?;
                // A creator who is neither owner nor administrator keeps
                // seeing it (they could see where they made it: the section
                // check above, or the server's view_channels), so they can
                // give it to roles below them. No permission is added.
                let creator_sees =
                    section_id.is_some() || (ctx.actor_perms & PERM_VIEW_CHANNELS) != 0;
                if !ctx.actor_is_super && creator_sees {
                    exec_cached(
                        tx,
                        "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
                         VALUES (?1, 'member', ?2, ?3, 0)",
                        params![id, actor, PERM_VIEW_CHANNELS as i64],
                    )?;
                }
            }
            let icon_hash = match icon_rgba {
                Some(rgba) => write_channel_icon(tx, id, &rgba)?,
                None => None,
            };
            json!({
                "channel_id": id,
                "name": name,
                "kind": kind.as_str(),
                "private": private,
                "section_id": section_id,
                "position": position,
                "icon_hash": icon_hash,
                "topic": topic,
            })
        }
        Command::RenameChannel { channel_id, name } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            require_managed_channel(tx, channel_id)?;
            require_can_view_channel(tx, actor, ctx.actor_is_super, channel_id)?;
            let name = clean_name(&name, CHANNEL_NAME_MAX_CHARS, "name")?;
            tx.execute(
                "UPDATE channels SET name = ?1 WHERE id = ?2",
                params![name, channel_id],
            )?;
            json!({"channel_id": channel_id, "name": name})
        }
        Command::MoveChannel {
            channel_id,
            section_id,
            position,
        } => {
            let mut final_order: Vec<Value> = Vec::new();
            let mut final_pos = 0i64;
            let lost = move_channel_in_section(tx, actor, ctx, channel_id, section_id, |_| {
                set_channel_section(tx, channel_id, section_id)?;
                let mut siblings = section_channel_ids(tx, section_id)?;
                siblings.retain(|&id| id != channel_id);
                let idx = position.map_or(siblings.len(), |p| (p as usize).min(siblings.len()));
                siblings.insert(idx, channel_id);
                final_pos = idx as i64;
                for (i, &cid) in siblings.iter().enumerate() {
                    tx.execute(
                        "UPDATE channels SET position = ?1 WHERE id = ?2",
                        params![i as i64, cid],
                    )?;
                    final_order.push(json!({"channel_id": cid, "position": i as i64}));
                }
                Ok(())
            })?;
            json!({
                "channel_id": channel_id,
                "section_id": section_id,
                "position": final_pos,
                "order": final_order,
                "access_lost": lost,
            })
        }
        Command::ReorderChannels {
            section_id,
            channel_ids,
        } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            if let Some(sec) = section_id {
                require_row(tx, "sections", sec)?;
                require_section_effective_perms(tx, actor, ctx.actor_is_super, sec)?;
            }
            if channel_ids.is_empty() {
                return deny(Denied::InvalidInput("channel_ids"));
            }
            let mut seen = BTreeSet::new();
            let mut old_sections = BTreeSet::new();
            for &cid in &channel_ids {
                if !seen.insert(cid) {
                    return deny(Denied::InvalidInput("channel_ids"));
                }
                require_managed_channel(tx, cid)?;
                require_can_view_channel(tx, actor, ctx.actor_is_super, cid)?;
                let old_sec: Option<i64> = tx
                    .query_row(
                        "SELECT section_id FROM channel_sections WHERE channel_id = ?1",
                        [cid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if old_sec != section_id {
                    old_sections.insert(old_sec);
                }
            }
            // Reordering within one section changes no access.
            let affected = if old_sections.is_empty() {
                Vec::new()
            } else {
                all_active_member_ids(tx)?
            };
            let mut ordered: Vec<i64> = Vec::new();
            let lost = permissions::access_diff_members_in(tx, &affected, Some(&channel_ids), || {
                for &cid in &channel_ids {
                    set_channel_section(tx, cid, section_id)?;
                }
                let existing = section_channel_ids(tx, section_id)?;
                ordered.extend_from_slice(&channel_ids);
                for cid in existing {
                    if !seen.contains(&cid) {
                        ordered.push(cid);
                    }
                }
                for (i, &cid) in ordered.iter().enumerate() {
                    tx.execute(
                        "UPDATE channels SET position = ?1 WHERE id = ?2",
                        params![i as i64, cid],
                    )?;
                }
                for old_sec in old_sections {
                    compact_section_channel_positions(tx, old_sec)?;
                }
                Ok(())
            })?;
            json!({
                "section_id": section_id,
                "channel_ids": ordered,
                "access_lost": lost,
            })
        }
        Command::DeleteChannel {
            channel_id,
            confirm_token,
        } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            require_managed_channel(tx, channel_id)?;
            require_can_view_channel(tx, actor, ctx.actor_is_super, channel_id)?;
            let name: String = tx.query_row(
                "SELECT name FROM channels WHERE id = ?1",
                [channel_id],
                |r| r.get(0),
            )?;
            let now_s = now();
            tx.execute(
                "DELETE FROM channel_delete_tokens WHERE expires_at <= ?1",
                [now_s],
            )?;
            match confirm_token {
                None => {
                    let token = random_token()?;
                    let expires_at = now_s + CHANNEL_DELETE_TOKEN_TTL;
                    tx.execute(
                        "INSERT INTO channel_delete_tokens(channel_id, actor_id, token_hash, expires_at)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(channel_id, actor_id) DO UPDATE SET
                           token_hash = excluded.token_hash,
                           expires_at = excluded.expires_at",
                        params![channel_id, actor, hash(CHANNEL_DELETE, &token), expires_at],
                    )?;
                    let message_count: i64 = if table_exists(tx, "history_messages")? {
                        tx.query_row(
                            "SELECT COUNT(*) FROM history_messages WHERE channel_id = ?1",
                            [channel_id],
                            |r| r.get(0),
                        )?
                    } else {
                        0
                    };
                    let attachment_count: i64 = if table_exists(tx, "history_attachments")? {
                        tx.query_row(
                            "SELECT COUNT(*) FROM history_attachments WHERE channel_id = ?1",
                            [channel_id],
                            |r| r.get(0),
                        )?
                    } else {
                        0
                    };
                    json!({
                        "channel_id": channel_id,
                        "name": name,
                        "deleted": false,
                        "confirm_token": token,
                        "expires_at": expires_at,
                        "message_count": message_count,
                        "attachment_count": attachment_count,
                    })
                }
                Some(token) => {
                    if !well_formed(&token) {
                        return deny(Denied::InvalidInput("confirm_token"));
                    }
                    let stored: Option<(Vec<u8>, i64)> = tx
                        .query_row(
                            "SELECT token_hash, expires_at FROM channel_delete_tokens
                             WHERE channel_id = ?1 AND actor_id = ?2",
                            params![channel_id, actor],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let presented = hash(CHANNEL_DELETE, &token);
                    let valid = stored.is_some_and(|(h, exp)| {
                        exp > now_s && bool::from(h.ct_eq(&presented))
                    });
                    if !valid {
                        return deny(Denied::InvalidInput("confirm_token"));
                    }
                    let old_section: Option<i64> = tx
                        .query_row(
                            "SELECT section_id FROM channel_sections WHERE channel_id = ?1",
                            [channel_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    // Explicitly delete history messages and uploads before the
                    // channel row when history tables are present so every
                    // AFTER DELETE trigger (`history_usage`, `history_search`)
                    // runs cleanly without relying on recursive FK triggers.
                    if table_exists(tx, "history_attachments")? {
                        tx.execute(
                            "DELETE FROM history_attachments WHERE channel_id = ?1",
                            [channel_id],
                        )?;
                    }
                    if table_exists(tx, "history_messages")? {
                        tx.execute(
                            "DELETE FROM history_messages WHERE channel_id = ?1",
                            [channel_id],
                        )?;
                    }
                    if table_exists(tx, "history_uploads")? {
                        tx.execute(
                            "DELETE FROM history_uploads WHERE channel_id = ?1",
                            [channel_id],
                        )?;
                    }
                    tx.execute(
                        "UPDATE workspace_presence SET voice_channel = NULL, voice_join_seq = NULL
                         WHERE voice_channel = ?1",
                        [channel_id],
                    )?;
                    tx.execute("DELETE FROM channels WHERE id = ?1", [channel_id])?;
                    compact_section_channel_positions(tx, old_section)?;
                    json!({
                        "channel_id": channel_id,
                        "name": name,
                        "deleted": true,
                    })
                }
            }
        }
        Command::CreateSection { name } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            let name = clean_name(&name, CHANNEL_NAME_MAX_CHARS, "name")?;
            let position: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM sections",
                [],
                |r| r.get(0),
            )?;
            if tx.execute(
                "INSERT INTO sections(name, position) VALUES (?1, ?2) ON CONFLICT(name) DO NOTHING",
                params![&name, position],
            )? == 0
            {
                return deny(Denied::Conflict("section_exists"));
            }
            json!({"section_id": tx.last_insert_rowid(), "name": name, "position": position})
        }
        Command::RenameSection { section_id, name } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            require_row(tx, "sections", section_id)?;
            require_section_effective_perms(tx, actor, ctx.actor_is_super, section_id)?;
            let name = clean_name(&name, CHANNEL_NAME_MAX_CHARS, "name")?;
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sections WHERE name = ?1 AND id != ?2)",
                params![&name, section_id],
                |r| r.get(0),
            )?;
            if taken {
                return deny(Denied::Conflict("section_exists"));
            }
            tx.execute(
                "UPDATE sections SET name = ?1 WHERE id = ?2",
                params![name, section_id],
            )?;
            json!({"section_id": section_id, "name": name})
        }
        Command::ReorderSections { section_ids } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            if section_ids.is_empty() {
                return deny(Denied::InvalidInput("section_ids"));
            }
            let mut seen = BTreeSet::new();
            for &sid in &section_ids {
                if !seen.insert(sid) {
                    return deny(Denied::InvalidInput("section_ids"));
                }
                require_row(tx, "sections", sid)?;
                require_section_effective_perms(tx, actor, ctx.actor_is_super, sid)?;
            }
            let existing: Vec<i64> = {
                let mut stmt = tx.prepare("SELECT id FROM sections ORDER BY position, id")?;
                stmt.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let mut ordered = section_ids;
            for sid in existing {
                if !seen.contains(&sid) {
                    ordered.push(sid);
                }
            }
            for (i, &sid) in ordered.iter().enumerate() {
                tx.execute(
                    "UPDATE sections SET position = ?1 WHERE id = ?2",
                    params![i as i64, sid],
                )?;
            }
            json!({"section_ids": ordered})
        }
        Command::DeleteSection { section_id } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            require_row(tx, "sections", section_id)?;
            require_section_effective_perms(tx, actor, ctx.actor_is_super, section_id)?;
            let affected = all_active_member_ids(tx)?;
            let moved_channels = section_channel_ids(tx, Some(section_id))?;
            let lost = permissions::access_diff_members_in(tx, &affected, Some(&moved_channels), || {
                let before = channel_access_snapshot(tx, &moved_channels)?;
                // Materialize inherited section overrides onto every channel
                // leaving this section so section-private channels stay private.
                for &cid in &moved_channels {
                    materialize_section_overrides(tx, cid, section_id)?;
                }
                let mut next_unsec = next_channel_position(tx, None)?;
                exec_cached(
                    tx,
                    "DELETE FROM channel_sections WHERE section_id = ?1",
                    [section_id],
                )?;
                for &cid in &moved_channels {
                    tx.execute(
                        "UPDATE channels SET position = ?1 WHERE id = ?2",
                        params![next_unsec, cid],
                    )?;
                    next_unsec += 1;
                }
                tx.execute("DELETE FROM sections WHERE id = ?1", [section_id])?;
                deny_access_gains(tx, &before)?;
                // Compact remaining section positions.
                let rem: Vec<i64> = {
                    let mut stmt = tx.prepare("SELECT id FROM sections ORDER BY position, id")?;
                    stmt.query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?
                };
                for (i, sid) in rem.iter().enumerate() {
                    tx.execute(
                        "UPDATE sections SET position = ?1 WHERE id = ?2",
                        params![i as i64, sid],
                    )?;
                }
                Ok(())
            })?;
            json!({
                "section_id": section_id,
                "deleted": true,
                "moved_channel_ids": moved_channels,
                "access_lost": lost,
            })
        }
        Command::SetChannelSection { channel_id, section_id } => {
            let mut new_pos = 0i64;
            let lost = move_channel_in_section(tx, actor, ctx, channel_id, section_id, |old_section| {
                new_pos = if old_section != section_id {
                    next_channel_position(tx, section_id)?
                } else {
                    tx.query_row(
                        "SELECT position FROM channels WHERE id = ?1",
                        [channel_id],
                        |r| r.get(0),
                    )?
                };
                set_channel_section(tx, channel_id, section_id)?;
                tx.execute(
                    "UPDATE channels SET position = ?1 WHERE id = ?2",
                    params![new_pos, channel_id],
                )?;
                Ok(())
            })?;
            json!({"channel_id": channel_id, "section_id": section_id, "position": new_pos, "access_lost": lost})
        }
        Command::SetChannelIcon { channel_id, rgba } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            require_managed_channel(tx, channel_id)?;
            require_can_view_channel(tx, actor, ctx.actor_is_super, channel_id)?;
            json!({"channel_id": channel_id, "icon_hash": write_channel_icon(tx, channel_id, &rgba)?})
        }
        Command::SetChannelTopic { channel_id, topic } => {
            ctx.require(PERM_MANAGE_CHANNELS)?;
            require_managed_channel(tx, channel_id)?;
            require_can_view_channel(tx, actor, ctx.actor_is_super, channel_id)?;
            let topic = topic.as_deref().map(clean_topic).transpose()?.flatten();
            tx.execute(
                "UPDATE channels SET topic = ?1 WHERE id = ?2",
                params![topic, channel_id],
            )?;
            json!({"channel_id": channel_id, "topic": topic})
        }
        Command::GetChannelIcon { channel_id } => {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM channels WHERE id = ?1)",
                [channel_id],
                |r| r.get(0),
            )?;
            if !exists || !permissions::can_view_channel(tx, actor, channel_id)? {
                return deny(Denied::NotFound);
            }
            read_channel_icon(tx, channel_id)?
        }
        Command::CheckChannel { channel_id, kind } => {
            require_channel(tx, actor, channel_id, kind.as_str())?;
            let private = !permissions::everyone_can_view_channel(tx, channel_id)?;
            let verified_at = now();
            json!({"member_id":actor,"channel_id":channel_id,"private":private,"verified_at_ms":verified_at*1000,
                "offline_until_ms":private.then_some((verified_at+24*3600)*1000)})
        }
        Command::ListChannels => {
            let resolved = permissions::resolve_all_for_member(tx, actor)?;
            let can_manage = (resolved.server_perms & PERM_MANAGE_CHANNELS) != 0;
            let mut stmt = tx.prepare(
                "SELECT c.id, c.name, c.kind, c.private, s.section_id, i.digest, c.topic, c.position
                FROM channels c LEFT JOIN channel_sections s ON s.channel_id = c.id
                LEFT JOIN channel_icons i ON i.channel_id = c.id
                WHERE c.id NOT IN (SELECT channel_id FROM dm_channels)
                ORDER BY c.position, c.id",
            )?;
            let mut visible_sections = BTreeSet::new();
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, bool>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let channels: Vec<Value> = rows
                .into_iter()
                .filter_map(|(id, name, kind, private, section_id, icon_hash, topic, position)| {
                    let accessible = resolved.channels.contains_key(&id);
                    accessible.then(|| {
                        visible_sections.extend(section_id);
                        json!({
                            "channel_id": id,
                            "name": name,
                            "kind": kind,
                            "private": private,
                            "accessible": true,
                            "section_id": section_id,
                            "position": position,
                            "icon_hash": icon_hash,
                            "topic": topic,
                        })
                    })
                })
                .collect();
            let mut dm_stmt = tx.prepare(
                "SELECT d.channel_id, m.id, m.display_name, m.rank, v.digest
                 FROM dm_channels d
                 JOIN members m ON m.id = CASE WHEN d.member_a = ?1 THEN d.member_b ELSE d.member_a END
                 LEFT JOIN member_avatars v ON v.member_id = m.id
                 WHERE (d.member_a = ?1 OR d.member_b = ?1) AND m.removed_at IS NULL
                 ORDER BY d.channel_id DESC",
            )?;
            let dms: Vec<Value> = dm_stmt
                .query_map([actor], |r| {
                    Ok(json!({
                        "channel_id": r.get::<_, i64>(0)?,
                        "peer_id": r.get::<_, i64>(1)?,
                        "peer_name": r.get::<_, String>(2)?,
                        "peer_rank": r.get::<_, String>(3)?,
                        "peer_avatar_hash": r.get::<_, Option<String>>(4)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut stmt = tx.prepare("SELECT id, name, position FROM sections ORDER BY position, id")?;
            let mut sections = Vec::new();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id = row.get::<_, i64>(0)?;
                let show_empty = ctx.actor_is_super
                    || (can_manage
                        && (permissions::resolve_section_permissions(tx, actor, id)?
                            & PERM_VIEW_CHANNELS)
                            != 0);
                if show_empty || visible_sections.contains(&id) {
                    sections.push(json!({
                        "section_id": id,
                        "name": row.get::<_, String>(1)?,
                        "position": row.get::<_, i64>(2)?,
                    }));
                }
            }
            json!({"channels": channels, "sections": sections, "dms": dms, "server": server_json(tx)?})
        }
        _ => unreachable!("dispatched by member_command"),
    })
}

#[derive(Clone, Copy)]
enum OverrideScope {
    Channel(i64),
    Section(i64),
}

impl OverrideScope {
    fn parts(self) -> (&'static str, &'static str, i64) {
        match self {
            Self::Channel(id) => ("channel_overrides", "channel_id", id),
            Self::Section(id) => ("section_overrides", "section_id", id),
        }
    }
}

fn get_overrides(
    tx: &Transaction<'_>,
    actor: i64,
    ctx: &MemberCtx,
    scope: OverrideScope,
) -> Result<Value> {
    if (ctx.actor_perms & (PERM_MANAGE_CHANNELS | PERM_MANAGE_ROLES)) == 0 {
        return deny(Denied::Forbidden);
    }
    match scope {
        OverrideScope::Channel(id) => {
            require_managed_channel(tx, id)?;
            require_can_view_channel(tx, actor, ctx.actor_is_super, id)?;
        }
        OverrideScope::Section(id) => {
            require_row(tx, "sections", id)?;
            require_section_effective_perms(tx, actor, ctx.actor_is_super, id)?;
        }
    }
    let (table, col, id) = scope.parts();
    let mut stmt = tx.prepare(&format!(
        "SELECT target_type, target_id, allow_bits, deny_bits
         FROM {table} WHERE {col} = ?1 ORDER BY target_type, target_id"
    ))?;
    let overrides: Vec<Value> = stmt
        .query_map([id], |r| {
            Ok(json!({
                "target_type": r.get::<_, String>(0)?,
                "target_id": r.get::<_, i64>(1)?,
                "allow": permissions::format_permissions(r.get::<_, i64>(2)? as u64),
                "deny": permissions::format_permissions(r.get::<_, i64>(3)? as u64),
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = json!({"overrides": overrides});
    out[col] = json!(id);
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn set_override(
    tx: &Transaction<'_>,
    actor: i64,
    ctx: &MemberCtx,
    scope: OverrideScope,
    target_type: OverrideTarget,
    target_id: i64,
    allow: &[String],
    deny_names: &[String],
) -> Result<Value> {
    ctx.require(PERM_MANAGE_CHANNELS)?;
    let actor_sec = match scope {
        OverrideScope::Channel(id) => {
            require_managed_channel(tx, id)?;
            require_can_view_channel(tx, actor, ctx.actor_is_super, id)?;
            None
        }
        OverrideScope::Section(id) => {
            require_row(tx, "sections", id)?;
            Some(require_section_effective_perms(tx, actor, ctx.actor_is_super, id)?)
        }
    };
    check_override_target_hierarchy(tx, actor, ctx.is_owner, target_type, target_id)?;
    let allow_bits = permissions::parse_permissions(allow, CHANNEL_SCOPED_MASK, "allow")?;
    let deny_bits = permissions::parse_permissions(deny_names, CHANNEL_SCOPED_MASK, "deny")?;
    if (allow_bits & deny_bits) != 0 {
        return deny(Denied::InvalidInput("overrides"));
    }
    let (table, col, id) = scope.parts();
    let (prev_allow, prev_deny): (u64, u64) = tx
        .query_row(
            &format!(
                "SELECT allow_bits, deny_bits FROM {table}
                 WHERE {col} = ?1 AND target_type = ?2 AND target_id = ?3"
            ),
            params![id, target_type.as_str(), target_id],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )
        .optional()?
        .unwrap_or((0, 0));
    // Anti-escalation: non-owner/non-admin cannot add an allow OR remove
    // a deny for any permission they do not hold on this channel/section.
    if !ctx.actor_is_super {
        let actor_effective = match scope {
            OverrideScope::Channel(cid) => permissions::resolve_channel_permissions(tx, actor, cid)?,
            OverrideScope::Section(_) => actor_sec.unwrap(),
        };
        let added_allow = allow_bits & !prev_allow;
        let removed_deny = prev_deny & !deny_bits;
        if ((added_allow | removed_deny) & !actor_effective) != 0 {
            return deny(Denied::Forbidden);
        }
    }
    let everyone_id = permissions::everyone_role_id(tx)?;
    let can_lose = permissions::override_edit_can_lose_access(
        (prev_allow, prev_deny),
        (allow_bits, deny_bits),
    );
    let scope_channels = match scope {
        OverrideScope::Channel(cid) => vec![cid],
        OverrideScope::Section(sid) => section_channel_ids(tx, Some(sid))?,
    };
    let affected = match target_type {
        _ if !can_lose => Vec::new(),
        OverrideTarget::Member => vec![target_id],
        OverrideTarget::Role if target_id == everyone_id => all_active_member_ids(tx)?,
        OverrideTarget::Role => ids(
            tx,
            "SELECT member_id FROM member_roles WHERE role_id = ?1",
            target_id,
        )?,
    };
    let lost = permissions::access_diff_members_in(tx, &affected, Some(&scope_channels), || {
        if allow_bits == 0 && deny_bits == 0 {
            exec_cached(
                tx,
                &format!("DELETE FROM {table} WHERE {col} = ?1 AND target_type = ?2 AND target_id = ?3"),
                params![id, target_type.as_str(), target_id],
            )?;
        } else {
            exec_cached(
                tx,
                &format!(
                    "INSERT INTO {table}({col}, target_type, target_id, allow_bits, deny_bits)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT({col}, target_type, target_id) DO UPDATE SET
                       allow_bits = excluded.allow_bits,
                       deny_bits = excluded.deny_bits"
                ),
                params![id, target_type.as_str(), target_id, allow_bits as i64, deny_bits as i64],
            )?;
        }
        // Keep `channels.private` in sync with the `everyone` view override.
        if let OverrideScope::Channel(channel_id) = scope
            && target_type == OverrideTarget::Role
            && target_id == everyone_id
        {
            let priv_flag = i64::from((deny_bits & PERM_VIEW_CHANNELS) != 0);
            tx.execute(
                "UPDATE channels SET private = ?1 WHERE id = ?2",
                params![priv_flag, channel_id],
            )?;
        }
        Ok(())
    })?;
    let mut out = json!({
        "target_type": target_type.as_str(),
        "target_id": target_id,
        "allow": permissions::format_permissions(allow_bits),
        "deny": permissions::format_permissions(deny_bits),
        "access_lost": lost,
    });
    out[col] = json!(id);
    Ok(out)
}

fn move_channel_in_section(
    tx: &Transaction<'_>,
    actor: i64,
    ctx: &MemberCtx,
    channel_id: i64,
    section_id: Option<i64>,
    apply: impl FnOnce(Option<i64>) -> Result<()>,
) -> Result<Vec<Value>> {
    ctx.require(PERM_MANAGE_CHANNELS)?;
    require_managed_channel(tx, channel_id)?;
    require_can_view_channel(tx, actor, ctx.actor_is_super, channel_id)?;
    if let Some(sec) = section_id {
        require_row(tx, "sections", sec)?;
        require_section_effective_perms(tx, actor, ctx.actor_is_super, sec)?;
    }
    let old_section: Option<i64> = tx
        .query_row(
            "SELECT section_id FROM channel_sections WHERE channel_id = ?1",
            [channel_id],
            |r| r.get(0),
        )
        .optional()?;
    let affected = if old_section != section_id {
        all_active_member_ids(tx)?
    } else {
        Vec::new()
    };
    permissions::access_diff_members_in(tx, &affected, Some(&[channel_id]), || {
        apply(old_section)?;
        if old_section != section_id {
            compact_section_channel_positions(tx, old_section)?;
        }
        Ok(())
    })
}

pub(super) fn require_can_view_channel(
    tx: &Transaction<'_>,
    actor: i64,
    actor_is_super: bool,
    channel_id: i64,
) -> Result<()> {
    if !actor_is_super && !permissions::can_view_channel(tx, actor, channel_id)? {
        return deny(Denied::Forbidden);
    }
    Ok(())
}

pub(super) fn require_section_effective_perms(
    tx: &Transaction<'_>,
    actor: i64,
    actor_is_super: bool,
    section_id: i64,
) -> Result<u64> {
    if actor_is_super {
        return Ok(CHANNEL_SCOPED_MASK);
    }
    match permissions::resolve_section_effective_permissions(tx, actor, section_id)? {
        Some(perms) => Ok(perms),
        None => deny(Denied::Forbidden),
    }
}

pub(super) fn check_override_target_hierarchy(
    tx: &Transaction<'_>,
    actor: i64,
    is_owner: bool,
    target_type: OverrideTarget,
    target_id: i64,
) -> Result<()> {
    match target_type {
        OverrideTarget::Role => {
            let Some((role_pos, is_everyone)) = tx
                .query_row(
                    "SELECT position, is_everyone FROM roles WHERE id = ?1",
                    [target_id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
                )
                .optional()?
            else {
                return deny(Denied::NotFound);
            };
            if !is_owner
                && !is_everyone
                && !permissions::can_manage_role_position(tx, actor, role_pos)?
            {
                return deny(Denied::Forbidden);
            }
        }
        OverrideTarget::Member => {
            if !active(tx, target_id)? {
                return deny(Denied::NotFound);
            }
            if !is_owner && !permissions::can_act_on(tx, actor, target_id)? {
                return deny(Denied::Forbidden);
            }
        }
    }
    Ok(())
}

/// Copies inherited `section_overrides` from `section_id` onto `channel_id`'s
/// `channel_overrides` so the channel keeps its effective visibility and
/// permissions when leaving `section_id` (via move, reorder, or section delete).
pub(super) fn materialize_section_overrides(
    tx: &Transaction<'_>,
    channel_id: i64,
    section_id: i64,
) -> Result<()> {
    let sec_overrides: Vec<(String, i64, u64, u64)> = {
        let mut stmt = tx.prepare(
            "SELECT target_type, target_id, allow_bits, deny_bits
             FROM section_overrides WHERE section_id = ?1",
        )?;
        stmt.query_map([section_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, i64>(3)? as u64,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    if sec_overrides.is_empty() {
        return Ok(());
    }
    let everyone_id = permissions::everyone_role_id(tx)?;
    let (c_ev_allow, c_ev_deny): (u64, u64) = tx
        .query_row(
            "SELECT allow_bits, deny_bits FROM channel_overrides
             WHERE channel_id = ?1 AND target_type = 'role' AND target_id = ?2",
            params![channel_id, everyone_id],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )
        .optional()?
        .unwrap_or((0, 0));
    let c_ev_spec = c_ev_allow | c_ev_deny;

    for (target_type, target_id, s_allow, s_deny) in sec_overrides {
        let (c_allow, c_deny): (u64, u64) = tx
            .query_row(
                "SELECT allow_bits, deny_bits FROM channel_overrides
                 WHERE channel_id = ?1 AND target_type = ?2 AND target_id = ?3",
                params![channel_id, &target_type, target_id],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
            )
            .optional()?
            .unwrap_or((0, 0));
        let c_spec = c_allow | c_deny;
        let is_ev = target_type == "role" && target_id == everyone_id;
        // Any bit explicitly set on the channel's own `everyone` override already
        // overrode all section-level overrides before the channel left the section.
        let masked = if is_ev { c_spec } else { c_spec | c_ev_spec };
        let merged_allow = c_allow | (s_allow & !masked);
        let merged_deny = c_deny | (s_deny & !masked);
        if merged_allow != c_allow || merged_deny != c_deny {
            exec_cached(
                tx,
                "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(channel_id, target_type, target_id) DO UPDATE SET
                   allow_bits = excluded.allow_bits,
                   deny_bits = excluded.deny_bits",
                params![
                    channel_id,
                    &target_type,
                    target_id,
                    merged_allow as i64,
                    merged_deny as i64,
                ],
            )?;
            if is_ev {
                let priv_flag = i64::from((merged_deny & PERM_VIEW_CHANNELS) != 0);
                tx.execute(
                    "UPDATE channels SET private = ?1 WHERE id = ?2",
                    params![priv_flag, channel_id],
                )?;
            }
        }
    }
    Ok(())
}

/// Channel-scoped permissions of every active member on `channels`, taken
/// before a channel leaves its section, so `deny_access_gains` can undo any
/// access the move would grant. Copying section overrides onto the channel
/// keeps most access as it was, but allows and denies combine across roles
/// and members (an allow on one role beats a deny on another), so a copy can
/// still widen access; the rc.4 re-review found two such cases.
pub(super) fn channel_access_snapshot(tx: &Transaction<'_>, channels: &[i64]) -> Result<Vec<(i64, i64, u64)>> {
    let members = all_active_member_ids(tx)?;
    let resolved = permissions::PermissionSnapshot::load(tx, &members, Some(channels))?;
    let mut snap = Vec::with_capacity(members.len() * channels.len());
    for &member in &members {
        for &channel in channels {
            snap.push((member, channel, resolved.channel_permissions(member, channel)));
        }
    }
    Ok(snap)
}

/// After a section change, deny every member exactly the channel permissions
/// they gained compared with `before` (a member-level deny is the last layer,
/// so it holds whatever their roles allow). Moving or deleting a section never
/// widens who can see or use a channel; narrowing stays reported by the
/// caller's `access_lost`.
pub(super) fn deny_access_gains(tx: &Transaction<'_>, before: &[(i64, i64, u64)]) -> Result<()> {
    if before.is_empty() {
        return Ok(());
    }
    // Each deny below only changes its own member's permissions on its own
    // channel, so one resolution taken before any of them is exact for all.
    let members: Vec<i64> = before
        .iter()
        .map(|&(m, _, _)| m)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let channels: Vec<i64> = before
        .iter()
        .map(|&(_, c, _)| c)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let resolved = permissions::PermissionSnapshot::load(tx, &members, Some(&channels))?;
    for &(member, channel, was) in before {
        let now = resolved.channel_permissions(member, channel);
        let gained = now & !was & permissions::CHANNEL_SCOPED_MASK;
        if gained == 0 {
            continue;
        }
        exec_cached(
            tx,
            "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
             VALUES (?1, 'member', ?2, 0, ?3)
             ON CONFLICT(channel_id, target_type, target_id) DO UPDATE SET
               allow_bits = allow_bits & ~excluded.deny_bits,
               deny_bits = deny_bits | excluded.deny_bits",
            params![channel, member, gained as i64],
        )?;
    }
    Ok(())
}

pub(super) fn all_active_member_ids(db: &Connection) -> Result<Vec<i64>> {
    let mut stmt = db.prepare_cached("SELECT id FROM members WHERE removed_at IS NULL ORDER BY id")?;
    let rows = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub(super) fn section_channel_ids(db: &Connection, section_id: Option<i64>) -> Result<Vec<i64>> {
    match section_id {
        Some(sid) => {
            let mut stmt = db.prepare_cached(
                "SELECT c.id FROM channels c
                 JOIN channel_sections cs ON cs.channel_id = c.id
                 WHERE cs.section_id = ?1 AND c.id NOT IN (SELECT channel_id FROM dm_channels)
                 ORDER BY c.position, c.id",
            )?;
            let rows = stmt
                .query_map([sid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        }
        None => {
            let mut stmt = db.prepare_cached(
                "SELECT c.id FROM channels c
                 LEFT JOIN channel_sections cs ON cs.channel_id = c.id
                 WHERE cs.section_id IS NULL AND c.id NOT IN (SELECT channel_id FROM dm_channels)
                 ORDER BY c.position, c.id",
            )?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        }
    }
}

pub(super) fn next_channel_position(db: &Connection, section_id: Option<i64>) -> Result<i64> {
    let max_pos: i64 = match section_id {
        Some(sid) => db.query_row(
            "SELECT COALESCE(MAX(c.position), -1) FROM channels c
             JOIN channel_sections cs ON cs.channel_id = c.id
             WHERE cs.section_id = ?1 AND c.id NOT IN (SELECT channel_id FROM dm_channels)",
            [sid],
            |r| r.get(0),
        )?,
        None => db.query_row(
            "SELECT COALESCE(MAX(c.position), -1) FROM channels c
             LEFT JOIN channel_sections cs ON cs.channel_id = c.id
             WHERE cs.section_id IS NULL AND c.id NOT IN (SELECT channel_id FROM dm_channels)",
            [],
            |r| r.get(0),
        )?,
    };
    Ok(max_pos + 1)
}

pub(super) fn compact_section_channel_positions(tx: &Transaction<'_>, section_id: Option<i64>) -> Result<()> {
    let chs = section_channel_ids(tx, section_id)?;
    for (i, cid) in chs.iter().enumerate() {
        tx.execute(
            "UPDATE channels SET position = ?1 WHERE id = ?2",
            params![i as i64, cid],
        )?;
    }
    Ok(())
}

pub(super) fn set_channel_section(tx: &Transaction, channel: i64, section: Option<i64>) -> Result<()> {
    let old_section: Option<i64> = tx
        .query_row(
            "SELECT section_id FROM channel_sections WHERE channel_id = ?1",
            [channel],
            |r| r.get(0),
        )
        .optional()?;
    if old_section == section {
        return Ok(());
    }
    // Any change of section, including an unsectioned channel entering one,
    // must not widen access: the destination's allows are never applied
    // without a check of what the mover holds.
    let before = channel_access_snapshot(tx, &[channel])?;
    if let Some(old_sec) = old_section {
        materialize_section_overrides(tx, channel, old_sec)?;
    }
    if let Some(section) = section {
        require_row(tx, "sections", section)?;
        insert_channel_section(tx, channel, section)?;
    } else {
        exec_cached(
            tx,
            "DELETE FROM channel_sections WHERE channel_id=?1",
            [channel],
        )?;
    }
    deny_access_gains(tx, &before)
}

pub(super) fn insert_channel_section(tx: &Transaction, channel: i64, section: i64) -> Result<()> {
    exec_cached(
        tx,
        "INSERT INTO channel_sections(channel_id, section_id) VALUES (?1, ?2)
         ON CONFLICT(channel_id) DO UPDATE SET section_id=excluded.section_id",
        params![channel, section],
    )?;
    Ok(())
}

/// A server channel the owner manages (call after the owner check): like
/// sections and icons, private channels are managed without a granted role.
/// DMs and missing channels are not found.
pub(super) fn require_managed_channel(db: &Connection, channel: i64) -> Result<()> {
    let is_dm: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dm_channels WHERE channel_id = ?1)",
        [channel],
        |r| r.get(0),
    )?;
    if is_dm {
        return deny(Denied::NotFound);
    }
    require_row(db, "channels", channel)
}

/// Trimmed single-line text; blank clears it.
pub(super) fn clean_topic(topic: &str) -> Result<Option<String>> {
    let trimmed = topic.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > CHANNEL_TOPIC_MAX_CHARS || trimmed.chars().any(char::is_control) {
        return deny(Denied::InvalidInput("topic"));
    }
    Ok(Some(trimmed.to_owned()))
}
