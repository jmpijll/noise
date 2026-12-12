use super::*;

/// Soundboard storage and upload caps (consistent with custom emoji & history upload caps).
pub const SOUNDBOARD_MAX_CLIPS: i64 = 100;
pub const SOUNDBOARD_MAX_CLIP_BYTES: i64 = 4 * 1024 * 1024;
pub const SOUNDBOARD_MAX_TOTAL_BYTES: i64 = 64 * 1024 * 1024;
pub const SOUNDBOARD_MAX_CHUNKS: u32 = 96;
pub const SOUNDBOARD_MAX_PENDING_PER_MEMBER: i64 = 4;
pub const SOUNDBOARD_MAX_PENDING_TOTAL: i64 = 32;
pub const SOUNDBOARD_FRAME_MS: i64 = 20;
pub const SOUNDBOARD_MAX_DURATION_MS: i64 = 5 * 60 * 1000;

fn emoji_magic_matches(content_type: &str, raw: &[u8]) -> bool {
    match content_type {
        "image/png" => raw.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/webp" => raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP",
        "image/gif" => raw.starts_with(b"GIF87a") || raw.starts_with(b"GIF89a"),
        _ => false,
    }
}

/// Streaming validator for length-prefixed Opus frames (`[u16 LE len][len bytes]`)
/// across ordered soundboard chunks (chunk boundaries may split frames).
struct SoundboardFrameValidator {
    carry: Vec<u8>,
    frames: u32,
}

impl SoundboardFrameValidator {
    fn new() -> Self {
        Self {
            carry: Vec::new(),
            frames: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Option<()> {
        let mut buf: &[u8] = chunk;
        let combined;
        if !self.carry.is_empty() {
            let mut merged = std::mem::take(&mut self.carry);
            merged.extend_from_slice(chunk);
            combined = merged;
            buf = &combined;
        }
        let mut pos = 0usize;
        while pos + 2 <= buf.len() {
            let len = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
            if len == 0 || len > crate::rtc::media::MAX_AUDIO_PAYLOAD {
                return None;
            }
            if pos + 2 + len > buf.len() {
                break;
            }
            pos += 2 + len;
            self.frames = self.frames.checked_add(1)?;
        }
        if pos < buf.len() {
            self.carry.extend_from_slice(&buf[pos..]);
        }
        Some(())
    }

    fn finish(self) -> Option<u32> {
        (self.carry.is_empty() && self.frames > 0).then_some(self.frames)
    }
}

/// `Command` arms of the `media_assets` group, dispatched from [`member_command`].
pub(super) fn media_assets_command(
    tx: &Transaction,
    actor: i64,
    _session: &str,
    ctx: &MemberCtx,
    command: Command,
) -> Result<Value> {
    Ok(match command {
        Command::ListEmojis => {
            let mut stmt = tx.prepare(
                "SELECT id, name, content_type, digest FROM server_emojis ORDER BY name COLLATE NOCASE, id",
            )?;
            let emojis: Vec<Value> = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "emoji_id": r.get::<_, i64>(0)?,
                        "name": r.get::<_, String>(1)?,
                        "content_type": r.get::<_, String>(2)?,
                        "hash": r.get::<_, String>(3)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            json!({"emojis": emojis})
        }
        Command::CreateEmoji {
            name,
            content_type,
            data_b64,
        } => {
            ctx.require(PERM_CREATE_EXPRESSIONS)?;
            let clean = name.trim();
            if !(2..=32).contains(&clean.len())
                || !clean.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return deny(Denied::InvalidInput("name"));
            }
            if !matches!(content_type.as_str(), "image/png" | "image/webp" | "image/gif") {
                return deny(Denied::InvalidInput("content_type"));
            }
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM server_emojis", [], |r| r.get(0))?;
            if count >= 100 {
                return deny(Denied::Conflict("emoji_limit"));
            }
            let raw = BASE64
                .decode(data_b64.as_bytes())
                .map_err(|_| Denied::InvalidInput("data_b64"))?;
            if raw.is_empty()
                || raw.len() > 131_072
                || !emoji_magic_matches(content_type.as_str(), &raw)
            {
                return deny(Denied::InvalidInput("data_b64"));
            }
            let digest = crate::hex_lower(digest(&SHA256, &raw).as_ref());
            if tx.execute(
                "INSERT INTO server_emojis(name, content_type, digest, data, created_by, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(name) DO NOTHING",
                params![clean, content_type, digest, raw, actor, now()],
            )? == 0
            {
                return deny(Denied::Conflict("emoji_exists"));
            }
            json!({
                "emoji_id": tx.last_insert_rowid(),
                "name": clean,
                "content_type": content_type,
                "hash": digest,
            })
        }
        Command::DeleteEmoji { emoji_id } => {
            let creator: Option<Option<i64>> = tx
                .query_row(
                    "SELECT created_by FROM server_emojis WHERE id = ?1",
                    [emoji_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(created_by) = creator else {
                return deny(Denied::NotFound);
            };
            if created_by != Some(actor) && (ctx.actor_perms & PERM_MANAGE_EXPRESSIONS) == 0 {
                return deny(Denied::Forbidden);
            }
            tx.execute("DELETE FROM server_emojis WHERE id = ?1", [emoji_id])?;
            json!({"emoji_id": emoji_id, "deleted": true})
        }
        Command::GetEmoji { emoji_id } => {
            let Some((name, content_type, digest, raw)) = tx
                .query_row(
                    "SELECT name, content_type, digest, data FROM server_emojis WHERE id = ?1",
                    [emoji_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Vec<u8>>(3)?,
                        ))
                    },
                )
                .optional()?
            else {
                return deny(Denied::NotFound);
            };
            json!({
                "emoji_id": emoji_id,
                "name": name,
                "content_type": content_type,
                "hash": digest,
                "data_b64": BASE64.encode(raw),
            })
        }
        Command::SetServerProfile { name, icon } => {
            ctx.require(PERM_MANAGE_SERVER)?;
            // Validate everything before the first write; the transaction
            // also rolls back on any later error.
            let name = name.as_deref().map(server_name).transpose()?;
            let icon = match icon {
                None => None,
                Some(None) => Some(None),
                Some(Some(ServerIcon {
                    content_type,
                    data_b64,
                })) => Some(Some(server_icon(content_type, &data_b64)?)),
            };
            if let Some(name) = name {
                write_server_name(tx, name.as_deref())?;
            }
            if let Some(icon) = icon {
                write_server_icon(tx, icon)?;
            }
            server_json(tx)?
        }
        Command::GetServerIcon => {
            let Some((content_type, digest, raw)) = tx
                .query_row(
                    "SELECT icon_content_type, icon_digest, icon_data FROM server_profile
                     WHERE id = 1 AND icon_data IS NOT NULL",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Vec<u8>>(2)?,
                        ))
                    },
                )
                .optional()?
            else {
                return deny(Denied::NotFound);
            };
            json!({"content_type": content_type, "hash": digest, "data_b64": BASE64.encode(raw)})
        }
        Command::ListSoundboard => {
            let mut stmt = tx.prepare(
                "SELECT id, name, emoji, duration_ms, volume, frame_count, size_bytes, uploaded_by, created_at
                 FROM soundboard_clips WHERE committed = 1 ORDER BY name COLLATE NOCASE, id",
            )?;
            let clips: Vec<Value> = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "clip_id": r.get::<_, i64>(0)?,
                        "name": r.get::<_, String>(1)?,
                        "emoji": r.get::<_, String>(2)?,
                        "duration_ms": r.get::<_, i64>(3)?,
                        "volume": r.get::<_, i64>(4)?,
                        "frame_count": r.get::<_, i64>(5)?,
                        "size_bytes": r.get::<_, i64>(6)?,
                        "uploaded_by": r.get::<_, Option<i64>>(7)?,
                        "created_at": r.get::<_, i64>(8)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            json!({"clips": clips})
        }
        Command::BeginSoundboardUpload {
            name,
            emoji,
            volume,
            duration_ms,
        } => {
            ctx.require(PERM_CREATE_EXPRESSIONS)?;
            let clean = clean_name(&name, 48, "name")?;
            let icon = emoji
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= 8)
                .unwrap_or("🔊")
                .to_owned();
            let vol = volume.unwrap_or(100).clamp(1, 200);
            let dur = i64::try_from(duration_ms.unwrap_or(0))
                .map_err(|_| Denied::InvalidInput("duration_ms"))?;
            if dur > SOUNDBOARD_MAX_DURATION_MS {
                return deny(Denied::InvalidInput("duration_ms"));
            }
            // Clean up any abandoned uncommitted uploads older than 1 hour.
            tx.execute(
                "DELETE FROM soundboard_clips WHERE committed = 0 AND created_at < ?1",
                [now() - 3600],
            )?;
            let committed_clips: i64 = tx.query_row(
                "SELECT COUNT(*) FROM soundboard_clips WHERE committed = 1",
                [],
                |r| r.get(0),
            )?;
            if committed_clips >= SOUNDBOARD_MAX_CLIPS {
                return deny(Denied::Conflict("soundboard_limit"));
            }
            let pending_member: i64 = tx.query_row(
                "SELECT COUNT(*) FROM soundboard_clips WHERE committed = 0 AND uploaded_by = ?1",
                [actor],
                |r| r.get(0),
            )?;
            if pending_member >= SOUNDBOARD_MAX_PENDING_PER_MEMBER {
                return deny(Denied::Conflict("soundboard_limit"));
            }
            let pending_total: i64 = tx.query_row(
                "SELECT COUNT(*) FROM soundboard_clips WHERE committed = 0",
                [],
                |r| r.get(0),
            )?;
            if pending_total >= SOUNDBOARD_MAX_PENDING_TOTAL {
                return deny(Denied::Conflict("soundboard_limit"));
            }
            let total_bytes: i64 = tx.query_row(
                "SELECT COALESCE(SUM(length(data)), 0) FROM soundboard_chunks",
                [],
                |r| r.get(0),
            )?;
            if total_bytes >= SOUNDBOARD_MAX_TOTAL_BYTES {
                return deny(Denied::Conflict("soundboard_storage_limit"));
            }
            tx.execute(
                "INSERT INTO soundboard_clips(name, emoji, duration_ms, volume, uploaded_by, created_at, committed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
                params![clean, icon, dur, i64::from(vol), actor, now()],
            )?;
            json!({"clip_id": tx.last_insert_rowid(), "name": clean, "emoji": icon, "volume": vol})
        }
        Command::UploadSoundboardChunk {
            clip_id,
            chunk_index,
            data_b64,
        } => {
            ctx.require(PERM_CREATE_EXPRESSIONS)?;
            if chunk_index >= SOUNDBOARD_MAX_CHUNKS {
                return deny(Denied::InvalidInput("chunk_index"));
            }
            let owner: Option<(Option<i64>, bool)> = tx
                .query_row(
                    "SELECT uploaded_by, committed FROM soundboard_clips WHERE id = ?1",
                    [clip_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((uploaded_by, committed)) = owner else {
                return deny(Denied::NotFound);
            };
            if committed || uploaded_by != Some(actor) {
                return deny(Denied::Forbidden);
            }
            let raw = BASE64
                .decode(data_b64.as_bytes())
                .map_err(|_| Denied::InvalidInput("data_b64"))?;
            if raw.is_empty() || raw.len() > 65_536 {
                return deny(Denied::InvalidInput("data_b64"));
            }
            let prev_len: i64 = tx
                .query_row(
                    "SELECT COALESCE(length(data), 0) FROM soundboard_chunks WHERE clip_id = ?1 AND chunk_index = ?2",
                    params![clip_id, i64::from(chunk_index)],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let clip_bytes: i64 = tx.query_row(
                "SELECT COALESCE(SUM(length(data)), 0) FROM soundboard_chunks WHERE clip_id = ?1",
                [clip_id],
                |r| r.get(0),
            )?;
            let new_clip_bytes = clip_bytes - prev_len + raw.len() as i64;
            if new_clip_bytes > SOUNDBOARD_MAX_CLIP_BYTES {
                return deny(Denied::Conflict("soundboard_clip_too_large"));
            }
            let server_bytes: i64 = tx.query_row(
                "SELECT COALESCE(SUM(length(data)), 0) FROM soundboard_chunks",
                [],
                |r| r.get(0),
            )?;
            if server_bytes - prev_len + raw.len() as i64 > SOUNDBOARD_MAX_TOTAL_BYTES {
                return deny(Denied::Conflict("soundboard_storage_limit"));
            }
            tx.execute(
                "INSERT OR REPLACE INTO soundboard_chunks(clip_id, chunk_index, data) VALUES (?1, ?2, ?3)",
                params![clip_id, i64::from(chunk_index), raw],
            )?;
            tx.execute(
                "UPDATE soundboard_clips SET size_bytes = ?1 WHERE id = ?2",
                params![new_clip_bytes, clip_id],
            )?;
            json!({"clip_id": clip_id, "chunk_index": chunk_index, "size_bytes": new_clip_bytes})
        }
        Command::CommitSoundboardUpload {
            clip_id,
            frame_count,
            duration_ms,
        } => {
            let dur = i64::try_from(duration_ms)
                .map_err(|_| Denied::InvalidInput("duration_ms"))?;
            if dur > SOUNDBOARD_MAX_DURATION_MS {
                return deny(Denied::InvalidInput("duration_ms"));
            }
            let owner: Option<(Option<i64>, bool, i64, i64)> = tx
                .query_row(
                    "SELECT uploaded_by, committed, frame_count, duration_ms FROM soundboard_clips WHERE id = ?1",
                    [clip_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((uploaded_by, committed, stored_frames, stored_duration_ms)) = owner else {
                return deny(Denied::NotFound);
            };
            let can_commit = (uploaded_by == Some(actor)
                && (ctx.actor_perms & PERM_CREATE_EXPRESSIONS) != 0)
                || (ctx.actor_perms & PERM_MANAGE_EXPRESSIONS) != 0;
            if !can_commit {
                return deny(Denied::Forbidden);
            }
            let (final_frames, final_duration_ms) = if !committed {
                let committed_clips: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM soundboard_clips WHERE committed = 1",
                    [],
                    |r| r.get(0),
                )?;
                if committed_clips >= SOUNDBOARD_MAX_CLIPS {
                    return deny(Denied::Conflict("soundboard_limit"));
                }
                let mut total_bytes = 0i64;
                let mut validator = SoundboardFrameValidator::new();
                let mut chunk_count = 0i64;
                {
                    let mut stmt = tx.prepare(
                        "SELECT data FROM soundboard_chunks WHERE clip_id = ?1 ORDER BY chunk_index",
                    )?;
                    let mut rows = stmt.query([clip_id])?;
                    while let Some(row) = rows.next()? {
                        let data: Vec<u8> = row.get(0)?;
                        if validator.push(&data).is_none() {
                            return deny(Denied::InvalidInput("clip_id"));
                        }
                        chunk_count += 1;
                        total_bytes += data.len() as i64;
                    }
                }
                let Some(total_frames) = validator.finish() else {
                    return deny(Denied::InvalidInput("clip_id"));
                };
                if chunk_count == 0
                    || frame_count == 0
                    || total_frames == 0
                    || total_bytes > SOUNDBOARD_MAX_CLIP_BYTES
                {
                    return deny(Denied::InvalidInput("clip_id"));
                }
                let computed_duration_ms = i64::from(total_frames).saturating_mul(SOUNDBOARD_FRAME_MS);
                if computed_duration_ms > SOUNDBOARD_MAX_DURATION_MS {
                    return deny(Denied::InvalidInput("duration_ms"));
                }
                let final_frames = i64::from(total_frames);
                tx.execute(
                    "UPDATE soundboard_clips SET committed = 1, frame_count = ?1, duration_ms = ?2, size_bytes = ?3 WHERE id = ?4",
                    params![final_frames, computed_duration_ms, total_bytes, clip_id],
                )?;
                (final_frames, computed_duration_ms)
            } else {
                (stored_frames, stored_duration_ms)
            };
            json!({"clip_id": clip_id, "committed": true, "frame_count": final_frames, "duration_ms": final_duration_ms})
        }
        Command::DeleteSoundboardClip { clip_id } => {
            let owner: Option<Option<i64>> = tx
                .query_row(
                    "SELECT uploaded_by FROM soundboard_clips WHERE id = ?1",
                    [clip_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(uploaded_by) = owner else {
                return deny(Denied::NotFound);
            };
            if uploaded_by != Some(actor) && (ctx.actor_perms & PERM_MANAGE_EXPRESSIONS) == 0 {
                return deny(Denied::Forbidden);
            }
            tx.execute("DELETE FROM soundboard_clips WHERE id = ?1", [clip_id])?;
            json!({"clip_id": clip_id, "deleted": true})
        }
        _ => unreachable!("dispatched by member_command"),
    })
}

/// Thumbnails travel as fixed 32x32 row-major RGBA8. Directory reads return only
/// the SHA-256 digest so an upload does not multiply the size of every refresh.
pub(super) const RGBA_PICTURE_BYTES: usize = 32 * 32 * 4;

pub(super) fn decode_rgba_picture(encoded: &str) -> Result<Vec<u8>> {
    if encoded.len() != RGBA_PICTURE_BYTES.div_ceil(3) * 4 {
        return deny(Denied::InvalidInput("rgba"));
    }
    let bytes = BASE64
        .decode(encoded)
        .map_err(|_| Denied::InvalidInput("rgba"))?;
    if bytes.len() != RGBA_PICTURE_BYTES {
        return deny(Denied::InvalidInput("rgba"));
    }
    Ok(bytes)
}

/// Pre-validated and resized member avatar, prepared outside SQLite's write
/// transaction so image decoding and resizing never stall concurrent writers.
pub(crate) enum PreparedAvatar {
    Clear,
    Store {
        hash: String,
        rgba: Vec<u8>,
        image_ct: Option<String>,
        image_raw: Option<Vec<u8>>,
    },
}

/// Pre-validated server icon, prepared outside SQLite's write transaction.
pub(crate) struct PreparedServerIcon(StoredIcon);

pub(crate) fn prepare_member_avatar(
    avatar_rgba: Option<&str>,
    avatar_image: Option<AvatarImage>,
) -> Result<Option<PreparedAvatar>> {
    if avatar_rgba == Some("") {
        if avatar_image.is_some() {
            return deny(Denied::InvalidInput("avatar_rgba"));
        }
        return Ok(Some(PreparedAvatar::Clear));
    }
    let provided_rgba = match avatar_rgba {
        Some(encoded) => Some(decode_rgba_picture(encoded)?),
        None => None,
    };
    let validated_image = match avatar_image {
        Some(img) => Some(validate_avatar_image(img)?),
        None => None,
    };
    let (rgba, image_ct, image_raw) = match (provided_rgba, validated_image) {
        (Some(rgba), None) => (rgba, None, None),
        (Some(rgba), Some((ct, raw, _decoded))) => (rgba, Some(ct), Some(raw)),
        (None, Some((ct, raw, decoded))) => {
            let derived = decoded
                .resize_exact(32, 32, image::imageops::FilterType::CatmullRom)
                .to_rgba8()
                .into_raw();
            debug_assert_eq!(derived.len(), RGBA_PICTURE_BYTES);
            (derived, Some(ct), Some(raw))
        }
        (None, None) => return Ok(None),
    };
    let hash = match (&image_ct, &image_raw) {
        (Some(ct), Some(raw)) => {
            let mut ctx = ring::digest::Context::new(&SHA256);
            ctx.update(b"noise/avatar-image\0");
            ctx.update(&rgba);
            ctx.update(&[0]);
            ctx.update(ct.as_bytes());
            ctx.update(&[0]);
            ctx.update(raw);
            base64url(ctx.finish().as_ref())
        }
        _ => base64url(digest(&SHA256, &rgba).as_ref()),
    };
    Ok(Some(PreparedAvatar::Store {
        hash,
        rgba,
        image_ct,
        image_raw,
    }))
}

pub(crate) fn prepare_server_icon(
    content_type: String,
    data_b64: &str,
) -> Result<PreparedServerIcon> {
    server_icon(content_type, data_b64).map(PreparedServerIcon)
}

pub(crate) fn validate_profile_display_name(name: &str) -> Result<String> {
    clean_name(name, NAME_MAX_CHARS, "display_name")
}

pub(crate) fn validate_server_name_input(name: &str) -> Result<Option<String>> {
    server_name(name)
}

pub(crate) fn require_server_permission(
    db: &Connection,
    session: Option<&str>,
    perm: u64,
) -> Result<i64> {
    let token = session.ok_or(Denied::Unauthenticated)?;
    let actor = authenticate(db, token)?;
    if !permissions::has_server_permission(db, actor, perm)? {
        return deny(Denied::Forbidden);
    }
    Ok(actor)
}

pub(super) fn apply_profile_updates(
    tx: &Transaction<'_>,
    actor: i64,
    display_name: Option<String>,
    prepare_avatar: Option<impl FnOnce() -> Result<Option<PreparedAvatar>>>,
    bio: Option<String>,
) -> Result<Value> {
    if display_name.is_none() && prepare_avatar.is_none() && bio.is_none() {
        return deny(Denied::InvalidInput("profile"));
    }
    if let Some(name) = display_name {
        let name = clean_name(&name, NAME_MAX_CHARS, "display_name")?;
        tx.execute(
            "UPDATE members SET display_name = ?1 WHERE id = ?2",
            params![name, actor],
        )?;
    }
    if let Some(prepare) = prepare_avatar
        && let Some(prepared) = prepare()?
    {
        store_prepared_avatar(tx, actor, prepared)?;
    }
    if let Some(bio) = bio {
        let bio = clean_bio(&bio)?;
        if bio.is_empty() {
            tx.execute("DELETE FROM member_profiles WHERE member_id = ?1", [actor])?;
        } else {
            tx.execute(
                "INSERT INTO member_profiles(member_id, bio) VALUES (?1, ?2)
                 ON CONFLICT(member_id) DO UPDATE SET bio = excluded.bio",
                params![actor, bio],
            )?;
        }
    }
    member_json(tx, actor)
}

pub(crate) fn execute_set_profile_prepared(
    db: &mut Connection,
    session: Option<&str>,
    display_name: Option<String>,
    avatar: Option<PreparedAvatar>,
    bio: Option<String>,
) -> Result<Value> {
    let token = session.ok_or(Denied::Unauthenticated)?;
    let tx = begin(db)?;
    let actor = authenticate(&tx, token)?;
    let result = apply_profile_updates(&tx, actor, display_name, avatar.map(|p| move || Ok(Some(p))), bio)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn execute_set_server_profile_prepared(
    db: &mut Connection,
    session: Option<&str>,
    name: Option<Option<String>>,
    icon: Option<Option<PreparedServerIcon>>,
) -> Result<Value> {
    let token = session.ok_or(Denied::Unauthenticated)?;
    let tx = begin(db)?;
    let actor = authenticate(&tx, token)?;
    if !permissions::has_server_permission(&tx, actor, PERM_MANAGE_SERVER)? {
        return deny(Denied::Forbidden);
    }
    if let Some(name) = name {
        write_server_name(&tx, name.as_deref())?;
    }
    if let Some(icon) = icon {
        write_server_icon(&tx, icon.map(|i| i.0))?;
    }
    let result = server_json(&tx)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn store_prepared_avatar(
    tx: &Transaction,
    member_id: i64,
    prepared: PreparedAvatar,
) -> Result<()> {
    match prepared {
        PreparedAvatar::Clear => {
            tx.execute("DELETE FROM member_avatars WHERE member_id = ?1", [member_id])?;
        }
        PreparedAvatar::Store {
            hash,
            rgba,
            image_ct,
            image_raw,
        } => {
            tx.execute(
                "INSERT INTO member_avatars(member_id, digest, rgba, image_content_type, image_data)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(member_id) DO UPDATE SET
                     digest = excluded.digest,
                     rgba = excluded.rgba,
                     image_content_type = excluded.image_content_type,
                     image_data = excluded.image_data",
                params![member_id, hash, rgba, image_ct, image_raw],
            )?;
        }
    }
    Ok(())
}

pub(super) fn read_member_avatar(tx: &Transaction, member_id: i64) -> Result<Value> {
    let row = tx
        .query_row(
            "SELECT digest, rgba, image_content_type, image_data
             FROM member_avatars WHERE member_id = ?1",
            [member_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<Vec<u8>>>(3)?,
                ))
            },
        )
        .optional()?;
    Ok(match row {
        Some((hash, rgba, Some(ct), Some(data))) => json!({
            "hash": hash,
            "rgba": BASE64.encode(rgba),
            "image": {
                "content_type": ct,
                "data_b64": BASE64.encode(data),
            },
        }),
        Some((hash, rgba, _, _)) => json!({"hash": hash, "rgba": BASE64.encode(rgba)}),
        None => json!({"hash": null, "rgba": null}),
    })
}

pub(super) fn validate_avatar_image(img: AvatarImage) -> Result<(String, Vec<u8>, image::DynamicImage)> {
    if img.data_b64.len() > AVATAR_IMAGE_MAX_BYTES.div_ceil(3) * 4 {
        return deny(Denied::InvalidInput("avatar_image"));
    }
    let raw = BASE64
        .decode(img.data_b64.as_bytes())
        .map_err(|_| Denied::InvalidInput("avatar_image"))?;
    if raw.is_empty() || raw.len() > AVATAR_IMAGE_MAX_BYTES {
        return deny(Denied::InvalidInput("avatar_image"));
    }
    let bounds = PictureBounds {
        min_side: AVATAR_IMAGE_MIN_SIDE,
        max_side: AVATAR_IMAGE_MAX_SIDE,
        square: true,
        max_pixel_bytes: AVATAR_IMAGE_MAX_PIXEL_BYTES,
        max_alloc: AVATAR_IMAGE_MAX_ALLOC,
        error_field: "avatar_image",
    };
    let decoded = if img.content_type == "image/gif" {
        decode_avatar_gif(&raw, bounds)?
    } else {
        decode_still_picture(&raw, &img.content_type, bounds)?
    };
    Ok((img.content_type, raw, decoded))
}

/// Validate every frame, retaining only the first for the static thumbnail.
/// Charge the full composited canvas even for small delta frames.
fn decode_avatar_gif(raw: &[u8], bounds: PictureBounds) -> Result<image::DynamicImage> {
    use std::io::BufRead;

    let bad = Denied::InvalidInput(bounds.error_field);
    let mut options = gif::DecodeOptions::new();
    options.set_memory_limit(gif::MemoryLimit::Bytes(bounds.max_alloc.try_into().unwrap()));
    options.check_frame_consistency(true);
    options.check_lzw_end_code(true);
    let mut decoder = options.read_info(raw).map_err(|_| bad)?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    if !bounds.fits(width, height) {
        return deny(bad);
    }
    let pixels = (width * height) as usize;
    let limit = AVATAR_GIF_MAX_FRAMES.min(AVATAR_GIF_MAX_PIXELS / pixels);
    let mut poster = image::RgbaImage::new(width, height);
    let mut indices = vec![0; pixels];
    let mut count = 0;
    while let Some(frame) = decoder.next_frame_info().map_err(|_| bad)? {
        if count >= limit || frame.width == 0 || frame.height == 0 {
            return deny(bad);
        }
        let (left, top) = (u32::from(frame.left), u32::from(frame.top));
        let row = u32::from(frame.width);
        let transparent = frame.transparent;
        let data = &mut indices[..usize::from(frame.width) * usize::from(frame.height)];
        decoder.read_into_buffer(data).map_err(|_| bad)?;
        // Consume through the LZW end code and reject excess pixel data.
        if decoder.fill_buffer(&mut [0]).map_err(|_| bad)? {
            return deny(bad);
        }
        let palette = decoder.palette().map_err(|_| bad)?;
        for (i, &index) in data.iter().enumerate() {
            let offset = usize::from(index) * 3;
            let rgb = palette.get(offset..offset + 3).ok_or(bad)?;
            if count == 0 && Some(index) != transparent {
                let i = i as u32;
                let pixel = image::Rgba([rgb[0], rgb[1], rgb[2], 255]);
                poster.put_pixel(left + i % row, top + i / row, pixel);
            }
        }
        count += 1;
    }
    if count == 0 || !decoder.into_inner().fill_buf().map_err(|_| bad)?.is_empty() {
        return deny(bad);
    }
    Ok(image::DynamicImage::ImageRgba8(poster))
}

pub(super) fn write_channel_icon(
    tx: &Transaction,
    channel_id: i64,
    encoded: &str,
) -> Result<Option<String>> {
    if encoded.is_empty() {
        tx.execute("DELETE FROM channel_icons WHERE channel_id=?1", [channel_id])?;
        return Ok(None);
    }
    let bytes = decode_rgba_picture(encoded)?;
    let hash = base64url(digest(&SHA256, &bytes).as_ref());
    tx.execute(
        "INSERT INTO channel_icons(channel_id, digest, rgba) VALUES (?1, ?2, ?3)
         ON CONFLICT(channel_id) DO UPDATE SET digest=excluded.digest, rgba=excluded.rgba",
        params![channel_id, hash, bytes],
    )?;
    Ok(Some(hash))
}

pub(super) fn read_channel_icon(tx: &Transaction, channel_id: i64) -> Result<Value> {
    let image = tx
        .query_row(
            "SELECT digest, rgba FROM channel_icons WHERE channel_id=?1",
            [channel_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    Ok(match image {
        Some((hash, bytes)) => json!({"hash":hash, "rgba":BASE64.encode(bytes)}),
        None => json!({"hash":null, "rgba":null}),
    })
}

/// The server name and icon digest every member sees. `name` is null until
/// the owner sets one; clients then show the host address.
pub(super) fn server_json(db: &Connection) -> Result<Value> {
    let row = db
        .query_row(
            "SELECT name, icon_digest FROM server_profile WHERE id = 1",
            [],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    let (name, icon_hash) = row.unwrap_or((None, None));
    Ok(json!({"name": name, "icon_hash": icon_hash}))
}

/// A blank name clears it (clients then show the host address).
pub(super) fn server_name(name: &str) -> Result<Option<String>> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        clean_name(trimmed, SERVER_NAME_MAX_CHARS, "name").map(Some)
    }
}

pub(super) fn write_server_name(tx: &Transaction, name: Option<&str>) -> Result<()> {
    tx.execute(
        "INSERT INTO server_profile(id, name) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name",
        [&name],
    )?;
    Ok(())
}

/// A validated server icon: (content type, SHA-256 hex digest, bytes).
pub(super) type StoredIcon = (String, String, Vec<u8>);

pub(super) fn server_icon(content_type: String, data_b64: &str) -> Result<StoredIcon> {
    let raw = BASE64
        .decode(data_b64.as_bytes())
        .map_err(|_| Denied::InvalidInput("data_b64"))?;
    if raw.is_empty() || raw.len() > SERVER_ICON_MAX_BYTES {
        return deny(Denied::InvalidInput("data_b64"));
    }
    check_still_picture(&raw, &content_type)?;
    let digest = crate::hex_lower(digest(&SHA256, &raw).as_ref());
    Ok((content_type, digest, raw))
}

/// `None` removes the icon and keeps the name.
pub(super) fn write_server_icon(tx: &Transaction, icon: Option<StoredIcon>) -> Result<()> {
    match icon {
        None => tx.execute(
            "INSERT INTO server_profile(id) VALUES (1) ON CONFLICT(id) DO UPDATE SET
             icon_content_type = NULL, icon_digest = NULL, icon_data = NULL",
            [],
        )?,
        Some((content_type, digest, raw)) => tx.execute(
            "INSERT INTO server_profile(id, icon_content_type, icon_digest, icon_data)
             VALUES (1, ?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET
             icon_content_type = excluded.icon_content_type,
             icon_digest = excluded.icon_digest, icon_data = excluded.icon_data",
            params![content_type, digest, raw],
        )?,
    };
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct PictureBounds {
    min_side: u32,
    max_side: u32,
    square: bool,
    max_pixel_bytes: u64,
    max_alloc: u64,
    error_field: &'static str,
}

impl PictureBounds {
    fn fits(self, width: u32, height: u32) -> bool {
        (self.min_side..=self.max_side).contains(&width)
            && (self.min_side..=self.max_side).contains(&height)
            && (!self.square || width == height)
            && u64::from(width) * u64::from(height) * 4 <= self.max_pixel_bytes
    }
}

/// Accept only a picture whose signature matches `content_type` and that
/// fully decodes as one still frame within [`SERVER_ICON_MAX_SIDE`] and
/// [`SERVER_ICON_MAX_PIXEL_BYTES`]. Dimensions come from the header and are
/// checked before any pixel is decoded; decoder memory is capped from the
/// first byte read, metadata included. Every refusal is
/// `invalid_input:content_type`: the bytes are not the picture they claim to
/// be.
pub(super) fn check_still_picture(raw: &[u8], content_type: &str) -> Result<()> {
    let bounds = PictureBounds {
        min_side: 1,
        max_side: SERVER_ICON_MAX_SIDE,
        square: false,
        max_pixel_bytes: SERVER_ICON_MAX_PIXEL_BYTES,
        max_alloc: SERVER_ICON_MAX_ALLOC,
        error_field: "content_type",
    };
    decode_still_picture(raw, content_type, bounds).map(|_| ())
}

pub(super) fn decode_still_picture(
    raw: &[u8],
    content_type: &str,
    bounds: PictureBounds,
) -> Result<image::DynamicImage> {
    use image::{ImageDecoder, ImageFormat, ImageReader, Limits, codecs::png::PngDecoder};
    use std::io::Cursor;

    let bad = || deny(Denied::InvalidInput(bounds.error_field));
    let format = match sniff_picture(raw) {
        Some(sniffed) if sniffed == content_type => match sniffed {
            "image/png" => ImageFormat::Png,
            "image/jpeg" => ImageFormat::Jpeg,
            _ => ImageFormat::WebP,
        },
        _ => return bad(),
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(bounds.max_side);
    limits.max_image_height = Some(bounds.max_side);
    limits.max_alloc = Some(bounds.max_alloc);
    match format {
        ImageFormat::Png => {
            // `png` stops reading once the pixels are in, so a missing or
            // damaged IEND would go unnoticed: check the chunk list first.
            if !png_chunks_complete(raw) {
                return bad();
            }
            // One decoder, bounded before it reads a chunk: `png` inflates an
            // embedded colour profile (iCCP) while reading the header, within
            // this same byte budget. Text chunks stay compressed.
            let Ok(mut decoder) = PngDecoder::with_limits(Cursor::new(raw), limits) else {
                return bad();
            };
            // Animation is declared before the image data (APNG `acTL`).
            if decoder.is_apng().unwrap_or(true) {
                return bad();
            }
            // `png` drops a profile that inflates past the budget (or is
            // corrupt) rather than failing: refuse the file instead.
            if png_has_chunk(raw, b"iCCP") && !matches!(decoder.icc_profile(), Ok(Some(_))) {
                return bad();
            }
            decode_still(decoder, bounds)
        }
        ImageFormat::WebP => {
            // `image-webp` sizes a lossy frame from its own header before
            // comparing it with the canvas, so check every header first.
            if !webp_still_within_bounds(raw, bounds) {
                return bad();
            }
            let mut reader = ImageReader::with_format(Cursor::new(raw), format);
            reader.limits(limits);
            let Ok(decoder) = reader.into_decoder() else {
                return bad();
            };
            decode_still(decoder, bounds)
        }
        _ => {
            // A JPEG must also end with its end-of-image marker: a cut-short
            // file can otherwise still look complete to the decoder.
            if !raw.ends_with(&[0xFF, 0xD9]) {
                return bad();
            }
            // Decode once in strict mode via zune-jpeg directly instead of
            // decoding twice through both `image` and `zune-jpeg`.
            let options = zune_core::options::DecoderOptions::default()
                .set_strict_mode(true)
                .set_max_width(bounds.max_side as usize)
                .set_max_height(bounds.max_side as usize);
            let mut strict = zune_jpeg::JpegDecoder::new_with_options(
                zune_core::bytestream::ZCursor::new(raw),
                options,
            );
            if strict.decode_headers().is_err() {
                return bad();
            }
            let Some((width, height)) = strict.dimensions() else {
                return bad();
            };
            let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
                return bad();
            };
            if !bounds.fits(w, h) {
                return bad();
            }
            let Some(out_bytes) = strict.output_buffer_size() else {
                return bad();
            };
            if (out_bytes as u64) > bounds.max_pixel_bytes || (out_bytes as u64) > bounds.max_alloc {
                return bad();
            }
            let Ok(pixels) = strict.decode() else {
                return bad();
            };
            match strict.output_colorspace() {
                Some(zune_core::colorspace::ColorSpace::RGB) => {
                    image::RgbImage::from_raw(w, h, pixels)
                        .map(image::DynamicImage::ImageRgb8)
                        .ok_or_else(|| Denied::InvalidInput(bounds.error_field).into())
                }
                Some(zune_core::colorspace::ColorSpace::RGBA) => {
                    image::RgbaImage::from_raw(w, h, pixels)
                        .map(image::DynamicImage::ImageRgba8)
                        .ok_or_else(|| Denied::InvalidInput(bounds.error_field).into())
                }
                Some(zune_core::colorspace::ColorSpace::Luma) => {
                    image::GrayImage::from_raw(w, h, pixels)
                        .map(image::DynamicImage::ImageLuma8)
                        .ok_or_else(|| Denied::InvalidInput(bounds.error_field).into())
                }
                Some(zune_core::colorspace::ColorSpace::LumaA) => {
                    image::GrayAlphaImage::from_raw(w, h, pixels)
                        .map(image::DynamicImage::ImageLumaA8)
                        .ok_or_else(|| Denied::InvalidInput(bounds.error_field).into())
                }
                Some(
                    zune_core::colorspace::ColorSpace::CMYK
                    | zune_core::colorspace::ColorSpace::YCCK,
                ) => {
                    // Already validated in strict mode above; fall back to
                    // `image`'s CMYK->RGB conversion only for CMYK JPEGs.
                    let mut reader = ImageReader::with_format(Cursor::new(raw), format);
                    reader.limits(limits);
                    let Ok(decoder) = reader.into_decoder() else {
                        return bad();
                    };
                    decode_still(decoder, bounds)
                }
                _ => bad(),
            }
        }
    }
}

/// Decode one bounded still frame whose header size is already in range.
pub(super) fn decode_still(
    decoder: impl image::ImageDecoder,
    bounds: PictureBounds,
) -> Result<image::DynamicImage> {
    let (width, height) = decoder.dimensions();
    if !bounds.fits(width, height) || decoder.total_bytes() > bounds.max_pixel_bytes {
        return deny(Denied::InvalidInput(bounds.error_field));
    }
    match image::DynamicImage::from_decoder(decoder) {
        Ok(image) if image.width() == width && image.height() == height => Ok(image),
        _ => deny(Denied::InvalidInput(bounds.error_field)),
    }
}

/// Whether a PNG's chunks after the signature are all whole with a matching
/// CRC-32, and the file ends exactly with an empty IEND chunk: nothing cut
/// short, nothing appended.
pub(super) fn png_chunks_complete(raw: &[u8]) -> bool {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = flate2::Crc::new();
        crc.update(bytes);
        crc.sum()
    }
    let mut at = 8;
    while let Some(header) = raw.get(at..at + 8) {
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let Some(end) = at.checked_add(12).and_then(|n| n.checked_add(len)) else {
            return false;
        };
        let Some(chunk) = raw.get(at + 4..end) else {
            return false;
        };
        let (typed, crc) = chunk.split_at(chunk.len() - 4);
        if crc32(typed) != u32::from_be_bytes([crc[0], crc[1], crc[2], crc[3]]) {
            return false;
        }
        if &typed[..4] == b"IEND" {
            return len == 0 && end == raw.len();
        }
        at = end;
    }
    false
}

/// Whether a chunk of `kind` comes before the PNG image data.
pub(super) fn png_has_chunk(raw: &[u8], kind: &[u8; 4]) -> bool {
    let mut at = 8;
    while let Some(header) = raw.get(at..at + 8) {
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        match &header[4..8] {
            found if found == kind => return true,
            b"IDAT" | b"IEND" => return false,
            _ => at = at.saturating_add(12).saturating_add(len),
        }
    }
    false
}

/// Walk a WebP file's RIFF chunks without decoding anything: one still frame
/// (VP8 lossy keyframe or VP8L lossless), optionally inside an extended
/// (VP8X) container whose canvas it must match, within `bounds`. Animation,
/// truncation, stray or repeated frame chunks are refused.
pub(super) fn webp_still_within_bounds(raw: &[u8], bounds: PictureBounds) -> bool {
    let le16 = |b: &[u8], i: usize| u32::from(u16::from_le_bytes([b[i], b[i + 1]]));
    let le24 = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], 0]);
    let fits = |(w, h): (u32, u32)| bounds.fits(w, h);
    // The RIFF size covers exactly the rest of the file.
    if raw.len() < 12
        || u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize != raw.len() - 8
    {
        return false;
    }
    let mut canvas = None;
    let mut frame = None;
    let mut alpha = false;
    let mut at = 12;
    while at < raw.len() {
        let Some(header) = raw.get(at..at + 8) else {
            return false;
        };
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let Some(data) = raw.get(at + 8..).and_then(|rest| rest.get(..len)) else {
            return false;
        };
        let first = at == 12;
        at += 8 + len + (len & 1);
        if at > raw.len() {
            return false;
        }
        let size = match &header[..4] {
            b"VP8X" if first && len >= 10 => {
                // Flags: 0x02 marks an animation.
                if data[0] & 0x02 != 0 {
                    return false;
                }
                canvas = Some((le24(data, 4) + 1, le24(data, 7) + 1));
                continue;
            }
            b"ALPH" if canvas.is_some() && frame.is_none() && !alpha => {
                alpha = true;
                continue;
            }
            // Lossy keyframe: frame tag (bit 0 clear), start code, 14-bit sides.
            b"VP8 " if frame.is_none() && (first || canvas.is_some()) => {
                if len < 10 || data[0] & 1 != 0 || data[3..6] != [0x9D, 0x01, 0x2A] {
                    return false;
                }
                (le16(data, 6) & 0x3FFF, le16(data, 8) & 0x3FFF)
            }
            // Lossless: signature, then 14-bit width-1 and height-1, version 0.
            b"VP8L" if frame.is_none() && !alpha && (first || canvas.is_some()) => {
                if len < 5 || data[0] != 0x2F {
                    return false;
                }
                let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
                if bits >> 29 != 0 {
                    return false;
                }
                ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
            }
            b"ANIM" | b"ANMF" | b"VP8X" | b"ALPH" | b"VP8 " | b"VP8L" => return false,
            // Metadata (ICCP, EXIF, XMP, unknown) only inside an extended file.
            _ if canvas.is_some() => continue,
            _ => return false,
        };
        if !fits(size) || canvas.is_some_and(|c| c != size) {
            return false;
        }
        frame = Some(size);
    }
    frame.is_some()
}

/// The picture type named by the file's own signature, never the caller's
/// label: PNG, JPEG or WebP. Anything else (SVG, HTML, GIF) is refused.
pub(super) fn sniff_picture(raw: &[u8]) -> Option<&'static str> {
    if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if raw.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SoundboardClipMeta {
    pub name: String,
    pub emoji: String,
    pub duration_ms: u64,
    pub volume: u8,
    pub chunk_count: u32,
}

pub(crate) fn load_soundboard_clip(db: &Connection, clip_id: i64) -> Result<SoundboardClipMeta> {
    let row = db
        .query_row(
            "SELECT name, emoji, duration_ms, volume,
                    (SELECT COUNT(*) FROM soundboard_chunks WHERE clip_id = soundboard_clips.id)
             FROM soundboard_clips WHERE id = ?1 AND committed = 1",
            [clip_id],
            |r| {
                Ok(SoundboardClipMeta {
                    name: r.get(0)?,
                    emoji: r.get(1)?,
                    duration_ms: r.get::<_, i64>(2)?.max(0) as u64,
                    volume: r.get::<_, i64>(3)?.clamp(1, 200) as u8,
                    chunk_count: r.get::<_, i64>(4)?.max(0) as u32,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| Denied::NotFound.into())
}

/// Up to `limit` consecutive chunks of `clip_id` from index `first`, in order,
/// stopping before the first missing index.
pub(crate) fn load_soundboard_chunks(
    db: &Connection,
    clip_id: i64,
    first: u32,
    limit: u32,
) -> Result<Vec<Vec<u8>>> {
    let mut stmt = db.prepare_cached(
        "SELECT chunk_index, data FROM soundboard_chunks
         WHERE clip_id = ?1 AND chunk_index >= ?2 ORDER BY chunk_index LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![clip_id, i64::from(first), i64::from(limit)])?;
    let mut chunks = Vec::new();
    let mut expected = i64::from(first);
    while let Some(row) = rows.next()? {
        if row.get::<_, i64>(0)? != expected {
            break;
        }
        chunks.push(row.get(1)?);
        expected += 1;
    }
    Ok(chunks)
}
