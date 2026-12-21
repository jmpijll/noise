use std::collections::BTreeSet;

use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use noise_relay::{cross_dm, health::hex as hex_lower, identity};
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Minimal test harness implementing the exact `crate::accounts` contract required by
/// `src/history.rs`:
/// - `members(id INTEGER PRIMARY KEY)`
/// - `channels(id INTEGER PRIMARY KEY)`
/// - `authenticate(&Connection, &str) -> Result<i64>`
/// - `require_channel(&Connection, member: i64, channel: i64, kind: &str) -> Result<()>`
mod accounts {
    use anyhow::{Result, anyhow};
    use rusqlite::{Connection, OptionalExtension, params};

    pub fn schema(db: &Connection) -> Result<()> {
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS members (
                id INTEGER PRIMARY KEY,
                removed INTEGER NOT NULL DEFAULT 0,
                name TEXT NOT NULL DEFAULT '',
                joined_ms INTEGER NOT NULL DEFAULT 0,
                moderator INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE
            );
            CREATE TABLE IF NOT EXISTS channels (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL DEFAULT 'room',
                kind TEXT NOT NULL CHECK (kind IN ('text', 'voice')),
                private INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS dm_channels (
                channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
                member_a INTEGER NOT NULL DEFAULT 0,
                member_b INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS channel_access (
                channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
                PRIMARY KEY (channel_id, member_id)
            );
            ",
        )?;
        Ok(())
    }

    pub fn add_member(db: &Connection, id: i64, token: &str) -> Result<()> {
        db.execute("INSERT INTO members (id, removed) VALUES (?1, 0)", [id])?;
        db.execute(
            "INSERT INTO sessions (token, member_id) VALUES (?1, ?2)",
            params![token, id],
        )?;
        Ok(())
    }

    pub fn remove_member(db: &Connection, id: i64) -> Result<()> {
        db.execute("UPDATE members SET removed = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn add_channel(db: &Connection, id: i64, kind: &str, private: bool) -> Result<()> {
        db.execute(
            "INSERT INTO channels (id, kind, private) VALUES (?1, ?2, ?3)",
            params![id, kind, i64::from(private)],
        )?;
        Ok(())
    }

    pub fn grant_channel(db: &Connection, channel_id: i64, member_id: i64) -> Result<()> {
        db.execute(
            "INSERT OR IGNORE INTO channel_access (channel_id, member_id) VALUES (?1, ?2)",
            params![channel_id, member_id],
        )?;
        Ok(())
    }

    pub fn revoke_channel(db: &Connection, channel_id: i64, member_id: i64) -> Result<()> {
        db.execute(
            "DELETE FROM channel_access WHERE channel_id = ?1 AND member_id = ?2",
            params![channel_id, member_id],
        )?;
        Ok(())
    }

    pub fn authenticate(db: &Connection, token: &str) -> Result<i64> {
        let member_id: Option<i64> = db
            .query_row(
                "SELECT s.member_id
                 FROM sessions s
                 JOIN members m ON m.id = s.member_id
                 WHERE s.token = ?1 AND m.removed = 0",
                [token],
                |r| r.get(0),
            )
            .optional()?;
        member_id.ok_or_else(|| anyhow!("unauthenticated"))
    }

    pub fn require_channel(db: &Connection, member: i64, channel: i64, kind: &str) -> Result<()> {
        require_channel_in(db, member, channel, &[kind])
    }

    pub const PERM_SEND_MESSAGES: u64 = 1 << 1;

    pub mod permissions {
        use anyhow::Result;
        use rusqlite::{Connection, OptionalExtension};

        pub fn everyone_can_view_channel(db: &Connection, channel_id: i64) -> Result<bool> {
            Ok(db
                .query_row(
                    "SELECT private = 0 FROM channels WHERE id = ?1",
                    [channel_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(false))
        }

        pub fn can_announce_room_in(
            db: &Connection,
            room_id: i64,
            _target_channel: i64,
        ) -> Result<bool> {
            everyone_can_view_channel(db, room_id)
        }
    }

    pub fn require_chat_channel(db: &Connection, member: i64, channel: i64) -> Result<()> {
        require_channel_in(db, member, channel, &["text", "voice"])
    }

    pub fn require_chat_permission(
        db: &Connection,
        member: i64,
        channel: i64,
        _perm: u64,
    ) -> Result<()> {
        require_chat_channel(db, member, channel)
    }

    pub fn can_manage_messages(db: &Connection, member: i64, _channel: i64) -> Result<bool> {
        is_moderator_or_owner(db, member)
    }

    fn require_channel_in(db: &Connection, member: i64, channel: i64, allowed: &[&str]) -> Result<()> {
        let Some((actual_kind, private)) = db
            .query_row(
                "SELECT kind, private FROM channels WHERE id = ?1",
                [channel],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?
        else {
            return Err(anyhow!("not_found"));
        };
        if !allowed.contains(&actual_kind.as_str()) {
            return Err(anyhow!("not_found"));
        }
        let active: bool = db
            .query_row(
                "SELECT removed = 0 FROM members WHERE id = ?1",
                [member],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !active {
            return Err(anyhow!("unauthenticated"));
        }
        if let Some((a, b)) = db
            .query_row(
                "SELECT member_a, member_b FROM dm_channels WHERE channel_id = ?1",
                [channel],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
        {
            if member != a && member != b {
                return Err(anyhow!("forbidden"));
            }
            return Ok(());
        }
        if private {
            let allowed: Option<i64> = db
                .query_row(
                    "SELECT 1 FROM channel_access WHERE channel_id = ?1 AND member_id = ?2",
                    params![channel, member],
                    |r| r.get(0),
                )
                .optional()?;
            if allowed.is_none() {
                return Err(anyhow!("forbidden"));
            }
        }
        Ok(())
    }

    pub fn is_moderator_or_owner(db: &Connection, member: i64) -> Result<bool> {
        Ok(db
            .query_row(
                "SELECT moderator != 0 FROM members WHERE id = ?1 AND removed = 0",
                [member],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    pub fn set_moderator(db: &Connection, id: i64, moderator: bool) -> Result<()> {
        db.execute(
            "UPDATE members SET moderator = ?2 WHERE id = ?1",
            params![id, i64::from(moderator)],
        )?;
        Ok(())
    }

    pub fn add_dm(db: &Connection, channel_id: i64, a: i64, b: i64) -> Result<()> {
        db.execute(
            "INSERT INTO channels (id, kind, private) VALUES (?1, 'text', 1)",
            [channel_id],
        )?;
        db.execute(
            "INSERT INTO dm_channels (channel_id, member_a, member_b) VALUES (?1, ?2, ?3)",
            params![channel_id, a, b],
        )?;
        Ok(())
    }

    pub fn set_name(db: &Connection, id: i64, name: &str) -> Result<()> {
        db.execute("UPDATE members SET name = ?2 WHERE id = ?1", params![id, name])?;
        Ok(())
    }

    pub fn set_joined_ms(db: &Connection, id: i64, joined_ms: i64) -> Result<()> {
        db.execute(
            "UPDATE members SET joined_ms = ?2 WHERE id = ?1",
            params![id, joined_ms],
        )?;
        Ok(())
    }

    pub fn readable_chat_channels(
        db: &Connection,
        member: i64,
        channels: &[i64],
    ) -> Result<std::collections::HashSet<i64>> {
        Ok(channels
            .iter()
            .copied()
            .filter(|&c| require_chat_channel(db, member, c).is_ok())
            .collect())
    }

    pub fn readable_chat_channel_ids(db: &Connection, member: i64) -> Result<Vec<i64>> {
        let mut stmt = db.prepare("SELECT id FROM channels ORDER BY id")?;
        let ids: Vec<i64> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids
            .into_iter()
            .filter(|&c| require_chat_channel(db, member, c).is_ok())
            .collect())
    }

    pub fn member_names(db: &Connection) -> Result<Vec<(i64, String)>> {
        let mut stmt =
            db.prepare("SELECT id, name FROM members WHERE removed = 0 AND name <> '' ORDER BY id")?;
        let names = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(names)
    }

    pub fn member_joined_ms(db: &Connection, member: i64) -> Result<i64> {
        Ok(db
            .query_row("SELECT joined_ms FROM members WHERE id = ?1", [member], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or(0))
    }
}

#[path = "../src/mentions.rs"]
mod mentions;

// Through a directory module, so `history`'s and `search`'s own submodules
// resolve to src/history/*.rs and src/search/*.rs as they do in the library.
#[path = "../src/"]
#[allow(dead_code, unused_imports)] // The library's history and search: these tests use only part of them.
mod src_modules {
    pub mod history;
    pub mod search;
}
use src_modules::{history, search};

use history::{
    Command, ConfigUpdate, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_TOTAL_BYTES, DEFAULT_SYNC_LIMIT,
    DEFAULT_UPLOAD_TTL_SECS, DEFAULT_WARNING_THRESHOLD_PERCENT, Denied,
    MAX_ATTACHMENTS_PER_MESSAGE, MAX_CHUNK_BYTES, MAX_MESSAGE_BODY_BYTES, MAX_RESPONSE_JSON_BYTES,
    MAX_SYNC_LIMIT, MAX_WIRE_JSON_BYTES, OUTER_ENVELOPE_RESERVE_BYTES,
};

fn setup_db() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    accounts::schema(&db)?;
    history::schema(&db)?;
    // Calling schema twice must be idempotent.
    history::schema(&db)?;
    accounts::add_channel(&db, 1, "text", false)?;
    accounts::add_channel(&db, 2, "voice", false)?;
    accounts::add_channel(&db, 3, "text", true)?;
    accounts::add_member(&db, 10, "tok-alice")?;
    accounts::add_member(&db, 20, "tok-bob")?;
    accounts::add_member(&db, 30, "tok-charlie")?;
    accounts::grant_channel(&db, 3, 10)?;
    accounts::grant_channel(&db, 3, 20)?;
    accounts::set_name(&db, 10, "Alice")?;
    accounts::set_name(&db, 20, "Bob")?;
    accounts::set_name(&db, 30, "Charlie")?;
    Ok(db)
}

#[test]
fn history_sync_reads_committed_messages_while_a_writer_is_active() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("history.sqlite");
    let mut writer = Connection::open(&path)?;
    writer.pragma_update(None, "journal_mode", "WAL")?;
    accounts::schema(&writer)?;
    history::schema(&writer)?;
    accounts::add_channel(&writer, 1, "text", false)?;
    accounts::add_member(&writer, 10, "reader")?;
    run(
        &mut writer,
        Some("reader"),
        json!({"op":"send_message","channel_id":1,"client_message_id":"first","body":"committed"}),
    )?;
    let mut reader = Connection::open(path)?;
    reader.busy_timeout(std::time::Duration::ZERO)?;
    let _writing = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let page = run(
        &mut reader,
        Some("reader"),
        json!({"op":"sync","channel_id":1}),
    )?;
    assert_eq!(page["messages"][0]["body"], "committed");
    Ok(())
}

#[test]
fn quota_migration_preserves_existing_payload_and_staged_reservations() -> Result<()> {
    let mut db = setup_db()?;
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"send_message","channel_id":1,"client_message_id":"m","body":"hello"}),
    )?;
    let upload = run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"start_upload","channel_id":1,"filename":"notes.txt","content_type":"text/plain","size_bytes":12}),
    )?;
    // Represent an earlier database with real data and no quota counter.
    db.execute_batch("DROP TABLE history_usage")?;
    history::schema(&db)?;
    history::schema(&db)?;
    let policy = run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"get_policy","channel_id":1}),
    )?;
    assert_eq!(policy["policy"]["used_bytes"], 5);
    assert_eq!(policy["policy"]["reserved_bytes"], 12);
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"abort_upload","channel_id":1,"upload_id":upload["upload_id"]}),
    )?;
    let (used, reserved): (i64, i64) =
        db.query_row("SELECT committed,reserved FROM history_usage", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    assert_eq!((used, reserved), (5, 0));
    Ok(())
}

fn run(db: &mut Connection, session: Option<&str>, wire: Value) -> Result<Value> {
    let raw = serde_json::to_vec(&wire)?;
    assert!(
        raw.len() <= MAX_WIRE_JSON_BYTES,
        "test request exceeded 128 KiB wire cap: {}",
        raw.len()
    );
    let cmd: Command = serde_json::from_slice(&raw)?;
    let resp = history::execute(db, session, cmd)?;
    let resp_bytes = serde_json::to_vec(&resp)?;
    assert!(
        resp_bytes.len() <= MAX_RESPONSE_JSON_BYTES,
        "response exceeded 128 KiB - 64B reserve cap: {} > {}",
        resp_bytes.len(),
        MAX_RESPONSE_JSON_BYTES,
    );
    Ok(resp)
}

fn sha256_hex(data: &[u8]) -> String {
    let d = digest(&SHA256, data);
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

#[allow(clippy::too_many_arguments)]
fn upload_all_chunks(
    db: &mut Connection,
    session: &str,
    channel_id: i64,
    filename: &str,
    content_type: &str,
    data: &[u8],
    inline: bool,
    chunk_size: usize,
) -> Result<String> {
    let start = run(
        db,
        Some(session),
        json!({
            "op": "start_upload",
            "channel_id": channel_id,
            "filename": filename,
            "content_type": content_type,
            "size_bytes": data.len(),
            "sha256": sha256_hex(data),
            "inline": inline,
            "width": if inline { Some(1280) } else { None::<u32> },
            "height": if inline { Some(720) } else { None::<u32> },
        }),
    )?;
    let upload_id = start["upload_id"].as_str().unwrap().to_string();
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + chunk_size).min(data.len());
        let chunk = &data[offset..end];
        let res = run(
            db,
            Some(session),
            json!({
                "op": "upload_chunk",
                "channel_id": channel_id,
                "upload_id": upload_id,
                "offset": offset,
                "data_b64": BASE64.encode(chunk),
            }),
        )?;
        assert_eq!(res["received_bytes"].as_u64(), Some(end as u64));
        offset = end;
    }
    Ok(upload_id)
}

fn download_all_chunks(
    db: &mut Connection,
    session: &str,
    channel_id: i64,
    attachment_id: &str,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut offset = 0u64;
    loop {
        let mut req = json!({
            "op": "download_chunk",
            "channel_id": channel_id,
            "attachment_id": attachment_id,
            "offset": offset,
        });
        if let Some(mb) = max_bytes {
            req["max_bytes"] = json!(mb);
        }
        let res = run(db, Some(session), req)?;
        let chunk = BASE64.decode(res["data_b64"].as_str().unwrap())?;
        assert_eq!(chunk.len() as u64, res["length"].as_u64().unwrap());
        out.extend_from_slice(&chunk);
        offset = res["next_offset"].as_u64().unwrap();
        if res["eof"].as_bool().unwrap() {
            assert_eq!(out.len() as u64, res["total_size"].as_u64().unwrap());
            assert_eq!(sha256_hex(&out), res["sha256"].as_str().unwrap());
            break;
        }
    }
    Ok(out)
}

#[test]
fn wire_deserialization_rejects_unknown_fields_and_ops() -> Result<()> {
    let err = serde_json::from_value::<Command>(json!({
        "op": "send_message",
        "channel_id": 1,
        "client_message_id": "m1",
        "body": "hi",
        "extra_field": true,
    }))
    .unwrap_err();
    assert!(err.to_string().contains("unknown field"));

    let err = serde_json::from_value::<Command>(json!({
        "op": "configure",
        "max_total_bytes": 1,
    }))
    .unwrap_err();
    assert!(err.to_string().contains("unknown variant"));

    // Verify exported constants are consistent with defaults.
    const {
        assert!(MAX_WIRE_JSON_BYTES == 128 * 1024);
        assert!(OUTER_ENVELOPE_RESERVE_BYTES == 64);
        assert!(MAX_RESPONSE_JSON_BYTES == MAX_WIRE_JSON_BYTES - OUTER_ENVELOPE_RESERVE_BYTES);
        assert!(MAX_CHUNK_BYTES == 64 * 1024);
        assert!(MAX_MESSAGE_BODY_BYTES < MAX_WIRE_JSON_BYTES);
        assert!(MAX_ATTACHMENTS_PER_MESSAGE > 0);
        assert!(DEFAULT_SYNC_LIMIT <= MAX_SYNC_LIMIT);
        assert!(DEFAULT_MAX_FILE_BYTES <= DEFAULT_MAX_TOTAL_BYTES);
        assert!(DEFAULT_UPLOAD_TTL_SECS > 0);
        assert!(DEFAULT_WARNING_THRESHOLD_PERCENT >= 1 && DEFAULT_WARNING_THRESHOLD_PERCENT <= 100);
    }
    Ok(())
}

#[test]
fn replay_idempotency_after_lost_ack_text_and_attachments() -> Result<()> {
    let mut db = setup_db()?;

    // 1. Text-only send + receipt lookup + replay.
    let first = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "msg-001",
            "body": "hello world",
        }),
    )?;
    assert_eq!(first["deduplicated"], false);
    let msg_id = first["message"]["message_id"].as_i64().unwrap();
    let seq = first["message"]["seq"].as_i64().unwrap();
    assert_eq!(seq, 1);

    let receipt = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "get_receipt",
            "channel_id": 1,
            "client_message_id": "msg-001",
        }),
    )?;
    assert_eq!(receipt["status"], "delivered");
    assert_eq!(receipt["message"]["message_id"], msg_id);
    assert_eq!(receipt["message"]["seq"], seq);

    let replay = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "msg-001",
            "body": "hello world",
        }),
    )?;
    assert_eq!(replay["deduplicated"], true);
    assert_eq!(replay["message"]["message_id"], msg_id);
    assert_eq!(replay["message"]["seq"], seq);

    // Conflicting replay with different body must be rejected.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "msg-001",
            "body": "different text",
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("client_message_id_mismatch"))
    );

    // Same client_message_id by a different author does NOT collide.
    let bob_msg = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "msg-001",
            "body": "bob's own msg",
        }),
    )?;
    assert_eq!(bob_msg["deduplicated"], false);
    assert_eq!(bob_msg["message"]["seq"], 2);

    // 2. Attachment upload with start_upload + upload_chunk idempotent retries + atomic commit replay.
    let payload: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    let start1 = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "client_upload_id": "up-client-1",
            "filename": "screenshot.png",
            "content_type": "image/png",
            "size_bytes": payload.len(),
            "sha256": sha256_hex(&payload),
            "inline": true,
            "width": 1920,
            "height": 1080,
        }),
    )?;
    assert_eq!(start1["deduplicated"], false);
    let upload_id = start1["upload_id"].as_str().unwrap().to_string();

    // Retry start_upload with same client_upload_id -> deduplicated without doubling reservation.
    let start2 = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "client_upload_id": "up-client-1",
            "filename": "screenshot.png",
            "content_type": "image/png",
            "size_bytes": payload.len(),
            "sha256": sha256_hex(&payload),
            "inline": true,
            "width": 1920,
            "height": 1080,
        }),
    )?;
    assert_eq!(start2["deduplicated"], true);
    assert_eq!(start2["upload_id"], upload_id);
    assert_eq!(
        start2["storage"]["reserved_bytes"].as_u64(),
        Some(payload.len() as u64)
    );

    // Upload chunk 0, then replay chunk 0 with exact bytes (idempotent), then corrupted bytes (error).
    let c0 = &payload[..65_536];
    let r0 = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": upload_id,
            "offset": 0,
            "data_b64": BASE64.encode(c0),
        }),
    )?;
    assert_eq!(r0["deduplicated"], false);

    let r0_dup = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": upload_id,
            "offset": 0,
            "data_b64": BASE64.encode(c0),
        }),
    )?;
    assert_eq!(r0_dup["deduplicated"], true);

    let mut bad_c0 = c0.to_vec();
    bad_c0[0] ^= 0xff;
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": upload_id,
            "offset": 0,
            "data_b64": BASE64.encode(&bad_c0),
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("chunk_mismatch"))
    );

    // Skipping ahead out-of-order must fail.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": upload_id,
            "offset": 131_072,
            "data_b64": BASE64.encode(&payload[131_072..]),
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("unexpected_offset"))
    );

    // Finish remaining chunks.
    run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": upload_id,
            "offset": 65_536,
            "data_b64": BASE64.encode(&payload[65_536..131_072]),
        }),
    )?;
    let last_chunk = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": upload_id,
            "offset": 131_072,
            "data_b64": BASE64.encode(&payload[131_072..]),
        }),
    )?;
    assert_eq!(last_chunk["complete"], true);

    // Commit message with attachment, then replay send_message after simulated lost ACK.
    let sent = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "msg-img-1",
            "body": "",
            "upload_ids": [upload_id],
        }),
    )?;
    assert_eq!(sent["deduplicated"], false);
    assert_eq!(sent["storage"]["reserved_bytes"], 0);
    let att_id = sent["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let sent_replay = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "msg-img-1",
            "body": "",
            "upload_ids": [upload_id],
        }),
    )?;
    assert_eq!(sent_replay["deduplicated"], true);
    assert_eq!(
        sent_replay["message"]["message_id"],
        sent["message"]["message_id"]
    );
    assert_eq!(
        sent_replay["message"]["attachments"][0]["attachment_id"],
        att_id
    );

    // Cannot reuse the already-committed upload in a brand new message.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "msg-img-2",
            "body": "reuse attempt",
            "upload_ids": [upload_id],
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("upload_already_committed"))
    );

    // Download in uneven chunks (e.g. 20 KiB) and verify exact byte fidelity.
    let downloaded = download_all_chunks(&mut db, "tok-bob", 1, &att_id, Some(20_000))?;
    assert_eq!(downloaded, payload);

    // Nonexistent receipt reports not_found.
    let missing = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "get_receipt",
            "channel_id": 1,
            "client_message_id": "never-sent",
        }),
    )?;
    assert_eq!(missing["status"], "not_found");

    Ok(())
}

#[test]
fn interleaving_commit_order_pagination_and_128kib_wire_cap() -> Result<()> {
    let mut db = setup_db()?;

    // Alice starts a staged upload (not yet committed).
    let file_data = b"interleaved binary payload 0123456789";
    let start = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "savegame.bin",
            "content_type": "application/octet-stream",
            "size_bytes": file_data.len(),
            "sha256": sha256_hex(file_data),
        }),
    )?;
    let upload_id = start["upload_id"].as_str().unwrap().to_string();

    // Bob posts two messages while Alice is still uploading.
    let m1 = run(
        &mut db,
        Some("tok-bob"),
        json!({ "op": "send_message", "channel_id": 1, "client_message_id": "b1", "body": "first" }),
    )?;
    let m2 = run(
        &mut db,
        Some("tok-bob"),
        json!({ "op": "send_message", "channel_id": 1, "client_message_id": "b2", "body": "second" }),
    )?;
    assert_eq!(m1["message"]["seq"], 1);
    assert_eq!(m2["message"]["seq"], 2);

    // Sync before Alice commits must NOT reveal the uncommitted upload.
    let sync_before = run(
        &mut db,
        Some("tok-charlie"),
        json!({ "op": "sync", "channel_id": 1 }),
    )?;
    assert_eq!(sync_before["messages"].as_array().unwrap().len(), 2);

    // Alice finishes upload and commits -> gets server-assigned seq 3 (commit order, not start order).
    run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": upload_id,
            "offset": 0,
            "data_b64": BASE64.encode(file_data),
        }),
    )?;
    let m3 = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "a1",
            "body": "third with file",
            "upload_ids": [upload_id],
        }),
    )?;
    assert_eq!(m3["message"]["seq"], 3);

    // Separate channel has independent sequence numbering starting at 1.
    let ch3_m1 = run(
        &mut db,
        Some("tok-alice"),
        json!({ "op": "send_message", "channel_id": 3, "client_message_id": "a1", "body": "private 1" }),
    )?;
    assert_eq!(ch3_m1["message"]["seq"], 1);

    // Post 10 large messages (~24 KiB each = ~240 KiB total) to test dynamic 128 KiB wire cap.
    let big_body = "x".repeat(24 * 1024);
    for i in 0..10 {
        run(
            &mut db,
            Some("tok-bob"),
            json!({
                "op": "send_message",
                "channel_id": 1,
                "client_message_id": format!("big-{i}"),
                "body": big_body,
            }),
        )?;
    }

    // Forward paginate all 13 messages in channel 1 with limit=50; response must split under 128 KiB.
    let mut collected_seqs = Vec::new();
    let mut after_seq: Option<i64> = None;
    let mut pages = 0usize;
    loop {
        pages += 1;
        let page = run(
            &mut db,
            Some("tok-charlie"),
            json!({
                "op": "sync",
                "channel_id": 1,
                "after_seq": after_seq,
                "limit": 50,
            }),
        )?;
        let msgs = page["messages"].as_array().unwrap();
        assert!(!msgs.is_empty());
        for m in msgs {
            collected_seqs.push(m["seq"].as_i64().unwrap());
        }
        if !page["has_more"].as_bool().unwrap() {
            break;
        }
        after_seq = page["next_after_seq"].as_i64();
        assert!(after_seq.is_some());
    }
    assert!(
        pages >= 2,
        "expected multiple pages due to 128 KiB wire cap"
    );
    assert_eq!(collected_seqs, (1..=13).collect::<Vec<i64>>());

    // Backward paginate from seq 14 -> must also respect 128 KiB cap with zero gaps.
    let mut back_seqs = Vec::new();
    let mut before_seq: Option<i64> = Some(14);
    loop {
        let page = run(
            &mut db,
            Some("tok-charlie"),
            json!({
                "op": "sync",
                "channel_id": 1,
                "before_seq": before_seq,
                "limit": 50,
            }),
        )?;
        let msgs = page["messages"].as_array().unwrap();
        assert!(!msgs.is_empty());
        // Within each page, messages are in ascending server order.
        let page_seqs: Vec<i64> = msgs.iter().map(|m| m["seq"].as_i64().unwrap()).collect();
        let mut sorted = page_seqs.clone();
        sorted.sort_unstable();
        assert_eq!(page_seqs, sorted);
        back_seqs.extend(page_seqs);
        if !page["has_more"].as_bool().unwrap() {
            break;
        }
        before_seq = page["next_before_seq"].as_i64();
        assert!(before_seq.is_some());
    }
    let unique: BTreeSet<i64> = back_seqs.iter().copied().collect();
    assert_eq!(unique.len(), 13);
    assert_eq!(back_seqs.len(), 13);

    Ok(())
}

#[test]
fn atomic_multi_attachment_scoping_and_validation() -> Result<()> {
    let mut db = setup_db()?;

    // General 0-byte file succeeds; 0-byte inline image fails.
    let zero_up = upload_all_chunks(
        &mut db,
        "tok-alice",
        1,
        "empty.txt",
        "text/plain",
        b"",
        false,
        MAX_CHUNK_BYTES,
    )?;
    let zero_msg = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "zero-file",
            "upload_ids": [zero_up],
        }),
    )?;
    let zero_att = zero_msg["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .unwrap();
    assert_eq!(
        download_all_chunks(&mut db, "tok-bob", 1, zero_att, None)?,
        b""
    );

    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "empty.png",
            "content_type": "image/png",
            "size_bytes": 0,
            "inline": true,
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::InvalidInput("empty_inline_image"))
    );

    // SVG cannot be marked inline (XSS risk), but works as general file attachment.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "icon.svg",
            "content_type": "image/svg+xml",
            "size_bytes": 12,
            "inline": true,
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::InvalidInput("inline_content_type"))
    );

    // Actor & channel scoping: Alice stages an upload in channel 1.
    let alice_bytes = b"alice private draft bytes";
    let alice_up = upload_all_chunks(
        &mut db,
        "tok-alice",
        1,
        "draft.bin",
        "application/octet-stream",
        alice_bytes,
        false,
        10,
    )?;

    // Bob (even with access to channel 1) cannot commit or abort Alice's upload.
    assert!(
        run(
            &mut db,
            Some("tok-bob"),
            json!({
                "op": "send_message",
                "channel_id": 1,
                "client_message_id": "steal",
                "upload_ids": [alice_up],
            }),
        )
        .is_err()
    );
    let bob_abort = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "abort_upload",
            "channel_id": 1,
            "upload_id": alice_up,
        }),
    )?;
    assert_eq!(bob_abort["aborted"], false);

    // Alice cannot commit her channel-1 upload into channel 3.
    assert!(
        run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "send_message",
                "channel_id": 3,
                "client_message_id": "cross-channel",
                "upload_ids": [alice_up],
            }),
        )
        .is_err()
    );

    // Uncommitted upload cannot be downloaded.
    assert!(
        run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "download_chunk",
                "channel_id": 1,
                "attachment_id": alice_up,
            }),
        )
        .is_err()
    );

    // Atomicity: second upload is incomplete -> whole send_message rolls back, alice_up stays staging.
    let partial_start = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "part2.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 100,
        }),
    )?;
    let partial_up = partial_start["upload_id"].as_str().unwrap().to_string();

    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "atomic-1",
            "body": "both files",
            "upload_ids": [alice_up, partial_up],
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("upload_incomplete"))
    );

    // No message was committed.
    let receipt = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "get_receipt",
            "channel_id": 1,
            "client_message_id": "atomic-1",
        }),
    )?;
    assert_eq!(receipt["status"], "not_found");

    // Duplicate upload_id in one send_message is rejected.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "dup-att",
            "upload_ids": [alice_up, alice_up],
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::InvalidInput("duplicate_upload_id"))
    );

    // SHA-256 mismatch rejects commit atomically.
    let bad_hash_start = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "corrupt.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 4,
            "sha256": "0".repeat(64),
        }),
    )?;
    let bad_hash_up = bad_hash_start["upload_id"].as_str().unwrap().to_string();
    run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": bad_hash_up,
            "offset": 0,
            "data_b64": BASE64.encode(b"abcd"),
        }),
    )?;
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "bad-sha",
            "upload_ids": [alice_up, bad_hash_up],
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("sha256_mismatch"))
    );
    // Uploaded bytes and the expected digest are immutable. Reclaim just the
    // irreparable file, so retrying the other files still works.
    let remaining_bad: i64 = db.query_row(
        "SELECT count(*) FROM history_uploads WHERE id=?",
        [&bad_hash_up],
        |r| r.get(0),
    )?;
    assert_eq!(remaining_bad, 0);
    let remaining_reserved: u64 =
        db.query_row("SELECT reserved FROM history_usage", [], |r| r.get(0))?;
    assert_eq!(
        remaining_reserved + 4,
        bad_hash_start["storage"]["reserved_bytes"]
            .as_u64()
            .unwrap()
    );

    // Finish partial_up and now commit both uploads atomically!
    let p2_bytes = vec![42u8; 100];
    run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": partial_up,
            "offset": 0,
            "data_b64": BASE64.encode(&p2_bytes),
        }),
    )?;
    let committed = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "atomic-1",
            "body": "both files",
            "upload_ids": [alice_up, partial_up],
        }),
    )?;
    assert_eq!(
        committed["message"]["attachments"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    Ok(())
}

#[test]
fn limits_concurrent_reservations_preserve_history_and_reclaim_stale() -> Result<()> {
    let mut db = setup_db()?;

    // Configure tight host limits: per-file 600 B, total 1000 B, warning at 80%.
    let policy = history::configure(
        &mut db,
        ConfigUpdate {
            max_file_bytes: Some(600),
            max_total_bytes: Some(1000),
            upload_ttl_secs: Some(60),
            warning_threshold_percent: Some(80),
            ..Default::default()
        },
    )?;
    assert_eq!(policy.max_file_bytes, 600);
    assert_eq!(
        history::operator_policy(&mut db)?.max_total_bytes,
        policy.max_total_bytes
    );
    assert_eq!(policy.max_total_bytes, 1000);
    assert_eq!(policy.retention_secs, None);
    assert!(!policy.storage_warning);

    // Per-file limit rejects 601 bytes.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "too-big.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 601,
        }),
    )
    .unwrap_err();
    assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::FileTooLarge));

    // Alice reserves 600 bytes (60% of 1000).
    let up_a = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "a.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 600,
        }),
    )?;
    let up_a_id = up_a["upload_id"].as_str().unwrap().to_string();
    assert_eq!(up_a["storage"]["reserved_bytes"], 600);
    assert_eq!(up_a["storage"]["storage_warning"], false);

    // Concurrent upload by Bob for 500 bytes fails (600 + 500 > 1000).
    let err = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "b.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 500,
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::InsufficientSpace)
    );

    // Meanwhile, a 250-byte text message from Bob still fits (600 + 250 = 850 <= 1000)
    // and triggers the 80% host storage warning!
    let text_ok = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "fits-1",
            "body": "a".repeat(250),
        }),
    )?;
    assert_eq!(text_ok["storage"]["used_bytes"], 250);
    assert_eq!(text_ok["storage"]["reserved_bytes"], 600);
    assert_eq!(text_ok["storage"]["storage_warning"], true);

    // Aborting Alice's upload releases 600 bytes immediately -> Bob's 500-byte upload now succeeds!
    let aborted = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "abort_upload",
            "channel_id": 1,
            "upload_id": up_a_id,
        }),
    )?;
    assert_eq!(aborted["aborted"], true);
    assert_eq!(aborted["released_bytes"], 600);
    assert_eq!(aborted["storage"]["reserved_bytes"], 0);

    let bob_bytes = vec![7u8; 500];
    let bob_up = upload_all_chunks(
        &mut db,
        "tok-bob",
        1,
        "b.bin",
        "application/octet-stream",
        &bob_bytes,
        false,
        256,
    )?;
    let bob_committed = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "bob-file",
            "body": "ok",
            "upload_ids": [bob_up],
        }),
    )?;
    let bob_att_id = bob_committed["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .unwrap()
        .to_string();
    // Used = 250 (fits-1) + 2 ("ok") + 500 (b.bin) = 752.
    assert_eq!(bob_committed["storage"]["used_bytes"], 752);

    // Stale staging reclamation: Charlie starts a 200-byte upload, uploads 100 bytes, then goes stale.
    let stale_up = run(
        &mut db,
        Some("tok-charlie"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "stale.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 200,
        }),
    )?;
    let stale_id = stale_up["upload_id"].as_str().unwrap().to_string();
    run(
        &mut db,
        Some("tok-charlie"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": stale_id,
            "offset": 0,
            "data_b64": BASE64.encode([9u8; 100]),
        }),
    )?;
    // Currently 752 + 200 = 952 -> a 100-byte upload fails.
    assert!(
        run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "start_upload",
                "channel_id": 1,
                "filename": "c.bin",
                "content_type": "application/octet-stream",
                "size_bytes": 100,
            }),
        )
        .is_err()
    );
    // Expire Charlie's staged upload -> space is automatically reclaimed and Alice's upload succeeds!
    db.execute(
        "UPDATE history_uploads SET expires_at_ms = expires_at_ms - 120000 WHERE id = ?1",
        [&stale_id],
    )?;
    let c_up = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "c.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 100,
        }),
    )?;
    assert_eq!(c_up["storage"]["reserved_bytes"], 100);
    // Verify stale upload chunks were physically removed.
    let stale_chunks: i64 = db.query_row(
        "SELECT COUNT(*) FROM history_chunks WHERE upload_id = ?1",
        [&stale_id],
        |r| r.get(0),
    )?;
    assert_eq!(stale_chunks, 0);
    run(
        &mut db,
        Some("tok-alice"),
        json!({ "op": "abort_upload", "channel_id": 1, "upload_id": c_up["upload_id"] }),
    )?;

    // Lowering host limits below current usage MUST preserve all existing history & attachments!
    let tightened = history::configure(
        &mut db,
        ConfigUpdate {
            max_file_bytes: Some(100),
            max_total_bytes: Some(400),
            ..Default::default()
        },
    )?;
    assert_eq!(tightened.used_bytes, 752);
    assert!(tightened.storage_warning);

    // Existing history & 500-byte attachment remain fully readable and downloadable.
    let synced = run(
        &mut db,
        Some("tok-charlie"),
        json!({ "op": "sync", "channel_id": 1 }),
    )?;
    assert_eq!(synced["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        download_all_chunks(&mut db, "tok-charlie", 1, &bob_att_id, None)?,
        bob_bytes
    );

    // New writes are rejected while over the tightened limit.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "blocked-over-quota",
            "body": "hi",
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::InsufficientSpace)
    );

    Ok(())
}

#[test]
fn retention_expiry_and_deletions_on_sync_release_space() -> Result<()> {
    let mut db = setup_db()?;

    // Default retention is indefinite: even a message backdated by 5 years survives sync.
    let data = vec![55u8; 300];
    let up = upload_all_chunks(
        &mut db,
        "tok-alice",
        1,
        "old.bin",
        "application/octet-stream",
        &data,
        false,
        300,
    )?;
    let old_msg = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "old-1",
            "body": "ancient",
            "upload_ids": [up],
        }),
    )?;
    let old_id = old_msg["message"]["message_id"].as_i64().unwrap();
    let old_att = old_msg["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let five_years_ms: i64 = 5 * 365 * 86_400 * 1000;
    db.execute(
        "UPDATE history_messages SET created_at_ms = created_at_ms - ?1 WHERE id = ?2",
        params![five_years_ms, old_id],
    )?;

    let initial_sync = run(
        &mut db,
        Some("tok-bob"),
        json!({ "op": "sync", "channel_id": 1 }),
    )?;
    assert_eq!(initial_sync["messages"].as_array().unwrap().len(), 1);
    assert_eq!(initial_sync["policy"]["retention_secs"], Value::Null);
    assert_eq!(initial_sync["messages"][0]["expires_at_ms"], Value::Null);
    let cursor_change_seq = initial_sync["current_change_seq"].as_i64().unwrap();

    // Post a fresh message.
    let fresh_msg = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "fresh-1",
            "body": "recent",
        }),
    )?;
    let fresh_id = fresh_msg["message"]["message_id"].as_i64().unwrap();

    // Enable 1-hour retention -> old message expires immediately, freeing its 307 bytes!
    let updated_policy = history::configure(
        &mut db,
        ConfigUpdate {
            retention_secs: Some(Some(3600)),
            ..Default::default()
        },
    )?;
    assert_eq!(updated_policy.retention_secs, Some(3600));
    assert_eq!(updated_policy.used_bytes, 6); // only "recent" remains!

    // Chunks of the expired attachment must be physically deleted.
    let remaining_chunks: i64 =
        db.query_row("SELECT COUNT(*) FROM history_chunks", [], |r| r.get(0))?;
    assert_eq!(remaining_chunks, 0);

    // Sync with previous change cursor reports the expired deletion tombstone!
    let catchup = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "sync",
            "channel_id": 1,
            "after_seq": 1,
            "after_change_seq": cursor_change_seq,
        }),
    )?;
    assert_eq!(catchup["snapshot_required"], false);
    assert_eq!(catchup["messages"].as_array().unwrap().len(), 1);
    assert_eq!(catchup["messages"][0]["message_id"], fresh_id);
    assert!(catchup["messages"][0]["expires_at_ms"].as_i64().is_some());
    let deletions = catchup["deletions"].as_array().unwrap();
    assert_eq!(deletions.len(), 1);
    assert_eq!(deletions[0]["message_id"], old_id);
    assert_eq!(deletions[0]["reason"], "expired");

    // Replaying or checking receipt of the expired message does NOT resurrect a duplicate!
    let receipt = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "get_receipt",
            "channel_id": 1,
            "client_message_id": "old-1",
        }),
    )?;
    assert_eq!(receipt["status"], "deleted");
    assert_eq!(receipt["reason"], "expired");

    let replay_expired = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "old-1",
            "body": "ancient",
            "upload_ids": [up],
        }),
    )?;
    assert_eq!(replay_expired["deduplicated"], true);
    assert_eq!(replay_expired["message"], Value::Null);
    assert_eq!(replay_expired["deleted"]["reason"], "expired");

    // Downloading the expired attachment fails.
    assert!(
        run(
            &mut db,
            Some("tok-bob"),
            json!({
                "op": "download_chunk",
                "channel_id": 1,
                "attachment_id": old_att,
            }),
        )
        .is_err()
    );

    // Test expiry detection BEFORE a write/sync runs (read-only download_chunk + get_receipt):
    let up2 = upload_all_chunks(
        &mut db,
        "tok-bob",
        1,
        "soon-expired.txt",
        "text/plain",
        b"ephemeral",
        false,
        64,
    )?;
    let soon = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "soon-1",
            "body": "temp",
            "upload_ids": [up2],
        }),
    )?;
    let soon_id = soon["message"]["message_id"].as_i64().unwrap();
    let soon_att = soon["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .unwrap()
        .to_string();
    db.execute(
        "UPDATE history_messages SET created_at_ms = created_at_ms - 7200000 WHERE id = ?1",
        [soon_id],
    )?;
    // Download must refuse immediately with Expired even before sync deletes the row!
    let err = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "download_chunk",
            "channel_id": 1,
            "attachment_id": soon_att,
        }),
    )
    .unwrap_err();
    assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::Expired));

    // Explicit author deletion vs non-author forbidden + sync deletion delivery.
    let c2 = catchup["next_change_seq"].as_i64().unwrap();
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({ "op": "delete_message", "channel_id": 1, "message_id": fresh_id }),
    )
    .unwrap_err();
    assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::Forbidden));

    let del_res = run(
        &mut db,
        Some("tok-bob"),
        json!({ "op": "delete_message", "channel_id": 1, "message_id": fresh_id }),
    )?;
    assert_eq!(del_res["deleted"], true);

    let after_del = run(
        &mut db,
        Some("tok-alice"),
        json!({ "op": "sync", "channel_id": 1, "after_change_seq": c2 }),
    )?;
    assert!(after_del["messages"].as_array().unwrap().is_empty());
    let dels = after_del["deletions"].as_array().unwrap();
    assert!(
        dels.iter()
            .any(|d| d["message_id"] == fresh_id && d["reason"] == "deleted")
    );
    assert!(
        dels.iter()
            .any(|d| d["message_id"] == soon_id && d["reason"] == "expired")
    );

    // Reset retention back to indefinite (`Some(None)`).
    let back_to_indef = history::configure(
        &mut db,
        ConfigUpdate {
            retention_secs: Some(None),
            ..Default::default()
        },
    )?;
    assert_eq!(back_to_indef.retention_secs, None);

    // Compaction horizon / stale change cursor triggers `snapshot_required: true`.
    db.execute(
        "UPDATE history_channel_state SET compacted_change_seq = 50 WHERE channel_id = 1",
        [],
    )?;
    let stale_sync = run(
        &mut db,
        Some("tok-alice"),
        json!({ "op": "sync", "channel_id": 1, "after_change_seq": 1 }),
    )?;
    assert_eq!(stale_sync["snapshot_required"], true);

    Ok(())
}

#[test]
fn denied_access_live_revocation_and_new_joiner_backfill() -> Result<()> {
    let mut db = setup_db()?;

    // Missing or invalid session is rejected.
    assert!(run(&mut db, None, json!({ "op": "sync", "channel_id": 1 }),).is_err());
    assert!(
        run(
            &mut db,
            Some("bogus-token"),
            json!({ "op": "sync", "channel_id": 1 }),
        )
        .is_err()
    );

    // Voice channel (id = 2) supports integrated voice-channel text chat, while nonexistent
    // channels are rejected.
    assert!(
        run(
            &mut db,
            Some("tok-alice"),
            json!({ "op": "sync", "channel_id": 2 }),
        )
        .is_ok()
    );
    assert!(
        run(
            &mut db,
            Some("tok-alice"),
            json!({ "op": "sync", "channel_id": 9999 }),
        )
        .is_err()
    );

    // Alice posts a message + inline image in private channel 3.
    let img = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4, 5, 6];
    let up = upload_all_chunks(
        &mut db,
        "tok-alice",
        3,
        "secret.png",
        "image/png",
        &img,
        true,
        16,
    )?;
    let msg = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 3,
            "client_message_id": "priv-1",
            "body": "top secret",
            "upload_ids": [up],
        }),
    )?;
    let att_id = msg["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Charlie has NO grant to private channel 3 -> denied across every operation.
    for cmd in [
        json!({ "op": "sync", "channel_id": 3 }),
        json!({ "op": "get_policy", "channel_id": 3 }),
        json!({ "op": "get_receipt", "channel_id": 3, "client_message_id": "priv-1" }),
        json!({ "op": "send_message", "channel_id": 3, "client_message_id": "c1", "body": "hi" }),
        json!({ "op": "download_chunk", "channel_id": 3, "attachment_id": att_id }),
        json!({
            "op": "start_upload",
            "channel_id": 3,
            "filename": "x.txt",
            "content_type": "text/plain",
            "size_bytes": 1,
        }),
    ] {
        assert!(run(&mut db, Some("tok-charlie"), cmd).is_err());
    }

    // Bob currently has access -> can sync, download chunk 0, and start an upload.
    assert_eq!(
        download_all_chunks(&mut db, "tok-bob", 3, &att_id, Some(4))?,
        img
    );
    let bob_up = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "start_upload",
            "channel_id": 3,
            "filename": "wip.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 10,
        }),
    )?;
    let bob_up_id = bob_up["upload_id"].as_str().unwrap().to_string();

    // Revoke Bob's access to private channel 3 -> immediate denial on every op including
    // re-downloading the known attachment_id and continuing his staged upload!
    accounts::revoke_channel(&db, 3, 20)?;
    assert!(
        run(
            &mut db,
            Some("tok-bob"),
            json!({ "op": "download_chunk", "channel_id": 3, "attachment_id": att_id }),
        )
        .is_err()
    );
    assert!(
        run(
            &mut db,
            Some("tok-bob"),
            json!({
                "op": "upload_chunk",
                "channel_id": 3,
                "upload_id": bob_up_id,
                "offset": 0,
                "data_b64": BASE64.encode(b"0123456789"),
            }),
        )
        .is_err()
    );
    assert!(
        run(
            &mut db,
            Some("tok-bob"),
            json!({ "op": "sync", "channel_id": 3 }),
        )
        .is_err()
    );

    // Grant Charlie access AFTER the message was sent -> new joiner receives retained history
    // and can download previously sent attachments!
    accounts::grant_channel(&db, 3, 30)?;
    let charlie_sync = run(
        &mut db,
        Some("tok-charlie"),
        json!({ "op": "sync", "channel_id": 3 }),
    )?;
    assert_eq!(charlie_sync["messages"].as_array().unwrap().len(), 1);
    assert_eq!(charlie_sync["messages"][0]["body"], "top secret");
    assert_eq!(
        download_all_chunks(&mut db, "tok-charlie", 3, &att_id, None)?,
        img
    );

    // Removing a member ends their access immediately.
    accounts::remove_member(&db, 30)?;
    assert!(
        run(
            &mut db,
            Some("tok-charlie"),
            json!({ "op": "sync", "channel_id": 3 }),
        )
        .is_err()
    );

    // Alice still gets policy cleanly.
    let pol = run(
        &mut db,
        Some("tok-alice"),
        json!({ "op": "get_policy", "channel_id": 3 }),
    )?;
    assert_eq!(pol["policy"]["max_chunk_bytes"], MAX_CHUNK_BYTES);

    Ok(())
}

#[test]
fn wire_bounds_persistence_and_fk_safety() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db_path = temp.path().join("noise.sqlite");

    // 1. Create on-disk DB, post message + attachment, verify wire caps.
    let att_id: String;
    let payload = vec![0xab; 70_000];
    {
        let mut db = Connection::open(&db_path)?;
        accounts::schema(&db)?;
        history::schema(&db)?;
        accounts::add_channel(&db, 1, "text", false)?;
        accounts::add_member(&db, 10, "tok-alice")?;
        accounts::add_member(&db, 20, "tok-bob")?;

        // Oversized body (> 32 KiB) is rejected.
        let huge_cmd = Command::SendMessage {
            channel_id: json!(1),
            client_message_id: Some(json!("huge-body")),
            body: Some(json!("z".repeat(MAX_MESSAGE_BODY_BYTES + 1))),
            upload_ids: Some(json!([])),
            reply_to_seq: None,
            thread_root_seq: None,
        };
        let err = history::execute(&mut db, Some("tok-alice"), huge_cmd).unwrap_err();
        assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::PayloadTooLarge));

        // Oversized upload chunk (> 64 KiB raw) is rejected before storing.
        let up = run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "start_upload",
                "channel_id": 1,
                "filename": "big.bin",
                "content_type": "application/octet-stream",
                "size_bytes": payload.len(),
            }),
        )?;
        let up_id = up["upload_id"].as_str().unwrap().to_string();
        let err = history::execute(
            &mut db,
            Some("tok-alice"),
            Command::UploadChunk {
                channel_id: 1,
                upload_id: up_id.clone(),
                offset: 0,
                data_b64: BASE64.encode(vec![1u8; MAX_CHUNK_BYTES + 1]),
            },
        )
        .unwrap_err();
        assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::PayloadTooLarge));

        // Upload properly in <= 64 KiB chunks and commit.
        run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "upload_chunk",
                "channel_id": 1,
                "upload_id": up_id,
                "offset": 0,
                "data_b64": BASE64.encode(&payload[..MAX_CHUNK_BYTES]),
            }),
        )?;
        run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "upload_chunk",
                "channel_id": 1,
                "upload_id": up_id,
                "offset": MAX_CHUNK_BYTES,
                "data_b64": BASE64.encode(&payload[MAX_CHUNK_BYTES..]),
            }),
        )?;
        let msg = run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "send_message",
                "channel_id": 1,
                "client_message_id": "persist-1",
                "body": "survives restart",
                "upload_ids": [up_id],
            }),
        )?;
        att_id = msg["message"]["attachments"][0]["attachment_id"]
            .as_str()
            .unwrap()
            .to_string();

        // Oversized download max_bytes (> 64 KiB) is rejected.
        let err = run(
            &mut db,
            Some("tok-bob"),
            json!({
                "op": "download_chunk",
                "channel_id": 1,
                "attachment_id": att_id,
                "max_bytes": MAX_CHUNK_BYTES + 1,
            }),
        )
        .unwrap_err();
        assert_eq!(err.downcast_ref::<Denied>(), Some(&Denied::PayloadTooLarge));
    }

    // 2. Reopen SQLite file from disk -> history & attachment bytes survive intact!
    {
        let mut db = Connection::open(&db_path)?;
        accounts::schema(&db)?;
        history::schema(&db)?;

        let synced = run(
            &mut db,
            Some("tok-bob"),
            json!({ "op": "sync", "channel_id": 1 }),
        )?;
        assert_eq!(synced["messages"].as_array().unwrap().len(), 1);
        assert_eq!(synced["messages"][0]["body"], "survives restart");
        assert_eq!(
            download_all_chunks(&mut db, "tok-bob", 1, &att_id, None)?,
            payload
        );

        // Hard-deleting member 10 with foreign_keys=ON preserves historical message & attachment!
        db.execute("DELETE FROM members WHERE id = 10", [])?;
        let after_member_delete = run(
            &mut db,
            Some("tok-bob"),
            json!({ "op": "sync", "channel_id": 1 }),
        )?;
        assert_eq!(after_member_delete["messages"].as_array().unwrap().len(), 1);
        assert_eq!(after_member_delete["messages"][0]["author_id"], Value::Null);
        assert_eq!(
            download_all_chunks(&mut db, "tok-bob", 1, &att_id, None)?,
            payload
        );

        // Deleting channel 1 with foreign_keys=ON cascades cleanly without FK errors.
        db.execute("DELETE FROM channels WHERE id = 1", [])?;
        let left: i64 = db.query_row("SELECT COUNT(*) FROM history_chunks", [], |r| r.get(0))?;
        assert_eq!(left, 0);
    }

    Ok(())
}

#[test]
fn durable_receipts_survive_tombstone_pruning() -> Result<()> {
    let mut db = setup_db()?;

    // 1. Alice sends M1 and deletes it -> change_seq = 1, receipt marked deleted.
    let m1 = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "pruned-msg-1",
            "body": "must never resurrect",
        }),
    )?;
    let m1_id = m1["message"]["message_id"].as_i64().unwrap();
    let m1_seq = m1["message"]["seq"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "delete_message",
            "channel_id": 1,
            "message_id": m1_id,
        }),
    )?;

    // 2. Seed 10,004 additional deletion tombstones, then delete one real message M2 via
    // `execute` so `record_deletion` executes its real pruning path (> 10,000 tombstones).
    {
        let tx = db.transaction()?;
        let mut stmt = tx.prepare(
            "INSERT INTO history_deletions (
                channel_id, change_seq, message_id, message_seq, reason, deleted_at_ms
             ) VALUES (1, ?1, ?2, ?2, 'deleted', 1000)",
        )?;
        for cs in 2..=10_005i64 {
            stmt.execute(params![cs, 100_000 + cs])?;
        }
        drop(stmt);
        tx.execute(
            "UPDATE history_channel_state SET next_change_seq = 10006 WHERE channel_id = 1",
            [],
        )?;
        tx.commit()?;
    }

    let m2 = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "trigger-prune",
            "body": "triggers pruning",
        }),
    )?;
    let m2_id = m2["message"]["message_id"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "delete_message",
            "channel_id": 1,
            "message_id": m2_id,
        }),
    )?;

    // Verify M1's tombstone was actually pruned from `history_deletions` and compacted horizon moved.
    let m1_tombstones: i64 = db.query_row(
        "SELECT COUNT(*) FROM history_deletions WHERE channel_id = 1 AND message_id = ?1",
        [m1_id],
        |r| r.get(0),
    )?;
    assert_eq!(m1_tombstones, 0);
    let total_tombstones: i64 = db.query_row(
        "SELECT COUNT(*) FROM history_deletions WHERE channel_id = 1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(total_tombstones, 10_000);
    let compacted: i64 = db.query_row(
        "SELECT compacted_change_seq FROM history_channel_state WHERE channel_id = 1",
        [],
        |r| r.get(0),
    )?;
    assert!(compacted >= 1);

    // Syncing with cursor 0 now demands a fresh snapshot.
    let sync = run(
        &mut db,
        Some("tok-bob"),
        json!({ "op": "sync", "channel_id": 1, "after_change_seq": 0 }),
    )?;
    assert_eq!(sync["snapshot_required"], true);
    assert!(sync["messages"].as_array().unwrap().is_empty());

    // Durable receipt STILL knows M1 was deleted!
    let receipt = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "get_receipt",
            "channel_id": 1,
            "client_message_id": "pruned-msg-1",
        }),
    )?;
    assert_eq!(receipt["status"], "deleted");
    assert_eq!(receipt["message_id"], m1_id);
    assert_eq!(receipt["seq"], m1_seq);
    assert_eq!(receipt["reason"], "deleted");

    // Replaying M1 after tombstone pruning MUST NOT resurrect deleted content!
    let replay = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "pruned-msg-1",
            "body": "must never resurrect",
        }),
    )?;
    assert_eq!(replay["deduplicated"], true);
    assert_eq!(replay["message"], Value::Null);
    assert_eq!(replay["deleted"]["message_id"], m1_id);
    assert_eq!(replay["deleted"]["reason"], "deleted");

    // Conflicting payload with same client_message_id after pruning is still rejected.
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "pruned-msg-1",
            "body": "sneaky different content",
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("client_message_id_mismatch"))
    );

    // Confirm channel 1 still has zero messages.
    let after = run(
        &mut db,
        Some("tok-bob"),
        json!({ "op": "sync", "channel_id": 1 }),
    )?;
    assert!(after["messages"].as_array().unwrap().is_empty());

    Ok(())
}

#[test]
fn idle_host_maintenance_physical_reclamation_and_staging_cap() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db_path = temp.path().join("idle-maintain.sqlite");
    let mut db = Connection::open(&db_path)?;
    // Enable incremental auto_vacuum on fresh DB before creating tables.
    db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    accounts::schema(&db)?;
    history::schema(&db)?;
    accounts::add_channel(&db, 1, "text", false)?;
    accounts::add_member(&db, 10, "tok-alice")?;
    accounts::add_member(&db, 20, "tok-bob")?;

    // Configure 1-hour retention and 60s upload TTL.
    history::configure(
        &mut db,
        ConfigUpdate {
            retention_secs: Some(Some(3600)),
            upload_ttl_secs: Some(60),
            ..Default::default()
        },
    )?;

    // Upload a ~256 KiB attachment and commit it, plus leave a 32 KiB stale staged upload.
    let big_file: Vec<u8> = (0..256 * 1024u32).map(|i| ((i * 31) % 251) as u8).collect();
    let up = upload_all_chunks(
        &mut db,
        "tok-alice",
        1,
        "clip.bin",
        "application/octet-stream",
        &big_file,
        false,
        MAX_CHUNK_BYTES,
    )?;
    let msg = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "send_message",
            "channel_id": 1,
            "client_message_id": "idle-exp-1",
            "body": "will expire while host is idle",
            "upload_ids": [up],
        }),
    )?;
    let msg_id = msg["message"]["message_id"].as_i64().unwrap();

    let stale = run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "abandoned.bin",
            "content_type": "application/octet-stream",
            "size_bytes": 32 * 1024,
        }),
    )?;
    let stale_id = stale["upload_id"].as_str().unwrap().to_string();
    run(
        &mut db,
        Some("tok-bob"),
        json!({
            "op": "upload_chunk",
            "channel_id": 1,
            "upload_id": stale_id,
            "offset": 0,
            "data_b64": BASE64.encode(vec![0x5a; 32 * 1024]),
        }),
    )?;

    // Record physical DB allocated size before idle expiry.
    let before = history::maintain(&mut db)?;
    assert_eq!(before.expired_messages, 0);
    assert_eq!(before.reclaimed_uploads, 0);
    assert!(before.used_bytes >= 256 * 1024);
    assert_eq!(before.reserved_bytes, 32 * 1024);
    assert!(before.db_allocated_bytes >= 256 * 1024);

    // Advance time by backdating message and stale upload (host is idle, no client calls).
    db.execute(
        "UPDATE history_messages SET created_at_ms = created_at_ms - 7200000 WHERE id = ?1",
        [msg_id],
    )?;
    db.execute(
        "UPDATE history_uploads SET expires_at_ms = expires_at_ms - 120000 WHERE id = ?1",
        [&stale_id],
    )?;

    // Idle-host maintenance sweep purges both and shrinks physical DB via incremental_vacuum.
    let after = history::maintain(&mut db)?;
    assert_eq!(after.expired_messages, 1);
    assert_eq!(after.reclaimed_uploads, 1);
    assert_eq!(
        after.freed_payload_bytes,
        (256 * 1024) + "will expire while host is idle".len() as u64 + (32 * 1024)
    );
    assert_eq!(after.used_bytes, 0);
    assert_eq!(after.reserved_bytes, 0);
    assert!(
        after.db_allocated_bytes < before.db_allocated_bytes,
        "expected incremental_vacuum to shrink physical DB: before={} after={}",
        before.db_allocated_bytes,
        after.db_allocated_bytes,
    );

    // Durable receipt & sync tombstone reflect the idle-host expiration.
    let receipt = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "get_receipt",
            "channel_id": 1,
            "client_message_id": "idle-exp-1",
        }),
    )?;
    assert_eq!(receipt["status"], "deleted");
    assert_eq!(receipt["reason"], "expired");

    let sync = run(
        &mut db,
        Some("tok-bob"),
        json!({ "op": "sync", "channel_id": 1, "after_change_seq": 0 }),
    )?;
    assert_eq!(sync["deletions"].as_array().unwrap().len(), 1);
    assert_eq!(sync["deletions"][0]["message_id"], msg_id);
    assert_eq!(sync["deletions"][0]["reason"], "expired");

    // Zero-byte staging flood is capped per member (`MAX_STAGING_UPLOADS_PER_MEMBER` = 32).
    for i in 0..32 {
        run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "start_upload",
                "channel_id": 1,
                "filename": format!("z{i}.txt"),
                "content_type": "text/plain",
                "size_bytes": 0,
            }),
        )?;
    }
    let err = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "filename": "overflow.txt",
            "content_type": "text/plain",
            "size_bytes": 0,
        }),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<Denied>(),
        Some(&Denied::Conflict("too_many_staged_uploads"))
    );

    Ok(())
}

/// Go-live rows: one per member and room per quiet window, in the default text
/// channel for a public room and in the room's own chat for a private one;
/// members cannot edit them; old databases gain the columns.
#[test]
fn go_live_rows_land_once_in_the_right_channel() -> Result<()> {
    let mut db = setup_db()?;
    db.execute("UPDATE channels SET name = 'Lounge' WHERE id = 2", [])?;
    accounts::add_channel(&db, 4, "voice", true)?;
    accounts::grant_channel(&db, 4, 10)?;
    // A DM and a private text channel with lower ids than general must never
    // receive the row.
    accounts::add_channel(&db, 0, "text", true)?;
    accounts::grant_channel(&db, 0, 10)?;
    db.execute("INSERT INTO channels (id, kind, private) VALUES (-1, 'text', 0)", [])?;
    db.execute("INSERT INTO dm_channels (channel_id) VALUES (-1)", [])?;
    let start = history::LiveStart {
        track: Some(1),
        generation: Some(7),
        codec: Some("av1".into()),
        width: Some(3840),
        height: Some(2160),
        fps: Some(60),
    };
    let t0 = 1_700_000_000_000_i64;

    // Public room: posted once in the default public text channel (#general, id 1).
    assert_eq!(history::announce_live(&mut db, 10, 2, &start, t0)?, Some(1));
    // The same publication again changes nothing.
    assert_eq!(history::announce_live(&mut db, 10, 2, &start, t0 + 30_000)?, None);
    // A replacement inside the quiet window updates the existing row instead
    // of posting a second one, so Watch opens the stream that is live now.
    let replaced = history::LiveStart { generation: Some(8), height: Some(1440), width: Some(2560), ..start.clone() };
    let synced = run(&mut db, Some("tok-alice"), json!({"op":"sync","channel_id":1,"after_change_seq":0}))?;
    let change_cursor = synced["next_change_seq"].clone();
    assert_eq!(
        history::announce_live(&mut db, 10, 2, &replaced, t0 + history::LIVE_EVENT_QUIET_MS - 1)?,
        Some(1)
    );
    let live: Vec<(i64, String)> = db
        .prepare("SELECT channel_id, meta FROM history_messages WHERE kind = 'live'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(live.len(), 1);
    assert_eq!(serde_json::from_str::<Value>(&live[0].1)?["generation"], 8);
    // A client past the row learns of the update through the change cursor.
    let page = run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"sync","channel_id":1,"after_seq":synced["next_after_seq"],"after_change_seq":change_cursor}),
    )?;
    assert_eq!(page["updates"][0]["event"]["generation"], 8);
    // Restore the first description for the assertions below.
    assert_eq!(history::announce_live(&mut db, 10, 2, &start, t0 + 60_000)?, Some(1));
    // Another member in the same room is their own stream.
    assert_eq!(history::announce_live(&mut db, 20, 2, &history::LiveStart::default(), t0 + 1)?, Some(1));

    let page = run(&mut db, Some("tok-alice"), json!({"op":"sync","channel_id":1}))?;
    let rows = page["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["kind"], "live");
    assert_eq!(rows[0]["author_id"], 10);
    assert_eq!(rows[0]["body"], "went live in Lounge");
    assert_eq!(
        rows[0]["event"],
        json!({"room_id":2,"room_name":"Lounge","track":1,"generation":7,"codec":"av1","width":3840,"height":2160,"fps":60})
    );
    assert_eq!(rows[1]["event"]["codec"], Value::Null);
    // Nothing reached the DM or the private text channel.
    for channel in [0, -1] {
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM history_messages WHERE channel_id = ?1",
            [channel],
            |r| r.get(0),
        )?;
        assert_eq!(n, 0, "channel {channel}");
    }

    // After the window a new stream start posts again.
    assert_eq!(
        history::announce_live(&mut db, 10, 2, &start, t0 + history::LIVE_EVENT_QUIET_MS + 1)?,
        Some(1)
    );

    // Private room: stays in the room's own chat; members without access post nothing.
    assert_eq!(history::announce_live(&mut db, 10, 4, &start, t0)?, Some(4));
    assert_eq!(history::announce_live(&mut db, 30, 4, &start, t0)?, None);
    // Not a voice room, or no such room: nothing.
    assert_eq!(history::announce_live(&mut db, 10, 1, &start, t0)?, None);
    assert_eq!(history::announce_live(&mut db, 10, 99, &start, t0)?, None);

    // The author cannot edit a host-posted row but can delete it.
    let id = rows[0]["message_id"].as_i64().unwrap();
    let edit = run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"edit_message","channel_id":1,"message_id":id,"body":"hijacked"}),
    );
    assert!(edit.unwrap_err().to_string().contains("forbidden"));
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":id}))?;

    // Ordinary messages carry neither field.
    let sent = run(
        &mut db,
        Some("tok-bob"),
        json!({"op":"send_message","channel_id":1,"client_message_id":"plain","body":"hi"}),
    )?;
    assert!(sent["message"].get("kind").is_none() && sent["message"].get("event").is_none());

    // A pre-rc.5 database missing the migrated message columns is refused cleanly.
    let old = Connection::open_in_memory()?;
    accounts::schema(&old)?;
    old.execute_batch(
        "CREATE TABLE history_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT, channel_id INTEGER NOT NULL, seq INTEGER NOT NULL,
            author_id INTEGER, client_message_id TEXT NOT NULL, payload_hash TEXT NOT NULL,
            body TEXT NOT NULL, body_bytes INTEGER NOT NULL, created_at_ms INTEGER NOT NULL,
            UNIQUE (channel_id, seq), UNIQUE (channel_id, author_id, client_message_id));",
    )?;
    let err = history::schema(&old).expect_err("pre-rc.5 history_messages must be refused");
    assert!(err.to_string().contains("pre-rc.5"), "{err:#}");
    let cols: Vec<String> = old
        .prepare("SELECT name FROM pragma_table_info('history_messages')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(!cols.iter().any(|c| c == "kind" || c == "meta"));
    Ok(())
}

/// The go-live cooldown lives in its own table, written with the row: deleting
/// the row, purging it under retention, reopening the database or racing two
/// publishers never posts a second announcement inside the quiet window.
#[test]
fn go_live_cooldown_survives_delete_purge_reopen_and_races() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("history.sqlite");
    let open = || -> Result<Connection> {
        let db = Connection::open(&path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        accounts::schema(&db)?;
        history::schema(&db)?;
        Ok(db)
    };
    let mut db = open()?;
    accounts::add_channel(&db, 1, "text", false)?;
    accounts::add_channel(&db, 2, "voice", false)?;
    accounts::add_member(&db, 10, "tok-alice")?;
    accounts::add_member(&db, 20, "tok-bob")?;
    let start = |generation| history::LiveStart {
        track: Some(1),
        generation: Some(generation),
        ..Default::default()
    };
    let live_rows = |db: &Connection| -> Result<i64> {
        Ok(db.query_row("SELECT COUNT(*) FROM history_messages WHERE kind = 'live'", [], |r| r.get(0))?)
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;

    // Concurrent publishes on two connections: exactly one row.
    let t0 = now - 120_000;
    let racers: Vec<_> = (0..2u64)
        .map(|n| {
            let path = path.clone();
            std::thread::spawn(move || -> Result<Option<i64>> {
                let mut db = Connection::open(&path)?;
                db.busy_timeout(std::time::Duration::from_secs(10))?;
                history::announce_live(&mut db, 10, 2, &start(100 + n), t0)
            })
        })
        .collect();
    let results: Vec<Option<i64>> = racers
        .into_iter()
        .map(|t| t.join().expect("racer panicked"))
        .collect::<Result<_>>()?;
    assert!(results.contains(&Some(1)), "{results:?}");
    assert_eq!(live_rows(&db)?, 1, "one row from two racing publishers");

    // Deleting the row does not re-arm the announcement.
    let id: i64 = db.query_row("SELECT id FROM history_messages WHERE kind = 'live'", [], |r| r.get(0))?;
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":id}))?;
    assert_eq!(live_rows(&db)?, 0);
    assert_eq!(history::announce_live(&mut db, 10, 2, &start(200), t0 + 1_000)?, None);
    assert_eq!(live_rows(&db)?, 0, "deleting an announcement keeps the cooldown");

    // Reopening the database keeps it too.
    drop(db);
    let mut db = open()?;
    assert_eq!(history::announce_live(&mut db, 10, 2, &start(201), t0 + 2_000)?, None);
    assert_eq!(live_rows(&db)?, 0, "reopening keeps the cooldown");

    // A retention purge of the row keeps it as well. Bob posts at t0, then a
    // 60 s retention purges his row while his window is still open.
    assert_eq!(history::announce_live(&mut db, 20, 2, &start(300), t0)?, Some(1));
    assert_eq!(live_rows(&db)?, 1);
    history::configure(
        &mut db,
        ConfigUpdate { retention_secs: Some(Some(60)), ..Default::default() },
    )?;
    assert_eq!(live_rows(&db)?, 0, "retention purged the row");
    assert_eq!(history::announce_live(&mut db, 20, 2, &start(301), now)?, None);
    assert_eq!(live_rows(&db)?, 0, "a purge keeps the cooldown");
    history::configure(&mut db, ConfigUpdate { retention_secs: Some(None), ..Default::default() })?;

    // After the window a new stream posts again.
    assert_eq!(
        history::announce_live(&mut db, 10, 2, &start(400), t0 + history::LIVE_EVENT_QUIET_MS + 1)?,
        Some(1)
    );
    assert_eq!(live_rows(&db)?, 1);
    Ok(())
}

/// Edits, reactions and deletions of a message far behind the newest one
/// reach a client through the change cursor, in cursor order and paged.
#[test]
fn old_message_edits_and_reactions_follow_the_change_cursor() -> Result<()> {
    let mut db = setup_db()?;
    let mut ids = Vec::new();
    for n in 0..365 {
        let sent = run(
            &mut db,
            Some("tok-alice"),
            json!({"op":"send_message","channel_id":1,"client_message_id":format!("m{n}"),"body":format!("row {n}")}),
        )?;
        ids.push(sent["message"]["message_id"].as_i64().unwrap());
    }
    // A client that has everything, with its cursors.
    let mut after = 0;
    let mut cursor = None;
    loop {
        let mut req = json!({"op":"sync","channel_id":1,"after_seq":after});
        if let Some(c) = cursor {
            req["after_change_seq"] = json!(c);
        }
        let page = run(&mut db, Some("tok-alice"), req)?;
        after = page["next_after_seq"].as_i64().unwrap_or(after);
        cursor = page["next_change_seq"].as_i64();
        if page["has_more"] != true && page["has_more_deletions"] != true {
            break;
        }
    }
    assert_eq!(after, 365);
    let cursor = cursor.unwrap();
    let (old, older, gone) = (ids[3], ids[0], ids[10]);
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"edit_message","channel_id":1,"message_id":old,"body":"row 3, edited"}),
    )?;
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op":"toggle_reaction","channel_id":1,"message_id":older,"emoji":"🔥"}),
    )?;
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"delete_message","channel_id":1,"message_id":gone}),
    )?;
    // Edited again later: one update entry, the newest state.
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"edit_message","channel_id":1,"message_id":old,"body":"row 3, edited twice"}),
    )?;
    let page = run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"sync","channel_id":1,"after_seq":after,"after_change_seq":cursor}),
    )?;
    assert_eq!(page["messages"].as_array().unwrap().len(), 0);
    let updates = page["updates"].as_array().unwrap();
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["message_id"], older);
    assert_eq!(updates[0]["reactions"][0]["emoji"], "🔥");
    assert_eq!(updates[1]["message_id"], old);
    assert_eq!(updates[1]["body"], "row 3, edited twice");
    assert_eq!(page["deletions"][0]["message_id"], gone);
    assert_eq!(page["has_more_deletions"], false);
    let next = page["next_change_seq"].as_i64().unwrap();
    assert_eq!(next, cursor + 4);
    // Caught up: nothing more.
    let page = run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"sync","channel_id":1,"after_seq":after,"after_change_seq":next}),
    )?;
    assert!(page["updates"].as_array().unwrap().is_empty());
    assert!(page["deletions"].as_array().unwrap().is_empty());

    // Many changes page through the cursor without gaps or repeats.
    for (n, id) in ids[100..350].iter().enumerate() {
        run(
            &mut db,
            Some("tok-bob"),
            json!({"op":"toggle_reaction","channel_id":1,"message_id":id,"emoji":format!("e{}", n % 3)}),
        )?;
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut cursor = next;
    let mut pages = 0;
    loop {
        let page = run(
            &mut db,
            Some("tok-alice"),
            json!({"op":"sync","channel_id":1,"after_seq":after,"after_change_seq":cursor}),
        )?;
        pages += 1;
        for update in page["updates"].as_array().unwrap() {
            assert!(seen.insert(update["message_id"].as_i64().unwrap()), "repeated update");
        }
        let next = page["next_change_seq"].as_i64().unwrap();
        assert!(next > cursor || page["has_more_deletions"] != true, "cursor must advance");
        cursor = next;
        if page["has_more_deletions"] != true {
            break;
        }
    }
    assert!(pages >= 2, "250 changes take more than one page");
    assert_eq!(seen.len(), 250);
    Ok(())
}

// ------------------------------------------------------------ read state

/// Counts stop at the cap; arrivals do not. Past 100 unread mentions the
/// state still names the newest message from someone else and the newest
/// mention (what notifications follow), never one of the reader's own; and
/// it carries its own times: when the host sampled it and when a timed mute
/// ends, on the host's clock.
#[test]
fn read_state_names_each_arrival_past_the_caps() -> Result<()> {
    let mut db = setup_db()?;
    let state = |db: &Connection| history::read_state(db, 20, 1, 1_000);
    let fresh = state(&db)?;
    assert_eq!((fresh["last_other_seq"].as_i64(), fresh["last_mention_seq"].as_i64()), (Some(0), Some(0)));
    let mut last = Value::Null;
    for i in 0..101 {
        last = send(&mut db, "tok-alice", 1, &format!("ping-{i}"), "@Bob ping")?;
    }
    let capped = state(&db)?;
    let seq = last["seq"].as_i64().unwrap();
    assert_eq!(
        (capped["mentions"].as_i64(), capped["last_mention_seq"].as_i64(), capped["last_other_seq"].as_i64()),
        (Some(100), Some(seq), Some(seq)),
        "{capped}"
    );
    let next = send(&mut db, "tok-charlie", 1, "plain", "no mention")?["seq"].as_i64().unwrap();
    let mine = send(&mut db, "tok-bob", 1, "mine", "my own @Bob")?["seq"].as_i64().unwrap();
    let after = state(&db)?;
    assert!(mine > next);
    assert_eq!(
        (after["unread"].as_i64(), after["mentions"].as_i64(), after["last_mention_seq"].as_i64(), after["last_other_seq"].as_i64(), after["latest_seq"].as_i64()),
        (Some(100), Some(100), Some(seq), Some(next), Some(mine)),
        "the reader's own message is no arrival: {after}"
    );
    let another = send(&mut db, "tok-alice", 1, "mention-102", "@Bob again")?["seq"].as_i64().unwrap();
    let again = state(&db)?;
    assert_eq!((again["last_mention_seq"].as_i64(), again["last_other_seq"].as_i64()), (Some(another), Some(another)));
    // The sample's times.
    assert_eq!((again["sampled_ms"].as_i64(), again["muted_until_ms"].as_i64()), (Some(1_000), None));
    run(&mut db, Some("tok-bob"), json!({"op":"set_notifications","channel_id":1,"mute":{"minutes":15}}))?;
    let at = now_ms();
    let muted = history::read_state(&db, 20, 1, at)?;
    let until = muted["muted_until_ms"].as_i64().unwrap();
    assert_eq!(muted["sampled_ms"].as_i64(), Some(at));
    assert_eq!(until - at, muted["mute_left_ms"].as_i64().unwrap(), "{muted}");
    run(&mut db, Some("tok-bob"), json!({"op":"set_notifications","channel_id":1,"mute":"forever"}))?;
    let forever = history::read_state(&db, 20, 1, now_ms())?;
    assert!(forever["muted"] == true && forever["muted_until_ms"].is_null(), "{forever}");
    let ended = history::read_state(&db, 20, 1, i64::MAX - 1)?;
    assert!(ended["muted"] == true, "forever outlasts any clock");
    Ok(())
}

fn send(db: &mut Connection, token: &str, channel: i64, id: &str, body: &str) -> Result<Value> {
    Ok(run(
        db,
        Some(token),
        json!({"op":"send_message","channel_id":channel,"client_message_id":id,"body":body}),
    )?["message"]
        .clone())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn read_of(db: &mut Connection, token: &str, channel: i64) -> Result<Value> {
    let reply = run(
        db,
        Some(token),
        json!({"op":"read_state","channel_ids":[channel]}),
    )?;
    Ok(reply["read"][0].clone())
}

#[test]
fn read_marker_counts_others_and_never_moves_back() -> Result<()> {
    let mut db = setup_db()?;
    let before = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (before["last_read_seq"].as_i64(), before["unread"].as_i64()),
        (Some(0), Some(0))
    );
    for i in 0..3 {
        send(&mut db, "tok-alice", 1, &format!("a{i}"), "from alice")?;
    }
    send(&mut db, "tok-bob", 1, "b0", "from bob")?;
    let bob = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(bob["unread"], 3, "own messages never count: {bob}");
    assert_eq!(bob["latest_seq"], 4);
    let alice = read_of(&mut db, "tok-alice", 1)?;
    assert_eq!(alice["unread"], 1);

    let marked = run(&mut db, Some("tok-bob"), json!({"op":"mark_read","channel_id":1,"seq":2}))?;
    assert_eq!(marked["moved"], true);
    assert_eq!(
        (marked["read"]["last_read_seq"].as_i64(), marked["read"]["unread"].as_i64()),
        (Some(2), Some(1))
    );
    let version = marked["read"]["version"].as_i64().unwrap();
    let back = run(&mut db, Some("tok-bob"), json!({"op":"mark_read","channel_id":1,"seq":1}))?;
    assert_eq!(back["moved"], false);
    assert_eq!(back["read"]["last_read_seq"], 2);
    assert_eq!(back["read"]["version"], version, "no move, no new version");
    let clamped = run(&mut db, Some("tok-bob"), json!({"op":"mark_read","channel_id":1,"seq":i64::MAX}))?;
    assert_eq!(clamped["read"]["last_read_seq"], 4, "never past the newest message");
    assert!(clamped["read"]["version"].as_i64().unwrap() > version);
    let negative = history::execute(
        &mut db,
        Some("tok-bob"),
        serde_json::from_value(json!({"op":"mark_read","channel_id":1,"seq":-1}))?,
    );
    assert!(negative.is_err());

    // Access: no marker or state for a private channel without a grant.
    let denied = history::execute(
        &mut db,
        Some("tok-charlie"),
        serde_json::from_value(json!({"op":"mark_read","channel_id":3,"seq":1}))?,
    );
    assert!(denied.is_err());
    let listed = run(&mut db, Some("tok-charlie"), json!({"op":"read_state"}))?;
    let ids: Vec<i64> = listed["read"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["channel_id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [1, 2], "voice chat included, private left out");
    let asked = run(&mut db, Some("tok-charlie"), json!({"op":"read_state","channel_ids":[3,1,1]}))?;
    assert_eq!(asked["read"].as_array().map(Vec::len), Some(1));
    let too_many: Vec<i64> = (0..513).collect();
    assert!(
        history::execute(
            &mut db,
            Some("tok-charlie"),
            serde_json::from_value(json!({"op":"read_state","channel_ids":too_many}))?,
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn mentions_count_outside_code_follow_edits_and_deletes() -> Result<()> {
    let mut db = setup_db()?;
    send(&mut db, "tok-alice", 1, "m1", "hey @Bob")?;
    send(&mut db, "tok-alice", 1, "m2", "code: `@Bob` and\n```\n@bob\n```")?;
    send(&mut db, "tok-bob", 1, "m3", "talking to myself @Bob")?;
    let edited = send(&mut db, "tok-alice", 1, "m4", "nobody yet")?;
    let deleted = send(&mut db, "tok-alice", 1, "m5", "@bob @Charlie both")?;
    // Charlie cannot read channel 3: a mention there is not recorded for them.
    send(&mut db, "tok-alice", 3, "p1", "@Charlie @Bob in private")?;
    assert_eq!(read_of(&mut db, "tok-bob", 1)?["mentions"], 2);
    assert_eq!(read_of(&mut db, "tok-charlie", 1)?["mentions"], 1);
    assert_eq!(read_of(&mut db, "tok-bob", 3)?["mentions"], 1);
    let charlie_private: i64 = db.query_row(
        "SELECT COUNT(*) FROM history_mentions WHERE member_id = 30",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(charlie_private, 1, "only the channel 1 mention");

    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"edit_message","channel_id":1,"message_id":edited["message_id"],"body":"now @Bob"}),
    )?;
    assert_eq!(read_of(&mut db, "tok-bob", 1)?["mentions"], 3, "an edit can add a mention");
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"edit_message","channel_id":1,"message_id":edited["message_id"],"body":"now `@Bob`"}),
    )?;
    assert_eq!(read_of(&mut db, "tok-bob", 1)?["mentions"], 2, "and take it back");
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"delete_message","channel_id":1,"message_id":deleted["message_id"]}),
    )?;
    assert_eq!(read_of(&mut db, "tok-bob", 1)?["mentions"], 1);
    assert_eq!(read_of(&mut db, "tok-charlie", 1)?["mentions"], 0);
    // Reading past a mention clears it.
    run(&mut db, Some("tok-bob"), json!({"op":"mark_read","channel_id":1,"seq":1}))?;
    assert_eq!(read_of(&mut db, "tok-bob", 1)?["mentions"], 0);
    // A removed member is never recorded as mentioned.
    accounts::remove_member(&db, 30)?;
    send(&mut db, "tok-alice", 1, "m6", "@Charlie?")?;
    let rows: i64 = db.query_row(
        "SELECT COUNT(*) FROM history_mentions WHERE member_id = 30",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(rows, 0);
    Ok(())
}

#[test]
fn notification_level_and_mute_are_stored_per_member() -> Result<()> {
    let mut db = setup_db()?;
    send(&mut db, "tok-alice", 1, "m1", "hello")?;
    let set = run(
        &mut db,
        Some("tok-bob"),
        json!({"op":"set_notifications","channel_id":1,"level":"mentions","mute":{"minutes":15}}),
    )?;
    let read = &set["read"];
    assert_eq!(
        (read["level"].as_str(), read["muted"].as_bool(), read["unread"].as_i64()),
        (Some("mentions"), Some(true), Some(1)),
        "a setting does not mark anything read"
    );
    let left = read["mute_left_ms"].as_i64().unwrap();
    assert!((14 * 60_000..=15 * 60_000).contains(&left), "{left}");
    // Level alone keeps the mute; mute alone keeps the level.
    let level = run(&mut db, Some("tok-bob"), json!({"op":"set_notifications","channel_id":1,"level":"nothing"}))?;
    assert_eq!((level["read"]["level"].as_str(), level["read"]["muted"].as_bool()), (Some("nothing"), Some(true)));
    let forever = run(&mut db, Some("tok-bob"), json!({"op":"set_notifications","channel_id":1,"mute":"forever"}))?;
    assert_eq!(
        (forever["read"]["muted"].as_bool(), forever["read"]["mute_left_ms"].is_null(), forever["read"]["level"].as_str()),
        (Some(true), true, Some("nothing"))
    );
    let off = run(&mut db, Some("tok-bob"), json!({"op":"set_notifications","channel_id":1,"mute":"off","level":"default"}))?;
    assert_eq!((off["read"]["muted"].as_bool(), off["read"]["level"].is_null()), (Some(false), true));
    assert_eq!(read_of(&mut db, "tok-alice", 1)?["level"], Value::Null, "per member");
    // An expired mute reads as not muted.
    run(&mut db, Some("tok-bob"), json!({"op":"set_notifications","channel_id":1,"mute":{"minutes":1}}))?;
    db.execute("UPDATE history_read_state SET muted_until_ms = 1 WHERE member_id = 20", [])?;
    assert_eq!(read_of(&mut db, "tok-bob", 1)?["muted"], false);
    for bad in [
        json!({"op":"set_notifications","channel_id":1}),
        json!({"op":"set_notifications","channel_id":1,"mute":{"minutes":0}}),
        json!({"op":"set_notifications","channel_id":1,"mute":{"minutes":43201}}),
        json!({"op":"set_notifications","channel_id":3,"level":"all","token":"x"}),
    ] {
        let parsed: Result<Command, _> = serde_json::from_value(bad.clone());
        if let Ok(cmd) = parsed {
            assert!(history::execute(&mut db, Some("tok-charlie"), cmd).is_err(), "{bad}");
        }
    }
    assert!(
        history::execute(
            &mut db,
            Some("tok-charlie"),
            serde_json::from_value(json!({"op":"set_notifications","channel_id":3,"level":"all"}))?,
        )
        .is_err(),
        "no settings for a channel without access"
    );
    Ok(())
}

#[test]
fn pre_read_state_database_is_refused() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_joined_ms(&db, 20, 1)?;
    send(&mut db, "tok-alice", 1, "old", "before the upgrade @Bob")?;
    // Represent a host from before read markers.
    db.execute_batch(
        "DROP TABLE history_mentions;
         DROP TABLE history_read_state;
         DROP TABLE history_read_clock;
         ALTER TABLE history_config DROP COLUMN read_since_ms;",
    )?;
    let err = history::schema(&db).expect_err("pre-rc.5 history_config without read_since_ms must be refused");
    assert!(err.to_string().contains("history_config.read_since_ms"), "{err:#}");
    let recreated: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'history_read_state')",
        [],
        |r| r.get(0),
    )?;
    assert!(!recreated, "refused database must not be half-migrated");
    Ok(())
}

/// One member's reads and settings never show in another member's state:
/// only new messages (and edits, deletes) change it.
#[test]
fn read_states_are_per_member() -> Result<()> {
    let mut db = setup_db()?;
    send(&mut db, "tok-charlie", 1, "c0", "hello")?;
    // The state without its sample time (when it was taken).
    let unsampled = |mut state: Value| {
        state.as_object_mut().map(|o| o.remove("sampled_ms"));
        state
    };
    let bob = unsampled(read_of(&mut db, "tok-bob", 1)?);
    for change in [
        json!({"op":"mark_read","channel_id":1,"seq":1}),
        json!({"op":"set_notifications","channel_id":1,"level":"mentions"}),
        json!({"op":"set_notifications","channel_id":1,"mute":{"minutes":30}}),
        json!({"op":"set_notifications","channel_id":1,"mute":"off","level":"nothing"}),
    ] {
        run(&mut db, Some("tok-alice"), change.clone())?;
        assert_eq!(unsampled(read_of(&mut db, "tok-bob", 1)?), bob, "{change}");
    }
    // Alice writing changes Bob's counts, never his version.
    send(&mut db, "tok-alice", 1, "a0", "and me")?;
    let after = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(after["version"], bob["version"]);
    assert_eq!((after["unread"].as_i64(), after["latest_seq"].as_i64()), (Some(2), Some(2)));
    // Bob's own writes move his clock, for every channel he has no row in
    // alike (never back).
    let other = unsampled(read_of(&mut db, "tok-bob", 2)?);
    run(&mut db, Some("tok-bob"), json!({"op":"mark_read","channel_id":1,"seq":2}))?;
    assert_eq!(unsampled(read_of(&mut db, "tok-bob", 2)?), other, "a row-less channel keeps its version");
    // Dropped rows (access lost) move the reset, so the state after is
    // never older than the dropped one.
    run(&mut db, Some("tok-bob"), json!({"op":"set_notifications","channel_id":3,"level":"nothing"}))?;
    let held = read_of(&mut db, "tok-bob", 3)?["version"].as_i64().unwrap();
    db.execute_batch(
        "UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1 WHERE member_id = 20;
         DELETE FROM history_read_state WHERE member_id = 20 AND channel_id = 3;",
    )?;
    let fresh = read_of(&mut db, "tok-bob", 3)?;
    assert!(fresh["version"].as_i64().unwrap() > held, "{fresh}");
    assert_eq!(fresh["level"], Value::Null);
    Ok(())
}

/// The shared fixture (tests/fixtures/mentions.json) through the host: on
/// send, and on an edit that adds the body to a message without mentions.
#[test]
fn mention_fixture_counts_on_send_and_edit() -> Result<()> {
    let mut db = setup_db()?;
    let fixture: Value = serde_json::from_str(include_str!("fixtures/mentions.json"))?;
    let names: Vec<&str> = fixture["names"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
    let tokens: Vec<String> = (0..names.len()).map(|i| format!("tok-name-{i}")).collect();
    for (i, name) in names.iter().enumerate() {
        let id = 100 + i as i64;
        accounts::add_member(&db, id, &tokens[i])?;
        accounts::set_name(&db, id, name)?;
    }
    let counts = |db: &mut Connection| -> Result<Vec<i64>> {
        tokens.iter().map(|t| Ok(read_of(db, t, 1)?["mentions"].as_i64().unwrap())).collect()
    };
    for (n, case) in fixture["cases"].as_array().unwrap().iter().enumerate() {
        let body = case["body"].as_str().unwrap();
        let want: Vec<&str> = case["expect"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
        let check = |before: &[i64], after: &[i64], how: &str| {
            for (i, name) in names.iter().enumerate() {
                let hit = want.contains(name) as i64;
                assert_eq!(after[i] - before[i], hit, "{how} {body:?}: {name}");
            }
        };
        let before = counts(&mut db)?;
        send(&mut db, "tok-alice", 1, &format!("s{n}"), body)?;
        let sent = counts(&mut db)?;
        check(&before, &sent, "send");
        let edited = send(&mut db, "tok-alice", 1, &format!("e{n}"), "nobody here")?;
        run(
            &mut db,
            Some("tok-alice"),
            json!({"op":"edit_message","channel_id":1,"message_id":edited["message_id"],"body":body}),
        )?;
        check(&sent, &counts(&mut db)?, "edit");
        // Read up to here, so no count reaches the cap.
        for t in &tokens {
            run(&mut db, Some(t), json!({"op":"mark_read","channel_id":1,"seq":i64::MAX}))?;
        }
    }
    Ok(())
}

/// A long run of the reader's own messages after their marker (posted
/// without reading, or a marker reset by access loss) neither hides what
/// others wrote after it nor makes a read state scan it: in a channel and in
/// a DM, the only message from someone else comes after the run and is
/// counted, mention included, in less time than one scan of the run. Past
/// it, the count stays exact up to the cap across authors.
#[test]
fn read_state_stays_exact_and_bounded_over_an_own_message_tail() -> Result<()> {
    let mut db = setup_db()?;
    accounts::add_channel(&db, 4, "text", true)?;
    db.execute("INSERT INTO dm_channels (channel_id, member_a, member_b) VALUES (4, 10, 20)", [])?;
    accounts::grant_channel(&db, 4, 10)?;
    accounts::grant_channel(&db, 4, 20)?;
    const TAIL: i64 = 200_000;
    for channel in [1_i64, 4] {
        send(&mut db, "tok-alice", channel, "first", "hi @Bob")?;
        let first = history::read_state(&db, 20, channel, now_ms())?["latest_seq"].as_i64().unwrap();
        run(&mut db, Some("tok-bob"), json!({"op":"mark_read","channel_id":channel,"seq":first}))?;
        {
            let tx = db.transaction()?;
            let mut insert = tx.prepare(
                "INSERT INTO history_messages
                     (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms)
                 VALUES (?1, ?2, 20, ?3, 'h', 'mine', 4, ?4)",
            )?;
            for seq in first + 1..=first + TAIL {
                insert.execute(params![channel, seq, format!("own-{seq}"), now_ms()])?;
            }
            drop(insert);
            tx.execute(
                "UPDATE history_channel_state SET next_seq = ?1 WHERE channel_id = ?2",
                params![first + TAIL + 1, channel],
            )?;
            tx.commit()?;
        }
        send(&mut db, "tok-alice", channel, "last", "after the tail, @Bob")?;
        // The reference: one pass over the tail.
        let started = std::time::Instant::now();
        let all: i64 = db.query_row(
            "SELECT COUNT(*) FROM history_messages WHERE channel_id = ?1 AND seq > ?2 AND author_id IS NOT 20",
            params![channel, first],
            |r| r.get(0),
        )?;
        let scan = started.elapsed();
        assert_eq!(all, 1);
        let started = std::time::Instant::now();
        let mut state = Value::Null;
        for _ in 0..10 {
            state = history::read_state(&db, 20, channel, now_ms())?;
        }
        let ten = started.elapsed();
        assert!(ten < scan, "channel {channel}: ten read states took {ten:?}; one scan of the tail {scan:?}");
        assert_eq!(
            (state["last_read_seq"].as_i64(), state["unread"].as_i64(), state["mentions"].as_i64()),
            (Some(first), Some(1), Some(1)),
            "channel {channel}: the only message from someone else is past the run: {state}"
        );
    }
    // Exact up to the cap across authors (and a removed member's messages),
    // whatever the reader's own run in between.
    let unread = |db: &Connection| -> Result<i64> {
        Ok(history::read_state(db, 20, 1, now_ms())?["unread"].as_i64().unwrap())
    };
    for i in 0..97 {
        let token = if i % 2 == 0 { "tok-charlie" } else { "tok-alice" };
        send(&mut db, token, 1, &format!("more-{i}"), "more")?;
        send(&mut db, "tok-bob", 1, &format!("mine-{i}"), "mine")?;
    }
    assert_eq!(unread(&db)?, 98);
    db.execute(
        "INSERT INTO history_messages
             (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms)
         SELECT 1, next_seq, NULL, 'gone', 'h', 'from a removed member', 21, 0 FROM history_channel_state WHERE channel_id = 1",
        [],
    )?;
    db.execute("UPDATE history_channel_state SET next_seq = next_seq + 1 WHERE channel_id = 1", [])?;
    assert_eq!(unread(&db)?, 99);
    send(&mut db, "tok-charlie", 1, "hundredth", "100")?;
    assert_eq!(unread(&db)?, 100);
    send(&mut db, "tok-alice", 1, "past-the-cap", "101")?;
    assert_eq!(unread(&db)?, 100);
    Ok(())
}

#[test]
fn read_only_classification_and_sync_fast_path() -> Result<()> {
    let mut db = setup_db()?;
    send(&mut db, "tok-alice", 1, "m1", "hello")?;

    assert!(history::is_read_only(&Command::GetPolicy { channel_id: 1 }));
    assert!(history::is_read_only(&Command::ReadState {
        channel_ids: None,
    }));
    assert!(history::is_read_only(&Command::GetReceipt {
        channel_id: 1,
        client_message_id: "m1".into(),
    }));
    assert!(history::is_read_only(&Command::DownloadChunk {
        channel_id: 1,
        attachment_id: "att-1".into(),
        offset: 0,
        max_bytes: Some(64),
    }));
    assert!(!history::is_read_only(&Command::Sync {
        channel_id: 1,
        after_seq: None,
        before_seq: None,
        after_change_seq: None,
        limit: None,
    }));
    assert!(!history::is_read_only(&Command::MarkRead {
        channel_id: 1,
        seq: 1,
    }));

    // With no cleanup due, `try_sync_read_only` answers directly without writing.
    let sync_cmd = Command::Sync {
        channel_id: 1,
        after_seq: None,
        before_seq: None,
        after_change_seq: None,
        limit: None,
    };
    let fast = history::try_sync_read_only(&mut db, Some("tok-alice"), &sync_cmd)?;
    assert!(fast.is_some(), "expected read-only sync fast path");
    assert_eq!(fast.unwrap()["messages"].as_array().unwrap().len(), 1);

    // Non-sync commands return Ok(None).
    assert!(
        history::try_sync_read_only(
            &mut db,
            Some("tok-alice"),
            &Command::GetPolicy { channel_id: 1 }
        )?
        .is_none()
    );

    // When retention cleanup is due, `try_sync_read_only` defers to the writer (Ok(None)).
    history::configure(
        &mut db,
        ConfigUpdate {
            max_file_bytes: None,
            max_total_bytes: None,
            retention_secs: Some(Some(60)),
            upload_ttl_secs: None,
            warning_threshold_percent: None,
        },
    )?;
    db.execute(
        "UPDATE history_messages SET created_at_ms = 1 WHERE channel_id = 1",
        [],
    )?;
    let deferred = history::try_sync_read_only(&mut db, Some("tok-alice"), &sync_cmd)?;
    assert!(
        deferred.is_none(),
        "sync with expired retention must defer to serialized writer"
    );
    Ok(())
}

/// Room activity rows (WP7, C6) at the history layer: one system row per
/// (room, member, publication, kind), end rows only for an open span, only
/// in voice rooms, no join or leave rows (rc.8), and the spans a stopped host
/// left open closed at start (a voice span an older host opened without a
/// row).
#[test]
fn voice_activity_rows_idempotent_system_rows() -> Result<()> {
    let mut db = setup_db()?;
    history::voice_activity_schema(&db)?;
    history::voice_activity_schema(&db)?;
    let row = |kind: &'static str, occupancy: &str, event: Value, at: i64| history::VoiceRow {
        room_id: 2,
        member_id: 10,
        occupancy: occupancy.into(),
        kind,
        event,
        started_at_ms: 1_000,
        now_ms: at,
    };
    // Joins and leaves write nothing.
    let join = row("voice_join", "7", json!({"member_id": 10, "occupancy": 7}), 1_000);
    assert!(!history::write_voice_row(&mut db, &join)?);
    let leave = row("voice_leave", "7", json!({"member_id": 10, "occupancy": 7}), 1_200);
    assert!(!history::write_voice_row(&mut db, &leave)?);
    // An older host's open voice span: closed at start without a row.
    db.execute(
        "INSERT INTO voice_activity_open VALUES (2, 10, '6', 'voice', 900, '{\"occupancy\":6}')",
        [],
    )?;
    let live = row(
        "live",
        "1:5",
        json!({"member_id": 10, "room_id": 2, "track": 1, "generation": 5}),
        1_500,
    );
    assert!(history::write_voice_row(&mut db, &live)?);
    assert!(!history::write_voice_row(&mut db, &live)?, "a replay writes nothing");
    // An end row without its start row, and a row in a text room: nothing.
    let stray = row("stream_end", "1:6", json!({"member_id": 10, "track": 1, "generation": 6}), 2_000);
    assert!(!history::write_voice_row(&mut db, &stray)?);
    let mut text = live.clone();
    text.room_id = 1;
    text.occupancy = "1:7".into();
    assert!(!history::write_voice_row(&mut db, &text)?);
    // The host stops with both spans open; the next start closes them.
    assert_eq!(history::close_open_voice_activity(&mut db, 9_000)?, vec![2]);
    assert!(history::close_open_voice_activity(&mut db, 9_500)?.is_empty());
    let end = row("stream_end", "1:5", json!({"member_id": 10, "track": 1, "generation": 5}), 9_900);
    assert!(!history::write_voice_row(&mut db, &end)?, "already closed at start");
    let rows: Vec<(Option<i64>, String, String)> = db
        .prepare("SELECT author_id, kind, meta FROM history_messages WHERE channel_id = 2 ORDER BY seq")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let kinds: Vec<&str> = rows.iter().map(|(_, kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["live", "stream_end"]);
    assert!(rows.iter().all(|(author, ..)| author.is_none()), "system author");
    let end: Value = serde_json::from_str(&rows[1].2)?;
    assert_eq!(end["started_at_ms"], 1_000);
    assert_eq!(end["ended_at_ms"], 9_000);
    assert_eq!(end["duration_ms"], 8_000);
    assert_eq!(end["generation"], 5);
    let text_rows: i64 =
        db.query_row("SELECT count(*) FROM history_messages WHERE channel_id = 1", [], |r| r.get(0))?;
    assert_eq!(text_rows, 0);
    Ok(())
}

/// Final review blocker 4: a replayed publication transition writes
/// nothing. The same `live` job twice, then the same `stream_end` job twice,
/// for one track and generation: one row per kind, the span open after the
/// start and closed after the end. A second generation of the same track is
/// the control: its own rows and span, untouched by the first one's replays.
#[test]
fn publication_activity_replay_keeps_one_row_per_transition() -> Result<()> {
    let mut db = setup_db()?;
    history::voice_activity_schema(&db)?;
    let live = |generation: u64, at: i64| history::VoiceRow {
        room_id: 2,
        member_id: 10,
        occupancy: format!("3:{generation}"),
        kind: "live",
        event: json!({"member_id": 10, "room_id": 2, "track": 3, "generation": generation}),
        started_at_ms: at,
        now_ms: at,
    };
    let end = |generation: u64, started: i64, ended: i64| history::VoiceRow {
        room_id: 2,
        member_id: 10,
        occupancy: format!("3:{generation}"),
        kind: "stream_end",
        event: json!({"member_id": 10, "track": 3, "generation": generation,
            "started_at_ms": started, "ended_at_ms": ended, "duration_ms": ended - started}),
        started_at_ms: started,
        now_ms: ended,
    };
    let count = |db: &rusqlite::Connection, kind: &str, generation: u64| -> Result<i64> {
        Ok(db.query_row(
            "SELECT count(*) FROM history_messages
             WHERE channel_id = 2 AND kind = ?1 AND client_message_id = ?2",
            params![kind, format!("voice:{kind}:2:10:3:{generation}")],
            |r| r.get(0),
        )?)
    };
    let open = |db: &rusqlite::Connection, generation: u64| -> Result<i64> {
        Ok(db.query_row(
            "SELECT count(*) FROM voice_activity_open
             WHERE room_id = 2 AND member_id = 10 AND occupancy = ?1",
            [format!("3:{generation}")],
            |r| r.get(0),
        )?)
    };
    // Generation 5 goes live; the job is replayed.
    assert!(history::write_voice_row(&mut db, &live(5, 1_000))?);
    assert!(!history::write_voice_row(&mut db, &live(5, 1_000))?, "a replayed start");
    assert_eq!(count(&db, "live", 5)?, 1);
    assert_eq!(open(&db, 5)?, 1, "one open span");
    // The control: generation 6 of the same track goes live.
    assert!(history::write_voice_row(&mut db, &live(6, 1_200))?);
    assert_eq!((count(&db, "live", 6)?, open(&db, 6)?), (1, 1));
    // Generation 5 ends; the job is replayed.
    assert!(history::write_voice_row(&mut db, &end(5, 1_000, 4_000))?);
    assert!(!history::write_voice_row(&mut db, &end(5, 1_000, 4_000))?, "a replayed end");
    assert_eq!(count(&db, "stream_end", 5)?, 1);
    assert_eq!(open(&db, 5)?, 0, "its span closed");
    // A start replayed after the end opens nothing again.
    assert!(!history::write_voice_row(&mut db, &live(5, 1_000))?);
    assert_eq!((count(&db, "live", 5)?, open(&db, 5)?), (1, 0));
    // The control is untouched: still one row and its span open, and its own
    // end lands once.
    assert_eq!((count(&db, "live", 6)?, count(&db, "stream_end", 6)?, open(&db, 6)?), (1, 0, 1));
    assert!(history::write_voice_row(&mut db, &end(6, 1_200, 5_000))?);
    assert!(!history::write_voice_row(&mut db, &end(6, 1_200, 5_000))?);
    assert_eq!((count(&db, "stream_end", 6)?, open(&db, 6)?), (1, 0));
    let kinds: Vec<String> = db
        .prepare("SELECT kind FROM history_messages WHERE channel_id = 2 ORDER BY seq")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(kinds, ["live", "live", "stream_end", "stream_end"]);
    Ok(())
}

// =========================================================================
// WP6 (message threads and pins) history tests
// =========================================================================

/// The whole `send_message` result (`send` keeps only its `message`).
fn send_full(db: &mut Connection, token: &str, channel: i64, id: &str, body: &str) -> Result<Value> {
    run(
        db,
        Some(token),
        json!({"op":"send_message","channel_id":channel,"client_message_id":id,"body":body}),
    )
}

fn send_reply(
    db: &mut Connection,
    token: &str,
    channel_id: i64,
    cid: &str,
    body: &str,
    root_seq: i64,
) -> Result<Value> {
    run(
        db,
        Some(token),
        json!({
            "op": "send_message",
            "channel_id": channel_id,
            "client_message_id": cid,
            "body": body,
            "upload_ids": [],
            "thread_root_seq": root_seq,
        }),
    )
}

fn denied_of(res: Result<Value>) -> Denied {
    let err = res.expect_err("expected command to be denied");
    *err.downcast_ref::<Denied>()
        .unwrap_or_else(|| panic!("expected history::Denied, got {err:?}"))
}

#[test]
fn context_bounds_and_paging() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    let mut main_seqs = Vec::new();
    for i in 0..60 {
        let msg = send_full(&mut db, "tok-alice", 1, &format!("m-{i}"), &format!("main {i}"))?;
        let seq = msg["message"]["seq"].as_i64().unwrap();
        main_seqs.push(seq);
        if i == 25 || i == 30 || i == 35 {
            // Crowd pages around the middle with replies.
            for j in 0..45 {
                send_reply(
                    &mut db,
                    "tok-bob",
                    1,
                    &format!("r-{i}-{j}"),
                    &format!("reply {i}-{j}"),
                    seq,
                )?;
            }
        }
    }
    let target_seq = main_seqs[30];
    let target_id = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": target_seq - 1, "limit": 1}),
    )?["messages"][0]["message_id"]
        .as_i64()
        .unwrap();

    // Pin target so we also have a system pin row to target with 0/0.
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "pin_message", "channel_id": 1, "message_id": target_id, "pinned": true}),
    )?;
    let pin_seq: i64 = db.query_row(
        "SELECT seq FROM history_messages WHERE channel_id = 1 AND kind = 'pin'",
        [],
        |r| r.get(0),
    )?;

    // 0/0 on ordinary and system targets returns target only.
    let zero_ord = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "message_context", "channel_id": 1, "seq": target_seq, "before": 0, "after": 0}),
    )?;
    assert_eq!(zero_ord["target_seq"], target_seq);
    assert_eq!(
        zero_ord["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![target_seq]
    );
    let zero_sys = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "message_context", "channel_id": 1, "seq": pin_seq, "before": 0, "after": 0}),
    )?;
    assert_eq!(zero_sys["target_seq"], pin_seq);
    assert_eq!(
        zero_sys["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![pin_seq]
    );

    // Omitted bounds default to 5 before and 5 after (replies skipped).
    let def = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "message_context", "channel_id": 1, "seq": target_seq}),
    )?;
    assert_eq!(
        def["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        main_seqs[25..=35].to_vec()
    );

    // 25/25 across pages crowded with replies: nearest main-feed rows in ascending order.
    let wide = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "message_context", "channel_id": 1, "seq": target_seq, "before": 25, "after": 25}),
    )?;
    assert_eq!(
        wide["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        main_seqs[5..=55].to_vec()
    );
    // Near channel start: fewer rows only because of the channel boundary.
    let near_start = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "message_context", "channel_id": 1, "seq": main_seqs[2], "before": 25, "after": 2}),
    )?;
    assert_eq!(
        near_start["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        main_seqs[0..=4].to_vec()
    );

    // Invalid bounds (string, null, fraction, negative, 26) -> invalid_input:seq after access.
    for field in ["before", "after"] {
        for bad in [json!("1"), Value::Null, json!(0.5), json!(-1), json!(26)] {
            let mut cmd = json!({"op": "message_context", "channel_id": 1, "seq": target_seq});
            cmd[field] = bad;
            assert_eq!(
                denied_of(run(&mut db, Some("tok-bob"), cmd)),
                Denied::InvalidInput("seq")
            );
        }
    }

    // Target kinds & access: reply, deleted, expired, unknown, unreadable private -> not_found.
    let reply_seq: i64 = db.query_row(
        "SELECT seq FROM history_messages WHERE channel_id = 1 AND thread_root_seq = ?1 LIMIT 1",
        [target_seq],
        |r| r.get(0),
    )?;
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-bob"),
            json!({"op": "message_context", "channel_id": 1, "seq": reply_seq}),
        )),
        Denied::NotFound
    );
    let del_msg = send_full(&mut db, "tok-alice", 1, "to-delete", "gone")?;
    let del_seq = del_msg["message"]["seq"].as_i64().unwrap();
    let del_id = del_msg["message"]["message_id"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "delete_message", "channel_id": 1, "message_id": del_id}),
    )?;
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-bob"),
            json!({"op": "message_context", "channel_id": 1, "seq": del_seq}),
        )),
        Denied::NotFound
    );
    // Unreadable private channel 3 gives not_found (never forbidden), even with bad bounds.
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-charlie"),
            json!({"op": "message_context", "channel_id": 3, "seq": 1, "before": -1}),
        )),
        Denied::NotFound
    );
    Ok(())
}

#[test]
fn empty_thread_and_fractional_root() -> Result<()> {
    let mut db = setup_db()?;
    let root = send_full(&mut db, "tok-alice", 1, "empty-root", "root")?;
    let root_seq = root["message"]["seq"].as_i64().unwrap();
    let root_at = root["message"]["created_at_ms"].as_i64().unwrap();
    // Set threads_since_ms past root creation so baseline > 0.
    db.execute(
        "UPDATE history_config SET threads_since_ms = ?1 WHERE id = 1",
        [root_at + 10],
    )?;

    let ts = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "thread_state", "channel_id": 1, "root_seq": root_seq}),
    )?;
    assert_eq!(ts["channel_id"], 1);
    assert_eq!(ts["root_seq"], root_seq);
    assert_eq!(ts["last_read_seq"], root_seq);
    assert_eq!(ts["latest_seq"], 0);
    assert_eq!(ts["unread"], 0);
    assert_eq!(ts["mentions"], 0);

    // Fractional channel_id or root_seq on thread_state and mark_thread_read -> invalid_input:seq.
    for cmd in [
        json!({"op": "thread_state", "channel_id": 1.5, "root_seq": root_seq}),
        json!({"op": "thread_state", "channel_id": 1, "root_seq": (root_seq as f64) + 0.5}),
        json!({"op": "mark_thread_read", "channel_id": 1.5, "root_seq": root_seq, "seq": 1}),
        json!({"op": "mark_thread_read", "channel_id": 1, "root_seq": (root_seq as f64) + 0.5, "seq": 1}),
    ] {
        assert_eq!(
            denied_of(run(&mut db, Some("tok-bob"), cmd)),
            Denied::InvalidInput("seq")
        );
    }
    Ok(())
}

#[test]
fn edit_unread_reply_mention_twice() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_name(&db, 10, "Alice")?;
    accounts::set_name(&db, 20, "Bob")?;
    let root = send_full(&mut db, "tok-alice", 1, "er-root", "root")?;
    let root_seq = root["message"]["seq"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "mark_read", "channel_id": 1, "seq": root_seq}),
    )?;
    let r = send_reply(&mut db, "tok-alice", 1, "er-r1", "no mention yet", root_seq)?;
    let r_id = r["message"]["message_id"].as_i64().unwrap();
    let r_seq = r["message"]["seq"].as_i64().unwrap();

    let check = |db: &mut Connection, want_mentions: i64, want_last_mention: i64| -> Result<()> {
        let ts = run(
            db,
            Some("tok-bob"),
            json!({"op": "thread_state", "channel_id": 1, "root_seq": root_seq}),
        )?;
        let rs = history::read_state(db, 20, 1, now_ms())?;
        assert_eq!(ts["mentions"], want_mentions);
        assert_eq!(ts["unread"], 1);
        assert_eq!(ts["last_read_seq"], 0);
        assert_eq!(ts["latest_seq"], r_seq);
        assert_eq!(rs["mentions"], 0, "main mentions untouched");
        assert_eq!(rs["unread"], 0, "main unread untouched");
        assert_eq!(rs["thread_mentions_total"], want_mentions);
        assert_eq!(rs["last_thread_mention_seq"], want_last_mention);
        assert_eq!(rs["threads"][0]["mentions"], want_mentions);
        let sync = run(
            db,
            Some("tok-bob"),
            json!({"op": "sync", "channel_id": 1, "after_seq": 0}),
        )?;
        let root_rec = sync["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["seq"] == root_seq)
            .unwrap();
        assert_eq!(root_rec["thread"]["reply_count"], 1);
        assert_eq!(root_rec["thread"]["last_reply_seq"], r_seq);
        Ok(())
    };

    check(&mut db, 0, 0)?;

    // Edit to add mention -> 1, last_thread_mention_seq = r_seq.
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "edit_message", "channel_id": 1, "message_id": r_id, "body": "hey @Bob look"}),
    )?;
    check(&mut db, 1, r_seq)?;

    // Edit to remove mention -> back to 0.
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "edit_message", "channel_id": 1, "message_id": r_id, "body": "plain again"}),
    )?;
    check(&mut db, 0, 0)?;

    // Own reply mentioning self: never counts.
    let own = send_reply(&mut db, "tok-bob", 1, "er-own", "plain", root_seq)?;
    let own_id = own["message"]["message_id"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "edit_message", "channel_id": 1, "message_id": own_id, "body": "@Bob self"}),
    )?;
    assert_eq!(history::read_state(&db, 20, 1, now_ms())?["thread_mentions_total"], 0);

    // Already-read reply edited to mention Bob: never counts.
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "mark_thread_read", "channel_id": 1, "root_seq": root_seq, "seq": r_seq}),
    )?;
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "edit_message", "channel_id": 1, "message_id": r_id, "body": "late @Bob"}),
    )?;
    let rs = history::read_state(&db, 20, 1, now_ms())?;
    assert_eq!(rs["thread_mentions_total"], 0);
    assert_eq!(rs["last_thread_mention_seq"], 0);
    Ok(())
}

#[test]
fn threads_replies_summaries_and_updates() -> Result<()> {
    let mut db = setup_db()?;
    let root = send_full(&mut db, "tok-alice", 1, "t-root", "root")?;
    let root_id = root["message"]["message_id"].as_i64().unwrap();
    let root_seq = root["message"]["seq"].as_i64().unwrap();
    let s0 = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "sync", "channel_id": 1, "after_seq": 0, "after_change_seq": 0}),
    )?;
    let c0 = s0["current_change_seq"].as_i64().unwrap();

    // Reply record carries thread_root_seq and root arrives in updates with thread summary.
    let r1 = send_reply(&mut db, "tok-bob", 1, "t-r1", "first", root_seq)?;
    assert_eq!(r1["message"]["thread_root_seq"], root_seq);
    let r1_id = r1["message"]["message_id"].as_i64().unwrap();
    let r1_seq = r1["message"]["seq"].as_i64().unwrap();
    let s1 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": r1_seq, "after_change_seq": c0}),
    )?;
    let root_upd = s1["updates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["seq"] == root_seq)
        .expect("root in updates after reply");
    assert_eq!(root_upd["thread"]["reply_count"], 1);
    assert_eq!(root_upd["thread"]["last_reply_seq"], r1_seq);
    assert_eq!(root_upd["thread"]["last_author_id"], 20);

    // Edit reply -> both reply and root appear in updates.
    let c1 = s1["current_change_seq"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "edit_message", "channel_id": 1, "message_id": r1_id, "body": "edited"}),
    )?;
    let s2 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": r1_seq, "after_change_seq": c1}),
    )?;
    assert!(s2["updates"].as_array().unwrap().iter().any(|m| m["seq"] == r1_seq && m["body"] == "edited"));
    assert!(s2["updates"].as_array().unwrap().iter().any(|m| m["seq"] == root_seq));

    // Delete reply -> root arrives in updates without `thread`.
    let c2 = s2["current_change_seq"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "delete_message", "channel_id": 1, "message_id": r1_id}),
    )?;
    let s3 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": r1_seq, "after_change_seq": c2}),
    )?;
    let root_cleared = s3["updates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["seq"] == root_seq)
        .expect("root in updates after reply delete");
    assert!(root_cleared.get("thread").is_none());

    // Delete root with replies -> cascade tombstones carry reason "deleted".
    let r2 = send_reply(&mut db, "tok-bob", 1, "t-r2", "child", root_seq)?;
    let r2_seq = r2["message"]["seq"].as_i64().unwrap();
    let c3 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": r2_seq, "after_change_seq": 0}),
    )?["current_change_seq"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "delete_message", "channel_id": 1, "message_id": root_id}),
    )?;
    let s4 = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "sync", "channel_id": 1, "after_seq": r2_seq, "after_change_seq": c3}),
    )?;
    let dels: Vec<(i64, &str)> = s4["deletions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["seq"].as_i64().unwrap(), d["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(dels, vec![(root_seq, "deleted"), (r2_seq, "deleted")]);

    // Expiring root cascades to younger reply with reason "expired".
    let exp_root = send_full(&mut db, "tok-alice", 1, "exp-root", "will expire")?;
    let exp_root_id = exp_root["message"]["message_id"].as_i64().unwrap();
    let exp_root_seq = exp_root["message"]["seq"].as_i64().unwrap();
    let young = send_reply(&mut db, "tok-bob", 1, "young-r", "young", exp_root_seq)?;
    let young_seq = young["message"]["seq"].as_i64().unwrap();
    let c4 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": young_seq, "after_change_seq": 0}),
    )?["current_change_seq"]
        .as_i64()
        .unwrap();
    db.execute(
        "UPDATE history_messages SET created_at_ms = 1 WHERE id = ?1",
        [exp_root_id],
    )?;
    history::configure(
        &mut db,
        ConfigUpdate {
            retention_secs: Some(Some(60)),
            ..Default::default()
        },
    )?;
    let s5 = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "sync", "channel_id": 1, "after_seq": young_seq, "after_change_seq": c4}),
    )?;
    let exp_dels: Vec<(i64, &str)> = s5["deletions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["seq"].as_i64().unwrap(), d["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(exp_dels, vec![(exp_root_seq, "expired"), (young_seq, "expired")]);
    Ok(())
}

#[test]
fn threads_send_validation_order_and_receipts() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    let root = send_full(&mut db, "tok-alice", 1, "v-root", "root")?;
    let root_id = root["message"]["message_id"].as_i64().unwrap();
    let root_seq = root["message"]["seq"].as_i64().unwrap();
    let other_root = send_full(&mut db, "tok-alice", 1, "v-root2", "root2")?;
    let other_seq = other_root["message"]["seq"].as_i64().unwrap();
    let reply = send_reply(&mut db, "tok-bob", 1, "v-rep", "reply", root_seq)?;
    let reply_seq = reply["message"]["seq"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "pin_message", "channel_id": 1, "message_id": root_id, "pinned": true}),
    )?;
    let pin_seq: i64 = db.query_row(
        "SELECT seq FROM history_messages WHERE channel_id = 1 AND kind = 'pin'",
        [],
        |r| r.get(0),
    )?;

    // Bad root values -> invalid_input:thread_root_seq (even with reply_to_seq).
    for bad in [json!(0), json!(-1), json!(0.5), json!("bad")] {
        assert_eq!(
            denied_of(run(
                &mut db,
                Some("tok-bob"),
                json!({
                    "op": "send_message",
                    "channel_id": 1,
                    "client_message_id": "bad-root",
                    "body": "x",
                    "reply_to_seq": root_seq,
                    "thread_root_seq": bad,
                }),
            )),
            Denied::InvalidInput("thread_root_seq")
        );
    }
    // Valid root + reply_to_seq -> invalid_input:reply_to_seq before lookup.
    for target in [root_seq, 999_999, reply_seq, pin_seq] {
        assert_eq!(
            denied_of(run(
                &mut db,
                Some("tok-bob"),
                json!({
                    "op": "send_message",
                    "channel_id": 1,
                    "client_message_id": "quote-check",
                    "body": "x",
                    "reply_to_seq": root_seq,
                    "thread_root_seq": target,
                }),
            )),
            Denied::InvalidInput("reply_to_seq")
        );
    }
    // Never existed, reply, system row -> invalid_input:thread_root_seq.
    for target in [999_999, reply_seq, pin_seq] {
        assert_eq!(
            denied_of(run(
                &mut db,
                Some("tok-bob"),
                json!({
                    "op": "send_message",
                    "channel_id": 1,
                    "client_message_id": "non-root",
                    "body": "x",
                    "thread_root_seq": target,
                }),
            )),
            Denied::InvalidInput("thread_root_seq")
        );
    }

    // Receipt replay with same root succeeds; mismatch with another root or omitted root fails.
    let replay = send_reply(&mut db, "tok-bob", 1, "v-rep", "reply", root_seq)?;
    assert_eq!(replay["deduplicated"], true);
    assert_eq!(replay["message"]["seq"], reply_seq);
    assert_eq!(
        denied_of(send_reply(&mut db, "tok-bob", 1, "v-rep", "reply", other_seq)),
        Denied::Conflict("client_message_id_mismatch")
    );
    assert_eq!(
        denied_of(send_full(&mut db, "tok-bob", 1, "v-rep", "reply")),
        Denied::Conflict("client_message_id_mismatch")
    );

    // Deleted root -> conflict:thread_root_gone with detail "deleted".
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "delete_message", "channel_id": 1, "message_id": root_id}),
    )?;
    let gone_del = denied_of(send_reply(&mut db, "tok-bob", 1, "after-del", "x", root_seq));
    assert_eq!(gone_del, Denied::ConflictDetail("thread_root_gone", "deleted"));
    assert_eq!(gone_del.detail(), Some("deleted"));

    // Expired root -> conflict:thread_root_gone with detail "expired".
    let exp_id = other_root["message"]["message_id"].as_i64().unwrap();
    db.execute(
        "UPDATE history_messages SET created_at_ms = 1 WHERE id = ?1",
        [exp_id],
    )?;
    history::configure(
        &mut db,
        ConfigUpdate {
            retention_secs: Some(Some(60)),
            ..Default::default()
        },
    )?;
    let gone_exp = denied_of(send_reply(&mut db, "tok-bob", 1, "after-exp", "x", other_seq));
    assert_eq!(gone_exp, Denied::ConflictDetail("thread_root_gone", "expired"));
    assert_eq!(gone_exp.detail(), Some("expired"));
    assert!(history::CommittedEvents::default().is_empty());
    Ok(())
}

#[test]
fn pins_roles_limits_idempotency_and_ordering() -> Result<()> {
    let mut db = setup_db()?;
    accounts::add_dm(&db, 10, 20, 30)?;
    let m1 = send_full(&mut db, "tok-bob", 1, "p1", "one")?;
    let m1_id = m1["message"]["message_id"].as_i64().unwrap();
    let m1_seq = m1["message"]["seq"].as_i64().unwrap();
    let m2 = send_full(&mut db, "tok-bob", 1, "p2", "two")?;
    let m2_id = m2["message"]["message_id"].as_i64().unwrap();
    let m2_seq = m2["message"]["seq"].as_i64().unwrap();

    // Regular member cannot pin in server channel.
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-bob"),
            json!({"op": "pin_message", "channel_id": 1, "message_id": m1_id, "pinned": true}),
        )),
        Denied::Forbidden
    );
    // Promote Alice -> can pin immediately; demote -> forbidden immediately.
    accounts::set_moderator(&db, 10, true)?;
    let p1 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "pin_message", "channel_id": 1, "message_id": m1_id, "pinned": true}),
    )?;
    assert_eq!(p1["pin_count"], 1);
    assert_eq!(p1["pinned"]["by"], 10);
    let cursor_after_p1 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": 0, "after_change_seq": 0}),
    )?;
    let pin_row = cursor_after_p1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["kind"] == "pin")
        .expect("pin system row");
    assert_eq!(pin_row["author_id"], 10);
    assert_eq!(pin_row["event"], json!({"message_id": m1_id, "seq": m1_seq}));
    let pin_row_id = pin_row["message_id"].as_i64().unwrap();
    let cs_before_repeat = cursor_after_p1["current_change_seq"].as_i64().unwrap();

    // Repeat pin is idempotent: no cursor bump, no second pin row.
    let p1_again = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "pin_message", "channel_id": 1, "message_id": m1_id, "pinned": true}),
    )?;
    assert_eq!(p1_again, p1);
    let after_repeat = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": 0, "after_change_seq": cs_before_repeat}),
    )?;
    assert_eq!(after_repeat["current_change_seq"], cs_before_repeat);
    assert_eq!(
        after_repeat["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["kind"] == "pin")
            .count(),
        1
    );

    // Pinning a reply or system row -> invalid_input:message_id.
    let rep = send_reply(&mut db, "tok-bob", 1, "p-rep", "reply", m1_seq)?;
    let rep_id = rep["message"]["message_id"].as_i64().unwrap();
    for bad_id in [rep_id, pin_row_id] {
        assert_eq!(
            denied_of(run(
                &mut db,
                Some("tok-alice"),
                json!({"op": "pin_message", "channel_id": 1, "message_id": bad_id, "pinned": true}),
            )),
            Denied::InvalidInput("message_id")
        );
    }

    // Demote Alice -> forbidden immediately; re-promote for rest of test.
    accounts::set_moderator(&db, 10, false)?;
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-alice"),
            json!({"op": "pin_message", "channel_id": 1, "message_id": m1_id, "pinned": false}),
        )),
        Denied::Forbidden
    );
    accounts::set_moderator(&db, 10, true)?;

    // Either DM participant can pin; non-participant gets not_found.
    let dm_msg = send_full(&mut db, "tok-bob", 10, "dm1", "hi")?;
    let dm_id = dm_msg["message"]["message_id"].as_i64().unwrap();
    let dm_pin = run(
        &mut db,
        Some("tok-charlie"),
        json!({"op": "pin_message", "channel_id": 10, "message_id": dm_id, "pinned": true}),
    )?;
    assert_eq!(dm_pin["pinned"]["by"], 30);
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-alice"),
            json!({"op": "pin_message", "channel_id": 10, "message_id": dm_id, "pinned": false}),
        )),
        Denied::NotFound
    );
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-alice"),
            json!({"op": "list_pins", "channel_id": 10}),
        )),
        Denied::NotFound
    );

    // list_pins tie ordering: pinned_at_ms DESC, ties by seq DESC.
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "pin_message", "channel_id": 1, "message_id": m2_id, "pinned": true}),
    )?;
    db.execute("UPDATE history_pins SET pinned_at_ms = 5000 WHERE channel_id = 1", [])?;
    let listed = run(&mut db, Some("tok-bob"), json!({"op": "list_pins", "channel_id": 1}))?;
    assert_eq!(
        listed["pins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![m2_seq, m1_seq]
    );

    // Deleting a pinned message removes its pin; pinning a deleted message -> not_found.
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "delete_message", "channel_id": 1, "message_id": m2_id}),
    )?;
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-alice"),
            json!({"op": "pin_message", "channel_id": 1, "message_id": m2_id, "pinned": true}),
        )),
        Denied::NotFound
    );
    assert_eq!(
        run(&mut db, Some("tok-bob"), json!({"op": "list_pins", "channel_id": 1}))?["pins"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Repeat unpin on an unpinned message is a no-op with no cursor advance.
    let m3 = send_full(&mut db, "tok-bob", 1, "p3", "three")?;
    let m3_id = m3["message"]["message_id"].as_i64().unwrap();
    let cs_before_unpin = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": 0, "after_change_seq": 0}),
    )?["current_change_seq"]
        .as_i64()
        .unwrap();
    let noop_unpin = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "pin_message", "channel_id": 1, "message_id": m3_id, "pinned": false}),
    )?;
    assert_eq!(noop_unpin["pinned"], Value::Null);
    assert_eq!(noop_unpin["pin_count"], 1);
    let cs_after_unpin = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "sync", "channel_id": 1, "after_seq": 0, "after_change_seq": 0}),
    )?["current_change_seq"]
        .as_i64()
        .unwrap();
    assert_eq!(cs_after_unpin, cs_before_unpin);

    // 50-pin limit: 51st gives conflict:pin_limit, while repeat pin at limit succeeds!
    for i in 0..49 {
        let m = send_full(&mut db, "tok-bob", 1, &format!("lim-{i}"), &format!("msg {i}"))?;
        let mid = m["message"]["message_id"].as_i64().unwrap();
        run(
            &mut db,
            Some("tok-alice"),
            json!({"op": "pin_message", "channel_id": 1, "message_id": mid, "pinned": true}),
        )?;
    }
    let repeat_at_50 = run(
        &mut db,
        Some("tok-alice"),
        json!({"op": "pin_message", "channel_id": 1, "message_id": m1_id, "pinned": true}),
    )?;
    assert_eq!(repeat_at_50["pin_count"], 50);
    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-alice"),
            json!({"op": "pin_message", "channel_id": 1, "message_id": m3_id, "pinned": true}),
        )),
        Denied::Conflict("pin_limit")
    );
    Ok(())
}

#[test]
fn threads_markers_state_and_read_totals() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_name(&db, 10, "Alice")?;
    accounts::set_name(&db, 20, "Bob")?;
    accounts::set_name(&db, 30, "Charlie")?;

    // 52 threads, each with unread replies; thread #0 has 2 mentions (so exact totals > 50).
    let mut roots = Vec::new();
    for i in 0..52 {
        let r = send_full(&mut db, "tok-alice", 1, &format!("r-{i}"), &format!("root {i}"))?;
        roots.push(r["message"]["seq"].as_i64().unwrap());
    }
    let last_main = *roots.last().unwrap();
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "mark_read", "channel_id": 1, "seq": last_main}),
    )?;
    let mut first_reply_seqs = Vec::new();
    for (i, &root_seq) in roots.iter().enumerate() {
        let body = if i == 0 { "hey @Bob once" } else { "reply" };
        let rep = send_reply(&mut db, "tok-alice", 1, &format!("rr-{i}"), body, root_seq)?;
        first_reply_seqs.push(rep["message"]["seq"].as_i64().unwrap());
    }
    // Add own reply from Bob to thread 0 (excluded from unread) and a second mention in thread 0.
    send_reply(&mut db, "tok-bob", 1, "bob-own", "my own", roots[0])?;
    let m2 = send_reply(&mut db, "tok-alice", 1, "rr-0-m2", "again @Bob", roots[0])?;
    let m2_seq = m2["message"]["seq"].as_i64().unwrap();
    // Add 105 replies to thread 51 so per-thread unread caps at 100 and total caps at 100.
    let mut last_51 = first_reply_seqs[51];
    for j in 0..104 {
        let rep = send_reply(&mut db, "tok-alice", 1, &format!("cap51-{j}"), "ping @Bob", roots[51])?;
        last_51 = rep["message"]["seq"].as_i64().unwrap();
    }

    let rs = history::read_state(&db, 20, 1, now_ms())?;
    assert_eq!(rs["latest_main_seq"], last_main);
    assert_eq!(rs["latest_seq"], last_51);
    assert_eq!(rs["unread"], 0, "main-feed unread excludes replies");
    assert_eq!(rs["mentions"], 0, "main-feed mentions exclude replies");
    assert_eq!(rs["last_other_seq"], last_main, "main-feed last_other_seq excludes replies");
    assert_eq!(rs["last_mention_seq"], 0, "main-feed last_mention_seq excludes replies");
    assert_eq!(rs["threads"].as_array().unwrap().len(), 50);
    assert_eq!(rs["threads_more"], true);
    assert_eq!(rs["thread_unread_total"], 100, "capped at 100");
    assert_eq!(rs["thread_mentions_total"], 106, "exact past 50 threads and past 100 cap");
    assert_eq!(rs["last_thread_mention_seq"], last_51);
    // Ordering: latest_seq DESC, then root_seq DESC.
    assert_eq!(rs["threads"][0]["root_seq"], roots[51]);
    assert_eq!(rs["threads"][0]["unread"], 100);
    assert_eq!(rs["threads"][0]["mentions"], 104);
    assert_eq!(rs["threads"][1]["root_seq"], roots[0]);
    assert_eq!(rs["threads"][1]["unread"], 2);
    assert_eq!(rs["threads"][1]["mentions"], 2);
    // Omitted root (roots[1]) is queryable via thread_state.
    assert!(!rs["threads"].as_array().unwrap().iter().any(|t| t["root_seq"] == roots[1]));
    let omitted = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "thread_state", "channel_id": 1, "root_seq": roots[1]}),
    )?;
    assert_eq!(omitted["unread"], 1);
    assert_eq!(omitted["latest_seq"], first_reply_seqs[1]);

    // mark_thread_read is monotonic and clamped, accepts reply markers, raises version.
    let v_before = rs["version"].as_i64().unwrap();
    let marked = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "mark_thread_read", "channel_id": 1, "root_seq": roots[51], "seq": 999_999}),
    )?;
    assert_eq!(marked["thread"]["last_read_seq"], last_51);
    assert_eq!(marked["thread"]["unread"], 0);
    assert_eq!(marked["thread"]["mentions"], 0);
    assert_eq!(marked["read"]["last_thread_mention_seq"], m2_seq);
    assert_eq!(marked["read"]["thread_mentions_total"], 2);
    assert!(marked["read"]["version"].as_i64().unwrap() > v_before);
    let v_after = marked["read"]["version"].as_i64().unwrap();
    // Moving backwards is a no-op (version unchanged).
    let back = run(
        &mut db,
        Some("tok-bob"),
        json!({"op": "mark_thread_read", "channel_id": 1, "root_seq": roots[51], "seq": 1}),
    )?;
    assert_eq!(back["thread"]["last_read_seq"], last_51);
    assert_eq!(back["read"]["version"].as_i64().unwrap(), v_after);

    // Unknown, deleted, and non-root root_seq values give not_found.
    for bad in [999_999, first_reply_seqs[0]] {
        assert_eq!(
            denied_of(run(
                &mut db,
                Some("tok-bob"),
                json!({"op": "mark_thread_read", "channel_id": 1, "root_seq": bad, "seq": 1}),
            )),
            Denied::NotFound
        );
        assert_eq!(
            denied_of(run(
                &mut db,
                Some("tok-bob"),
                json!({"op": "thread_state", "channel_id": 1, "root_seq": bad}),
            )),
            Denied::NotFound
        );
    }

    // Late joiner baseline: Charlie joins after all messages so nothing is unread.
    accounts::set_joined_ms(&db, 30, now_ms() + 10_000)?;
    let late = history::read_state(&db, 30, 1, now_ms())?;
    assert_eq!(late["threads"].as_array().unwrap().len(), 0);
    assert_eq!(late["thread_unread_total"], 0);
    assert_eq!(late["thread_mentions_total"], 0);
    Ok(())
}

#[test]
fn pre_wp6_database_is_refused_without_half_migration() -> Result<()> {
    let db = Connection::open_in_memory()?;
    accounts::schema(&db)?;
    accounts::add_member(&db, 10, "tok-alice")?;
    accounts::add_member(&db, 20, "tok-bob")?;
    accounts::add_channel(&db, 1, "text", false)?;

    // Build a pre-WP6 schema (WP4 tables without WP6 columns/tables).
    db.execute_batch(
        "
        CREATE TABLE history_config (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            max_file_bytes INTEGER NOT NULL,
            max_total_bytes INTEGER NOT NULL,
            retention_secs INTEGER,
            upload_ttl_secs INTEGER NOT NULL,
            warning_threshold_percent INTEGER NOT NULL,
            policy_version INTEGER NOT NULL,
            read_since_ms INTEGER NOT NULL DEFAULT 0
        );
        INSERT INTO history_config VALUES (1, 67108864, 1073741824, NULL, 900, 80, 1, 0);
        CREATE TABLE history_channel_state (
            channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
            next_seq INTEGER NOT NULL DEFAULT 1,
            next_change_seq INTEGER NOT NULL DEFAULT 1,
            compacted_change_seq INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE history_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            seq INTEGER NOT NULL,
            author_id INTEGER REFERENCES members(id) ON DELETE SET NULL,
            client_message_id TEXT NOT NULL,
            payload_hash TEXT NOT NULL,
            body TEXT NOT NULL,
            body_bytes INTEGER NOT NULL,
            created_at_ms INTEGER NOT NULL,
            edited_at_ms INTEGER,
            reply_to_seq INTEGER,
            kind TEXT,
            meta TEXT,
            changed_seq INTEGER,
            UNIQUE (channel_id, seq),
            UNIQUE (channel_id, author_id, client_message_id)
        );
        CREATE TABLE history_receipts (
            channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            author_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
            client_message_id TEXT NOT NULL,
            message_id INTEGER NOT NULL,
            message_seq INTEGER NOT NULL,
            payload_hash TEXT NOT NULL,
            deleted_reason TEXT CHECK (deleted_reason IS NULL OR deleted_reason IN ('deleted', 'expired')),
            deleted_at_ms INTEGER,
            PRIMARY KEY (channel_id, author_id, client_message_id)
        ) WITHOUT ROWID;
        CREATE TABLE history_deletions (
            channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            change_seq INTEGER NOT NULL,
            message_id INTEGER NOT NULL,
            message_seq INTEGER NOT NULL,
            reason TEXT NOT NULL CHECK (reason IN ('deleted', 'expired')),
            deleted_at_ms INTEGER NOT NULL,
            PRIMARY KEY (channel_id, change_seq)
        ) WITHOUT ROWID;
        CREATE TABLE history_mentions (
            member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
            channel_id INTEGER NOT NULL,
            seq INTEGER NOT NULL,
            message_id INTEGER NOT NULL REFERENCES history_messages(id) ON DELETE CASCADE,
            PRIMARY KEY (member_id, channel_id, seq)
        ) WITHOUT ROWID;
        ",
    )?;

    let before_master: Vec<(String, String, Option<String>)> = db
        .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let err = history::schema(&db).expect_err("pre-WP6 history database must be refused");
    assert!(err.to_string().contains("pre-rc.5"), "{err:#}");

    let after_master: Vec<(String, String, Option<String>)> = db
        .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(after_master, before_master, "pre-WP6 database must not be half-migrated");
    Ok(())
}

// =========================================================================
// WP6 required host tests (IMPLEMENTATION.md, "Required Rust host tests
// (WP6 backend)", contract v3.6). Each request runs through
// `execute_with_commit`, the entry point the product host uses, so every
// committed transaction's events (what the host publishes, in commit order)
// are captured. Delivery through the product event bus and its replay are
// covered in tests/product/wp6.rs.
// =========================================================================

type Committed = Vec<history::CommittedEvents>;

/// Run one wire command as the product host does, capturing the events of
/// every transaction it commits, in commit order.
fn exec_hooked(
    db: &mut Connection,
    token: Option<&str>,
    wire: Value,
    hook: Option<&history::HookFn>,
) -> (Result<Value>, Committed) {
    let cmd: Command = serde_json::from_value(wire).expect("wire command");
    let mut committed = Vec::new();
    let res = history::execute_with_commit(db, token, cmd, hook, |tx, events| {
        tx.commit()?;
        committed.push(events);
        Ok(())
    });
    (res, committed)
}

fn exec_ev(db: &mut Connection, token: &str, wire: Value) -> (Result<Value>, Committed) {
    exec_hooked(db, Some(token), wire, None)
}

/// One maintenance sweep (the host's retention loop); the events it would
/// publish, nothing for an empty sweep.
fn sweep(db: &mut Connection) -> Result<Committed> {
    let mut committed = Vec::new();
    history::maintain_with_commit(db, |tx, events| {
        tx.commit()?;
        if !events.is_empty() {
            committed.push(events);
        }
        Ok(())
    })?;
    Ok(committed)
}

fn keep_for(db: &mut Connection, secs: u64) -> Result<()> {
    history::configure(
        db,
        ConfigUpdate {
            retention_secs: Some(Some(secs)),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Make the row at `seq` due for retention expiry; nothing sweeps it until a
/// request or the maintenance loop runs cleanup.
fn make_due(db: &Connection, channel: i64, seq: i64) -> Result<()> {
    let n = db.execute(
        "UPDATE history_messages SET created_at_ms = 1 WHERE channel_id = ?1 AND seq = ?2",
        params![channel, seq],
    )?;
    assert_eq!(n, 1, "no row at seq {seq}");
    Ok(())
}

/// Post an unrelated main-feed message and make it due.
fn due_row(db: &mut Connection, token: &str, channel: i64, cid: &str) -> Result<i64> {
    let seq = send(db, token, channel, cid, "unrelated")?["seq"]
        .as_i64()
        .unwrap();
    make_due(db, channel, seq)?;
    Ok(seq)
}

fn seq_of(v: &Value) -> i64 {
    v["message"]["seq"].as_i64().expect("message seq")
}

fn id_of(v: &Value) -> i64 {
    v["message"]["message_id"].as_i64().expect("message id")
}

fn expired_of(committed: &Committed) -> Vec<&history::ExpiredEvent> {
    committed.iter().flat_map(|c| c.expired.iter()).collect()
}

fn writes_of(committed: &Committed) -> Vec<&history::WriteEvent> {
    committed.iter().filter_map(|c| c.write.as_ref()).collect()
}

fn chat_revision(committed: &Committed) -> i64 {
    match writes_of(committed).as_slice() {
        [history::WriteEvent::Chat { change_seq, .. }] => *change_seq,
        other => panic!("expected one chat, got {other:?}"),
    }
}

/// (next_seq, next_change_seq) of a channel.
fn cursors(db: &Connection, channel: i64) -> Result<(i64, i64)> {
    Ok(db.query_row(
        "SELECT next_seq, next_change_seq FROM history_channel_state WHERE channel_id = ?1",
        [channel],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

fn count(db: &Connection, sql: &str) -> Result<i64> {
    Ok(db.query_row(sql, [], |r| r.get(0))?)
}

fn has_receipt(db: &Connection, author: i64, cid: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM history_receipts WHERE author_id = ?1 AND client_message_id = ?2)",
        params![author, cid],
        |r| r.get(0),
    )?)
}

fn has_message(db: &Connection, channel: i64, seq: i64) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM history_messages WHERE channel_id = ?1 AND seq = ?2)",
        params![channel, seq],
        |r| r.get(0),
    )?)
}

fn sync_from(
    db: &mut Connection,
    token: &str,
    channel: i64,
    after_seq: i64,
    after_change_seq: i64,
) -> Result<Value> {
    run(
        db,
        Some(token),
        json!({"op":"sync","channel_id":channel,"after_seq":after_seq,
               "after_change_seq":after_change_seq,"limit":100}),
    )
}

/// Every tombstone from `after_change_seq` on, following `next_change_seq`.
fn all_tombstones(db: &mut Connection, token: &str, channel: i64, from: i64) -> Result<Vec<Value>> {
    let mut cursor = from;
    let mut out = Vec::new();
    loop {
        let latest = sync_from(db, token, channel, i64::MAX / 2, cursor)?;
        out.extend(latest["deletions"].as_array().unwrap().iter().cloned());
        let next = latest["next_change_seq"].as_i64().unwrap();
        if latest["has_more_deletions"] != true {
            return Ok(out);
        }
        assert!(next > cursor, "paging makes progress");
        cursor = next;
    }
}

fn tombstone(tombstones: &[Value], seq: i64) -> &Value {
    let found: Vec<&Value> = tombstones.iter().filter(|d| d["seq"] == seq).collect();
    assert_eq!(found.len(), 1, "one tombstone for seq {seq}: {tombstones:?}");
    found[0]
}

fn receipt_of(db: &mut Connection, token: &str, channel: i64, cid: &str) -> Result<Value> {
    run(
        db,
        Some(token),
        json!({"op":"get_receipt","channel_id":channel,"client_message_id":cid}),
    )
}

/// The same seeded store as `setup_db`, in a WAL file a second connection
/// (the sweeper) can share.
fn setup_file_db(dir: &std::path::Path) -> Result<(Connection, std::path::PathBuf)> {
    let path = dir.join("history.sqlite");
    let db = Connection::open(&path)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    accounts::schema(&db)?;
    history::schema(&db)?;
    accounts::add_channel(&db, 1, "text", false)?;
    accounts::add_channel(&db, 2, "voice", false)?;
    accounts::add_channel(&db, 3, "text", true)?;
    accounts::add_member(&db, 10, "tok-alice")?;
    accounts::add_member(&db, 20, "tok-bob")?;
    accounts::add_member(&db, 30, "tok-charlie")?;
    accounts::grant_channel(&db, 3, 10)?;
    accounts::grant_channel(&db, 3, 20)?;
    accounts::set_name(&db, 10, "Alice")?;
    accounts::set_name(&db, 20, "Bob")?;
    accounts::set_name(&db, 30, "Charlie")?;
    Ok((db, path))
}

fn second_connection(path: &std::path::Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(10))?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(db)
}

/// The receipt digest a pre-WP6 host stored for a text-only main-feed send.
fn legacy_payload_hash(body: &str) -> String {
    let mut ctx = ring::digest::Context::new(&SHA256);
    ctx.update(b"noise/history/msg/v1");
    ctx.update(&(body.len() as u64).to_le_bytes());
    ctx.update(body.as_bytes());
    ctx.update(&0u64.to_le_bytes());
    ctx.finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn reply_validates_root_after_cleanup() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    let root_seq = send(&mut db, "tok-alice", 1, "root", "root")?["seq"]
        .as_i64()
        .unwrap();
    make_due(&db, 1, root_seq)?;
    let before = cursors(&db, 1)?;
    let (res, committed) = exec_ev(
        &mut db,
        "tok-bob",
        json!({"op":"send_message","channel_id":1,"client_message_id":"late",
               "body":"late reply","thread_root_seq":root_seq}),
    );
    assert_eq!(
        denied_of(res),
        Denied::ConflictDetail("thread_root_gone", "expired")
    );
    // The cleanup committed and publishes; the send wrote nothing.
    assert_eq!(committed.len(), 1, "{committed:?}");
    assert!(writes_of(&committed).is_empty(), "no chat: {committed:?}");
    let expired = expired_of(&committed);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].seqs, vec![root_seq]);
    assert!(!has_message(&db, 1, root_seq)?, "the expiry is committed");
    assert_eq!(cursors(&db, 1)?.0, before.0, "no seq allocated");
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM history_messages WHERE client_message_id = 'late'")?,
        0,
        "no child row"
    );
    assert!(!has_receipt(&db, 20, "late")?, "no send receipt");
    assert_eq!(receipt_of(&mut db, "tok-bob", 1, "late")?["status"], "not_found");
    let tombs = all_tombstones(&mut db, "tok-bob", 1, 0)?;
    let t = tombstone(&tombs, root_seq);
    assert_eq!((t["reason"].as_str(), t["change_seq"].as_i64()), (Some("expired"), Some(expired[0].change_seq)));
    Ok(())
}

#[test]
fn pin_validates_target_after_cleanup() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    keep_for(&mut db, 3600)?;
    let target = send(&mut db, "tok-bob", 1, "target", "pin me")?;
    let (seq, id) = (target["seq"].as_i64().unwrap(), target["message_id"].as_i64().unwrap());
    make_due(&db, 1, seq)?;
    let (res, committed) = exec_ev(
        &mut db,
        "tok-alice",
        json!({"op":"pin_message","channel_id":1,"message_id":id,"pinned":true}),
    );
    assert_eq!(denied_of(res), Denied::NotFound);
    assert!(writes_of(&committed).is_empty(), "no chat: {committed:?}");
    let expired = expired_of(&committed);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].seqs, vec![seq]);
    assert!(expired[0].pins_removed.is_empty(), "it was never pinned");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_pins")?, 0, "no pin");
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?,
        0,
        "no pin row"
    );
    let tombs = all_tombstones(&mut db, "tok-alice", 1, 0)?;
    let t = tombstone(&tombs, seq);
    assert_eq!((t["reason"].as_str(), t["change_seq"].as_i64()), (Some("expired"), Some(expired[0].change_seq)));
    Ok(())
}

#[test]
fn receipt_replay_skips_retention() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut db, path) = setup_file_db(tmp.path())?;
    keep_for(&mut db, 3600)?;
    let original = send_full(&mut db, "tok-alice", 1, "m1", "hello")?;
    let unrelated = due_row(&mut db, "tok-bob", 1, "u1")?;
    let replay = json!({"op":"send_message","channel_id":1,"client_message_id":"m1","body":"hello"});
    let state = |db: &Connection| -> Result<(i64, i64, i64, i64)> {
        let (s, c) = cursors(db, 1)?;
        Ok((s, c, count(db, "SELECT COUNT(*) FROM history_messages")?, count(db, "SELECT COUNT(*) FROM history_deletions")?))
    };

    // The sweeper is paused: the replay leaves the due row, the cursors and
    // the event stream untouched.
    let before = state(&db)?;
    let (res, committed) = exec_ev(&mut db, "tok-alice", replay.clone());
    let res = res?;
    assert_eq!(res["deduplicated"], true);
    assert_eq!((res["message"]["message_id"].clone(), res["message"]["seq"].clone()),
               (original["message"]["message_id"].clone(), original["message"]["seq"].clone()));
    assert!(committed.is_empty(), "a replay publishes nothing: {committed:?}");
    assert_eq!(state(&db)?, before);
    assert!(has_message(&db, 1, unrelated)?, "the due row is still there");

    // A concurrent sweep commits while the replay waits for its transaction:
    // only the sweep publishes, at its own revision.
    let swept = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let hook = {
        let sweeper = std::sync::Mutex::new(second_connection(&path)?);
        let swept = swept.clone();
        move |point: &str| {
            if point == "before_send_tx" {
                let mut conn = sweeper.lock().unwrap();
                swept.lock().unwrap().extend(sweep(&mut conn).unwrap());
            }
        }
    };
    let (res, committed) =
        exec_hooked(&mut db, Some("tok-alice"), replay, Some(&hook as &history::HookFn));
    assert_eq!(res?["deduplicated"], true);
    assert!(committed.is_empty(), "the replay still publishes nothing");
    let swept = std::mem::take(&mut *swept.lock().unwrap());
    let expired = expired_of(&swept);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].seqs, vec![unrelated]);
    let (_, change) = cursors(&db, 1)?;
    assert_eq!(expired[0].change_seq, change - 1, "the sweep's own commit revision");
    assert_eq!(change, before.1 + 1, "only the sweep's tombstone moved the cursor");
    let tombs = all_tombstones(&mut db, "tok-alice", 1, 0)?;
    assert_eq!(tombstone(&tombs, unrelated)["change_seq"], expired[0].change_seq);
    Ok(())
}

#[test]
fn send_error_precedence_after_cleanup() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    keep_for(&mut db, 3600)?;
    let live = seq_of(&send_full(&mut db, "tok-alice", 1, "live", "live root")?);
    let reply = seq_of(&send_reply(&mut db, "tok-bob", 1, "reply", "a reply", live)?);
    let pinned = send_full(&mut db, "tok-alice", 1, "pinned", "pinned root")?;
    run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":id_of(&pinned),"pinned":true}))?;
    let system: i64 = db.query_row("SELECT seq FROM history_messages WHERE kind = 'pin'", [], |r| r.get(0))?;
    let deleted = send_full(&mut db, "tok-alice", 1, "deleted", "deleted root")?;
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&deleted)}))?;
    let deleted = seq_of(&deleted);
    let expiring_a = seq_of(&send_full(&mut db, "tok-alice", 1, "exp-a", "expiring root a")?);
    let expiring_b = seq_of(&send_full(&mut db, "tok-alice", 1, "exp-b", "expiring root b")?);

    let mut n = 0;
    // `also_expires` is made due after the filler is posted (that send runs
    // cleanup too), so this request is the one that expires it.
    let mut case = |db: &mut Connection, extra: Value, expected: Denied, also_expires: Option<i64>| -> Result<()> {
        n += 1;
        let filler = due_row(db, "tok-charlie", 1, &format!("filler-{n}"))?;
        if let Some(seq) = also_expires {
            make_due(db, 1, seq)?;
        }
        let cid = format!("fresh-{n}");
        let mut wire = json!({"op":"send_message","channel_id":1,"client_message_id":cid,"body":"text"});
        for (k, v) in extra.as_object().unwrap() {
            wire[k] = v.clone();
        }
        let (rows_before, next_seq) = (count(db, "SELECT COUNT(*) FROM history_messages")?, cursors(db, 1)?.0);
        let (res, committed) = exec_ev(db, "tok-bob", wire.clone());
        assert_eq!(denied_of(res), expected, "{wire}");
        assert!(writes_of(&committed).is_empty(), "no chat for {wire}");
        let expired: Vec<i64> = expired_of(&committed).iter().flat_map(|e| e.seqs.clone()).collect();
        let mut want = vec![filler];
        want.extend(also_expires);
        want.sort_unstable();
        assert_eq!(expired, want, "every due expiry publishes for {wire}");
        let removed = want.len() as i64;
        assert_eq!(count(db, "SELECT COUNT(*) FROM history_messages")?, rows_before - removed, "no new message for {wire}");
        assert_eq!(cursors(db, 1)?.0, next_seq, "no seq allocated for {wire}");
        assert!(!has_receipt(db, 20, &cid)?, "no receipt for {wire}");
        Ok(())
    };

    // A quote with a malformed root: the root error.
    for bad in [json!("7"), json!(0), json!(-3), json!(1.5), json!(true), json!([live])] {
        case(&mut db, json!({"thread_root_seq": bad, "reply_to_seq": live}), Denied::InvalidInput("thread_root_seq"), None)?;
    }
    // A quote with any valid root number: the quote error, before lookup.
    for root in [live, 999_999, reply, system, deleted] {
        case(&mut db, json!({"thread_root_seq": root, "reply_to_seq": live}), Denied::InvalidInput("reply_to_seq"), None)?;
    }
    case(&mut db, json!({"thread_root_seq": expiring_a, "reply_to_seq": live}), Denied::InvalidInput("reply_to_seq"), Some(expiring_a))?;

    // Without a quote, each lookup error comes before the ordinary checks.
    case(&mut db, json!({"thread_root_seq": 999_999, "body": 5}), Denied::InvalidInput("thread_root_seq"), None)?;
    case(&mut db, json!({"thread_root_seq": reply, "upload_ids": "none"}), Denied::InvalidInput("thread_root_seq"), None)?;
    case(&mut db, json!({"thread_root_seq": system, "body": ""}), Denied::InvalidInput("thread_root_seq"), None)?;
    case(&mut db, json!({"thread_root_seq": deleted, "body": 5}), Denied::ConflictDetail("thread_root_gone", "deleted"), None)?;
    case(&mut db, json!({"thread_root_seq": expiring_a, "client_message_id": 5}), Denied::ConflictDetail("thread_root_gone", "expired"), None)?;
    case(&mut db, json!({"thread_root_seq": expiring_b, "body": 5}), Denied::ConflictDetail("thread_root_gone", "expired"), Some(expiring_b))?;

    // A live root gets the ordinary errors, in Host order.
    case(&mut db, json!({"thread_root_seq": live, "client_message_id": 5, "body": 5}), Denied::InvalidInput("client_message_id"), None)?;
    case(&mut db, json!({"thread_root_seq": live, "body": 5, "upload_ids": "none"}), Denied::InvalidInput("body"), None)?;
    case(&mut db, json!({"thread_root_seq": live, "upload_ids": [7]}), Denied::InvalidInput("upload_ids"), None)?;
    case(&mut db, json!({"thread_root_seq": live, "body": ""}), Denied::InvalidInput("empty_message"), None)?;
    case(&mut db, json!({"thread_root_seq": live, "upload_ids": ["not-staged"]}), Denied::NotFound, None)?;
    Ok(())
}

#[test]
fn receipt_mismatch_commits_cleanup() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    let root = send_full(&mut db, "tok-alice", 1, "root", "root")?;
    let other = seq_of(&send_full(&mut db, "tok-alice", 1, "other", "other root")?);
    let reply = send_reply(&mut db, "tok-bob", 1, "rep", "hi", seq_of(&root))?;
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&root)}))?;
    type StoredReceiptRow = (i64, i64, String, Option<i64>, Option<String>, Option<i64>);
    let stored = |db: &Connection| -> Result<StoredReceiptRow> {
        Ok(db.query_row(
            "SELECT message_id, message_seq, payload_hash, thread_root_seq, deleted_reason, deleted_at_ms
             FROM history_receipts WHERE author_id = 20 AND client_message_id = 'rep'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?)
    };
    let original = stored(&db)?;
    assert_eq!(original.4.as_deref(), Some("deleted"), "the reply went with its root");
    let (after_seq, after_change) = {
        let s = sync_from(&mut db, "tok-bob", 1, 0, 0)?;
        (s["latest_seq"].as_i64().unwrap(), s["current_change_seq"].as_i64().unwrap())
    };

    let root_seq = seq_of(&root);
    let mut fillers = Vec::new();
    let mut published = Vec::new();
    for (k, changed) in [
        json!({"body": "changed", "thread_root_seq": root_seq}),
        json!({"body": "hi", "thread_root_seq": root_seq, "upload_ids": ["abc"]}),
        json!({"body": "hi", "thread_root_seq": other}),
        json!({"body": "hi", "thread_root_seq": "bad"}),
        json!({"body": "hi", "thread_root_seq": -1, "reply_to_seq": other}),
        json!({"body": "changed", "thread_root_seq": root_seq, "reply_to_seq": other}),
        json!({"body": "hi"}),
    ]
    .into_iter()
    .enumerate()
    {
        let filler = due_row(&mut db, "tok-charlie", 1, &format!("filler-{k}"))?;
        fillers.push(filler);
        let mut wire = json!({"op":"send_message","channel_id":1,"client_message_id":"rep"});
        for (key, v) in changed.as_object().unwrap() {
            wire[key] = v.clone();
        }
        let (res, committed) = exec_ev(&mut db, "tok-bob", wire.clone());
        assert_eq!(denied_of(res), Denied::Conflict("client_message_id_mismatch"), "{wire}");
        assert!(writes_of(&committed).is_empty(), "no chat for {wire}");
        let expired = expired_of(&committed);
        assert_eq!(expired.len(), 1, "{wire}");
        assert_eq!(expired[0].seqs, vec![filler], "only the committed expiry for {wire}");
        published.push((filler, expired[0].change_seq));
        assert_eq!(stored(&db)?, original, "the original receipt is intact after {wire}");
    }
    assert_eq!(seq_of(&reply), original.1);
    let r = receipt_of(&mut db, "tok-bob", 1, "rep")?;
    assert_eq!((r["status"].as_str(), r["reason"].as_str()), (Some("deleted"), Some("deleted")));
    // Sync from before the retries: only the expiries, at their published revisions.
    let s = sync_from(&mut db, "tok-bob", 1, after_seq, after_change)?;
    assert!(s["messages"].as_array().unwrap().is_empty(), "no new message: {s}");
    assert!(s["updates"].as_array().unwrap().is_empty(), "no update: {s}");
    let tombs: Vec<(i64, i64)> = s["deletions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            assert_eq!(d["reason"], "expired");
            (d["seq"].as_i64().unwrap(), d["change_seq"].as_i64().unwrap())
        })
        .collect();
    assert_eq!(tombs, published);
    Ok(())
}

#[test]
fn legacy_receipt_rejects_explicit_root() -> Result<()> {
    let mut db = setup_db()?;
    let legacy = send_full(&mut db, "tok-alice", 1, "legacy", "from before the upgrade")?;
    // A main-feed receipt keeps the pre-WP6 digest and no root: it is the
    // receipt an older host stored.
    let (hash, root): (String, Option<i64>) = db.query_row(
        "SELECT payload_hash, thread_root_seq FROM history_receipts WHERE client_message_id = 'legacy'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!((hash, root), (legacy_payload_hash("from before the upgrade"), None));
    let live = seq_of(&send_full(&mut db, "tok-bob", 1, "live", "live root")?);
    let gone = send_full(&mut db, "tok-bob", 1, "gone", "removed root")?;
    run(&mut db, Some("tok-bob"), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&gone)}))?;
    let before = cursors(&db, 1)?;
    for root in [json!(live), json!(seq_of(&gone)), json!(seq_of(&legacy)), json!(999_999)] {
        let (res, committed) = exec_ev(
            &mut db,
            "tok-alice",
            json!({"op":"send_message","channel_id":1,"client_message_id":"legacy",
                   "body":"from before the upgrade","thread_root_seq":root}),
        );
        assert_eq!(denied_of(res), Denied::Conflict("client_message_id_mismatch"), "root {root}");
        assert!(committed.is_empty());
    }
    for root in [None, Some(Value::Null)] {
        let mut wire = json!({"op":"send_message","channel_id":1,"client_message_id":"legacy","body":"from before the upgrade"});
        if let Some(r) = root {
            wire["thread_root_seq"] = r;
        }
        let (res, committed) = exec_ev(&mut db, "tok-alice", wire);
        let res = res?;
        assert_eq!(res["deduplicated"], true);
        assert_eq!(res["message"]["message_id"], legacy["message"]["message_id"]);
        assert_eq!(res["message"]["seq"], legacy["message"]["seq"]);
        assert!(res["message"].get("thread_root_seq").is_none());
        assert!(committed.is_empty());
    }
    assert_eq!(cursors(&db, 1)?, before);
    // The original stays in the main feed, and the live root has no thread.
    let s = sync_from(&mut db, "tok-alice", 1, 0, 0)?;
    let feed = s["messages"].as_array().unwrap();
    let original = feed.iter().find(|m| m["client_message_id"] == "legacy").unwrap();
    assert!(original.get("thread_root_seq").is_none());
    assert!(feed.iter().find(|m| m["seq"] == live).unwrap().get("thread").is_none());
    Ok(())
}

#[test]
fn removed_rows_keep_root_kind() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    keep_for(&mut db, 3600)?;
    let live = seq_of(&send_full(&mut db, "tok-alice", 1, "live", "live root")?);
    let deleted_reply = send_reply(&mut db, "tok-alice", 1, "dr", "deleted reply", live)?;
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&deleted_reply)}))?;
    let expired_reply = seq_of(&send_reply(&mut db, "tok-alice", 1, "er", "expired reply", live)?);
    make_due(&db, 1, expired_reply)?;
    let pin_target = |db: &mut Connection, cid: &str| -> Result<i64> {
        let m = send_full(db, "tok-alice", 1, cid, "pinned")?;
        run(db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":id_of(&m),"pinned":true}))?;
        Ok(db.query_row("SELECT MAX(seq) FROM history_messages WHERE kind = 'pin'", [], |r| r.get(0))?)
    };
    let live_system = pin_target(&mut db, "p1")?;
    let deleted_system = pin_target(&mut db, "p2")?;
    let deleted_system_id: i64 = db.query_row(
        "SELECT id FROM history_messages WHERE channel_id = 1 AND seq = ?1",
        [deleted_system],
        |r| r.get(0),
    )?;
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":deleted_system_id}))?;
    let expired_system = pin_target(&mut db, "p3")?;
    make_due(&db, 1, expired_system)?;
    let deleted_root = send_full(&mut db, "tok-alice", 1, "droot", "deleted root")?;
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&deleted_root)}))?;
    let expired_root = seq_of(&send_full(&mut db, "tok-alice", 1, "eroot", "expired root")?);
    make_due(&db, 1, expired_root)?;
    assert!(!sweep(&mut db)?.is_empty(), "the due rows expire");
    let deleted_root = seq_of(&deleted_root);

    // Bob has never synced.
    let check = |db: &mut Connection, n: &str| -> Result<()> {
        for root in [seq_of(&deleted_reply), expired_reply, live_system, deleted_system, expired_system] {
            assert_eq!(
                denied_of(send_reply(db, "tok-bob", 1, &format!("{n}-{root}"), "reply", root)),
                Denied::InvalidInput("thread_root_seq"),
                "row kind outlives row {root}"
            );
        }
        assert_eq!(
            denied_of(send_reply(db, "tok-bob", 1, &format!("{n}-d"), "reply", deleted_root)),
            Denied::ConflictDetail("thread_root_gone", "deleted")
        );
        assert_eq!(
            denied_of(send_reply(db, "tok-bob", 1, &format!("{n}-e"), "reply", expired_root)),
            Denied::ConflictDetail("thread_root_gone", "expired")
        );
        Ok(())
    };
    check(&mut db, "first")?;
    // Prune every sync tombstone: the root kind and removal reason are durable.
    let (_, next_change) = cursors(&db, 1)?;
    db.execute("DELETE FROM history_deletions WHERE channel_id = 1", [])?;
    db.execute(
        "UPDATE history_channel_state SET compacted_change_seq = ?1 WHERE channel_id = 1",
        [next_change - 1],
    )?;
    check(&mut db, "pruned")?;
    Ok(())
}

#[test]
fn pin_lookup_before_sync_is_channel_scoped() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    // A plain send by Bob; Alice has never synced either channel.
    let m = send_full(&mut db, "tok-bob", 1, "plain", "plain message")?;
    let pinned = run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":id_of(&m),"pinned":true}))?;
    assert_eq!(pinned["channel_id"], 1);
    assert_eq!(pinned["message_id"], id_of(&m));
    assert_eq!(pinned["pinned"]["by"], 10);
    assert_eq!(pinned["pin_count"], 1);
    let listed = run(&mut db, Some("tok-alice"), json!({"op":"list_pins","channel_id":1}))?;
    assert_eq!(listed["pins"][0]["message_id"], id_of(&m));
    assert_eq!(listed["pins"][0]["pinned"]["by"], 10);
    // The same ID in another channel Alice can read and pin in.
    assert_eq!(
        denied_of(run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":3,"message_id":id_of(&m),"pinned":true}))),
        Denied::NotFound
    );
    assert_eq!(
        denied_of(run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":3,"message_id":id_of(&m),"pinned":false}))),
        Denied::NotFound
    );
    assert_eq!(run(&mut db, Some("tok-alice"), json!({"op":"list_pins","channel_id":3}))?["pins"], json!([]));
    Ok(())
}

#[test]
fn delete_permission_follows_cleanup_and_lookup() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    let delete = |id: i64| json!({"op":"delete_message","channel_id":1,"message_id":id});

    // Bob is neither author nor moderator; Alice's root is due.
    let due = send_full(&mut db, "tok-alice", 1, "due", "due root")?;
    make_due(&db, 1, seq_of(&due))?;
    let (res, committed) = exec_ev(&mut db, "tok-bob", delete(id_of(&due)));
    assert_eq!(denied_of(res), Denied::NotFound);
    assert!(writes_of(&committed).is_empty());
    assert_eq!(expired_of(&committed)[0].seqs, vec![seq_of(&due)], "the expiry committed and publishes");
    assert!(!has_message(&db, 1, seq_of(&due))?);

    // A live root of Alice's: forbidden, and a due unrelated row still expires.
    let live = send_full(&mut db, "tok-alice", 1, "live", "live root")?;
    let filler = due_row(&mut db, "tok-charlie", 1, "filler")?;
    let (res, committed) = exec_ev(&mut db, "tok-bob", delete(id_of(&live)));
    assert_eq!(denied_of(res), Denied::Forbidden);
    assert!(writes_of(&committed).is_empty());
    assert_eq!(expired_of(&committed)[0].seqs, vec![filler]);
    assert!(has_message(&db, 1, seq_of(&live))?);

    // The author deleting their own due root: not_found, the expiry committed.
    let own = send_full(&mut db, "tok-alice", 1, "own", "own due root")?;
    make_due(&db, 1, seq_of(&own))?;
    let (res, committed) = exec_ev(&mut db, "tok-alice", delete(id_of(&own)));
    assert_eq!(denied_of(res), Denied::NotFound);
    assert!(writes_of(&committed).is_empty());
    assert_eq!(expired_of(&committed)[0].seqs, vec![seq_of(&own)]);
    let r = receipt_of(&mut db, "tok-alice", 1, "own")?;
    assert_eq!((r["status"].as_str(), r["reason"].as_str()), (Some("deleted"), Some("expired")));
    Ok(())
}

#[test]
fn replay_of_due_message_skips_cleanup() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    let original = send_full(&mut db, "tok-alice", 1, "m", "due soon")?;
    make_due(&db, 1, seq_of(&original))?;
    let wire = json!({"op":"send_message","channel_id":1,"client_message_id":"m","body":"due soon"});
    let before = (cursors(&db, 1)?, count(&db, "SELECT COUNT(*) FROM history_deletions")?);

    // Paused sweeper: both endpoints read the stored, still-live row.
    let (res, committed) = exec_ev(&mut db, "tok-alice", wire.clone());
    let replay = res?;
    assert!(committed.is_empty());
    assert_eq!(replay["deduplicated"], true);
    assert_eq!(replay["message"]["message_id"], original["message"]["message_id"]);
    assert_eq!(replay["message"]["seq"], original["message"]["seq"]);
    assert_eq!(replay["message"]["body"], "due soon");
    let receipt = receipt_of(&mut db, "tok-alice", 1, "m")?;
    assert_eq!(receipt["status"], "delivered");
    assert_eq!(receipt["message"], replay["message"], "the same delivered result");
    assert!(has_message(&db, 1, seq_of(&original))?);
    assert_eq!((cursors(&db, 1)?, count(&db, "SELECT COUNT(*) FROM history_deletions")?), before);
    let r: Option<String> = db.query_row("SELECT deleted_reason FROM history_receipts WHERE client_message_id = 'm'", [], |r| r.get(0))?;
    assert_eq!(r, None, "the receipt is unchanged");

    // The sweep commits: both now report the expiry and its time.
    let swept = sweep(&mut db)?;
    assert_eq!(expired_of(&swept)[0].seqs, vec![seq_of(&original)]);
    let (res, committed) = exec_ev(&mut db, "tok-alice", wire);
    let replay = res?;
    assert!(committed.is_empty());
    assert_eq!(replay["deduplicated"], true);
    assert!(replay["message"].is_null());
    assert_eq!(replay["deleted"]["reason"], "expired");
    assert_eq!(replay["deleted"]["message_id"], original["message"]["message_id"]);
    assert_eq!(replay["deleted"]["seq"], original["message"]["seq"]);
    let receipt = receipt_of(&mut db, "tok-alice", 1, "m")?;
    assert_eq!((receipt["status"].as_str(), receipt["reason"].as_str()), (Some("deleted"), Some("expired")));
    assert_eq!(receipt["deleted_at_ms"], replay["deleted"]["deleted_at_ms"]);
    assert!(receipt["deleted_at_ms"].as_i64().unwrap() > 0);
    Ok(())
}

#[test]
fn cleanup_survives_rejected_and_idle_mutations() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    keep_for(&mut db, 3600)?;
    let state = |db: &Connection| -> Result<(i64, i64, i64, i64)> {
        Ok((
            cursors(db, 1)?.0,
            count(db, "SELECT COUNT(*) FROM history_pins")?,
            count(db, "SELECT COUNT(*) FROM history_thread_read WHERE member_id = 20")?,
            count(db, "SELECT COALESCE(MAX(clock), 0) FROM history_read_clock")?,
        ))
    };
    // Checks one request: the expected seqs expire and publish with no write,
    // and the change cursor moves by the tombstones alone.
    let expect_cleanup_only = |db: &Connection, committed: &Committed, before: (i64, i64), seqs: Vec<i64>| -> Result<()> {
        assert!(writes_of(committed).is_empty(), "no chat or read: {committed:?}");
        let expired: Vec<i64> = expired_of(committed).iter().flat_map(|e| e.seqs.clone()).collect();
        assert_eq!(expired, seqs);
        let (next_seq, next_change) = cursors(db, 1)?;
        assert_eq!(next_seq, before.0, "no requested row");
        assert_eq!(next_change, before.1 + seqs.len() as i64, "only cleanup's cursor advance");
        for e in expired_of(committed) {
            assert_eq!(e.change_seq, next_change - 1, "the commit revision");
        }
        Ok(())
    };

    // The root expires during a thread read.
    let root = seq_of(&send_full(&mut db, "tok-alice", 1, "r1", "root one")?);
    let reply = seq_of(&send_reply(&mut db, "tok-alice", 1, "r1-1", "reply", root)?);
    make_due(&db, 1, root)?;
    let before = (cursors(&db, 1)?, state(&db)?);
    let (res, committed) = exec_ev(&mut db, "tok-bob", json!({"op":"mark_thread_read","channel_id":1,"root_seq":root,"seq":reply}));
    assert_eq!(denied_of(res), Denied::NotFound);
    expect_cleanup_only(&db, &committed, before.0, vec![root, reply])?;
    assert_eq!(state(&db)?.2, before.1.2, "no marker");
    assert_eq!(state(&db)?.3, before.1.3, "no read version bump");

    // The root expires during its delete: the ordinary lookup error.
    let doomed = send_full(&mut db, "tok-alice", 1, "r2", "root two")?;
    make_due(&db, 1, seq_of(&doomed))?;
    let before = cursors(&db, 1)?;
    let (res, committed) = exec_ev(&mut db, "tok-alice", json!({"op":"delete_message","channel_id":1,"message_id":id_of(&doomed)}));
    assert_eq!(denied_of(res), Denied::NotFound);
    expect_cleanup_only(&db, &committed, before, vec![seq_of(&doomed)])?;

    // Repeat pin, repeat unpin and a read that does not advance, each while
    // an unrelated row expires: the current no-op result.
    let pinned = send_full(&mut db, "tok-alice", 1, "p", "pinned")?;
    let first = run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":id_of(&pinned),"pinned":true}))?;
    let unpinned = send_full(&mut db, "tok-alice", 1, "u", "never pinned")?;
    let thread = seq_of(&send_full(&mut db, "tok-alice", 1, "t", "thread")?);
    let last = seq_of(&send_reply(&mut db, "tok-alice", 1, "t-1", "reply", thread)?);
    let marked = run(&mut db, Some("tok-bob"), json!({"op":"mark_thread_read","channel_id":1,"root_seq":thread,"seq":last}))?;
    let pin_rows = count(&db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?;
    for (k, (token, wire)) in [
        ("tok-alice", json!({"op":"pin_message","channel_id":1,"message_id":id_of(&pinned),"pinned":true})),
        ("tok-alice", json!({"op":"pin_message","channel_id":1,"message_id":id_of(&unpinned),"pinned":false})),
        ("tok-bob", json!({"op":"mark_thread_read","channel_id":1,"root_seq":thread,"seq":thread})),
        ("tok-bob", json!({"op":"mark_thread_read","channel_id":1,"root_seq":thread,"seq":last})),
    ]
    .into_iter()
    .enumerate()
    {
        let filler = due_row(&mut db, "tok-charlie", 1, &format!("filler-{k}"))?;
        let before = (cursors(&db, 1)?, state(&db)?);
        let (res, committed) = exec_ev(&mut db, token, wire.clone());
        let res = res?;
        expect_cleanup_only(&db, &committed, before.0, vec![filler])?;
        assert_eq!(state(&db)?.1, before.1.1, "pins unchanged by {wire}");
        assert_eq!(state(&db)?.3, before.1.3, "no read version bump by {wire}");
        match k {
            0 => {
                assert_eq!(res["pinned"], first["pinned"]);
                assert_eq!(res["pin_count"], 1);
            }
            1 => {
                assert!(res["pinned"].is_null());
                assert_eq!(res["pin_count"], 1);
            }
            _ => {
                assert_eq!(res["thread"]["last_read_seq"], last);
                assert_eq!(res["read"]["version"], marked["read"]["version"]);
            }
        }
    }
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?, pin_rows, "no pin row");
    Ok(())
}

type SharedLog = std::sync::Arc<std::sync::Mutex<Committed>>;

/// A hook that, at `point`, runs `work` on its own connection to the same
/// store and logs what it commits. `work` runs inside the request, before the
/// request's next step.
fn hook_running(
    point: &'static str,
    path: &std::path::Path,
    work: impl Fn(&mut Connection) -> Result<Committed> + Send + Sync + 'static,
) -> Result<(Box<history::HookFn>, SharedLog)> {
    let log: SharedLog = Default::default();
    let conn = std::sync::Mutex::new(second_connection(path)?);
    let out = log.clone();
    Ok((
        Box::new(move |at: &str| {
            if at == point {
                let mut conn = conn.lock().unwrap();
                out.lock().unwrap().extend(work(&mut conn).unwrap());
            }
        }),
        log,
    ))
}

/// A hook that, at `point`, waits `lead` (so rows created `lead` before
/// now become due under a short retention), starts a sweep on its own
/// connection and returns while that sweep waits for the request's write
/// lock. Join the handle after the request returns.
type SweepHandle = std::sync::Arc<std::sync::Mutex<Option<std::thread::JoinHandle<Result<Committed>>>>>;

/// Threads whose SQLite connection has waited on a lock (the busy handler
/// ran): proof that a sweep is blocked behind a request's write lock.
static LOCK_WAITERS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>> =
    std::sync::LazyLock::new(Default::default);

fn note_lock_wait(_attempt: i32) -> bool {
    LOCK_WAITERS.lock().unwrap().insert(std::thread::current().id());
    std::thread::sleep(std::time::Duration::from_millis(5));
    true
}

fn hook_starting_sweep(
    point: &'static str,
    path: &std::path::Path,
    lead: std::time::Duration,
) -> (Box<history::HookFn>, SweepHandle) {
    let handle: SweepHandle = Default::default();
    let slot = handle.clone();
    let path = path.to_path_buf();
    (
        Box::new(move |at: &str| {
            if at == point {
                std::thread::sleep(lead);
                let path = path.clone();
                let sweeper = std::thread::spawn(move || {
                    let mut conn = second_connection(&path)?;
                    conn.busy_handler(Some(note_lock_wait))?;
                    sweep(&mut conn)
                });
                // Go on only once the sweep is waiting on this request's
                // write lock (its busy handler ran), not after a guess.
                let id = sweeper.thread().id();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !LOCK_WAITERS.lock().unwrap().contains(&id) {
                    assert!(!sweeper.is_finished(), "the sweep finished without waiting on the lock");
                    assert!(std::time::Instant::now() < deadline, "the sweep never reached the write lock");
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                *slot.lock().unwrap() = Some(sweeper);
            }
        }),
        handle,
    )
}

fn join_sweep(handle: &SweepHandle) -> Result<Committed> {
    handle
        .lock()
        .unwrap()
        .take()
        .expect("the sweep was started")
        .join()
        .expect("sweep thread")
}

fn set_created(db: &Connection, channel: i64, seq: i64, at_ms: i64) -> Result<()> {
    let n = db.execute(
        "UPDATE history_messages SET created_at_ms = ?3 WHERE channel_id = ?1 AND seq = ?2",
        params![channel, seq, at_ms],
    )?;
    assert_eq!(n, 1);
    Ok(())
}

fn reply_wire(cid: &str, root: i64) -> Value {
    json!({"op":"send_message","channel_id":1,"client_message_id":cid,"body":"a reply","thread_root_seq":root})
}

#[test]
fn independent_sweep_keeps_its_revision() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut db, path) = setup_file_db(tmp.path())?;
    keep_for(&mut db, 3600)?;
    let root = seq_of(&send_full(&mut db, "tok-alice", 1, "root", "live root")?);
    let unrelated = due_row(&mut db, "tok-charlie", 1, "unrelated")?;
    let (_, before_change) = cursors(&db, 1)?;
    // The sweep commits while the reply waits for its write transaction.
    let (hook, swept) = hook_running("before_send_tx", &path, sweep)?;
    let (res, committed) = exec_hooked(&mut db, Some("tok-bob"), reply_wire("reply", root), Some(&*hook));
    let reply = res?;
    let swept = swept.lock().unwrap().clone();
    let expired = expired_of(&swept);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].seqs, vec![unrelated]);
    let sweep_revision = expired[0].change_seq;
    assert_eq!(sweep_revision, before_change, "the sweep's own commit revision");
    // The reply carries no expiry and a later revision.
    assert!(expired_of(&committed).is_empty(), "{committed:?}");
    let chat = chat_revision(&committed);
    assert!(chat > sweep_revision, "chat {chat} after sweep {sweep_revision}");
    // Sync and its replay: the tombstone keeps the sweep revision; the root
    // update carries the reply's.
    for _ in 0..2 {
        let s = sync_from(&mut db, "tok-bob", 1, 0, before_change - 1)?;
        let tombs = s["deletions"].as_array().unwrap();
        assert_eq!(tombstone(tombs, unrelated)["change_seq"], sweep_revision);
        assert_eq!(s["current_change_seq"], chat);
        let root_update = s["updates"].as_array().unwrap().iter().find(|m| m["seq"] == root).unwrap();
        assert_eq!(root_update["thread"]["last_reply_seq"], reply["message"]["seq"]);
    }
    let later = sync_from(&mut db, "tok-bob", 1, 0, sweep_revision)?;
    assert!(later["deletions"].as_array().unwrap().is_empty(), "nothing re-delivered past the sweep revision");
    Ok(())
}

#[test]
fn sweep_races_reply_to_same_root() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut db, path) = setup_file_db(tmp.path())?;
    keep_for(&mut db, 3600)?;

    // The reply pauses before its write transaction; a sweep expires its root.
    let root = seq_of(&send_full(&mut db, "tok-alice", 1, "root", "doomed root")?);
    let (hook, swept) = hook_running("before_send_tx", &path, move |conn| {
        make_due(conn, 1, root)?;
        sweep(conn)
    })?;
    let (res, committed) = exec_hooked(&mut db, Some("tok-bob"), reply_wire("late", root), Some(&*hook));
    assert_eq!(denied_of(res), Denied::ConflictDetail("thread_root_gone", "expired"));
    assert!(committed.is_empty(), "only the sweep publishes: {committed:?}");
    let swept = swept.lock().unwrap().clone();
    assert_eq!(expired_of(&swept).len(), 1);
    assert_eq!(expired_of(&swept)[0].seqs, vec![root]);
    assert_eq!(count(&db, &format!("SELECT COUNT(*) FROM history_messages WHERE thread_root_seq = {root}"))?, 0, "no orphan reply");
    assert!(!has_receipt(&db, 20, "late")?, "no receipt");

    // Reversed: the root is live at validation and due when the sweep runs.
    // The sweep starts between lookup and insert, waits, then expires both.
    keep_for(&mut db, 2)?;
    let root = seq_of(&send_full(&mut db, "tok-alice", 1, "root-2", "root due soon")?);
    set_created(&db, 1, root, now_ms() - 1_500)?;
    let (hook, handle) = hook_starting_sweep("after_send_root_lookup", &path, std::time::Duration::from_millis(700));
    let (res, committed) = exec_hooked(&mut db, Some("tok-bob"), reply_wire("in-time", root), Some(&*hook));
    let reply = res?;
    assert_eq!(reply["deduplicated"], false);
    assert!(expired_of(&committed).is_empty(), "the root was live for the reply");
    let chat = chat_revision(&committed);
    let swept = join_sweep(&handle)?;
    let expired = expired_of(&swept);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].seqs, vec![root, seq_of(&reply)], "the waiting sweep expires both rows");
    assert!(expired[0].change_seq > chat);
    let r = receipt_of(&mut db, "tok-bob", 1, "in-time")?;
    assert_eq!((r["status"].as_str(), r["reason"].as_str()), (Some("deleted"), Some("expired")));
    Ok(())
}

#[test]
fn sweep_races_pin_of_same_target() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut db, path) = setup_file_db(tmp.path())?;
    accounts::set_moderator(&db, 10, true)?;
    keep_for(&mut db, 3600)?;
    let pin = |id: i64| json!({"op":"pin_message","channel_id":1,"message_id":id,"pinned":true});

    // The pin pauses before its write transaction; a sweep expires its target.
    let target = send_full(&mut db, "tok-bob", 1, "target", "unpinned target")?;
    let target_seq = seq_of(&target);
    let (hook, swept) = hook_running("before_pin_tx", &path, move |conn| {
        make_due(conn, 1, target_seq)?;
        sweep(conn)
    })?;
    let (res, committed) = exec_hooked(&mut db, Some("tok-alice"), pin(id_of(&target)), Some(&*hook));
    assert_eq!(denied_of(res), Denied::NotFound);
    assert!(committed.is_empty(), "only the sweep publishes: {committed:?}");
    let swept = swept.lock().unwrap().clone();
    let expired = expired_of(&swept);
    assert_eq!((expired.len(), expired[0].seqs.clone()), (1, vec![target_seq]));
    assert!(expired[0].pins_removed.is_empty());
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_pins")?, 0);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?, 0);

    // Reversed: live at pin validation, due when the sweep runs. The sweep
    // waits, then reports the pinned target once, after the pin's chat.
    keep_for(&mut db, 2)?;
    let target = send_full(&mut db, "tok-bob", 1, "target-2", "pinned target")?;
    set_created(&db, 1, seq_of(&target), now_ms() - 1_500)?;
    let (hook, handle) = hook_starting_sweep("after_pin_target_lookup", &path, std::time::Duration::from_millis(700));
    let (res, committed) = exec_hooked(&mut db, Some("tok-alice"), pin(id_of(&target)), Some(&*hook));
    let pinned = res?;
    assert_eq!(pinned["pin_count"], 1);
    let chat = chat_revision(&committed);
    let swept = join_sweep(&handle)?;
    let expired = expired_of(&swept);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].seqs, vec![seq_of(&target)], "the new pin row is not due");
    assert_eq!(expired[0].pins_removed, vec![seq_of(&target)]);
    assert!(expired[0].change_seq > chat);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_pins")?, 0);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?, 1, "the pin row stays as history");
    Ok(())
}

#[test]
fn sync_page_uses_one_snapshot() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut db, path) = setup_file_db(tmp.path())?;
    keep_for(&mut db, 3600)?;
    let root = seq_of(&send_full(&mut db, "tok-alice", 1, "root", "root")?);
    let reply = seq_of(&send_reply(&mut db, "tok-bob", 1, "reply", "doomed reply", root)?);
    send_full(&mut db, "tok-alice", 1, "after", "after the reply")?;
    let (_, before_change) = cursors(&db, 1)?;

    // The sweep commits while the page is being read.
    let (hook, swept) = hook_running("after_sync_messages", &path, move |conn| {
        make_due(conn, 1, reply)?;
        sweep(conn)
    })?;
    let (res, committed) = exec_hooked(
        &mut db,
        Some("tok-bob"),
        json!({"op":"sync","channel_id":1,"after_seq":0,"after_change_seq":0,"limit":100}),
        Some(&*hook),
    );
    let page = res?;
    assert!(committed.is_empty(), "the page ran no cleanup");
    let swept = swept.lock().unwrap().clone();
    let sweep_revision = expired_of(&swept)[0].change_seq;
    assert!(sweep_revision >= before_change);
    // One snapshot, from before the sweep: the reply, its root's summary, no
    // tombstone and the old cursors.
    let messages = page["messages"].as_array().unwrap();
    assert!(messages.iter().any(|m| m["seq"] == reply), "{page}");
    let root_record = messages.iter().find(|m| m["seq"] == root).unwrap();
    assert_eq!(root_record["thread"]["reply_count"], 1);
    assert!(page["deletions"].as_array().unwrap().is_empty());
    for update in page["updates"].as_array().unwrap() {
        if update["seq"] == root {
            assert_eq!(update["thread"]["reply_count"], 1, "summary from the same snapshot");
        }
    }
    assert_eq!(page["current_change_seq"], before_change - 1);
    assert_eq!(page["next_change_seq"], before_change - 1);
    assert!(sweep_revision > page["current_change_seq"].as_i64().unwrap());

    // Resuming from the returned cursors: the expiry, and no reply.
    let next = sync_from(
        &mut db,
        "tok-bob",
        1,
        page["next_after_seq"].as_i64().unwrap(),
        page["next_change_seq"].as_i64().unwrap(),
    )?;
    assert!(next["messages"].as_array().unwrap().iter().all(|m| m["seq"] != reply), "not resurrected");
    let tombs = next["deletions"].as_array().unwrap();
    let t = tombstone(tombs, reply);
    assert_eq!((t["reason"].as_str(), t["change_seq"].as_i64()), (Some("expired"), Some(sweep_revision)));
    let root_update = next["updates"].as_array().unwrap().iter().find(|m| m["seq"] == root).unwrap();
    assert!(root_update.get("thread").is_none(), "the root's summary went with its only reply");
    assert_eq!(next["current_change_seq"], sweep_revision);
    Ok(())
}

#[test]
fn receipt_replays_are_silent() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    let edit = |db: &mut Connection, token: &str, id: i64, body: &str| -> Result<Value> {
        run(db, Some(token), json!({"op":"edit_message","channel_id":1,"message_id":id,"body":body}))
    };
    let delete = |db: &mut Connection, token: &str, id: i64| -> Result<Value> {
        run(db, Some(token), json!({"op":"delete_message","channel_id":1,"message_id":id}))
    };
    let main = send_full(&mut db, "tok-alice", 1, "main", "main text")?;
    let legacy = send_full(&mut db, "tok-alice", 1, "legacy", "legacy text")?;
    let root = seq_of(&send_full(&mut db, "tok-alice", 1, "root", "root")?);
    let reply = send_reply(&mut db, "tok-bob", 1, "reply", "reply text", root)?;
    let gone_main = send_full(&mut db, "tok-alice", 1, "gone-main", "deleted main")?;
    let gone_reply = send_reply(&mut db, "tok-bob", 1, "gone-reply", "deleted reply", root)?;
    let expired_reply = send_reply(&mut db, "tok-bob", 1, "expired-reply", "expired reply", root)?;
    // The legacy receipt is a pre-upgrade one.
    db.execute(
        "UPDATE history_receipts SET payload_hash = ?1, thread_root_seq = NULL WHERE client_message_id = 'legacy'",
        [legacy_payload_hash("legacy text")],
    )?;
    edit(&mut db, "tok-alice", id_of(&main), "main text, edited")?;
    edit(&mut db, "tok-alice", id_of(&legacy), "legacy text, edited")?;
    edit(&mut db, "tok-bob", id_of(&reply), "reply text, edited")?;
    delete(&mut db, "tok-alice", id_of(&gone_main))?;
    delete(&mut db, "tok-bob", id_of(&gone_reply))?;
    make_due(&db, 1, seq_of(&expired_reply))?;
    assert!(!sweep(&mut db)?.is_empty());

    let snapshot = |db: &Connection| -> Result<Vec<i64>> {
        let (next_seq, next_change) = cursors(db, 1)?;
        Ok(vec![
            next_seq,
            next_change,
            count(db, "SELECT COUNT(*) FROM history_messages")?,
            count(db, "SELECT COUNT(*) FROM history_deletions")?,
            count(db, "SELECT COUNT(*) FROM history_receipts")?,
        ])
    };
    let before = snapshot(&db)?;
    let wire = |cid: &str, body: &str, root: Option<Value>| {
        let mut w = json!({"op":"send_message","channel_id":1,"client_message_id":cid,"body":body});
        if let Some(r) = root {
            w["thread_root_seq"] = r;
        }
        w
    };
    let cases = [
        ("tok-alice", wire("main", "main text", None), &main, Some("main text, edited")),
        ("tok-alice", wire("main", "main text", Some(Value::Null)), &main, Some("main text, edited")),
        ("tok-alice", wire("legacy", "legacy text", None), &legacy, Some("legacy text, edited")),
        ("tok-alice", wire("legacy", "legacy text", Some(Value::Null)), &legacy, Some("legacy text, edited")),
        ("tok-bob", wire("reply", "reply text", Some(json!(root))), &reply, Some("reply text, edited")),
        ("tok-alice", wire("gone-main", "deleted main", None), &gone_main, None),
        ("tok-bob", wire("gone-reply", "deleted reply", Some(json!(root))), &gone_reply, None),
        ("tok-bob", wire("expired-reply", "expired reply", Some(json!(root))), &expired_reply, None),
    ];
    for (token, wire, original, live_body) in cases {
        let (res, committed) = exec_ev(&mut db, token, wire.clone());
        let res = res?;
        assert_eq!(res["deduplicated"], true, "{wire}");
        assert!(committed.is_empty(), "a replay publishes nothing: {wire}");
        assert!(res["storage"].is_object());
        match live_body {
            Some(body) => {
                assert_eq!(res["message"]["message_id"], original["message"]["message_id"]);
                assert_eq!(res["message"]["seq"], original["message"]["seq"]);
                assert_eq!(res["message"]["body"], body, "the current record");
                assert_eq!(res["message"].get("thread_root_seq"), original["message"].get("thread_root_seq"));
            }
            None => {
                assert!(res["message"].is_null());
                assert_eq!(res["deleted"]["message_id"], original["message"]["message_id"]);
                assert_eq!(res["deleted"]["seq"], original["message"]["seq"]);
                let reason = if wire["client_message_id"] == "expired-reply" { "expired" } else { "deleted" };
                assert_eq!(res["deleted"]["reason"], reason, "{wire}");
                assert!(res["deleted"]["deleted_at_ms"].as_i64().unwrap() > 0);
            }
        }
        assert_eq!(snapshot(&db)?, before, "no row, cursor or receipt change: {wire}");
    }
    Ok(())
}

#[test]
fn root_removal_cascades_atomically() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    // Charlie stands for the workspace owner: a moderator who cannot read #3.
    accounts::set_moderator(&db, 30, true)?;
    keep_for(&mut db, 3600)?;

    let delete_cascade = |db: &mut Connection, channel: i64| -> Result<()> {
        let root = run(db, Some("tok-alice"), json!({"op":"send_message","channel_id":channel,"client_message_id":format!("root-{channel}"),"body":"root"}))?;
        let theirs = run(db, Some("tok-bob"), json!({"op":"send_message","channel_id":channel,"client_message_id":format!("bob-{channel}"),"body":"bob's reply","thread_root_seq":seq_of(&root)}))?;
        let mine = run(db, Some("tok-alice"), json!({"op":"send_message","channel_id":channel,"client_message_id":format!("alice-{channel}"),"body":"alice's reply","thread_root_seq":seq_of(&root)}))?;
        run(db, Some("tok-alice"), json!({"op":"pin_message","channel_id":channel,"message_id":id_of(&root),"pinned":true}))?;
        run(db, Some("tok-bob"), json!({"op":"mark_thread_read","channel_id":channel,"root_seq":seq_of(&root),"seq":seq_of(&mine)}))?;
        run(db, Some("tok-alice"), json!({"op":"mark_thread_read","channel_id":channel,"root_seq":seq_of(&root),"seq":seq_of(&theirs)}))?;
        let (_, from) = cursors(db, channel)?;
        let (res, committed) = exec_ev(db, "tok-alice", json!({"op":"delete_message","channel_id":channel,"message_id":id_of(&root)}));
        res?;
        assert!(matches!(writes_of(&committed).as_slice(), [history::WriteEvent::Chat { .. }]));
        let s = sync_from(db, "tok-alice", channel, 0, from - 1)?;
        let tombs = s["deletions"].as_array().unwrap();
        for seq in [seq_of(&root), seq_of(&theirs), seq_of(&mine)] {
            assert_eq!(tombstone(tombs, seq)["reason"], "deleted", "channel {channel}, seq {seq}");
        }
        assert_eq!(count(db, &format!("SELECT COUNT(*) FROM history_pins WHERE message_id = {}", id_of(&root)))?, 0, "the pin went");
        assert_eq!(
            count(db, &format!("SELECT COUNT(*) FROM history_thread_read WHERE channel_id = {channel} AND root_seq = {}", seq_of(&root)))?,
            0,
            "the markers went"
        );
        let receipt = receipt_of(db, "tok-bob", channel, &format!("bob-{channel}"))?;
        assert_eq!((receipt["status"].as_str(), receipt["reason"].as_str()), (Some("deleted"), Some("deleted")));
        assert_eq!(receipt["message_id"], theirs["message"]["message_id"]);
        let at = receipt["deleted_at_ms"].as_i64().unwrap();
        assert!(at > 0);
        let replay = run(db, Some("tok-bob"), json!({"op":"send_message","channel_id":channel,"client_message_id":format!("bob-{channel}"),"body":"bob's reply","thread_root_seq":seq_of(&root)}))?;
        assert_eq!(replay["deduplicated"], true);
        assert!(replay["message"].is_null());
        assert_eq!(replay["deleted"]["reason"], "deleted");
        assert_eq!(replay["deleted"]["deleted_at_ms"], at);
        assert_eq!(replay["deleted"]["seq"], theirs["message"]["seq"]);
        Ok(())
    };
    // A private channel the "owner" cannot read.
    assert!(run(&mut db, Some("tok-charlie"), json!({"op":"list_pins","channel_id":3})).is_err());
    delete_cascade(&mut db, 3)?;

    // Expiry: a root with a younger reply from an author who then signs out.
    let root = send_full(&mut db, "tok-alice", 1, "exp-root", "root")?;
    let young = send_reply(&mut db, "tok-charlie", 1, "young", "younger reply", seq_of(&root))?;
    run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":id_of(&root),"pinned":true}))?;
    run(&mut db, Some("tok-bob"), json!({"op":"mark_thread_read","channel_id":1,"root_seq":seq_of(&root),"seq":seq_of(&young)}))?;
    // The owner signs out: no step below can lean on another session.
    db.execute("DELETE FROM sessions WHERE member_id = 30", [])?;
    delete_cascade(&mut db, 1)?;
    make_due(&db, 1, seq_of(&root))?;
    let swept = sweep(&mut db)?;
    let expired = expired_of(&swept);
    assert_eq!(expired[0].seqs, vec![seq_of(&root), seq_of(&young)]);
    assert_eq!(expired[0].pins_removed, vec![seq_of(&root)]);
    assert!(expired[0].thread_roots_changed.is_empty(), "an expired root has no summary entry");
    assert_eq!(count(&db, &format!("SELECT COUNT(*) FROM history_thread_read WHERE root_seq = {}", seq_of(&root)))?, 0);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_pins")?, 0);
    for cid in ["exp-root", "young"] {
        let (reason, at): (Option<String>, Option<i64>) = db.query_row(
            "SELECT deleted_reason, deleted_at_ms FROM history_receipts WHERE channel_id = 1 AND client_message_id = ?1",
            [cid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(reason.as_deref(), Some("expired"), "{cid}");
        assert!(at.unwrap() > 0);
    }
    let tombs = all_tombstones(&mut db, "tok-bob", 1, 0)?;
    for seq in [seq_of(&root), seq_of(&young)] {
        let t = tombstone(&tombs, seq);
        assert_eq!((t["reason"].as_str(), t["change_seq"].as_i64()), (Some("expired"), Some(expired[0].change_seq)));
    }

    // A failed child delete rolls the whole delete back.
    let root = send_full(&mut db, "tok-alice", 1, "rb-root", "root")?;
    let child = send_reply(&mut db, "tok-bob", 1, "rb-child", "child", seq_of(&root))?;
    run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":id_of(&root),"pinned":true}))?;
    run(&mut db, Some("tok-bob"), json!({"op":"mark_thread_read","channel_id":1,"root_seq":seq_of(&root),"seq":seq_of(&child)}))?;
    db.execute_batch(
        "CREATE TEMP TRIGGER fail_child BEFORE DELETE ON history_messages
         WHEN OLD.thread_root_seq IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'injected child failure'); END;",
    )?;
    let state = |db: &Connection| -> Result<Vec<i64>> {
        let (s, c) = cursors(db, 1)?;
        Ok(vec![
            s,
            c,
            count(db, "SELECT COUNT(*) FROM history_messages")?,
            count(db, "SELECT COUNT(*) FROM history_deletions")?,
            count(db, "SELECT COUNT(*) FROM history_pins")?,
            count(db, "SELECT COUNT(*) FROM history_thread_read")?,
            count(db, "SELECT COUNT(*) FROM history_receipts WHERE deleted_reason IS NOT NULL")?,
        ])
    };
    let before = state(&db)?;
    let (res, committed) = exec_ev(&mut db, "tok-alice", json!({"op":"delete_message","channel_id":1,"message_id":id_of(&root)}));
    assert!(res.is_err(), "the injected failure surfaces");
    assert!(committed.is_empty(), "nothing committed or published");
    assert_eq!(state(&db)?, before, "the whole delete rolled back");
    db.execute_batch("DROP TRIGGER fail_child;")?;
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&root)}))?;
    assert!(!has_message(&db, 1, seq_of(&child))?);
    Ok(())
}

#[test]
fn split_sweep_uses_highest_reply_seq() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    let keeps = seq_of(&send_full(&mut db, "tok-alice", 1, "keeps", "keeps a reply")?);
    let empties = seq_of(&send_full(&mut db, "tok-alice", 1, "empties", "loses every reply")?);
    let a1 = seq_of(&send_reply(&mut db, "tok-bob", 1, "a1", "a1", keeps)?);
    let b1 = seq_of(&send_reply(&mut db, "tok-bob", 1, "b1", "b1", empties)?);
    let mut fillers = Vec::new();
    for i in 0..500 {
        fillers.push(seq_of(&send_full(&mut db, "tok-alice", 1, &format!("f-{i}"), "filler")?));
    }
    let a2 = seq_of(&send_reply(&mut db, "tok-bob", 1, "a2", "a2", keeps)?);
    let b2 = seq_of(&send_reply(&mut db, "tok-bob", 1, "b2", "b2", empties)?);
    let a3 = send_reply(&mut db, "tok-charlie", 1, "a3", "a3 survives", keeps)?;
    // Reply timestamps run opposite to seq order across the chunk boundary.
    for seq in [a1, b1] {
        set_created(&db, 1, seq, 1_000)?;
    }
    for &seq in &fillers {
        set_created(&db, 1, seq, 500)?;
    }
    for seq in [a2, b2] {
        set_created(&db, 1, seq, 10)?;
    }
    let (_, from) = cursors(&db, 1)?;
    let swept = sweep(&mut db)?;
    let chunks = expired_of(&swept);
    assert_eq!(chunks.len(), 2, "504 seqs: 500 + 4");
    let revision = chunks[0].change_seq;
    assert_eq!(chunks[1].change_seq, revision, "one shared final revision");
    let mut all: Vec<i64> = vec![a1, b1];
    all.extend(&fillers);
    all.extend([a2, b2]);
    assert_eq!(chunks[0].seqs, all[..500].to_vec());
    assert_eq!(chunks[1].seqs, all[500..].to_vec());
    assert!(chunks[0].thread_roots_changed.is_empty(), "a1 and b1 are not their roots' highest removed replies");
    let changed: BTreeSet<i64> = chunks[1].thread_roots_changed.iter().map(|c| c.root_seq).collect();
    assert_eq!(changed, BTreeSet::from([keeps, empties]));
    for change in &chunks[1].thread_roots_changed {
        if change.root_seq == keeps {
            let t = change.thread.as_ref().expect("a surviving reply");
            assert_eq!((t.reply_count, t.last_reply_seq, t.last_author_id), (1, seq_of(&a3), Some(30)));
            assert_eq!(t.last_reply_at_ms, a3["message"]["created_at_ms"].as_i64().unwrap());
        } else {
            assert_eq!(change.thread, None, "null for the last reply");
        }
    }
    // Every tombstone pages exactly once, stamped with the final revision.
    let tombs = all_tombstones(&mut db, "tok-bob", 1, from - 1)?;
    let seqs: Vec<i64> = tombs.iter().map(|t| t["seq"].as_i64().unwrap()).collect();
    assert_eq!(seqs.len(), 504);
    assert_eq!(seqs.iter().copied().collect::<BTreeSet<_>>().len(), 504, "no tombstone twice");
    assert_eq!(seqs.iter().copied().collect::<BTreeSet<_>>(), all.iter().copied().collect::<BTreeSet<_>>());
    assert!(tombs.iter().all(|t| t["change_seq"] == revision && t["reason"] == "expired"));
    Ok(())
}

#[test]
fn older_cursor_replays_root_update() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    let root = seq_of(&send_full(&mut db, "tok-alice", 1, "root", "root")?);
    let first = sync_from(&mut db, "tok-bob", 1, 0, 0)?;
    let (saved_seq, saved_change) = (first["next_after_seq"].as_i64().unwrap(), first["next_change_seq"].as_i64().unwrap());

    let reply = send_reply(&mut db, "tok-bob", 1, "reply", "reply", root)?;
    let after_reply = sync_from(&mut db, "tok-bob", 1, saved_seq, saved_change)?;
    assert!(after_reply["messages"].as_array().unwrap().iter().any(|m| m["seq"] == seq_of(&reply)));
    let bumped = after_reply["updates"].as_array().unwrap().iter().find(|m| m["seq"] == root).unwrap().clone();
    assert_eq!(bumped["thread"]["reply_count"], 1);
    assert_eq!(bumped["thread"]["last_reply_seq"], seq_of(&reply));
    assert!(after_reply["deletions"].as_array().unwrap().is_empty());

    make_due(&db, 1, seq_of(&reply))?;
    let swept = sweep(&mut db)?;
    let expired = expired_of(&swept);
    assert_eq!(expired[0].seqs, vec![seq_of(&reply)]);
    assert_eq!(expired[0].thread_roots_changed.len(), 1);
    assert_eq!(expired[0].thread_roots_changed[0].thread, None);
    // From the saved cursors (and their replay), and from the newer ones.
    let mut seen = Vec::new();
    for (seq, change) in [
        (saved_seq, saved_change),
        (saved_seq, saved_change),
        (after_reply["next_after_seq"].as_i64().unwrap(), after_reply["next_change_seq"].as_i64().unwrap()),
    ] {
        let s = sync_from(&mut db, "tok-bob", 1, seq, change)?;
        assert!(s["messages"].as_array().unwrap().iter().all(|m| m["seq"] != seq_of(&reply)));
        let root_update = s["updates"].as_array().unwrap().iter().find(|m| m["seq"] == root).unwrap();
        assert!(root_update.get("thread").is_none(), "bumped root without a summary: {s}");
        let t = tombstone(s["deletions"].as_array().unwrap(), seq_of(&reply));
        assert_eq!((t["reason"].as_str(), t["change_seq"].as_i64()), (Some("expired"), Some(expired[0].change_seq)));
        seen.push((s["updates"].clone(), s["deletions"].clone(), s["current_change_seq"].clone()));
    }
    assert_eq!(seen[0], seen[1], "the replay matches");
    Ok(())
}

#[test]
fn pin_and_thread_record_lifecycle() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    // Main rows and replies interleaved; every send result kept by seq.
    let mut sent = std::collections::BTreeMap::new();
    let mut roots = Vec::new();
    for i in 0..8 {
        let m = send_full(&mut db, "tok-alice", 1, &format!("m-{i}"), &format!("main {i}"))?;
        roots.push(seq_of(&m));
        sent.insert(seq_of(&m), m["message"].clone());
        if i % 2 == 1 {
            for (k, root) in [roots[i - 1], roots[i]].into_iter().enumerate() {
                let r = send_reply(&mut db, "tok-bob", 1, &format!("r-{i}-{k}"), &format!("reply {i}.{k}"), root)?;
                sent.insert(seq_of(&r), r["message"].clone());
            }
        }
    }
    // Page through the feed three at a time.
    let mut synced = std::collections::BTreeMap::new();
    let mut after = 0;
    loop {
        let page = run(&mut db, Some("tok-charlie"), json!({"op":"sync","channel_id":1,"after_seq":after,"limit":3}))?;
        for m in page["messages"].as_array().unwrap() {
            assert!(synced.insert(m["seq"].as_i64().unwrap(), m.clone()).is_none());
        }
        after = page["next_after_seq"].as_i64().unwrap();
        if page["has_more"] != true {
            break;
        }
    }
    assert_eq!(synced.keys().collect::<Vec<_>>(), sent.keys().collect::<Vec<_>>());
    for (seq, record) in &synced {
        let mut expected = sent[seq].clone();
        if roots.contains(seq) {
            let replies: Vec<&Value> = synced.values().filter(|m| m["thread_root_seq"] == *seq).collect();
            if let Some(last) = replies.last() {
                expected["thread"] = json!({
                    "reply_count": replies.len(),
                    "last_reply_seq": last["seq"],
                    "last_reply_at_ms": last["created_at_ms"],
                    "last_author_id": last["author_id"],
                });
            }
        }
        assert_eq!(record, &expected, "seq {seq}: the synced record is the sent one plus its summary");
    }
    let context = |db: &mut Connection, seq: i64| {
        run(db, Some("tok-charlie"), json!({"op":"message_context","channel_id":1,"seq":seq,"before":0,"after":0}))
    };
    let target = roots[2];
    let target_id = synced[&target]["message_id"].as_i64().unwrap();
    assert_eq!(context(&mut db, target)?["messages"][0], synced[&target], "context returns the same record");

    // Pin: the record gains `pinned`, a pin row names it, and the lists agree.
    let pin = |db: &mut Connection, pinned: bool| {
        run(db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":target_id,"pinned":pinned}))
    };
    let pinned = pin(&mut db, true)?;
    assert_eq!(pinned["pin_count"], 1);
    let page = run(&mut db, Some("tok-charlie"), json!({"op":"sync","channel_id":1,"after_seq":after,"after_change_seq":0,"limit":100}))?;
    let row = page["messages"].as_array().unwrap().iter().find(|m| m["kind"] == "pin").unwrap().clone();
    assert_eq!((row["author_id"].as_i64(), row["event"].clone()), (Some(10), json!({"message_id": target_id, "seq": target})));
    let updated = page["updates"].as_array().unwrap().iter().find(|m| m["seq"] == target).unwrap().clone();
    assert_eq!(updated["pinned"], pinned["pinned"]);
    let listed = run(&mut db, Some("tok-charlie"), json!({"op":"list_pins","channel_id":1}))?;
    assert_eq!(listed["pins"], json!([updated.clone()]));
    assert_eq!(context(&mut db, target)?["messages"][0], updated);

    // Editing keeps the pin; Jump from the pin row reaches the edited target.
    run(&mut db, Some("tok-alice"), json!({"op":"edit_message","channel_id":1,"message_id":target_id,"body":"edited target"}))?;
    let listed = run(&mut db, Some("tok-charlie"), json!({"op":"list_pins","channel_id":1}))?;
    assert_eq!(listed["pins"][0]["body"], "edited target");
    assert_eq!(listed["pins"][0]["pinned"], pinned["pinned"], "the pin survives the edit");
    let jump = context(&mut db, row["event"]["seq"].as_i64().unwrap())?;
    assert_eq!(jump["messages"][0], listed["pins"][0]);

    // Unpin: no row; the old row's Jump still works. Repin: a new row.
    let unpinned = pin(&mut db, false)?;
    assert_eq!((unpinned["pinned"].clone(), unpinned["pin_count"].clone()), (Value::Null, json!(0)));
    assert_eq!(run(&mut db, Some("tok-charlie"), json!({"op":"list_pins","channel_id":1}))?["pins"], json!([]));
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?, 1);
    assert!(context(&mut db, target)?["messages"][0].get("pinned").is_none());
    assert_eq!(pin(&mut db, true)?["pin_count"], 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?, 2);

    // Remove the target: the pin goes, the rows stay, Jump finds nothing.
    run(&mut db, Some("tok-alice"), json!({"op":"delete_message","channel_id":1,"message_id":target_id}))?;
    assert_eq!(run(&mut db, Some("tok-charlie"), json!({"op":"list_pins","channel_id":1}))?["pins"], json!([]));
    assert_eq!(denied_of(context(&mut db, target)), Denied::NotFound);
    assert_eq!(denied_of(pin(&mut db, true)), Denied::NotFound);
    let history_row = context(&mut db, row["seq"].as_i64().unwrap())?;
    assert_eq!(history_row["messages"][0]["kind"], "pin", "the pin row stays as history");
    let other = synced[&roots[3]]["message_id"].as_i64().unwrap();
    let final_count = run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":other,"pinned":true}))?;
    assert_eq!(final_count["pin_count"], 1, "the removed pin no longer counts");
    Ok(())
}

// =========================================================================
// WP6 host round 2: response limits, payload quota and bounded read state
// =========================================================================

/// The wire limit every product reply must fit (product::MAX_REQUEST).
const WIRE_LIMIT: usize = 128 * 1024;

fn wire_len(v: &Value) -> usize {
    serde_json::to_vec(v).unwrap().len()
}

fn seqs_of(v: &Value, key: &str) -> Vec<i64> {
    v[key].as_array().unwrap().iter().map(|m| m["seq"].as_i64().unwrap()).collect()
}

#[test]
fn wp6_large_pin_list_and_context_fit_transport() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    let big = |i: usize| format!("{i:02}").repeat(15_000);
    let mut ids = Vec::new();
    let mut seqs = Vec::new();
    for i in 0..11 {
        let sent = send_full(&mut db, "tok-alice", 1, &format!("big-{i}"), &big(i))?;
        ids.push(id_of(&sent));
        seqs.push(seq_of(&sent));
    }
    for (n, id) in ids.iter().enumerate() {
        // Distinct pin times keep the expected order explicit.
        let r = run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":id,"pinned":true}))?;
        assert_eq!(r["pin_count"], n as i64 + 1);
        db.execute("UPDATE history_pins SET pinned_at_ms = ?1 WHERE message_id = ?2", rusqlite::params![1_000 + n as i64, id])?;
    }

    // list_pins pages fit the wire and, followed by cursor, return every pin
    // once, newest pin first.
    let mut listed = Vec::new();
    let mut cursor = Value::Null;
    let mut pages = 0;
    loop {
        let mut req = json!({"op":"list_pins","channel_id":1});
        if !cursor.is_null() {
            req["cursor"] = cursor.clone();
        }
        let page = run(&mut db, Some("tok-bob"), req)?;
        assert!(wire_len(&page) <= WIRE_LIMIT, "list_pins page of {} bytes", wire_len(&page));
        assert!(!page["pins"].as_array().unwrap().is_empty(), "every page holds a pin");
        listed.extend(seqs_of(&page, "pins"));
        pages += 1;
        cursor = page["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
        assert!(pages < 20, "cursor must advance");
    }
    assert!(pages > 1, "eleven 30 KB pins need more than one page");
    let mut newest_first = seqs.clone();
    newest_first.reverse();
    assert_eq!(listed, newest_first);
    assert_eq!(
        denied_of(run(&mut db, Some("tok-bob"), json!({"op":"list_pins","channel_id":1,"cursor":{"at_ms":"x"}}))),
        Denied::InvalidInput("cursor")
    );

    // Default context (5 each side) around the middle fits the wire, says
    // which sides it cut short, and following them reaches all ten neighbours.
    let mid = seqs[5];
    let ctx = run(&mut db, Some("tok-bob"), json!({"op":"message_context","channel_id":1,"seq":mid}))?;
    assert!(wire_len(&ctx) <= WIRE_LIMIT, "context of {} bytes", wire_len(&ctx));
    let got = seqs_of(&ctx, "messages");
    assert!(got.contains(&mid));
    assert!(got.windows(2).all(|w| w[0] < w[1]), "ascending: {got:?}");
    let mut all: std::collections::BTreeSet<i64> = got.iter().copied().collect();
    // Nearest first on both sides: the immediate neighbours are present.
    assert!(got.contains(&seqs[4]) && got.contains(&seqs[6]), "{got:?}");
    assert!(ctx["more_before"].as_bool().unwrap() || ctx["more_after"].as_bool().unwrap());
    for (flag, dir) in [("more_before", -1i64), ("more_after", 1)] {
        let mut page = ctx.clone();
        while page[flag].as_bool().unwrap() {
            let page_seqs = seqs_of(&page, "messages");
            let edge = if dir < 0 { page_seqs[0] } else { *page_seqs.last().unwrap() };
            let have = all.iter().filter(|s| (**s - mid) * dir > 0).count() as i64;
            let (b, a) = if dir < 0 { (5 - have, 0) } else { (0, 5 - have) };
            page = run(&mut db, Some("tok-bob"), json!({"op":"message_context","channel_id":1,"seq":edge,"before":b,"after":a}))?;
            assert!(wire_len(&page) <= WIRE_LIMIT);
            all.extend(seqs_of(&page, "messages"));
        }
    }
    assert_eq!(all.into_iter().collect::<Vec<_>>(), seqs, "all ten neighbours reached");
    Ok(())
}

#[test]
fn wp6_pin_history_respects_payload_quota() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    let a = id_of(&send_full(&mut db, "tok-alice", 1, "q-a", "first message")?);
    let b = id_of(&send_full(&mut db, "tok-alice", 1, "q-b", "second message")?);
    let used = |db: &Connection| -> Result<i64> {
        Ok(db.query_row("SELECT committed FROM history_usage WHERE id = 1", [], |r| r.get(0))?)
    };
    let rows = |db: &Connection| -> Result<(i64, i64)> {
        Ok((
            count(db, "SELECT COUNT(*) FROM history_pins")?,
            count(db, "SELECT COUNT(*) FROM history_messages WHERE kind = 'pin'")?,
        ))
    };

    // Room for exactly one pin row.
    let full = used(&db)?;
    let pin_row = "pinned a message".len() as i64;
    history::configure(&mut db, ConfigUpdate { max_total_bytes: Some((full + pin_row) as u64), ..Default::default() })?;
    run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":a,"pinned":true}))?;
    assert_eq!(used(&db)?, full + pin_row, "the pin row is charged");
    assert_eq!(rows(&db)?, (1, 1));

    // Unpin retires the pin but keeps the historical row and its charge.
    run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":a,"pinned":false}))?;
    assert_eq!(used(&db)?, full + pin_row);
    assert_eq!(rows(&db)?, (0, 1));

    // The store is now full: a pin is refused with no partial state, and a
    // repeat unpin stays a no-op.
    let before = cursors(&db, 1)?;
    assert_eq!(
        denied_of(run(&mut db, Some("tok-alice"), json!({"op":"pin_message","channel_id":1,"message_id":b,"pinned":true}))),
        Denied::InsufficientSpace
    );
    assert_eq!(rows(&db)?, (0, 1));
    assert_eq!(used(&db)?, full + pin_row, "never past the limit");
    assert_eq!(cursors(&db, 1)?, before, "a refused pin bumps nothing");
    let synced = run(&mut db, Some("tok-bob"), json!({"op":"sync","channel_id":1}))?;
    assert!(synced["messages"].as_array().unwrap().iter().all(|m| m.get("pinned").is_none()));
    Ok(())
}

/// SQLite virtual-machine steps `f` takes on `db`: a deterministic measure
/// of query work (sqlite3_progress_handler called on every step).
fn vm_steps<T>(db: &mut Connection, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<(T, u64)> {
    use rusqlite::ffi;
    unsafe extern "C" fn tick(counter: *mut std::ffi::c_void) -> std::ffi::c_int {
        unsafe { *(counter as *mut u64) += 1 };
        0
    }
    let mut steps: Box<u64> = Box::new(0);
    let ptr: *mut u64 = &mut *steps;
    unsafe { ffi::sqlite3_progress_handler(db.handle(), 1, Some(tick), ptr.cast()) };
    let out = f(db);
    unsafe { ffi::sqlite3_progress_handler(db.handle(), 0, None, std::ptr::null_mut()) };
    Ok((out?, *steps))
}

#[test]
fn wp6_read_states_skip_read_archives_and_own_reply_tails() -> Result<()> {
    let mut db = setup_db()?;
    // Bob (20) reads; Alice (10) and Charlie (30) write.
    let mut n = 0;
    let mut cid = || {
        n += 1;
        format!("c{n}")
    };
    // A read archive: threads with Alice's replies, each read by Bob.
    let archive = |db: &mut Connection, cid: &mut dyn FnMut() -> String, threads: usize| -> Result<()> {
        for _ in 0..threads {
            let root = seq_of(&send_full(db, "tok-alice", 1, &cid(), "archived root")?);
            let mut last = 0;
            for _ in 0..3 {
                last = seq_of(&send_reply(db, "tok-alice", 1, &cid(), "archived reply", root)?);
            }
            run(db, Some("tok-bob"), json!({"op":"mark_thread_read","channel_id":1,"root_seq":root,"seq":last}))?;
        }
        Ok(())
    };
    // Past the main feed's unread cap from the start, so only thread work
    // is compared.
    archive(&mut db, &mut cid, 110)?;
    // Bob's own long tail after two unread replies (one mentions him).
    let tail = seq_of(&send_full(&mut db, "tok-alice", 1, &cid(), "tail root")?);
    send_reply(&mut db, "tok-charlie", 1, &cid(), "early other", tail)?;
    send_reply(&mut db, "tok-charlie", 1, &cid(), "hey @Bob", tail)?;
    let own_tail = |db: &mut Connection, cid: &mut dyn FnMut() -> String, n: usize| -> Result<()> {
        for _ in 0..n {
            send_reply(db, "tok-bob", 1, &cid(), "my own", tail)?;
        }
        Ok(())
    };
    own_tail(&mut db, &mut cid, 150)?;
    // A few unread threads above the archive: three by Charlie, one with a
    // mention, plus 120 unread replies across them to hit the cap.
    let mut unread_roots = Vec::new();
    for t in 0..3 {
        let root = seq_of(&send_full(&mut db, "tok-alice", 1, &cid(), "open root")?);
        for k in 0..40 {
            let body = if t == 0 && k == 0 { "ping @Bob" } else { "open reply" };
            send_reply(&mut db, "tok-charlie", 1, &cid(), body, root)?;
        }
        unread_roots.push(root);
    }

    let measure = |db: &mut Connection| -> Result<((Value, Value), u64, u64)> {
        let (bulk, bulk_steps) = vm_steps(db, |db| run(db, Some("tok-bob"), json!({"op":"read_state"})))?;
        let (direct, direct_steps) = vm_steps(db, |db| {
            run(db, Some("tok-bob"), json!({"op":"thread_state","channel_id":1,"root_seq":tail}))
        })?;
        let mut state = bulk["read"][0].clone();
        for k in ["sampled_ms", "version", "latest_seq", "change_seq", "latest_main_seq", "last_read_seq", "last_other_seq", "unread"] {
            state.as_object_mut().unwrap().remove(k);
        }
        Ok(((state, direct), bulk_steps, direct_steps))
    };
    let ((state, direct), bulk_before, direct_before) = measure(&mut db)?;
    assert_eq!(state["thread_unread_total"], 100, "capped: {state}");
    assert_eq!(state["thread_mentions_total"], 2, "exact unread mentions: {state}");
    let listed: Vec<i64> = state["threads"].as_array().unwrap().iter().map(|t| t["root_seq"].as_i64().unwrap()).collect();
    assert_eq!(listed, vec![unread_roots[2], unread_roots[1], unread_roots[0], tail], "unread only, newest first");
    assert_eq!(direct["unread"], 2, "others' replies only: {direct}");
    assert_eq!(direct["mentions"], 1);

    // Grow the read archive fourfold and the own tail fourfold: the
    // counters stay and the work does not grow with them.
    archive(&mut db, &mut cid, 330)?;
    own_tail(&mut db, &mut cid, 450)?;
    // Archive and tail rows sit below the unread threads' activity: move
    // those threads on so the newest-first order is unchanged.
    for &root in &unread_roots {
        send_reply(&mut db, "tok-charlie", 1, &cid(), "bump", root)?;
    }
    let ((state2, direct2), bulk_after, direct_after) = measure(&mut db)?;
    eprintln!("read-state steps: bulk {bulk_before} -> {bulk_after}, thread {direct_before} -> {direct_after}");
    let strip = |mut v: Value| {
        for t in v["threads"].as_array_mut().unwrap() {
            for k in ["latest_seq", "unread"] {
                t.as_object_mut().unwrap().remove(k);
            }
        }
        v
    };
    assert_eq!(strip(state2.clone()), strip(state.clone()), "same exact counters");
    assert_eq!(direct2["unread"], direct["unread"]);
    assert_eq!(direct2["mentions"], direct["mentions"]);
    assert!(
        bulk_after <= bulk_before + bulk_before / 10,
        "bulk read state work grew with read history: {bulk_before} -> {bulk_after} steps"
    );
    assert!(
        direct_after <= direct_before + direct_before / 10,
        "thread state work grew with the own-reply tail: {direct_before} -> {direct_after} steps"
    );

    // The index follows removal: Bob's thread whose one reply from others
    // is deleted reads as read again, and the root's removal drops it.
    let lone = seq_of(&send_full(&mut db, "tok-alice", 1, &cid(), "lone root")?);
    let theirs = send_reply(&mut db, "tok-charlie", 1, &cid(), "theirs", lone)?;
    send_reply(&mut db, "tok-bob", 1, &cid(), "mine", lone)?;
    let unread_of = |db: &mut Connection| -> Result<i64> {
        Ok(run(db, Some("tok-bob"), json!({"op":"thread_state","channel_id":1,"root_seq":lone}))?["unread"].as_i64().unwrap())
    };
    assert_eq!(unread_of(&mut db)?, 1);
    let other_latest = |db: &Connection| -> Result<i64> {
        Ok(db.query_row(
            "SELECT other_latest_seq FROM history_thread_read WHERE member_id = 20 AND channel_id = 1 AND root_seq = ?1",
            [lone],
            |r| r.get(0),
        )?)
    };
    assert_eq!(other_latest(&db)?, seq_of(&theirs));
    run(&mut db, Some("tok-charlie"), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&theirs)}))?;
    assert_eq!(unread_of(&mut db)?, 0);
    assert_eq!(other_latest(&db)?, 0, "recomputed past Bob's own reply");
    let listed = run(&mut db, Some("tok-bob"), json!({"op":"read_state","channel_ids":[1]}))?;
    assert!(listed["read"][0]["threads"].as_array().unwrap().iter().all(|t| t["root_seq"] != lone));
    Ok(())
}

#[test]
fn wp6_context_and_thread_state_removed_targets() -> Result<()> {
    let mut db = setup_db()?;
    keep_for(&mut db, 3600)?;
    accounts::set_moderator(&db, 10, true)?;
    let lookups = |root: i64, reply: i64| {
        vec![
            json!({"op":"thread_state","channel_id":1,"root_seq":root}),
            json!({"op":"mark_thread_read","channel_id":1,"root_seq":root,"seq":reply}),
            json!({"op":"message_context","channel_id":1,"seq":root}),
            json!({"op":"message_context","channel_id":1,"seq":root,"before":0,"after":0}),
        ]
    };
    let thread = |db: &mut Connection, tag: &str| -> Result<(Value, i64)> {
        let root = send_full(db, "tok-alice", 1, &format!("{tag}-root"), "a root")?;
        let reply = seq_of(&send_reply(db, "tok-bob", 1, &format!("{tag}-reply"), "a reply", seq_of(&root))?);
        Ok((root, reply))
    };
    // A neighbour keeps the context query from being trivially empty.
    send_full(&mut db, "tok-alice", 1, "before", "neighbour")?;

    // Expired: the root (and with it its reply) went by retention.
    let (expired_root, expired_reply) = thread(&mut db, "expired")?;
    let expired = seq_of(&expired_root);
    // (Whether read-only lookups hide a due row before a sweep is left to
    // WP14; here the sweep has committed.)
    make_due(&db, 1, expired)?;
    let swept = sweep(&mut db)?;
    let gone: Vec<i64> = expired_of(&swept).iter().flat_map(|e| e.seqs.clone()).collect();
    assert_eq!(gone, vec![expired, expired_reply], "root and reply expired together");
    for wire in lookups(expired, expired_reply) {
        assert_eq!(denied_of(run(&mut db, Some("tok-bob"), wire.clone())), Denied::NotFound, "{wire}");
    }

    // Explicitly deleted: by its author, and by a moderator.
    accounts::set_moderator(&db, 30, true)?;
    for (tag, deleter) in [("deleted", "tok-alice"), ("moderated", "tok-charlie")] {
        let (root, reply) = thread(&mut db, tag)?;
        run(&mut db, Some("tok-bob"), json!({"op":"mark_thread_read","channel_id":1,"root_seq":seq_of(&root),"seq":reply}))?;
        run(&mut db, Some(deleter), json!({"op":"delete_message","channel_id":1,"message_id":id_of(&root)}))?;
        for wire in lookups(seq_of(&root), reply) {
            assert_eq!(denied_of(run(&mut db, Some("tok-bob"), wire.clone())), Denied::NotFound, "{tag}: {wire}");
        }
        assert_eq!(
            count(&db, &format!("SELECT COUNT(*) FROM history_thread_read WHERE root_seq = {}", seq_of(&root)))?,
            0,
            "{tag}: markers went with the root"
        );
        assert_eq!(
            count(&db, &format!("SELECT COUNT(*) FROM history_threads WHERE root_seq = {}", seq_of(&root)))?,
            0,
            "{tag}: the thread index went with it"
        );
    }

    // Unknown and reply seqs stay not_found for the thread operations.
    let (root, reply) = thread(&mut db, "live")?;
    for wire in [
        json!({"op":"thread_state","channel_id":1,"root_seq":9_999}),
        json!({"op":"thread_state","channel_id":1,"root_seq":reply}),
        json!({"op":"mark_thread_read","channel_id":1,"root_seq":reply,"seq":reply}),
        json!({"op":"message_context","channel_id":1,"seq":9_999}),
    ] {
        assert_eq!(denied_of(run(&mut db, Some("tok-bob"), wire.clone())), Denied::NotFound, "{wire}");
    }
    // The live root still answers.
    assert_eq!(run(&mut db, Some("tok-bob"), json!({"op":"thread_state","channel_id":1,"root_seq":seq_of(&root)}))?["latest_seq"], reply);
    Ok(())
}

/// Cases from the retired dev fixture's conformance suite
/// (scripts/test-fixture-threads.mjs) that no other host test states as
/// such: the reply mention's place in the counts, the thread baseline at
/// the feature's arrival, and the main-feed cap beside replies.
#[test]
fn wp6_ported_fixture_counts_and_baseline() -> Result<()> {
    let mut db = setup_db()?;
    let state = |db: &mut Connection, token: &str| -> Result<Value> {
        Ok(run(db, Some(token), json!({"op":"read_state","channel_ids":[1]}))?["read"][0].clone())
    };
    // A mention in a reply counts in its thread, not the channel's counts.
    let root = send_full(&mut db, "tok-charlie", 1, "m-root", "root message")?;
    run(&mut db, Some("tok-bob"), json!({"op":"mark_read","channel_id":1,"seq":seq_of(&root)}))?;
    let ping = seq_of(&send_reply(&mut db, "tok-charlie", 1, "m-ping", "hey @Bob, look", seq_of(&root))?);
    let s = state(&mut db, "tok-bob")?;
    assert_eq!((s["mentions"].as_i64(), s["unread"].as_i64()), (Some(0), Some(0)), "replies never raise the channel's counts: {s}");
    assert_eq!((s["thread_mentions_total"].as_i64(), s["thread_unread_total"].as_i64()), (Some(1), Some(1)));
    assert_eq!(s["last_thread_mention_seq"], ping);
    assert!(s["last_mention_seq"].as_i64() < Some(ping) && s["last_other_seq"].as_i64() < Some(ping), "main feed only: {s}");
    assert_eq!((s["latest_main_seq"].as_i64(), s["latest_seq"].as_i64()), (Some(seq_of(&root)), Some(ping)));
    let marked = run(&mut db, Some("tok-bob"), json!({"op":"mark_thread_read","channel_id":1,"root_seq":seq_of(&root),"seq":ping}))?;
    assert_eq!(marked["thread"]["mentions"], 0);
    assert_eq!((marked["read"]["thread_mentions_total"].as_i64(), marked["read"]["last_thread_mention_seq"].as_i64()), (Some(0), Some(0)));
    assert!(marked["read"]["threads"].as_array().unwrap().is_empty());
    assert!(marked["read"]["version"].as_i64() > s["version"].as_i64(), "a thread read raises version");

    // A thread without a marker starts at the baseline: the newest message
    // before the feature arrived (threads_since_ms) when that is later
    // than the join.
    let b_root = send_full(&mut db, "tok-charlie", 1, "b-root", "root")?;
    let early = seq_of(&send_reply(&mut db, "tok-charlie", 1, "b-early", "before the feature", seq_of(&b_root))?);
    std::thread::sleep(std::time::Duration::from_millis(5));
    db.execute("UPDATE history_config SET threads_since_ms = ?1 WHERE id = 1", [now_ms()])?;
    std::thread::sleep(std::time::Duration::from_millis(5));
    let late = seq_of(&send_reply(&mut db, "tok-charlie", 1, "b-late", "after the feature", seq_of(&b_root))?);
    let t = run(&mut db, Some("tok-bob"), json!({"op":"thread_state","channel_id":1,"root_seq":seq_of(&b_root)}))?;
    assert_eq!((t["last_read_seq"].as_i64(), t["latest_seq"].as_i64(), t["unread"].as_i64()), (Some(early), Some(late), Some(1)));
    let s = state(&mut db, "tok-bob")?;
    let listed: Vec<(i64, i64, i64)> = s["threads"].as_array().unwrap().iter()
        .map(|t| (t["root_seq"].as_i64().unwrap(), t["last_read_seq"].as_i64().unwrap(), t["unread"].as_i64().unwrap()))
        .collect();
    assert_eq!(listed, vec![(seq_of(&b_root), early, 1)]);

    // The channel's unread is counted over main-feed rows, then capped:
    // never the capped count less the replies.
    let mut db = setup_db()?;
    let c_root = send_full(&mut db, "tok-charlie", 1, "c-root", "root")?;
    for i in 0..100 {
        send_full(&mut db, "tok-charlie", 1, &format!("c-main-{i}"), "main")?;
    }
    for i in 0..5 {
        send_reply(&mut db, "tok-charlie", 1, &format!("c-reply-{i}"), "reply", seq_of(&c_root))?;
    }
    let s = state(&mut db, "tok-bob")?;
    assert_eq!(s["unread"], 100, "101 main rows unread: capped at 100");
    assert_eq!((s["threads"][0]["unread"].as_i64(), s["thread_unread_total"].as_i64()), (Some(5), Some(5)));
    Ok(())
}

#[test]
fn announce_join_posts_event_row_skips_when_full_refuses_edit_and_keeps_unread_zero() -> Result<()> {
    let mut db = setup_db()?;
    // A lower-id private text channel and a DM must be skipped in favour of
    // the lowest-id public, non-DM text channel (channel 1).
    db.execute("INSERT INTO channels (id, name, kind, private) VALUES (-2, 'priv', 'text', 1)", [])?;
    db.execute("INSERT INTO channels (id, name, kind, private) VALUES (-1, 'dm', 'text', 0)", [])?;
    db.execute("INSERT INTO dm_channels (channel_id) VALUES (-1)", [])?;

    let t0 = now_ms();
    // Alice posts one real message and Bob reads it.
    let first = send(&mut db, "tok-alice", 1, "m1", "welcome")?;
    let first_seq = first["seq"].as_i64().unwrap();
    run(&mut db, Some("tok-bob"), json!({"op": "mark_read", "channel_id": 1, "seq": first_seq}))?;
    let before = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!((before["unread"].as_i64(), before["mentions"].as_i64(), before["last_other_seq"].as_i64()), (Some(0), Some(0), Some(first_seq)));

    // Bootstrap-style join (invited_by: None) and invited join (invited_by: Some(10)).
    assert_eq!(history::announce_join(&mut db, 10, None, t0 + 1)?, Some(1));
    assert_eq!(history::announce_join(&mut db, 30, Some(10), t0 + 2)?, Some(1));

    let synced = run(&mut db, Some("tok-bob"), json!({"op": "sync", "channel_id": 1, "after_seq": first_seq}))?;
    let msgs = synced["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2, "{synced}");
    assert_eq!(msgs[0]["kind"], "join");
    assert_eq!(msgs[0]["author_id"], 10);
    assert_eq!(msgs[0]["body"], "joined");
    assert_eq!(msgs[0]["event"], json!({"invited_by": null}));
    assert_eq!(msgs[1]["kind"], "join");
    assert_eq!(msgs[1]["author_id"], 30);
    assert_eq!(msgs[1]["body"], "joined");
    assert_eq!(msgs[1]["event"], json!({"invited_by": 10}));

    // Join rows cannot be edited even by their author.
    let join_msg_id = msgs[1]["message_id"].as_i64().unwrap();
    let edit_err = history::execute(
        &mut db,
        Some("tok-charlie"),
        Command::EditMessage {
            channel_id: 1,
            message_id: join_msg_id,
            body: "edited".into(),
        },
    )
    .unwrap_err();
    assert_eq!(edit_err.downcast_ref::<Denied>(), Some(&Denied::Forbidden));

    // Join rows do NOT raise unread, mentions, or last_other_seq for Bob.
    let after_join = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (
            after_join["unread"].as_i64(),
            after_join["mentions"].as_i64(),
            after_join["last_other_seq"].as_i64(),
            after_join["latest_seq"].as_i64(),
        ),
        (Some(0), Some(0), Some(first_seq), Some(first_seq + 2)),
        "join rows must not raise unread, mentions, or last_other_seq: {after_join}"
    );

    // Even if the joined member's author_id is nulled out (member removed),
    // the join row still must not count as unread.
    db.execute("UPDATE history_messages SET author_id = NULL WHERE id = ?1", [join_msg_id])?;
    let after_null = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (after_null["unread"].as_i64(), after_null["last_other_seq"].as_i64()),
        (Some(0), Some(first_seq)),
        "authorless join row still excluded: {after_null}"
    );

    // A normal message after the join rows still counts normally.
    let real = send(&mut db, "tok-alice", 1, "m2", "hi @Bob")?;
    let real_seq = real["seq"].as_i64().unwrap();
    let after_real = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (
            after_real["unread"].as_i64(),
            after_real["mentions"].as_i64(),
            after_real["last_other_seq"].as_i64(),
        ),
        (Some(1), Some(1), Some(real_seq)),
    );

    // When storage budget is full, announce_join skips the row cleanly (Ok(None)).
    let policy = history::configure(&mut db, ConfigUpdate::default())?;
    history::configure(
        &mut db,
        ConfigUpdate {
            max_total_bytes: Some(policy.used_bytes),
            ..Default::default()
        },
    )?;
    assert_eq!(history::announce_join(&mut db, 20, Some(10), t0 + 10)?, None);
    let after_full = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(after_full["latest_seq"], real_seq);
    Ok(())
}

/// rc.8 P8-C review: the `voice_join` / `voice_leave` rows an older host
/// wrote are hidden by clients, so read state never counts them, by any
/// author or none: not in the cached newest window, and not on the slow
/// author-stepping paths past it (a long tail of the reader's own messages).
#[test]
fn old_voice_rows_never_raise_unread_or_last_other() -> Result<()> {
    let mut db = setup_db()?;
    let first = send(&mut db, "tok-alice", 1, "v0", "hello")?;
    let first_seq = first["seq"].as_i64().unwrap();
    run(&mut db, Some("tok-bob"), json!({"op": "mark_read", "channel_id": 1, "seq": first_seq}))?;
    // An older host's rows: written as messages, then given their kind (and
    // no author, for a member removed since).
    let old_row = |db: &mut Connection, token: &str, id: &str, kind: &str, authorless: bool| -> Result<()> {
        let seq = send(db, token, 1, id, "voice")?["seq"].as_i64().unwrap();
        db.execute(
            "UPDATE history_messages SET kind = ?2, author_id = CASE WHEN ?3 THEN NULL ELSE author_id END
             WHERE channel_id = 1 AND seq = ?1",
            params![seq, kind, authorless],
        )?;
        Ok(())
    };
    old_row(&mut db, "tok-alice", "v1", "voice_join", false)?;
    old_row(&mut db, "tok-charlie", "v2", "voice_leave", true)?;
    let fast = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (fast["unread"].as_i64(), fast["last_other_seq"].as_i64()),
        (Some(0), Some(first_seq)),
        "{fast}"
    );

    let real = send(&mut db, "tok-alice", 1, "v3", "real")?;
    let real_seq = real["seq"].as_i64().unwrap();
    old_row(&mut db, "tok-alice", "v4", "voice_join", false)?;
    old_row(&mut db, "tok-charlie", "v5", "voice_leave", false)?;
    old_row(&mut db, "tok-charlie", "v6", "voice_leave", true)?;
    for i in 0..130 {
        send(&mut db, "tok-bob", 1, &format!("own-{i}"), "mine")?;
    }
    let slow = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (slow["unread"].as_i64(), slow["last_other_seq"].as_i64()),
        (Some(1), Some(real_seq)),
        "{slow}"
    );
    Ok(())
}

/// WP14 item 8. A private room's legacy go-live row (posted in the room's
/// own chat while previews were off) is not updated by a replacement once
/// the room has its own activity row: the duplicate guard now also covers
/// the update inside the quiet window. A public room's row elsewhere still
/// follows its replacement.
#[test]
fn a_room_with_its_own_row_leaves_its_legacy_row_alone() -> Result<()> {
    let mut db = setup_db()?;
    accounts::add_channel(&db, 4, "voice", true)?;
    accounts::grant_channel(&db, 4, 10)?;
    let start = history::LiveStart {
        track: Some(1),
        generation: Some(7),
        codec: Some("av1".into()),
        width: Some(1920),
        height: Some(1080),
        fps: Some(60),
    };
    let replaced = history::LiveStart { generation: Some(8), ..start.clone() };
    let t0 = 1_700_000_000_000_i64;
    let metas = |db: &Connection, channel: i64| -> Result<Vec<Value>> {
        let mut stmt = db.prepare("SELECT meta FROM history_messages WHERE kind = 'live' AND channel_id = ?1")?;
        let metas = stmt
            .query_map([channel], |r| r.get::<_, String>(0))?
            .map(|m| Ok(serde_json::from_str(&m?)?))
            .collect::<Result<Vec<Value>>>()?;
        Ok(metas)
    };
    // Previews off: the private room's row lands in its own chat.
    assert_eq!(history::announce_live_outside(&mut db, 10, 4, &start, t0, false)?, Some(4));
    // Previews on, inside the quiet window: the room has its own row now.
    assert_eq!(
        history::announce_live_outside(&mut db, 10, 4, &replaced, t0 + 1_000, true)?,
        None
    );
    let rows = metas(&db, 4)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["generation"], 7, "the legacy row was updated: {rows:?}");
    // A public room's row lives in #general: it still follows.
    assert_eq!(history::announce_live_outside(&mut db, 10, 2, &start, t0, false)?, Some(1));
    assert_eq!(
        history::announce_live_outside(&mut db, 10, 2, &replaced, t0 + 1_000, true)?,
        Some(1)
    );
    assert_eq!(metas(&db, 1)?[0]["generation"], 8);
    Ok(())
}

/// WP14 item 18. WP5 search and its context window are read-pool reads:
/// classified read-only (so the host runs them on `with_read_db`), and they
/// answer on a connection that refuses every write, as the read pool's do.
#[test]
fn search_and_context_run_on_the_read_pool() -> Result<()> {
    let search: Command = serde_json::from_value(json!({"op":"search","text":"hello"}))?;
    let context: Command = serde_json::from_value(json!({"op":"context","channel_id":1,"seq":1}))?;
    assert!(history::is_read_only(&search), "search runs on the writer");
    assert!(history::is_read_only(&context), "context runs on the writer");
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("history.sqlite");
    {
        let mut db = Connection::open(&path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        accounts::schema(&db)?;
        history::schema(&db)?;
        accounts::add_channel(&db, 1, "text", false)?;
        accounts::add_member(&db, 10, "tok-alice")?;
        send(&mut db, "tok-alice", 1, "m1", "hello there")?;
    }
    let mut read = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    read.pragma_update(None, "query_only", true)?;
    let found = history::execute(&mut read, Some("tok-alice"), search)?;
    assert_eq!(found["results"].as_array().map(Vec::len), Some(1), "{found}");
    let around = history::execute(&mut read, Some("tok-alice"), context)?;
    assert_eq!(around["messages"].as_array().map(Vec::len), Some(1), "{around}");
    Ok(())
}

/// WP14 item 30. The join row is skipped on purpose only when the member
/// may not read the channel; a database error while checking is not such a
/// refusal: it fails (so the host's join rolls back) instead of silently
/// posting nothing.
#[test]
fn a_database_error_is_not_a_join_row_skip() -> Result<()> {
    let mut db = setup_db()?;
    // An intentional skip: no access to the only public text channel.
    db.execute("UPDATE channels SET private = 1 WHERE id = 1", [])?;
    assert_eq!(history::announce_join(&mut db, 30, None, 1)?, None);
    db.execute("UPDATE channels SET private = 0 WHERE id = 1", [])?;
    // The access check itself fails: the members table is gone.
    db.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE members;")?;
    let error = history::announce_join(&mut db, 30, None, 2)
        .expect_err("a database error must not read as a skip");
    assert!(format!("{error:#}").contains("no such table"), "{error:#}");
    Ok(())
}

/// Read-only WP6 views (`list_pins`, `message_context`, `thread_state`) must
/// honour `retention_secs` even before a write or maintenance tick purges the
/// expired rows, matching `sync`, `download_chunk`, `search` and `context`.
#[test]
fn wp6_read_only_ops_hide_expired_messages() -> Result<()> {
    let mut db = setup_db()?;
    accounts::set_moderator(&db, 10, true)?;
    history::configure(
        &mut db,
        ConfigUpdate {
            retention_secs: Some(Some(3600)),
            ..Default::default()
        },
    )?;
    let old_pin = send(&mut db, "tok-alice", 1, "old-pin", "expiring pinned")?;
    let live_pin = send(&mut db, "tok-alice", 1, "live-pin", "surviving pinned")?;
    let old_root = send(&mut db, "tok-alice", 1, "old-root", "expiring root")?;
    let live_mid = send(&mut db, "tok-alice", 1, "live-mid", "surviving middle")?;
    let msg_id = |m: &Value| m["message_id"].as_i64().unwrap();
    let msg_seq = |m: &Value| m["seq"].as_i64().unwrap();
    for msg in [&old_pin, &live_pin] {
        run(
            &mut db,
            Some("tok-alice"),
            json!({"op":"pin_message","channel_id":1,"message_id":msg_id(msg),"pinned":true}),
        )?;
    }
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op":"send_message","channel_id":1,"client_message_id":"r1","body":"reply","thread_root_seq":msg_seq(&old_root)}),
    )?;
    // Age `old_pin` and `old_root` past the 1-hour retention window without
    // triggering a write purge yet.
    for msg in [&old_pin, &old_root] {
        db.execute(
            "UPDATE history_messages SET created_at_ms = 1 WHERE id = ?1",
            [msg_id(msg)],
        )?;
    }

    let pins = run(&mut db, Some("tok-bob"), json!({"op":"list_pins","channel_id":1}))?;
    let pin_ids: Vec<i64> = pins["pins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["message_id"].as_i64().unwrap())
        .collect();
    assert_eq!(pin_ids, vec![msg_id(&live_pin)], "expired pin leaked: {pins}");

    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-bob"),
            json!({"op":"message_context","channel_id":1,"seq":msg_seq(&old_pin),"before":0,"after":0}),
        )),
        Denied::NotFound,
        "expired target must not be returned by message_context"
    );
    let ctx = run(
        &mut db,
        Some("tok-bob"),
        json!({"op":"message_context","channel_id":1,"seq":msg_seq(&live_mid),"before":10,"after":10}),
    )?;
    let ctx_ids: Vec<i64> = ctx["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["message_id"].as_i64().unwrap())
        .collect();
    assert!(
        !ctx_ids.contains(&msg_id(&old_pin)) && !ctx_ids.contains(&msg_id(&old_root)),
        "expired neighbours leaked in message_context: {ctx}"
    );
    assert!(ctx_ids.contains(&msg_id(&live_mid)) && ctx_ids.contains(&msg_id(&live_pin)));

    assert_eq!(
        denied_of(run(
            &mut db,
            Some("tok-bob"),
            json!({"op":"thread_state","channel_id":1,"root_seq":msg_seq(&old_root)}),
        )),
        Denied::NotFound,
        "expired thread root must not be returned by thread_state"
    );
    Ok(())
}

/// A NUL byte in search text must be rejected as `invalid_input:text`, never
/// passed into SQLite FTS5's NUL-terminated MATCH parser (which fails with an
/// unhandled `fts5: syntax error`).
#[test]
fn search_rejects_nul_byte_instead_of_fts5_error() -> Result<()> {
    let mut db = setup_db()?;
    send(&mut db, "tok-alice", 1, "m1", "hello world")?;
    for bad in ["hello\0world", "hello\0", "\0"] {
        assert_eq!(
            denied_of(run(&mut db, Some("tok-alice"), json!({"op":"search","text":bad}))),
            Denied::InvalidInput("text"),
            "query {bad:?} must fail with invalid_input:text"
        );
    }
    Ok(())
}

#[test]
fn open_attachment_and_read_batch_stream_full_bytes_and_recheck_access() -> Result<()> {
    let mut db = setup_db()?;
    let payload: Vec<u8> = (0..(150 * 1024)).map(|i| ((i * 37) % 251) as u8).collect();
    let expected_sha = sha256_hex(&payload);
    let upload_id = run(
        &mut db,
        Some("tok-alice"),
        json!({
            "op": "start_upload",
            "channel_id": 1,
            "client_upload_id": "u-stream",
            "filename": "clip.bin",
            "content_type": "application/octet-stream",
            "size_bytes": payload.len(),
            "sha256": &expected_sha,
        }),
    )?["upload_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut off = 0usize;
    while off < payload.len() {
        let end = (off + 64 * 1024).min(payload.len());
        run(
            &mut db,
            Some("tok-alice"),
            json!({
                "op": "upload_chunk",
                "channel_id": 1,
                "upload_id": &upload_id,
                "offset": off,
                "data_b64": BASE64.encode(&payload[off..end]),
            }),
        )?;
        off = end;
    }
    let sent = run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"send_message","channel_id":1,"client_message_id":"m-stream","body":"big","upload_ids":[upload_id]}),
    )?;
    let att_id = sent["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let now_ms = 1_700_000_000_000i64;

    let meta = history::open_attachment(&mut db, "tok-bob", 1, &att_id, now_ms)?;
    assert_eq!(meta.filename, "clip.bin");
    assert_eq!(meta.content_type, "application/octet-stream");
    assert_eq!(meta.size_bytes, payload.len() as u64);
    assert_eq!(meta.sha256, expected_sha);

    let mut collected = Vec::new();
    let mut offset = 0u64;
    while offset < meta.size_bytes {
        let batch = history::read_attachment_batch(
            &mut db,
            "tok-bob",
            1,
            &att_id,
            &meta.upload_id,
            offset,
            meta.size_bytes,
            40_000,
            now_ms,
        )?;
        assert!(!batch.is_empty());
        collected.extend_from_slice(&batch);
        offset += batch.len() as u64;
    }
    assert_eq!(collected, payload);

    // Invalid token is rejected on both open and batch reads.
    assert!(history::open_attachment(&mut db, "tok-unknown", 1, &att_id, now_ms).is_err());
    assert!(
        history::read_attachment_batch(
            &mut db,
            "tok-unknown",
            1,
            &att_id,
            &meta.upload_id,
            0,
            meta.size_bytes,
            1024,
            now_ms,
        )
        .is_err()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// rc.5 P6: the search rewrite and the new-send index path.
// ---------------------------------------------------------------------------

/// A small deterministic generator (xorshift64*), so a failing corpus can be
/// rebuilt from its seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn pick<'a, T>(&mut self, list: &'a [T]) -> &'a T {
        &list[self.below(list.len() as u64) as usize]
    }
}

const P6_WORDS: [&str; 10] = [
    "alpha", "beta", "gamma", "delta", "omega", "zeta", "kappa", "sigma", "theta", "lambda",
];
const P6_BASE_MS: i64 = 1_700_000_000_000;

fn index_rows(db: &Connection) -> Result<Vec<(i64, String, String)>> {
    let mut stmt = db.prepare("SELECT rowid, body, scope FROM history_search ORDER BY rowid")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// What `search::index` writes when it (re)indexes every message from what
/// is stored: the reference for rows written by `search::index_new`.
fn reindexed_rows(db: &mut Connection) -> Result<Vec<(i64, String, String)>> {
    let tx = db.transaction()?;
    let ids: Vec<i64> = tx
        .prepare("SELECT id FROM history_messages ORDER BY id")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        search::index(&tx, id)?;
    }
    let rows = index_rows(&tx)?;
    tx.rollback()?;
    Ok(rows)
}

/// A random message body: words, with spoilers, inline code, a fenced block,
/// a link and mentions now and then.
fn p6_body(rng: &mut Rng) -> String {
    let mut parts: Vec<String> = Vec::new();
    for _ in 0..1 + rng.below(6) {
        parts.push((*rng.pick(&P6_WORDS)).to_owned());
    }
    if rng.chance(15) {
        parts.push(format!("||hiddenword {}||", rng.pick(&P6_WORDS)));
    }
    if rng.chance(15) {
        parts.push(format!("`{}`", rng.pick(&P6_WORDS)));
    }
    if rng.chance(10) {
        parts.push(format!("\n```\n{} code\n```\n", rng.pick(&P6_WORDS)));
    }
    if rng.chance(15) {
        parts.push(format!("https://example.com/{}", rng.pick(&P6_WORDS)));
    }
    if rng.chance(15) {
        parts.push(format!("@M{}", 10 + rng.below(6)));
    }
    if rng.chance(5) {
        parts.push("Ünïcödé ελληνικά".to_owned());
    }
    let at = rng.below(parts.len() as u64) as usize;
    parts.swap(0, at);
    parts.join(" ")
}

/// Attach an image and/or a file to a stored message (rows written as a
/// committed upload would leave them) and reindex it.
fn p6_attach(db: &Connection, message: i64, channel: i64, author: i64, image: bool, file: bool) -> Result<()> {
    let mut position = 0;
    for (on, name, content_type, inline) in [
        (image, "shot.png", "image/png", 1),
        (file, "notes.txt", "text/plain", 0),
    ] {
        if !on {
            continue;
        }
        let upload = format!("{message:016x}{position:016x}");
        db.execute(
            "INSERT INTO history_uploads (id, channel_id, member_id, filename, content_type, size_bytes,
                 received_bytes, inline_image, state, committed_message_id, created_at_ms, updated_at_ms, expires_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 4, 4, ?6, 'committed', ?7, 0, 0, 0)",
            params![upload, channel, author, name, content_type, inline, message],
        )?;
        db.execute(
            "INSERT INTO history_attachments (id, message_id, channel_id, position, upload_id, filename,
                 content_type, size_bytes, sha256, inline_image)
             VALUES (?1, ?2, ?3, ?4, ?1, ?5, ?6, 4, 'x', ?7)",
            params![upload, message, channel, position, name, content_type, inline],
        )?;
        position += 1;
    }
    search::index(db, message)?;
    Ok(())
}

/// Which channel restriction the rc.5 search takes for `member` (the test's
/// own reading of the rule, to show every form is exercised): 0 none, 1 the
/// unreadable channels excluded, 2 the readable ones listed.
fn p6_form(db: &Connection, member: i64) -> Result<usize> {
    let readable: BTreeSet<i64> = accounts::readable_chat_channel_ids(db, member)?.into_iter().collect();
    let mut stmt = db.prepare("SELECT channel_id, max(seq) FROM history_messages GROUP BY channel_id")?;
    let sizes: Vec<(i64, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (mut unreadable, mut un_size, mut re_size) = (0usize, 0i64, 0i64);
    for (channel, size) in sizes {
        if readable.contains(&channel) {
            re_size += size;
        } else {
            unreadable += 1;
            un_size += size;
        }
    }
    Ok(if unreadable == 0 {
        0
    } else if unreadable <= 16 && unreadable < readable.len() && un_size <= re_size {
        1
    } else {
        2
    })
}

/// A random search, as the wire would carry it.
fn p6_query(rng: &mut Rng, channels: &[i64]) -> Value {
    let mut q = serde_json::Map::new();
    if rng.chance(80) {
        let mut words: Vec<String> = Vec::new();
        for _ in 0..1 + rng.below(2) {
            let w = match rng.below(12) {
                0 => "hiddenword".to_owned(),
                1 => "bulk".to_owned(),
                2 => "code".to_owned(),
                3 => "example".to_owned(),
                _ => (*rng.pick(&P6_WORDS)).to_owned(),
            };
            words.push(w);
        }
        let mut text = words.join(" ");
        if rng.chance(30) {
            // An open last word: matched as a prefix.
            text.truncate(text.len() - rng.below(3) as usize);
        } else if rng.chance(30) {
            text.push(' ');
        }
        q.insert("text".into(), json!(text));
    }
    if rng.chance(20) {
        q.insert("from_member".into(), json!(if rng.chance(90) { 10 + rng.below(6) as i64 } else { 999 }));
    }
    if rng.chance(15) {
        let c = if rng.chance(85) { *rng.pick(channels) } else { 999_999 };
        q.insert("in_channel".into(), json!(c));
    }
    if rng.chance(15) {
        let has: Vec<&str> = ["code", "link", "image", "file"].into_iter().filter(|_| rng.chance(40)).collect();
        q.insert("has".into(), json!(has));
    }
    let dated = rng.chance(30) || q.is_empty();
    if dated {
        let after = P6_BASE_MS + rng.below(1_000_000) as i64;
        match rng.below(3) {
            0 => {
                q.insert("after_ms".into(), json!(after));
            }
            1 => {
                q.insert("before_ms".into(), json!(after));
            }
            _ => {
                q.insert("after_ms".into(), json!(after));
                q.insert("before_ms".into(), json!(after + 1 + rng.below(500_000) as i64));
            }
        }
    }
    if rng.chance(50) {
        q.insert("order".into(), json!("oldest"));
    }
    if rng.chance(60) {
        q.insert("limit".into(), json!(1 + rng.below(50)));
    }
    Value::Object(q)
}

/// rc.5 P6: the rewritten search (channel restriction left out, unreadable
/// channels excluded with `NOT`, or the readable ones listed; excerpts on
/// the verified hits; one attachment query per page) answers exactly as the
/// rc.4 search on randomized corpora: the same results in the same order,
/// the same excerpts and summaries, the same cursor on every page, never a
/// spoiler's word, never an unreadable channel, the scan budget and
/// retention expiry as before.
#[test]
fn search_answers_exactly_as_the_rc4_search_on_random_corpora() -> Result<()> {
    let mut forms = [0usize; 3];
    let mut compared = 0usize;
    let mut capped = 0usize;
    for seed in 1..=20u64 {
        let mut rng = Rng::new(seed);
        let mut db = Connection::open_in_memory()?;
        accounts::schema(&db)?;
        history::schema(&db)?;
        let members: Vec<i64> = (10..16).collect();
        for &m in &members {
            accounts::add_member(&db, m, &format!("tok-m{m}"))?;
            accounts::set_name(&db, m, &format!("M{m}"))?;
        }
        // Every fourth corpus: many small private channels, few grants (more
        // than 16 unreadable for most members).
        let many = seed % 4 == 0;
        let n_channels = if many { 24 + rng.below(8) } else { 2 + rng.below(14) };
        let mut channels = Vec::new();
        for i in 0..n_channels as i64 {
            let id = 100 + i;
            let private = rng.chance(if many { 85 } else { 45 });
            accounts::add_channel(&db, id, if rng.chance(15) { "voice" } else { "text" }, private)?;
            if private {
                accounts::grant_channel(&db, id, *rng.pick(&members))?;
                for &m in &members {
                    if rng.chance(if many { 10 } else { 40 }) {
                        accounts::grant_channel(&db, id, m)?;
                    }
                }
            }
            channels.push(id);
        }
        for d in 0..rng.below(4) as i64 {
            let a = *rng.pick(&members);
            let b = *rng.pick(&members);
            if a != b {
                accounts::add_dm(&db, 900 + d, a, b)?;
                channels.push(900 + d);
            }
        }
        // Messages through the real send path (search::index_new).
        let mut sent = 0;
        let rounds = channels.len() + 40 + rng.below(80) as usize;
        for i in 0..rounds {
            let channel = if i < channels.len() { channels[i] } else { *rng.pick(&channels) };
            let authors: Vec<i64> = members
                .iter()
                .copied()
                .filter(|&m| accounts::require_chat_channel(&db, m, channel).is_ok())
                .collect();
            if authors.is_empty() {
                continue;
            }
            let author = *rng.pick(&authors);
            let body = p6_body(&mut rng);
            send(&mut db, &format!("tok-m{author}"), channel, &format!("c{i}"), &body)?;
            sent += 1;
        }
        assert!(sent > 0);
        assert_eq!(index_rows(&db)?, reindexed_rows(&mut db)?, "seed {seed}: index_new wrote what index writes");
        // Attachments on some messages.
        let stored: Vec<(i64, i64, i64)> = db
            .prepare("SELECT id, channel_id, author_id FROM history_messages WHERE kind IS NULL")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for &(id, channel, author) in &stored {
            if rng.chance(12) {
                let image = rng.chance(60);
                p6_attach(&db, id, channel, author, image, !image || rng.chance(40))?;
            }
        }
        // Bulk rows past the scan budget, in a readable and another channel.
        if seed % 3 == 0 {
            for (k, &channel) in [channels[0], *channels.last().unwrap_or(&channels[0])].iter().enumerate() {
                let author = members[k];
                db.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2500)
                     INSERT INTO history_messages (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms)
                     SELECT ?1, 100000 + i, ?2, 'bulk' || ?3 || '-' || i, '', 'bulk alpha ' || i, 12, 0 FROM n",
                    params![channel, author, k as i64],
                )?;
                db.execute(
                    "INSERT INTO history_search (rowid, body, scope)
                     SELECT id, body, 'all c' || channel_id || ' a' || author_id FROM history_messages
                     WHERE client_message_id LIKE 'bulk' || ?1 || '-%'",
                    [k as i64],
                )?;
            }
        }
        // Times out of id order (a host clock that stepped back), and
        // sometimes a retention that has expired the oldest quarter.
        db.execute(
            "UPDATE history_messages SET created_at_ms = ?1 + ((id * 7919 + ?2) % 100000) * 10",
            params![P6_BASE_MS, seed as i64],
        )?;
        let now = P6_BASE_MS + 1_000_000;
        if seed % 3 == 0 || rng.chance(40) {
            db.execute("UPDATE history_config SET retention_secs = 750 WHERE id = 1", [])?;
        }
        if seed % 3 == 0 {
            // Most bulk rows expired: a search for them runs out of budget
            // before it fills a page.
            db.execute(
                "UPDATE history_messages SET created_at_ms = ?1 WHERE client_message_id LIKE 'bulk%' AND id % 50 <> 0",
                [P6_BASE_MS],
            )?;
        }

        for &member in &members {
            let token = format!("tok-m{member}");
            let form = p6_form(&db, member)?;
            for _ in 0..12 {
                let wire = p6_query(&mut rng, &channels);
                let restricted = wire.get("in_channel").is_none()
                    && (wire.get("text").and_then(Value::as_str).is_some_and(|t| t.chars().any(char::is_alphanumeric))
                        || wire.get("from_member").is_some()
                        || wire.get("has").and_then(Value::as_array).is_some_and(|h| !h.is_empty()));
                if restricted {
                    forms[form] += 1;
                }
                let mut wire = wire;
                for page in 0..4 {
                    let old = search::legacy::exec_search(&mut db, &token, serde_json::from_value(wire.clone())?, now);
                    let new = search::exec_search(&mut db, &token, serde_json::from_value(wire.clone())?, now);
                    let (old, new) = match (old, new) {
                        (Ok(old), Ok(new)) => (old, new),
                        (Err(old), Err(new)) => {
                            assert_eq!(old.to_string(), new.to_string(), "seed {seed} {wire}");
                            break;
                        }
                        (old, new) => panic!("seed {seed} member {member} {wire}: {old:?} against {new:?}"),
                    };
                    assert_eq!(new, old, "seed {seed} member {member} page {page}: {wire}");
                    compared += 1;
                    // Never a spoiler's word, never an unreadable channel.
                    let readable: BTreeSet<i64> = accounts::readable_chat_channel_ids(&db, member)?.into_iter().collect();
                    for r in new["results"].as_array().into_iter().flatten() {
                        assert!(readable.contains(&r["channel_id"].as_i64().unwrap_or(-1)), "seed {seed}: {r}");
                        let excerpt = r["excerpt"].to_string();
                        assert!(!excerpt.contains("hiddenword"), "seed {seed}: a spoiler's word: {r}");
                    }
                    match new["cursor"].as_i64() {
                        Some(cursor) => {
                            let channel: i64 = db.query_row(
                                "SELECT channel_id FROM history_messages WHERE id = ?1",
                                [cursor],
                                |r| r.get(0),
                            )?;
                            assert!(readable.contains(&channel), "seed {seed}: a cursor in an unreadable channel");
                            // A short page with a cursor: the scan budget ran out.
                            let limit = wire["limit"].as_u64().unwrap_or(25) as usize;
                            if new["results"].as_array().map_or(0, Vec::len) < limit {
                                capped += 1;
                            }
                            wire["cursor"] = json!(cursor);
                        }
                        None => break,
                    }
                }
            }
        }
    }
    eprintln!("compared {compared} pages; forms none/excluded/listed {forms:?}; {capped} scan-capped pages");
    assert!(forms.iter().all(|&n| n > 0), "every channel restriction exercised: {forms:?}");
    assert!(capped > 0, "the scan budget was reached");
    Ok(())
}

/// rc.5 P6: a new send indexes its message through `search::index_new`,
/// which must write the row `search::index` writes from the stored message
/// (text, spoilers, code, links, the author, attachments of each kind,
/// thread replies), byte for byte.
#[test]
fn index_new_writes_the_row_index_writes() -> Result<()> {
    let mut db = setup_db()?;
    for (i, body) in [
        "plain words",
        "a ||secret|| and `code`",
        "```\nfenced\n```",
        "see https://example.com/a and <https://example.org>",
        "hi @Bob and @Alice",
        "marks \u{1}stay\u{2} out",
        "Ünïcödé ελληνικά",
    ]
    .iter()
    .enumerate()
    {
        send(&mut db, "tok-alice", 1, &format!("t{i}"), body)?;
    }
    let root = send(&mut db, "tok-alice", 1, "root", "root message")?["seq"].as_i64().unwrap();
    run(
        &mut db,
        Some("tok-bob"),
        json!({"op":"send_message","channel_id":1,"client_message_id":"reply","body":"a reply","thread_root_seq":root}),
    )?;
    for (i, (name, content_type, inline)) in [
        ("a.png", "image/png", false),
        ("b.gif", "image/gif", true),
        ("c.txt", "text/plain", false),
    ]
    .iter()
    .enumerate()
    {
        let upload = upload_all_chunks(&mut db, "tok-alice", 1, name, content_type, b"data", *inline, 4)?;
        run(
            &mut db,
            Some("tok-alice"),
            json!({"op":"send_message","channel_id":1,"client_message_id":format!("f{i}"),"body":"","upload_ids":[upload]}),
        )?;
    }
    let image = upload_all_chunks(&mut db, "tok-alice", 1, "d.jpg", "image/jpeg", b"data", false, 4)?;
    let file = upload_all_chunks(&mut db, "tok-alice", 1, "e.zip", "application/zip", b"data", false, 4)?;
    run(
        &mut db,
        Some("tok-alice"),
        json!({"op":"send_message","channel_id":1,"client_message_id":"both","body":"both kinds","upload_ids":[image, file]}),
    )?;
    let rows = index_rows(&db)?;
    assert!(rows.iter().any(|(_, _, s)| s.contains("himage") && s.contains("hfile")), "{rows:?}");
    assert!(rows.iter().any(|(_, b, _)| b.contains("marks  stay  out")), "{rows:?}");
    assert!(!rows.iter().any(|(_, b, _)| b.contains("secret")), "{rows:?}");
    assert_eq!(rows, reindexed_rows(&mut db)?);
    Ok(())
}

/// rc.5 P6: the stale-upload check on every write seeks its indexes (no
/// walk over every staging upload), and still finds orphans not yet expired.
#[test]
fn stale_upload_check_uses_the_staging_indexes() -> Result<()> {
    let db = setup_db()?;
    let plan = |sql: &str| -> Result<String> {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let rows: Vec<String> = stmt
            .query_map([0_i64], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows.join("\n"))
    };
    let expired = plan("SELECT size_bytes FROM history_uploads WHERE state = 'staging' AND expires_at_ms <= ?1")?;
    assert!(expired.contains("idx_history_uploads_staging_expires"), "{expired}");
    let orphans = plan(
        "SELECT size_bytes FROM history_uploads WHERE state = 'staging' AND member_id IS NULL AND expires_at_ms > ?1",
    )?;
    assert!(orphans.contains("USING INDEX idx_history_uploads_staging"), "{orphans}");
    Ok(())
}

/// rc.11: stream-activity system rows (`live` and `stream_end`) are hidden by
/// default on clients, so host read state never counts them towards `unread`
/// or `last_other_seq` (fast path, slow path, and offline/unmarked baseline),
/// while real messages, real mentions, and watchable history in `sync` remain.
#[test]
fn live_and_stream_end_rows_never_raise_unread_or_last_other_while_preserving_history() -> Result<()> {
    let mut db = setup_db()?;
    history::voice_activity_schema(&db)?;
    let t0 = 1_700_000_000_000_i64;
    let start = history::LiveStart {
        track: Some(1),
        generation: Some(11),
        codec: Some("av1".into()),
        width: Some(1920),
        height: Some(1080),
        fps: Some(60),
    };

    // Offline / no history_read_state row: Alice goes live in public room 2
    // (posts `live` in #general channel 1 with author_id = Some(10)), and
    // voice room 2 records authorless `live` + `stream_end` rows (including
    // one closed by close_open_voice_activity).
    assert_eq!(history::announce_live(&mut db, 10, 2, &start, t0)?, Some(1));
    let voice_live = |gen_id: u64, at: i64| history::VoiceRow {
        room_id: 2,
        member_id: 10,
        occupancy: format!("1:{gen_id}"),
        kind: "live",
        event: json!({"member_id": 10, "room_id": 2, "track": 1, "generation": gen_id}),
        started_at_ms: at,
        now_ms: at,
    };
    let voice_end = |gen_id: u64, started: i64, ended: i64| history::VoiceRow {
        room_id: 2,
        member_id: 10,
        occupancy: format!("1:{gen_id}"),
        kind: "stream_end",
        event: json!({
            "member_id": 10, "track": 1, "generation": gen_id,
            "started_at_ms": started, "ended_at_ms": ended, "duration_ms": ended - started,
        }),
        started_at_ms: started,
        now_ms: ended,
    };
    assert!(history::write_voice_row(&mut db, &voice_live(11, t0))?);
    assert!(history::write_voice_row(&mut db, &voice_end(11, t0, t0 + 5_000))?);
    assert!(history::write_voice_row(&mut db, &voice_live(12, t0 + 6_000))?);
    assert_eq!(history::close_open_voice_activity(&mut db, t0 + 10_000)?, vec![2]);

    // Neither Bob nor Alice has any unread badge or last_other_seq on either channel.
    for (token, channel) in [("tok-bob", 1), ("tok-bob", 2), ("tok-alice", 1), ("tok-alice", 2)] {
        let state = read_of(&mut db, token, channel)?;
        assert_eq!(
            (
                state["unread"].as_i64(),
                state["mentions"].as_i64(),
                state["last_other_seq"].as_i64(),
            ),
            (Some(0), Some(0), Some(0)),
            "stream activity must not raise unread or last_other_seq ({token} ch {channel}): {state}"
        );
        assert!(state["latest_seq"].as_i64().unwrap() > 0, "{state}");
        assert!(state["latest_main_seq"].as_i64().unwrap() > 0, "{state}");
        assert!(
            state.get("last_other_is_voice_invite").is_none(),
            "flag must be omitted: {state}"
        );
    }

    // Opted-in watchable history remains intact through `sync`.
    let ch1_sync = run(&mut db, Some("tok-bob"), json!({"op": "sync", "channel_id": 1}))?;
    let ch1_msgs = ch1_sync["messages"].as_array().unwrap();
    assert_eq!(ch1_msgs.len(), 1);
    assert_eq!(ch1_msgs[0]["kind"], "live");
    assert_eq!(ch1_msgs[0]["event"]["generation"], 11);

    let ch2_sync = run(&mut db, Some("tok-bob"), json!({"op": "sync", "channel_id": 2}))?;
    let ch2_kinds: Vec<&str> = ch2_sync["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["kind"].as_str().unwrap())
        .collect();
    assert_eq!(ch2_kinds, ["live", "stream_end", "live", "stream_end"]);

    // Real message + mark_read, followed by another live announcement & quiet-window
    // update (plus a removed-member author_id = NULL live row) still leave unread = 0.
    let m1 = send(&mut db, "tok-alice", 1, "real-1", "hello")?;
    let m1_seq = m1["seq"].as_i64().unwrap();
    run(&mut db, Some("tok-bob"), json!({"op": "mark_read", "channel_id": 1, "seq": m1_seq}))?;

    let t1 = t0 + history::LIVE_EVENT_QUIET_MS + 10;
    let start2 = history::LiveStart { generation: Some(13), ..start.clone() };
    let replaced2 = history::LiveStart { generation: Some(14), ..start.clone() };
    assert_eq!(history::announce_live(&mut db, 10, 2, &start2, t1)?, Some(1));
    assert_eq!(history::announce_live(&mut db, 10, 2, &replaced2, t1 + 1_000)?, Some(1));
    // Simulate removed streamer on the latest live row.
    db.execute(
        "UPDATE history_messages SET author_id = NULL WHERE channel_id = 1 AND kind = 'live'",
        [],
    )?;
    let after_live = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (
            after_live["unread"].as_i64(),
            after_live["mentions"].as_i64(),
            after_live["last_other_seq"].as_i64(),
        ),
        (Some(0), Some(0), Some(m1_seq)),
        "post-mark live rows must keep unread 0 and last_other_seq at m1: {after_live}"
    );
    assert!(after_live["latest_seq"].as_i64().unwrap() > m1_seq);

    // Real mention after live rows counts normally, and further live/stream_end
    // rows after the real message do not bump unread or overwrite last_other_seq.
    let mention = send(&mut db, "tok-alice", 1, "real-2", "ping @Bob")?;
    let mention_seq = mention["seq"].as_i64().unwrap();
    let t2 = t1 + history::LIVE_EVENT_QUIET_MS + 10;
    assert_eq!(history::announce_live(&mut db, 30, 2, &start2, t2)?, Some(1));
    let with_mention = read_of(&mut db, "tok-bob", 1)?;
    assert_eq!(
        (
            with_mention["unread"].as_i64(),
            with_mention["mentions"].as_i64(),
            with_mention["last_other_seq"].as_i64(),
            with_mention["last_mention_seq"].as_i64(),
        ),
        (Some(1), Some(1), Some(mention_seq), Some(mention_seq)),
        "real message & mention remain intact: {with_mention}"
    );

    // Voice room: real message from Alice followed by live/stream_end rows and
    // a 130-message own-message tail from Bob (slow author-stepping path).
    let v_real = send(&mut db, "tok-alice", 2, "v-real", "in voice chat")?;
    let v_real_seq = v_real["seq"].as_i64().unwrap();
    assert!(history::write_voice_row(&mut db, &voice_live(20, t2))?);
    assert!(history::write_voice_row(&mut db, &voice_end(20, t2, t2 + 2_000))?);
    for i in 0..130 {
        send(&mut db, "tok-bob", 2, &format!("bob-tail-{i}"), "mine")?;
    }
    let slow_bob = read_of(&mut db, "tok-bob", 2)?;
    assert_eq!(
        (slow_bob["unread"].as_i64(), slow_bob["last_other_seq"].as_i64()),
        (Some(1), Some(v_real_seq)),
        "slow path must ignore live/stream_end rows: {slow_bob}"
    );
    assert!(slow_bob.get("last_other_is_voice_invite").is_none());

    // Snapshot matches a fresh load at identical cursors.
    let mut snap = history::ChannelReadSnapshot::load(&db, 2)?;
    let via_snap = history::read_state_with_snapshot(&db, 20, 2, now_ms(), &mut snap)?;
    assert_eq!(
        (via_snap["unread"].as_i64(), via_snap["last_other_seq"].as_i64()),
        (Some(1), Some(v_real_seq))
    );
    assert!(snap.matches_fresh(&history::ChannelReadSnapshot::load(&db, 2)?));
    Ok(())
}

/// rc.11: DM read state exposes true-only `last_other_is_voice_invite` when
/// `last_other_seq` is a `voice_invite` row, preserves invite unread badge and
/// read-marker semantics, handles mixed invite/real-DM sequences on both the
/// fast snapshot path (zero extra DB lookups per reader) and the slow
/// own-message-tail path, and omits the field whenever false.
#[test]
fn voice_invite_read_state_marks_last_other_on_fast_and_slow_paths() -> Result<()> {
    let mut db = setup_db()?;
    let dm = 50_i64;
    accounts::add_dm(&db, dm, 10, 20)?;
    let t0 = 1_700_000_000_000_i64;

    let post_invite = |db: &mut Connection, inviter: i64, invite_id: u64, at: i64| -> Result<i64> {
        let tx = db.transaction()?;
        history::announce_voice_invite_in_tx(&tx, dm, inviter, 2, invite_id, at, at + 60_000)?;
        let seq: i64 = tx.query_row(
            "SELECT MAX(seq) FROM history_messages WHERE channel_id = ?1",
            [dm],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(seq)
    };
    let flag = |s: &Value| s.get("last_other_is_voice_invite").and_then(Value::as_bool);

    // 1. Empty DM: flag is absent.
    for token in ["tok-alice", "tok-bob"] {
        let s = read_of(&mut db, token, dm)?;
        assert_eq!((s["unread"].as_i64(), s["last_other_seq"].as_i64()), (Some(0), Some(0)));
        assert_eq!(flag(&s), None, "empty DM must omit flag: {s}");
    }

    // 2. Voice invite from Alice: counts towards Bob's unread badge, sets flag for Bob only.
    let inv1 = post_invite(&mut db, 10, 1001, t0)?;
    let bob1 = read_of(&mut db, "tok-bob", dm)?;
    assert_eq!(
        (bob1["unread"].as_i64(), bob1["last_other_seq"].as_i64(), flag(&bob1)),
        (Some(1), Some(inv1), Some(true)),
        "{bob1}"
    );
    let alice1 = read_of(&mut db, "tok-alice", dm)?;
    assert_eq!(
        (alice1["unread"].as_i64(), alice1["last_other_seq"].as_i64(), flag(&alice1)),
        (Some(0), Some(0), None),
        "{alice1}"
    );

    // Marking read clears unread badge while keeping last_other_seq/flag accurate.
    let marked = run(&mut db, Some("tok-bob"), json!({"op": "mark_read", "channel_id": dm, "seq": inv1}))?;
    assert_eq!(
        (
            marked["read"]["unread"].as_i64(),
            marked["read"]["last_read_seq"].as_i64(),
            marked["read"]["last_other_seq"].as_i64(),
            flag(&marked["read"]),
        ),
        (Some(0), Some(inv1), Some(inv1), Some(true)),
        "{marked}"
    );

    // 3. Invite followed by real DM: both count as unread, flag omitted because newest is real DM.
    let inv2 = post_invite(&mut db, 10, 1002, t0 + 1_000)?;
    let real1 = send(&mut db, "tok-alice", dm, "dm-1", "hop in!")?;
    let real1_seq = real1["seq"].as_i64().unwrap();
    let real1_id = real1["message_id"].as_i64().unwrap();
    let bob_after_real = read_of(&mut db, "tok-bob", dm)?;
    assert_eq!(
        (
            bob_after_real["unread"].as_i64(),
            bob_after_real["last_other_seq"].as_i64(),
            flag(&bob_after_real),
        ),
        (Some(2), Some(real1_seq), None),
        "real DM after invite must omit flag while counting both: {bob_after_real}"
    );

    // Deleting the real DM exposes the invite again as last_other_seq -> flag returns true.
    run(&mut db, Some("tok-alice"), json!({"op": "delete_message", "channel_id": dm, "message_id": real1_id}))?;
    let bob_after_del = read_of(&mut db, "tok-bob", dm)?;
    assert_eq!(
        (
            bob_after_del["unread"].as_i64(),
            bob_after_del["last_other_seq"].as_i64(),
            flag(&bob_after_del),
        ),
        (Some(1), Some(inv2), Some(true)),
        "deleting real DM exposes earlier invite: {bob_after_del}"
    );

    // 4. Real DM followed by voice invite, then Bob replies without marking read:
    //    - Bob's newest from other is inv3 (`voice_invite`) via snapshot `prev_other`
    //    - Alice's newest from other is Bob's real reply (flag absent).
    let _real2 = send(&mut db, "tok-alice", dm, "dm-2", "are you around?")?;
    let inv3 = post_invite(&mut db, 10, 1003, t0 + 2_000)?;
    let bob_reply = send(&mut db, "tok-bob", dm, "dm-3", "one sec")?;
    let bob_reply_seq = bob_reply["seq"].as_i64().unwrap();

    // Hot path: preload one snapshot once, verify `prev_other_seq` is already
    // populated in memory, and serve both readers with zero extra DB scans.
    let mut snap = history::ChannelReadSnapshot::load(&db, dm)?;
    assert_eq!(snap.prev_other_seq, Some(inv3), "hot path resolves prev_other in load()");
    // Prove zero per-reader `history_messages` lookups on the hot path by
    // hiding all rows in `history_messages` inside a rolled-back savepoint:
    // Bob (who has a read row) still gets exact unread, last_other_seq, and
    // last_other_is_voice_invite purely from the cached snapshot.
    db.execute_batch("SAVEPOINT hot_path_no_msg_query; DELETE FROM history_messages WHERE channel_id = 50;")?;
    let bob_hot = history::read_state_with_snapshot(&db, 20, dm, t0 + 3_000, &mut snap)?;
    db.execute_batch("ROLLBACK TO hot_path_no_msg_query; RELEASE hot_path_no_msg_query;")?;
    let alice_hot = history::read_state_with_snapshot(&db, 10, dm, t0 + 3_000, &mut snap)?;
    assert_eq!(
        (bob_hot["unread"].as_i64(), bob_hot["last_other_seq"].as_i64(), flag(&bob_hot)),
        (Some(3), Some(inv3), Some(true)),
        "Bob hot path via prev_other: {bob_hot}"
    );
    assert_eq!(
        (alice_hot["unread"].as_i64(), alice_hot["last_other_seq"].as_i64(), flag(&alice_hot)),
        (Some(1), Some(bob_reply_seq), None),
        "Alice hot path sees Bob's real DM: {alice_hot}"
    );
    assert!(snap.matches_fresh(&history::ChannelReadSnapshot::load(&db, dm)?));

    // 5. Slow path (> 128 own-message tail by Bob after Alice's voice_invite):
    //    `prev_other_seq` starts None and falls back to `main_prev_other_by_author`.
    for i in 0..130 {
        send(&mut db, "tok-bob", dm, &format!("bob-own-{i}"), "chatting")?;
    }
    let mut slow_snap = history::ChannelReadSnapshot::load(&db, dm)?;
    assert_eq!(slow_snap.prev_other_seq, None, "130 own messages push other past cache");
    let bob_slow = history::read_state_with_snapshot(&db, 20, dm, t0 + 4_000, &mut slow_snap)?;
    assert_eq!(
        (bob_slow["unread"].as_i64(), bob_slow["last_other_seq"].as_i64(), flag(&bob_slow)),
        (Some(3), Some(inv3), Some(true)),
        "slow path preserves last_other_is_voice_invite: {bob_slow}"
    );
    assert_eq!(slow_snap.prev_other_seq, Some(inv3));

    // 6. Slow path in the opposite order: real DM newest from Alice, pushed
    //    past cache by 130 more messages from Bob -> flag omitted.
    let real3 = send(&mut db, "tok-alice", dm, "dm-4", "actually nvm")?;
    let real3_seq = real3["seq"].as_i64().unwrap();
    for i in 0..130 {
        send(&mut db, "tok-bob", dm, &format!("bob-own-2-{i}"), "ok")?;
    }
    let bob_slow_real = read_of(&mut db, "tok-bob", dm)?;
    assert_eq!(
        (
            bob_slow_real["unread"].as_i64(),
            bob_slow_real["last_other_seq"].as_i64(),
            flag(&bob_slow_real),
        ),
        (Some(4), Some(real3_seq), None),
        "slow path omits flag when newest from other is real DM: {bob_slow_real}"
    );

    // 7. Removed inviter (author_id = NULL) on a voice_invite row still counts
    //    and sets last_other_is_voice_invite = true (both fast and slow paths).
    let inv4 = post_invite(&mut db, 10, 1004, t0 + 5_000)?;
    db.execute(
        "UPDATE history_messages SET author_id = NULL WHERE channel_id = ?1 AND seq = ?2",
        params![dm, inv4],
    )?;
    let bob_null_fast = read_of(&mut db, "tok-bob", dm)?;
    assert_eq!(
        (
            bob_null_fast["unread"].as_i64(),
            bob_null_fast["last_other_seq"].as_i64(),
            flag(&bob_null_fast),
        ),
        (Some(5), Some(inv4), Some(true)),
        "authorless invite on fast path: {bob_null_fast}"
    );
    for i in 0..130 {
        send(&mut db, "tok-bob", dm, &format!("bob-own-3-{i}"), "after removal")?;
    }
    let bob_null_slow = read_of(&mut db, "tok-bob", dm)?;
    assert_eq!(
        (
            bob_null_slow["unread"].as_i64(),
            bob_null_slow["last_other_seq"].as_i64(),
            flag(&bob_null_slow),
        ),
        (Some(5), Some(inv4), Some(true)),
        "authorless invite on slow path: {bob_null_slow}"
    );
    Ok(())
}
