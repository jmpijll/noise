use std::collections::BTreeSet;

use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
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
                removed INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE
            );
            CREATE TABLE IF NOT EXISTS channels (
                id INTEGER PRIMARY KEY,
                kind TEXT NOT NULL CHECK (kind IN ('text', 'voice')),
                private INTEGER NOT NULL DEFAULT 0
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

    #[allow(dead_code)]
    pub fn require_channel(db: &Connection, member: i64, channel: i64, kind: &str) -> Result<()> {
        require_channel_in(db, member, channel, &[kind])
    }

    pub fn require_chat_channel(db: &Connection, member: i64, channel: i64) -> Result<()> {
        require_channel_in(db, member, channel, &["text", "voice"])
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
        if !allowed.iter().any(|k| *k == actual_kind.as_str()) {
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

    pub fn is_moderator_or_owner(_db: &Connection, _member: i64) -> Result<bool> {
        Ok(false)
    }
}

#[path = "../src/history.rs"]
mod history;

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
            channel_id: 1,
            client_message_id: "huge-body".into(),
            body: "z".repeat(MAX_MESSAGE_BODY_BYTES + 1),
            upload_ids: vec![],
            reply_to_seq: None,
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
