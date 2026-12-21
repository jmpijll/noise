use super::*;

/// `Command` arms of the `moderation` group, dispatched from [`member_command`].
pub(super) fn moderation_command(
    tx: &Transaction,
    actor: i64,
    _session: &str,
    ctx: &MemberCtx,
    command: Command,
    cleared_dm_routes: &mut Vec<i64>,
) -> Result<Value> {
    Ok(match command {
        Command::KickMember { member_id, reason } => {
            require_mod_target(tx, actor, ctx.actor_perms, PERM_KICK_MEMBERS, member_id)?;
            let reason = reason.as_deref().map(clean_reason).transpose()?.flatten();
            cleared_dm_routes.extend(remove_member_record(
                tx,
                member_id,
                "kicked",
                reason.as_deref(),
                actor,
            )?);
            json!({
                "member_id": member_id,
                "kicked": true,
                "reason": reason,
                "actor_id": actor,
            })
        }
        Command::BanMember { member_id, reason } => {
            require_mod_target(tx, actor, ctx.actor_perms, PERM_BAN_MEMBERS, member_id)?;
            let reason = reason.as_deref().map(clean_reason).transpose()?.flatten();
            let (display_name, username, password_hash, recovery_hash): (
                String,
                Option<String>,
                Option<String>,
                Option<Vec<u8>>,
            ) = tx.query_row(
                "SELECT m.display_name, a.username, a.password_hash, a.recovery_hash
                 FROM members m LEFT JOIN accounts a ON a.member_id = m.id
                 WHERE m.id = ?1",
                [member_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let banned_at = now();
            tx.execute(
                "INSERT INTO bans(member_id, display_name, username, password_hash, recovery_hash, banned_by, reason, banned_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    member_id,
                    display_name,
                    username,
                    password_hash,
                    recovery_hash,
                    actor,
                    reason,
                    banned_at,
                ],
            )?;
            let ban_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT OR IGNORE INTO ban_devices(member_id, device_hash)
                 SELECT member_id, device_hash FROM member_devices WHERE member_id = ?1",
                [member_id],
            )?;
            cleared_dm_routes.extend(remove_member_record(
                tx,
                member_id,
                "banned",
                reason.as_deref(),
                actor,
            )?);
            json!({
                "ban_id": ban_id,
                "member_id": member_id,
                "display_name": display_name,
                "username": username,
                "reason": reason,
                "banned_by": actor,
                "banned_at": banned_at,
                "banned": true,
            })
        }
        Command::UnbanMember { member_id } => {
            ctx.require(PERM_BAN_MEMBERS)?;
            let banned_by: Option<Option<i64>> = tx
                .query_row(
                    "SELECT banned_by FROM bans WHERE member_id = ?1",
                    [member_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(banned_by) = banned_by else {
                return deny(Denied::NotFound);
            };
            if !ctx.is_owner {
                let Some(maker) = banned_by else {
                    return deny(Denied::Forbidden);
                };
                if maker != actor {
                    let maker_is_owner: bool = tx
                        .query_row(
                            "SELECT rank = 'owner' FROM members WHERE id = ?1",
                            [maker],
                            |r| r.get(0),
                        )
                        .optional()?
                        .unwrap_or(false);
                    if maker_is_owner {
                        return deny(Denied::Forbidden);
                    }
                    let actor_pos = permissions::highest_assigned_role_position(tx, actor)?;
                    let maker_pos = permissions::highest_assigned_role_position(tx, maker)?;
                    if actor_pos <= maker_pos {
                        return deny(Denied::Forbidden);
                    }
                }
            }
            tx.execute("DELETE FROM bans WHERE member_id = ?1", [member_id])?;
            // Release old join secrets / removed-session records for this
            // member so their device can redeem a fresh invite cleanly.
            tx.execute("DELETE FROM joins WHERE member_id = ?1", [member_id])?;
            json!({"member_id": member_id, "unbanned": true})
        }
        Command::ListBans => {
            ctx.require(PERM_BAN_MEMBERS)?;
            let mut stmt = tx.prepare(
                "SELECT b.id, b.member_id, b.display_name, b.username, b.reason, b.banned_by,
                        actor.display_name, b.banned_at
                 FROM bans b
                 LEFT JOIN members actor ON actor.id = b.banned_by
                 ORDER BY b.banned_at DESC, b.id DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "ban_id": r.get::<_, i64>(0)?,
                        "member_id": r.get::<_, i64>(1)?,
                        "display_name": r.get::<_, String>(2)?,
                        "username": r.get::<_, Option<String>>(3)?,
                        "reason": r.get::<_, Option<String>>(4)?,
                        "banned_by": r.get::<_, Option<i64>>(5)?,
                        "banned_by_name": r.get::<_, Option<String>>(6)?,
                        "banned_at": r.get::<_, i64>(7)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            json!({"bans": rows})
        }
        Command::DisconnectVoice { member_id } => {
            disconnect_voice_in_tx(tx, actor, ctx.actor_perms, member_id)?
        }
        Command::MoveVoiceMember {
            member_id,
            channel_id,
        } => move_voice_member_in_tx(
            tx,
            actor,
            ctx.actor_perms,
            member_id,
            channel_id,
            workspace_presence::clock_ms(),
            workspace_presence::join_clock(),
        )?,
        Command::SetServerMute { member_id, muted } => {
            set_server_mute_in_tx(tx, actor, ctx.actor_perms, member_id, muted)?
        }
        Command::IssueReset { member_id } => {
            if !ctx.is_owner || member_id == actor {
                return deny(Denied::Forbidden);
            }
            if !active(tx, member_id)? {
                return deny(Denied::NotFound);
            }
            if !permissions::can_act_on(tx, actor, member_id)? {
                return deny(Denied::Forbidden);
            }
            let has_account = account(tx, member_id)?.is_some();
            let code = random_token()?;
            let expires_at = now() + RESET_TTL;
            tx.execute(
                "INSERT OR REPLACE INTO resets(member_id, code_hash, expires_at) VALUES (?1, ?2, ?3)",
                params![member_id, hash(RESET, &code), expires_at],
            )?;
            json!({
                "member_id": member_id,
                "reset_code": code,
                "expires_at": expires_at,
                "has_account": has_account,
            })
        }
        Command::InviteToVoice { .. }
        | Command::DeclineVoiceInvite { .. }
        | Command::ListVoiceInvites
        | Command::ListVoiceInviteCandidates { .. } => {
            return deny(Denied::InvalidInput("op"));
        }
        _ => unreachable!("dispatched by member_command"),
    })
}

pub(super) fn remove_member_record(
    tx: &Transaction<'_>,
    member_id: i64,
    action: &str,
    reason: Option<&str>,
    actor_id: i64,
) -> Result<Vec<i64>> {
    let ts = now();
    tx.execute(
        "UPDATE members SET removed_at = ?1, rank = 'member', server_muted = 0 WHERE id = ?2",
        params![ts, member_id],
    )?;
    tx.execute(
        "INSERT INTO removed_sessions(token_hash, member_id, action, reason, actor_id)
         SELECT s.token_hash, ?1, ?2, ?3, ?4
         FROM sessions s
         LEFT JOIN session_expiries se ON se.token_hash = s.token_hash
         WHERE s.member_id = ?1
           AND (se.expires_at IS NULL OR se.expires_at > ?5)
         ON CONFLICT(token_hash) DO UPDATE SET
           member_id = excluded.member_id,
           action = excluded.action,
           reason = excluded.reason,
           actor_id = excluded.actor_id",
        params![member_id, action, reason, actor_id, ts],
    )?;
    for table in [
        "sessions",
        "accounts",
        "resets",
        "member_roles",
        "member_avatars",
        "member_profiles",
        "member_devices",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE member_id = ?1"),
            [member_id],
        )?;
    }
    exec_cached(
        tx,
        "DELETE FROM channel_overrides WHERE target_type = 'member' AND target_id = ?1",
        [member_id],
    )?;
    exec_cached(
        tx,
        "DELETE FROM section_overrides WHERE target_type = 'member' AND target_id = ?1",
        [member_id],
    )?;
    tx.execute(
        "DELETE FROM channel_delete_tokens WHERE actor_id = ?1",
        [member_id],
    )?;
    tx.execute(
        "DELETE FROM voice_invites WHERE inviter_id = ?1 OR target_id = ?1",
        [member_id],
    )?;
    tx.execute(
        "UPDATE invites SET revoked_at = ?1 WHERE creator_id = ?2 AND revoked_at IS NULL",
        params![ts, member_id],
    )?;
    let cleared_dm_routes = crate::cross_dm::revoke_member_identity_in_tx(tx, member_id, ts)?;
    Ok(cleared_dm_routes)
}

fn require_mod_target(
    tx: &Transaction<'_>,
    actor: i64,
    actor_perms: u64,
    perm: u64,
    member_id: i64,
) -> Result<()> {
    if (actor_perms & perm) != perm {
        return deny(Denied::Forbidden);
    }
    if !active(tx, member_id)? {
        return deny(Denied::NotFound);
    }
    if !permissions::can_act_on(tx, actor, member_id)? {
        return deny(Denied::Forbidden);
    }
    Ok(())
}

pub(super) fn disconnect_voice_in_tx(
    tx: &Transaction<'_>,
    actor: i64,
    actor_perms: u64,
    member_id: i64,
) -> Result<Value> {
    require_mod_target(tx, actor, actor_perms, PERM_MOVE_MEMBERS, member_id)?;
    let prev: Option<i64> = tx
        .query_row(
            "SELECT p.voice_channel FROM workspace_presence p
             JOIN sessions s USING(token_hash)
             WHERE s.member_id = ?1 AND p.voice_channel IS NOT NULL
             LIMIT 1",
            [member_id],
            |r| r.get(0),
        )
        .optional()?;
    tx.execute(
        "UPDATE workspace_presence SET voice_channel = NULL, voice_join_seq = NULL
         WHERE token_hash IN (SELECT token_hash FROM sessions WHERE member_id = ?1)",
        [member_id],
    )?;
    Ok(json!({
        "member_id": member_id,
        "disconnected": true,
        "previous_channel_id": prev,
        "actor_id": actor,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn move_voice_member_in_tx(
    tx: &Transaction<'_>,
    actor: i64,
    actor_perms: u64,
    member_id: i64,
    channel_id: i64,
    now_ms: i64,
    join_us: i64,
) -> Result<Value> {
    require_mod_target(tx, actor, actor_perms, PERM_MOVE_MEMBERS, member_id)?;
    // Destination must exist, be a non-DM voice channel, be viewable by actor,
    // AND be viewable + connectable by target.
    let kind: Option<String> = tx
        .query_row(
            "SELECT kind FROM channels
             WHERE id = ?1 AND id NOT IN (SELECT channel_id FROM dm_channels)",
            [channel_id],
            |r| r.get(0),
        )
        .optional()?;
    if kind.as_deref() != Some("voice") {
        return deny(Denied::NotFound);
    }
    if !permissions::can_view_channel(tx, actor, channel_id)? {
        return deny(Denied::NotFound);
    }
    if !permissions::can_connect_voice(tx, member_id, channel_id)? {
        return deny(Denied::Forbidden);
    }
    let cutoff = workspace_presence::cutoff_at(now_ms);
    let db_channel: Option<i64> = tx
        .query_row(
            "SELECT p.voice_channel FROM workspace_presence p
             JOIN sessions s USING(token_hash)
             WHERE s.member_id = ?1 AND p.voice_channel IS NOT NULL AND p.seen_at > ?2
             LIMIT 1",
            params![member_id, cutoff],
            |r| r.get(0),
        )
        .optional()?;
    // Moving requires an unlapsed voice presence lease: never resurrect a
    // lapsed row and never report success after a 0-row update when only a
    // live microphone outlived its lease.
    let Some(prev_channel) = db_channel else {
        return deny(Denied::Conflict("not_in_voice"));
    };
    if prev_channel == channel_id {
        return Ok(json!({
            "member_id": member_id,
            "previous_channel_id": prev_channel,
            "channel_id": channel_id,
            "moved": false,
            "actor_id": actor,
        }));
    }
    let ticket: i64 = tx.query_row(
        "SELECT max(coalesce((
            SELECT max(voice_join_seq) FROM workspace_presence
            WHERE voice_join_seq IS NOT NULL
        ), 0) + 1, ?1)",
        [join_us],
        |r| r.get(0),
    )?;
    let updated = tx.execute(
        "UPDATE workspace_presence
         SET voice_channel = ?1, voice_join_seq = ?2
         WHERE voice_channel IS NOT NULL AND seen_at > ?3
           AND token_hash IN (SELECT token_hash FROM sessions WHERE member_id = ?4)",
        params![channel_id, ticket, cutoff, member_id],
    )?;
    // Defensive guard: db_channel matched under the same transaction & cutoff.
    if updated == 0 {
        return deny(Denied::Conflict("not_in_voice"));
    }
    Ok(json!({
        "member_id": member_id,
        "previous_channel_id": prev_channel,
        "channel_id": channel_id,
        "moved": true,
        "actor_id": actor,
    }))
}

pub(super) fn set_server_mute_in_tx(
    tx: &Transaction<'_>,
    actor: i64,
    actor_perms: u64,
    member_id: i64,
    muted: bool,
) -> Result<Value> {
    require_mod_target(tx, actor, actor_perms, PERM_MUTE_MEMBERS, member_id)?;
    tx.execute(
        "UPDATE members SET server_muted = ?1 WHERE id = ?2",
        params![muted, member_id],
    )?;
    let voice_channel: Option<i64> = tx
        .query_row(
            "SELECT p.voice_channel FROM workspace_presence p
             JOIN sessions s USING(token_hash)
             WHERE s.member_id = ?1 AND p.voice_channel IS NOT NULL
             LIMIT 1",
            [member_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(json!({
        "member_id": member_id,
        "server_muted": muted,
        "channel_id": voice_channel,
        "actor_id": actor,
    }))
}

fn in_actor_tx<T>(
    db: &mut Connection,
    session: Option<&str>,
    f: impl FnOnce(&Transaction<'_>, i64, u64) -> Result<T>,
) -> Result<(i64, T)> {
    let token = session.ok_or(Denied::Unauthenticated)?;
    let tx = begin(db)?;
    let actor = authenticate(&tx, token)?;
    let actor_perms = permissions::resolve_server_permissions(&tx, actor)?;
    let result = f(&tx, actor, actor_perms)?;
    tx.commit()?;
    Ok((actor, result))
}

/// Acquire the host's presence gate after BEGIN IMMEDIATE and return it
/// through commit. A media registration cannot slip between a voice move
/// and the closing of the old room's publishers.
pub(crate) fn execute_disconnect_voice<G>(
    db: &mut Connection,
    session: Option<&str>,
    member_id: i64,
    on_locked: impl FnOnce() -> G,
) -> Result<(i64, (Value, G))> {
    in_actor_tx(db, session, |tx, actor, perms| {
        let gate = on_locked();
        Ok((disconnect_voice_in_tx(tx, actor, perms, member_id)?, gate))
    })
}

pub(crate) fn execute_move_voice_member<G>(
    db: &mut Connection,
    session: Option<&str>,
    member_id: i64,
    channel_id: i64,
    on_locked: impl FnOnce() -> (G, i64, i64),
) -> Result<(i64, (Value, G))> {
    in_actor_tx(db, session, |tx, actor, perms| {
        let (gate, now_ms, join_us) = on_locked();
        let reply = move_voice_member_in_tx(
            tx, actor, perms, member_id, channel_id, now_ms, join_us,
        )?;
        Ok((reply, gate))
    })
}

/// Host helper for `SetServerMute` (returns `(actor_id, result)`).
pub(crate) fn execute_set_server_mute(
    db: &mut Connection,
    session: Option<&str>,
    member_id: i64,
    muted: bool,
) -> Result<(i64, Value)> {
    in_actor_tx(db, session, |tx, actor, perms| {
        set_server_mute_in_tx(tx, actor, perms, member_id, muted)
    })
}

/// Voice invite TTL when target is currently online (60 s live card).
pub(crate) const VOICE_INVITE_ONLINE_TTL_MS: i64 = 60_000;
/// Voice invite TTL when target is offline (12 hours, or until the inviter leaves the room).
pub(crate) const VOICE_INVITE_OFFLINE_TTL_MS: i64 = 12 * 3600 * 1000;

/// Validated metadata for a voice invite call (returned by `validate_voice_invite`).
pub(crate) struct ValidatedVoiceInvite {
    pub actor_id: i64,
    pub actor_name: String,
    pub channel_name: String,
    pub inviter_in_channel: bool,
    /// `(target_id, is_currently_online)` pairs.
    pub targets: Vec<(i64, bool)>,
}

/// Validates a voice invite request against DB permissions and voice occupancy.
/// `live_by_member` maps member IDs with live media to their voice channel ID.
pub(crate) fn validate_voice_invite(
    db: &Connection,
    session: Option<&str>,
    channel_id: i64,
    member_ids: &[i64],
    now_ms: i64,
    live_by_member: &std::collections::HashMap<i64, i64>,
) -> Result<ValidatedVoiceInvite> {
    let token = session.ok_or(Denied::Unauthenticated)?;
    let actor = authenticate(db, token)?;
    if member_ids.is_empty() || member_ids.len() > 20 {
        return deny(Denied::InvalidInput("member_ids"));
    }
    let ch_row: Option<(String, String)> = db
        .query_row(
            "SELECT name, kind FROM channels
             WHERE id = ?1 AND id NOT IN (SELECT channel_id FROM dm_channels)",
            [channel_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((channel_name, kind)) = ch_row else {
        return deny(Denied::NotFound);
    };
    if kind != "voice" {
        return deny(Denied::NotFound);
    }
    if !permissions::can_view_channel(db, actor, channel_id)? {
        return deny(Denied::NotFound);
    }
    let cutoff = workspace_presence::cutoff_at(now_ms);
    let mut online_members: BTreeSet<i64> = live_by_member.keys().copied().collect();
    let mut in_channel: BTreeSet<i64> = live_by_member
        .iter()
        .filter_map(|(&m, &ch)| (ch == channel_id).then_some(m))
        .collect();
    {
        let mut stmt = db.prepare_cached(
            "SELECT DISTINCT s.member_id, p.voice_channel FROM workspace_presence p
             JOIN sessions s USING(token_hash)
             WHERE p.seen_at > ?1",
        )?;
        let mut rows = stmt.query([cutoff])?;
        while let Some(r) = rows.next()? {
            let mid: i64 = r.get(0)?;
            let vc: Option<i64> = r.get(1)?;
            online_members.insert(mid);
            if vc == Some(channel_id) {
                in_channel.insert(mid);
            }
        }
    }
    let inviter_in_channel = in_channel.contains(&actor);
    let has_move = permissions::has_server_permission(db, actor, PERM_MOVE_MEMBERS)?;
    if !inviter_in_channel && !has_move {
        return deny(Denied::Forbidden);
    }
    let mut deduped = Vec::with_capacity(member_ids.len());
    let mut seen = BTreeSet::new();
    for &target in member_ids {
        if !seen.insert(target) {
            continue;
        }
        if target == actor {
            return deny(Denied::InvalidInput("member_ids"));
        }
        if !active(db, target)? {
            return deny(Denied::NotFound);
        }
        if !permissions::can_connect_voice(db, target, channel_id)? {
            return deny(Denied::Forbidden);
        }
        if in_channel.contains(&target) {
            return deny(Denied::Conflict("already_in_channel"));
        }
        deduped.push((target, online_members.contains(&target)));
    }
    let actor_name: String = db.query_row(
        "SELECT display_name FROM members WHERE id = ?1",
        [actor],
        |r| r.get(0),
    )?;
    Ok(ValidatedVoiceInvite {
        actor_id: actor,
        actor_name,
        channel_name,
        inviter_in_channel,
        targets: deduped,
    })
}

pub(crate) struct IssuedVoiceInvite {
    pub invite_id: u64,
    pub target_id: i64,
    pub expires_at_ms: i64,
    pub offline: bool,
    pub dm_channel_id: i64,
    pub change_seq: i64,
}

/// Persist each pending invitation and its DM together. Replacing, declining
/// or consuming the short-lived invitation leaves the conversation intact.
pub(crate) fn store_voice_invites(
    tx: &Transaction<'_>,
    validated: &ValidatedVoiceInvite,
    channel_id: i64,
    now_utc_ms: i64,
) -> Result<Vec<IssuedVoiceInvite>> {
    let inviter_id = validated.actor_id;
    tx.execute(
        "DELETE FROM voice_invites WHERE expires_at_ms <= ?1",
        [now_utc_ms],
    )?;
    let mut out = Vec::with_capacity(validated.targets.len());
    for &(target_id, is_online) in &validated.targets {
        let offline = !is_online;
        let ttl = if offline {
            VOICE_INVITE_OFFLINE_TTL_MS
        } else {
            VOICE_INVITE_ONLINE_TTL_MS
        };
        let expires_at_ms = now_utc_ms.saturating_add(ttl);
        tx.execute(
            "DELETE FROM voice_invites WHERE inviter_id = ?1 AND channel_id = ?2 AND target_id = ?3",
            params![inviter_id, channel_id, target_id],
        )?;
        // SQLite reuses ordinary rowids after deletion. Use a fresh JS-safe
        // identifier so a stale DM or Dismiss cannot act on a later invite.
        tx.execute(
            "INSERT INTO voice_invites(id, channel_id, inviter_id, target_id, created_at_ms, expires_at_ms, require_inviter_in_channel, offline)
             VALUES (1 + (random() & 0xFFFFFFFFFFFFF), ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                channel_id,
                inviter_id,
                target_id,
                now_utc_ms,
                expires_at_ms,
                validated.inviter_in_channel,
                offline,
            ],
        )?;
        let invite_id = tx.last_insert_rowid() as u64;
        let dm_channel_id = members::open_dm_channel(tx, inviter_id, target_id)?;
        let change_seq = crate::history::announce_voice_invite_in_tx(
            tx, dm_channel_id, inviter_id, channel_id, invite_id, now_utc_ms, expires_at_ms,
        )?;
        out.push(IssuedVoiceInvite {
            invite_id,
            target_id,
            expires_at_ms,
            offline,
            dm_channel_id,
            change_seq,
        });
    }
    Ok(out)
}

/// Declines and removes a pending voice invite for `target_id`.
/// Returns `Some((channel_id, inviter_id))` if an unexpired matching invite was removed.
pub(crate) fn decline_voice_invite_in_db(
    db: &mut Connection,
    invite_id: u64,
    target_id: i64,
    now_utc_ms: i64,
) -> Result<Option<(i64, i64)>> {
    let tx = begin(db)?;
    tx.execute(
        "DELETE FROM voice_invites WHERE expires_at_ms <= ?1",
        [now_utc_ms],
    )?;
    let row: Option<(i64, i64)> = tx
        .query_row(
            "SELECT channel_id, inviter_id FROM voice_invites
             WHERE id = ?1 AND target_id = ?2 AND expires_at_ms > ?3",
            params![invite_id as i64, target_id, now_utc_ms],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if row.is_some() {
        tx.execute(
            "DELETE FROM voice_invites WHERE id = ?1 AND target_id = ?2",
            params![invite_id as i64, target_id],
        )?;
    }
    tx.commit()?;
    Ok(row)
}

/// Lists pending unexpired voice invites for the authenticated member.
/// Invites created while the inviter was in the voice channel expire as soon
/// as the inviter leaves that channel.
pub(crate) fn list_voice_invites(
    db: &Connection,
    session: Option<&str>,
    now_ms: i64,
    now_utc_ms: i64,
    live_by_member: &std::collections::HashMap<i64, i64>,
) -> Result<Value> {
    let token = session.ok_or(Denied::Unauthenticated)?;
    let actor = authenticate(db, token)?;
    let cutoff = workspace_presence::cutoff_at(now_ms);
    let mut voice_by_member: std::collections::HashMap<i64, BTreeSet<i64>> =
        std::collections::HashMap::new();
    for (&mid, &ch) in live_by_member {
        voice_by_member.entry(mid).or_default().insert(ch);
    }
    {
        let mut stmt = db.prepare_cached(
            "SELECT s.member_id, p.voice_channel FROM workspace_presence p
             JOIN sessions s USING(token_hash)
             WHERE p.voice_channel IS NOT NULL AND p.seen_at > ?1",
        )?;
        let mut rows = stmt.query([cutoff])?;
        while let Some(r) = rows.next()? {
            let mid: i64 = r.get(0)?;
            let ch: i64 = r.get(1)?;
            voice_by_member.entry(mid).or_default().insert(ch);
        }
    }
    let actor_rooms = voice_by_member.get(&actor);
    let mut stmt = db.prepare_cached(
        "SELECT vi.id, vi.channel_id, c.name, vi.inviter_id, m.display_name,
                vi.created_at_ms, vi.expires_at_ms, vi.require_inviter_in_channel, vi.offline
         FROM voice_invites vi
         JOIN channels c ON c.id = vi.channel_id
         JOIN members m ON m.id = vi.inviter_id
         WHERE vi.target_id = ?1 AND vi.expires_at_ms > ?2 AND m.removed_at IS NULL
         ORDER BY vi.created_at_ms DESC, vi.id DESC",
    )?;
    let mut invites = Vec::new();
    let mut rows = stmt.query(params![actor, now_utc_ms])?;
    while let Some(r) = rows.next()? {
        let invite_id: i64 = r.get(0)?;
        let channel_id: i64 = r.get(1)?;
        let channel_name: String = r.get(2)?;
        let inviter_id: i64 = r.get(3)?;
        let inviter_name: String = r.get(4)?;
        let created_at_ms: i64 = r.get(5)?;
        let expires_at_ms: i64 = r.get(6)?;
        let require_inviter_in_channel: bool = r.get(7)?;
        let offline: bool = r.get(8)?;
        // Already in the target channel -> ignore.
        if actor_rooms.is_some_and(|rooms| rooms.contains(&channel_id)) {
            continue;
        }
        // If the inviter was in the channel when inviting, expire once they leave.
        if require_inviter_in_channel
            && !voice_by_member
                .get(&inviter_id)
                .is_some_and(|rooms| rooms.contains(&channel_id))
        {
            continue;
        }
        if !permissions::can_connect_voice(db, actor, channel_id)? {
            continue;
        }
        invites.push(json!({
            "invite_id": invite_id as u64,
            "channel_id": channel_id,
            "channel_name": channel_name,
            "inviter_id": inviter_id,
            "inviter_name": inviter_name,
            "created_at_ms": created_at_ms,
            "expires_at_ms": expires_at_ms,
            "offline": offline,
        }));
    }
    Ok(json!({ "invites": invites }))
}

/// Lists active members eligible to be invited to `channel_id`:
/// has `view_channels` + `connect_voice`, not currently in `channel_id`,
/// online first then display_name ascending.
pub(crate) fn list_voice_invite_candidates(
    db: &Connection,
    session: Option<&str>,
    channel_id: i64,
    now_ms: i64,
    live_by_member: &std::collections::HashMap<i64, i64>,
) -> Result<Value> {
    let token = session.ok_or(Denied::Unauthenticated)?;
    let actor = authenticate(db, token)?;
    let kind: Option<String> = db
        .query_row(
            "SELECT kind FROM channels
             WHERE id = ?1 AND id NOT IN (SELECT channel_id FROM dm_channels)",
            [channel_id],
            |r| r.get(0),
        )
        .optional()?;
    if kind.as_deref() != Some("voice") {
        return deny(Denied::NotFound);
    }
    if !permissions::can_view_channel(db, actor, channel_id)? {
        return deny(Denied::NotFound);
    }
    let actor_viewable = permissions::resolve_all_for_member(db, actor)?.channels;
    let cutoff = workspace_presence::cutoff_at(now_ms);

    // Online status and current voice channel per member from workspace_presence.
    let mut online_voice: std::collections::HashMap<i64, Option<i64>> =
        std::collections::HashMap::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT s.member_id, p.voice_channel FROM workspace_presence p
             JOIN sessions s USING(token_hash)
             WHERE p.seen_at > ?1",
        )?;
        let mut rows = stmt.query([cutoff])?;
        while let Some(r) = rows.next()? {
            let mid: i64 = r.get(0)?;
            let vc: Option<i64> = r.get(1)?;
            online_voice
                .entry(mid)
                .and_modify(|cur| {
                    if cur.is_none() {
                        *cur = vc;
                    }
                })
                .or_insert(vc);
        }
    }
    for (&mid, &vc) in live_by_member {
        online_voice.insert(mid, Some(vc));
    }

    let mut stmt = db.prepare_cached(
        "SELECT m.id, m.display_name, v.digest, v.image_data IS NOT NULL
         FROM members m
         LEFT JOIN member_avatars v ON v.member_id = m.id
         WHERE m.removed_at IS NULL AND m.id != ?1",
    )?;
    struct Candidate {
        online: bool,
        display_name: String,
        member_id: i64,
        in_voice_channel_id: Option<i64>,
        avatar_hash: Option<String>,
        avatar_image: bool,
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut rows = stmt.query([actor])?;
    while let Some(r) = rows.next()? {
        let mid: i64 = r.get(0)?;
        let cur_vc = online_voice.get(&mid).copied().flatten();
        if cur_vc == Some(channel_id) {
            continue;
        }
        if !permissions::can_connect_voice(db, mid, channel_id)? {
            continue;
        }
        let online = online_voice.contains_key(&mid);
        let visible_vc = cur_vc.filter(|vc| actor_viewable.contains_key(vc));
        candidates.push(Candidate {
            online,
            display_name: r.get(1)?,
            member_id: mid,
            in_voice_channel_id: visible_vc,
            avatar_hash: r.get(2)?,
            avatar_image: r.get(3)?,
        });
    }
    candidates.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| {
                a.display_name
                    .to_lowercase()
                    .cmp(&b.display_name.to_lowercase())
            })
            .then_with(|| a.member_id.cmp(&b.member_id))
    });
    let list: Vec<Value> = candidates
        .into_iter()
        .map(|c| {
            json!({
                "member_id": c.member_id,
                "display_name": c.display_name,
                "online": c.online,
                "in_voice_channel_id": c.in_voice_channel_id,
                "avatar_hash": c.avatar_hash,
                "avatar_image": c.avatar_image,
            })
        })
        .collect();
    Ok(json!({
        "channel_id": channel_id,
        "candidates": list,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_move_db() -> Result<(Connection, String, String, i64, i64)> {
        let db = Connection::open_in_memory()?;
        schema(&db)?;
        db.execute_batch(
            "INSERT INTO members(id,display_name,rank,joined_at) VALUES (10,'Owner','owner',0),(11,'Viewer','member',0);
             INSERT INTO channels(id,name,kind,private) VALUES (20,'Studio','voice',0);",
        )?;
        let owner = "o".repeat(48);
        let viewer = "v".repeat(48);
        db.execute(
            "INSERT INTO sessions VALUES (?1,10,0)",
            [hash(SESSION, &owner)],
        )?;
        db.execute(
            "INSERT INTO sessions VALUES (?1,11,0)",
            [hash(SESSION, &viewer)],
        )?;
        Ok((db, owner, viewer, GENERAL_VOICE, 20))
    }

    #[test]
    fn move_rejects_lapsed_presence_even_with_live_mic_and_never_resurrects_stale_rows() -> Result<()> {
        let (mut db, owner, viewer, voice1, voice2) = setup_move_db()?;
        let now_ms = workspace_presence::clock_ms();
        let lapsed_seen = workspace_presence::cutoff_at(now_ms);
        let viewer_hash = hash(SESSION, &viewer);
        db.execute(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
             VALUES (?1, 'stale-tab', ?2, ?3, 1)",
            params![viewer_hash, lapsed_seen, voice1],
        )?;

        // Cross-room move with lapsed presence must fail instead of succeeding
        // with a 0-row update or resurrecting the stale presence row.
        let err = execute_move_voice_member(&mut db, Some(&owner), 11, voice2, || {
            ((), now_ms, workspace_presence::join_clock())
        })
        .unwrap_err();
        assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::Conflict("not_in_voice")));

        // Same-room move with lapsed presence must also reject.
        let err_same = execute_move_voice_member(&mut db, Some(&owner), 11, voice1, || {
            ((), now_ms, workspace_presence::join_clock())
        })
        .unwrap_err();
        assert_eq!(
            err_same.downcast_ref::<Denied>(),
            Some(&Denied::Conflict("not_in_voice"))
        );

        // Stale row remains untouched (neither moved nor refreshed).
        let (seen_at, ch): (i64, Option<i64>) = db.query_row(
            "SELECT seen_at, voice_channel FROM workspace_presence WHERE client_id = 'stale-tab'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(seen_at, lapsed_seen);
        assert_eq!(ch, Some(voice1));

        // Swept/absent presence row also returns Conflict("not_in_voice").
        db.execute("DELETE FROM workspace_presence", [])?;
        let err_absent = execute_move_voice_member(&mut db, Some(&owner), 11, voice2, || {
            ((), now_ms, workspace_presence::join_clock())
        })
        .unwrap_err();
        assert_eq!(
            err_absent.downcast_ref::<Denied>(),
            Some(&Denied::Conflict("not_in_voice"))
        );
        Ok(())
    }

    #[test]
    fn move_updates_only_unlapsed_presence_rows_and_leaves_stale_rows_untouched() -> Result<()> {
        let (mut db, owner, viewer, voice1, voice2) = setup_move_db()?;
        let now_ms = workspace_presence::clock_ms();
        let lapsed_seen = workspace_presence::cutoff_at(now_ms) - 1;
        let fresh_seen = now_ms - 1_000;
        let viewer_hash = hash(SESSION, &viewer);
        db.execute(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
             VALUES (?1, 'stale-tab', ?2, ?3, 1), (?1, 'live-tab', ?4, ?3, 2)",
            params![viewer_hash, lapsed_seen, voice1, fresh_seen],
        )?;

        let (_, (reply, _)) = execute_move_voice_member(&mut db, Some(&owner), 11, voice2, || {
            ((), now_ms, workspace_presence::join_clock())
        })?;
        assert_eq!(reply["moved"], true);
        assert_eq!(reply["previous_channel_id"], voice1);
        assert_eq!(reply["channel_id"], voice2);

        let (stale_seen, stale_ch): (i64, Option<i64>) = db.query_row(
            "SELECT seen_at, voice_channel FROM workspace_presence WHERE client_id = 'stale-tab'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(stale_seen, lapsed_seen);
        assert_eq!(stale_ch, Some(voice1));

        let (live_seen, live_ch): (i64, Option<i64>) = db.query_row(
            "SELECT seen_at, voice_channel FROM workspace_presence WHERE client_id = 'live-tab'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(live_seen, fresh_seen);
        assert_eq!(live_ch, Some(voice2));
        Ok(())
    }
}
