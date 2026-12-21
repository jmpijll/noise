use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use super::messages::{compute_payload_hash, record_update};
use super::{
    CommittedEvents, WriteEvent, allocate_next_seq, current_change_seq, load_config,
    random_hex_id, storage_usage,
};

/// A stream a member started, as the go-live row records it. Every field is
/// optional: a browser publisher reports its format after it starts.
/// `track` and `generation` name the publication, so Watch opens exactly the
/// stream the row describes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveStart {
    pub track: Option<u8>,
    pub generation: Option<u64>,
    pub codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
}

fn first_public_text_channel(tx: &Transaction<'_>) -> Result<Option<i64>> {
    let candidates: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM channels
             WHERE kind = 'text'
               AND id NOT IN (SELECT channel_id FROM dm_channels)
             ORDER BY id",
        )?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for cid in candidates {
        if crate::accounts::permissions::everyone_can_view_channel(tx, cid)? {
            return Ok(Some(cid));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn try_insert_system_row(
    tx: &Transaction<'_>,
    channel_id: i64,
    author_id: Option<i64>,
    client_message_id: &str,
    body: &str,
    now_ms: i64,
    kind: &str,
    meta: &str,
) -> Result<Option<i64>> {
    let cfg = load_config(tx)?;
    let (used_bytes, reserved_bytes) = storage_usage(tx)?;
    if (used_bytes as u128) + (reserved_bytes as u128) + (body.len() as u128)
        > cfg.max_total_bytes as u128
    {
        return Ok(None);
    }
    let seq = allocate_next_seq(tx, channel_id)?;
    tx.execute(
        "INSERT INTO history_messages (
            channel_id, seq, author_id, client_message_id, payload_hash,
            body, body_bytes, created_at_ms, kind, meta
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            channel_id,
            seq,
            author_id,
            client_message_id,
            compute_payload_hash(body, &[]),
            body,
            body.len() as i64,
            now_ms,
            kind,
            meta,
        ],
    )?;
    Ok(Some(tx.last_insert_rowid()))
}

/// The DM remains in the normal history/retention pipeline after the pending
/// invite is consumed. Resolve the name against each reader's visible rooms
/// so history cannot disclose the name of a room they have since lost.
pub(crate) fn announce_voice_invite_in_tx(
    tx: &Transaction<'_>,
    dm: i64,
    inviter: i64,
    room: i64,
    invite_id: u64,
    now_ms: i64,
    expires_at_ms: i64,
) -> Result<i64> {
    let meta = json!({
        "invite_id": invite_id,
        "room_id": room,
        "expires_at_ms": expires_at_ms,
    });
    try_insert_system_row(
        tx,
        dm,
        Some(inviter),
        &format!("voice_invite:{invite_id}"),
        "sent a voice channel invitation",
        now_ms,
        "voice_invite",
        &meta.to_string(),
    )?
    .ok_or(super::Denied::InsufficientSpace)?;
    current_change_seq(tx, dm)
}

/// One go-live row per member and room in this window. A reconnect, a second
/// screen or a quick restart republishes inside it and updates that row.
pub const LIVE_EVENT_QUIET_MS: i64 = 5 * 60 * 1000;

/// Post the "went live" system row for `member_id` starting a stream in the
/// voice room `room_id`, and return the text channel that changed. `None`
/// when nothing changed: the room is gone or not voice, the member lacks
/// access, or history storage is full.
///
/// The last announcement per member and room is kept in its own table and
/// written in the same transaction as the row. Inside [`LIVE_EVENT_QUIET_MS`]
/// of it a new publication updates that row to describe the new stream; if the
/// row was deleted or purged in the meantime nothing is posted, so deleting
/// an announcement never re-arms it.
///
/// Where it lands: a private room keeps it in the room's own chat, so its
/// activity never shows in a public channel. A public room posts in the
/// server's default text channel (the lowest-numbered public, non-DM text
/// channel, #general on a new host) when the member can read it, otherwise in
/// the room's own chat. Join and leave rows are never posted.
pub fn announce_live(
    db: &mut Connection,
    member_id: i64,
    room_id: i64,
    start: &LiveStart,
    now_ms: i64,
) -> Result<Option<i64>> {
    announce_live_outside(db, member_id, room_id, start, now_ms, false)
}

/// [`announce_live`], except that with `room_has_own_row` (room previews on:
/// the room's chat gets its own `live` activity row, C6) a row that would
/// land in the room's own chat is not posted, so the room never shows two.
pub fn announce_live_outside(
    db: &mut Connection,
    member_id: i64,
    room_id: i64,
    start: &LiveStart,
    now_ms: i64,
    room_has_own_row: bool,
) -> Result<Option<i64>> {
    announce_live_outside_with_commit(
        db,
        member_id,
        room_id,
        start,
        now_ms,
        room_has_own_row,
        |tx, _events| {
            tx.commit()?;
            Ok(())
        },
    )
}

/// [`announce_live_outside`], committing through `on_commit` so the row's
/// `chat` event (and any expiry it carries) is published at its commit (WP6).
pub(crate) fn announce_live_outside_with_commit(
    db: &mut Connection,
    member_id: i64,
    room_id: i64,
    start: &LiveStart,
    now_ms: i64,
    room_has_own_row: bool,
    mut on_commit: impl FnMut(Transaction<'_>, CommittedEvents) -> Result<()>,
) -> Result<Option<i64>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(room_name) = tx
        .query_row(
            "SELECT name FROM channels WHERE id = ?1 AND kind = 'voice'",
            [room_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    if crate::accounts::require_channel(&tx, member_id, room_id, "voice").is_err() {
        return Ok(None);
    }
    let meta = json!({
        "room_id": room_id,
        "room_name": room_name,
        "track": start.track,
        "generation": start.generation,
        "codec": start.codec,
        "width": start.width,
        "height": start.height,
        "fps": start.fps,
    })
    .to_string();
    tx.execute(
        "DELETE FROM history_live_announcements WHERE announced_at_ms <= ?1",
        [now_ms - LIVE_EVENT_QUIET_MS],
    )?;
    let previous: Option<i64> = tx
        .query_row(
            "SELECT message_id FROM history_live_announcements WHERE member_id = ?1 AND room_id = ?2",
            params![member_id, room_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(message_id) = previous {
        // Inside the quiet window the existing row follows the replacement,
        // unless the room has since become less visible than the channel where
        // the earlier announcement was posted.
        let row: Option<(i64, Option<String>)> = tx
            .query_row(
                "SELECT channel_id, meta FROM history_messages
                 WHERE id = ?1 AND kind = 'live' AND author_id = ?2",
                params![message_id, member_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((channel, old)) = row else {
            return Ok(None);
        };
        if channel != room_id
            && !crate::accounts::permissions::can_announce_room_in(&tx, room_id, channel)?
        {
            return Ok(None);
        }
        // A legacy row in the room's own chat (posted before previews were
        // on) is left alone once the room has its own row: updating it
        // would put the new stream in the room's chat twice (WP14).
        if room_has_own_row && channel == room_id {
            return Ok(None);
        }
        if old.as_deref() == Some(meta.as_str()) {
            return Ok(None);
        }
        tx.execute(
            "UPDATE history_messages SET meta = ?1 WHERE id = ?2",
            params![&meta, message_id],
        )?;
        let change_seq = record_update(&tx, channel, message_id)?;
        on_commit(
            tx,
            CommittedEvents {
                expired: Vec::new(),
                write: Some(WriteEvent::Chat {
                    channel_id: channel,
                    change_seq,
                    clear_typing_author: None,
                    dm_route_qualified: false,
                }),
            },
        )?;
        return Ok(Some(channel));
    }
    let public_text = match first_public_text_channel(&tx)? {
        Some(cid) if crate::accounts::permissions::can_announce_room_in(&tx, room_id, cid)? => {
            Some(cid)
        }
        _ => None,
    };
    let target = public_text
        .filter(|&c| crate::accounts::require_chat_channel(&tx, member_id, c).is_ok())
        .unwrap_or(room_id);
    if room_has_own_row && target == room_id {
        return Ok(None);
    }

    let body = format!("went live in {room_name}");
    let client_message_id = format!("live:{room_id}:{}", random_hex_id()?);
    let Some(message_id) = try_insert_system_row(
        &tx,
        target,
        Some(member_id),
        &client_message_id,
        &body,
        now_ms,
        "live",
        &meta,
    )?
    else {
        return Ok(None);
    };
    tx.execute(
        "INSERT OR REPLACE INTO history_live_announcements (member_id, room_id, announced_at_ms, message_id)
         VALUES (?1, ?2, ?3, ?4)",
        params![member_id, room_id, now_ms, message_id],
    )?;
    let change_seq = current_change_seq(&tx, target)?;
    on_commit(
        tx,
        CommittedEvents {
            expired: Vec::new(),
            write: Some(WriteEvent::Chat {
                channel_id: target,
                change_seq,
                clear_typing_author: None,
                dm_route_qualified: false,
            }),
        },
    )?;
    Ok(Some(target))
}

/// Post the `"join"` event row for a member's first arrival to the first
/// public, non-DM text channel (`kind = 'text' AND private = 0`, lowest id),
/// and return that channel's id when a row was written.
/// Not used by the host (its join posts the row in the membership's own
/// transaction, [`announce_join_in_tx`]); kept for tools and tests.
///
/// Returns `Ok(None)` when no public text channel exists, the member cannot
/// read it, or the storage budget is full (skipping the row, never the join).
/// Join rows are event rows: they are not indexed for mentions, cannot be
/// edited, and are excluded from unread counts and `last_other_seq`.
pub fn announce_join(
    db: &mut Connection,
    member_id: i64,
    invited_by: Option<i64>,
    now_ms: i64,
) -> Result<Option<i64>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let posted = announce_join_in_tx(&tx, member_id, invited_by, now_ms)?;
    if posted.is_some() {
        tx.commit()?;
    }
    Ok(posted.map(|(channel, _)| channel))
}

/// Same as [`announce_join`], running inside an existing `BEGIN IMMEDIATE`
/// transaction so the product host can commit a new membership and its `"join"`
/// history row atomically in the shared SQLite store. Any SQLite error
/// propagates so the caller's transaction rolls back completely.
/// Returns the channel and its change cursor after the row (work package 6:
/// the `chat` event carries it once the transaction has committed).
pub(crate) fn announce_join_in_tx(
    tx: &Transaction<'_>,
    member_id: i64,
    invited_by: Option<i64>,
    now_ms: i64,
) -> Result<Option<(i64, i64)>> {
    let Some(target) = first_public_text_channel(tx)? else {
        return Ok(None);
    };
    // A member who may not read the channel gets no row (an intentional
    // skip); a database error is not a refusal and fails the join (WP14).
    if let Err(error) = crate::accounts::require_chat_channel(tx, member_id, target) {
        if error.downcast_ref::<rusqlite::Error>().is_some() {
            return Err(error);
        }
        return Ok(None);
    }
    let meta = json!({ "invited_by": invited_by }).to_string();
    let client_message_id = format!("join:{member_id}:{}", random_hex_id()?);
    if try_insert_system_row(
        tx,
        target,
        Some(member_id),
        &client_message_id,
        "joined",
        now_ms,
        "join",
        &meta,
    )?
    .is_none()
    {
        return Ok(None);
    }
    Ok(Some((target, current_change_seq(tx, target)?)))
}

/// One room activity row (UX work package 7, Host contract v3, C6): `live`
/// and `stream_end` per publication (`occupancy` is `track:generation`).
/// Since rc.8 joins and leaves are not written (owner feedback: they drowned
/// the room's chat); `voice_join` / `voice_leave` rows an older host wrote
/// stay in history and clients hide them.
#[derive(Debug, Clone)]
pub struct VoiceRow {
    pub room_id: i64,
    pub member_id: i64,
    pub occupancy: String,
    pub kind: &'static str,
    pub event: Value,
    /// When the occupancy or publication began, on the host's clock.
    pub started_at_ms: i64,
    pub now_ms: i64,
}

/// The table behind [`write_voice_row`]: the spans still open, one per
/// publication between its start row and its end row
/// (additive; written when room previews are on, i.e. unless
/// `NOISE_VOICE_PREVIEW=0`). The idempotency key lives in the row's own
/// message, so nothing outlives retention.
pub fn voice_activity_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE IF EXISTS voice_activity_rows;
         CREATE TABLE IF NOT EXISTS voice_activity_open (
            room_id INTEGER NOT NULL,
            member_id INTEGER NOT NULL,
            occupancy TEXT NOT NULL,
            kind TEXT NOT NULL,
            started_at_ms INTEGER NOT NULL,
            detail TEXT NOT NULL,
            PRIMARY KEY (room_id, member_id, occupancy, kind)
         ) WITHOUT ROWID;",
    )?;
    Ok(())
}

fn voice_row_text(kind: &str) -> &'static str {
    if kind == "live" { "went live" } else { "was live" }
}

/// Write one durable room activity row as the system (no author) in the
/// voice room's own chat. Exactly one row per (room, member, occupancy,
/// kind): the key is the message's own `client_message_id` (a system row's
/// `voice:kind:room:member:occupancy`), so a replay (a reconnect, a retry, a
/// restart) never writes a second one, and a row purged by retention leaves
/// nothing behind. A start row opens its span in `voice_activity_open`; an
/// end row is written only for a span its start row opened, and closes it.
/// At the storage limit nothing is written and no span opens. Returns
/// whether a row was written. The kind and the detail live in the message.
/// Only `live` and `stream_end` are written; any other kind writes nothing.
pub fn write_voice_row(db: &mut Connection, row: &VoiceRow) -> Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let written = insert_voice_row(&tx, row)?;
    tx.commit()?;
    Ok(written)
}

fn insert_voice_row(tx: &Transaction<'_>, row: &VoiceRow) -> Result<bool> {
    if !matches!(row.kind, "live" | "stream_end") {
        return Ok(false);
    }
    let ends = row.kind == "stream_end";
    if ends {
        let open = tx.execute(
            "DELETE FROM voice_activity_open
             WHERE room_id = ?1 AND member_id = ?2 AND occupancy = ?3 AND kind = 'live'",
            params![row.room_id, row.member_id, &row.occupancy],
        )?;
        if open == 0 {
            return Ok(false);
        }
    }
    let room: Option<String> = tx
        .query_row(
            "SELECT kind FROM channels WHERE id = ?1",
            [row.room_id],
            |r| r.get(0),
        )
        .optional()?;
    if room.as_deref() != Some("voice") {
        return Ok(false);
    }
    let client_message_id = format!(
        "voice:{}:{}:{}:{}",
        row.kind, row.room_id, row.member_id, row.occupancy
    );
    let written: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM history_messages
             WHERE channel_id = ?1 AND author_id IS NULL AND client_message_id = ?2)",
        params![row.room_id, &client_message_id],
        |r| r.get(0),
    )?;
    if written {
        return Ok(false);
    }
    let body = voice_row_text(row.kind);
    let meta = row.event.to_string();
    if try_insert_system_row(
        tx,
        row.room_id,
        None,
        &client_message_id,
        body,
        row.now_ms,
        row.kind,
        &meta,
    )?
    .is_none()
    {
        return Ok(false);
    }
    if !ends {
        tx.execute(
            "INSERT OR REPLACE INTO voice_activity_open
                (room_id, member_id, occupancy, kind, started_at_ms, detail)
             VALUES (?1, ?2, ?3, 'live', ?4, ?5)",
            params![
                row.room_id,
                row.member_id,
                &row.occupancy,
                row.started_at_ms,
                row.event.to_string(),
            ],
        )?;
    }
    Ok(true)
}

/// Close every span still open with its end row at `now_ms` (never before
/// the span's start). A clean stop calls it with the moment it stops; a host
/// start calls it for spans an unexpected termination left open, with the
/// start as the end (the recovery approximation: the host has no record of
/// when it died). A voice span an older host left open closes without a
/// row. Returns the rooms that changed.
pub fn close_open_voice_activity(db: &mut Connection, now_ms: i64) -> Result<Vec<i64>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let open: Vec<(i64, i64, String, i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT room_id, member_id, occupancy, started_at_ms, detail
             FROM voice_activity_open
             WHERE kind = 'live'
             ORDER BY room_id, member_id, started_at_ms, occupancy",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut rooms = Vec::new();
    for (room_id, member_id, occupancy, started_at_ms, detail) in open {
        let detail: Value = serde_json::from_str(&detail).unwrap_or(Value::Null);
        let ended = now_ms.max(started_at_ms);
        let row = VoiceRow {
            room_id,
            member_id,
            occupancy,
            kind: "stream_end",
            event: json!({"member_id": member_id, "track": detail["track"],
                "generation": detail["generation"], "started_at_ms": started_at_ms,
                "ended_at_ms": ended, "duration_ms": ended - started_at_ms}),
            started_at_ms,
            now_ms,
        };
        if insert_voice_row(&tx, &row)? {
            rooms.push(room_id);
        }
    }
    tx.execute("DELETE FROM voice_activity_open", [])?;
    tx.commit()?;
    rooms.sort_unstable();
    rooms.dedup();
    Ok(rooms)
}
