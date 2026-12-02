use super::{Denied, SESSION, hash, now, require_channel};
use anyhow::{Result, ensure};
use rusqlite::{Connection, Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

// Background browser timers can be throttled to one tick per minute.
const LEASE_SECONDS: i64 = 90;

fn validate_client(id: &str) -> Result<()> {
    ensure!(
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        Denied::InvalidInput("client_id")
    );
    Ok(())
}

pub(super) fn heartbeat(
    tx: &Transaction<'_>,
    member: i64,
    session: &str,
    client: &str,
    channel: Option<i64>,
    takeover: Option<bool>,
) -> Result<Value> {
    validate_client(client)?;
    if let Some(channel) = channel {
        require_channel(tx, member, channel, "voice")?;
    }
    let token = hash(SESSION, session);
    let time = now();
    tx.execute(
        "DELETE FROM workspace_presence WHERE seen_at <= ?1",
        [time - LEASE_SECONDS],
    )?;
    tx.execute(
        "DELETE FROM active_member_clients WHERE updated_at <= ?1",
        [time - LEASE_SECONDS],
    )?;

    // Single active client enforcement across Web & Desktop for the same identity.
    // Callers that omit `takeover` retain legacy behavior; v1.3+ clients send `takeover: true`
    // on connect/voice-join/"Switch here" and `takeover: false` on background heartbeats.
    let mut superseded = false;
    let mut evicted_other = false;
    if let Some(wants_takeover) = takeover {
        let current_active: Option<(Vec<u8>, String)> = tx
            .query_row(
                "SELECT token_hash, client_id FROM active_member_clients WHERE member_id = ?1",
                [member],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        let another_active = current_active
            .as_ref()
            .is_some_and(|(t, c)| t.as_slice() != token.as_slice() || c != client);
        if another_active && !wants_takeover && channel.is_none() {
            superseded = true;
            tx.execute(
                "DELETE FROM workspace_presence WHERE token_hash=?1 AND client_id=?2",
                params![token, client],
            )?;
        } else {
            if another_active {
                evicted_other = true;
                tx.execute(
                    "DELETE FROM workspace_presence WHERE token_hash IN (
                        SELECT token_hash FROM sessions WHERE member_id = ?1
                     ) AND NOT (token_hash = ?2 AND client_id = ?3)",
                    params![member, token, client],
                )?;
            }
            tx.execute(
                "INSERT INTO active_member_clients(member_id, token_hash, client_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(member_id) DO UPDATE SET
                   token_hash = excluded.token_hash,
                   client_id = excluded.client_id,
                   updated_at = excluded.updated_at",
                params![member, token, client, time],
            )?;
        }
    }

    if !superseded {
        tx.execute(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(token_hash, client_id) DO UPDATE SET
             seen_at=excluded.seen_at, voice_channel=excluded.voice_channel
             WHERE voice_channel IS NOT excluded.voice_channel OR seen_at!=excluded.seen_at",
            params![token, client, time, channel],
        )?;
        // Keep frequent reloads or fabricated client IDs from growing one session indefinitely.
        tx.execute(
            "DELETE FROM workspace_presence WHERE token_hash=?1 AND client_id IN (
                SELECT client_id FROM workspace_presence WHERE token_hash=?1 AND client_id!=?2
                ORDER BY seen_at DESC,client_id LIMIT -1 OFFSET 15)",
            params![token, client],
        )?;
    }
    let mut query = tx.prepare(
        "WITH active AS (
            SELECT DISTINCT s.member_id FROM workspace_presence p JOIN sessions s USING(token_hash)
         ), grouped AS (
            SELECT m.id, m.display_name, m.rank, v.digest,
                CASE WHEN m.rank='member' THEN (
                    SELECT min(mr.role_id) FROM member_roles mr WHERE mr.member_id=m.id
                ) END AS role_id
            FROM active a JOIN members m ON m.id=a.member_id
            LEFT JOIN member_avatars v ON v.member_id=m.id WHERE m.removed_at IS NULL
         )
         SELECT g.id,g.display_name,g.rank,g.digest,g.role_id,
             CASE WHEN g.rank='owner' THEN 'Owners' WHEN g.rank='moderator' THEN 'Moderators'
                  WHEN r.name COLLATE NOCASE IN ('Owners','Moderators','Members') THEN r.name || ' (custom)'
                  ELSE coalesce(r.name,'Members') END AS role_name
         FROM grouped g LEFT JOIN roles r ON r.id=g.role_id
         ORDER BY CASE WHEN g.rank='owner' THEN 0 WHEN g.rank='moderator' THEN 1
                       WHEN g.role_id IS NOT NULL THEN 2 ELSE 3 END,
                  role_name COLLATE NOCASE,g.role_id,g.display_name COLLATE NOCASE,g.id",
    )?;
    let members = query
        .query_map([], |r| {
            Ok(json!({
                "member_id": r.get::<_,i64>(0)?, "display_name": r.get::<_,String>(1)?,
                "rank": r.get::<_,String>(2)?, "avatar_hash": r.get::<_,Option<String>>(3)?,
                "role_id": r.get::<_,Option<i64>>(4)?, "role_name": r.get::<_,String>(5)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({
        "members": members,
        "superseded": superseded,
        "evicted_other": evicted_other,
    }))
}

pub(super) fn leave(tx: &Transaction<'_>, session: &str, client: &str) -> Result<Value> {
    validate_client(client)?;
    let token = hash(SESSION, session);
    tx.execute(
        "DELETE FROM workspace_presence WHERE token_hash=?1 AND client_id=?2",
        params![token, client],
    )?;
    tx.execute(
        "DELETE FROM active_member_clients WHERE token_hash=?1 AND client_id=?2",
        params![token, client],
    )?;
    Ok(json!({"left": true}))
}

/// Call only after checking the reader's access to this voice channel.
pub(crate) fn voice_members(db: &Connection, channel: i64) -> Result<BTreeSet<i64>> {
    let mut query = db.prepare(
        "SELECT DISTINCT s.member_id FROM workspace_presence p
         JOIN sessions s USING(token_hash) JOIN members m ON m.id=s.member_id
         JOIN channels c ON c.id=p.voice_channel
         WHERE p.voice_channel=?1 AND p.seen_at>?2 AND m.removed_at IS NULL
           AND (c.private=0 OR EXISTS (
              SELECT 1 FROM member_roles mr JOIN channel_grants g USING(role_id)
              WHERE mr.member_id=s.member_id AND g.channel_id=c.id))",
    )?;
    Ok(query
        .query_map(params![channel, now() - LEASE_SECONDS], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts;

    #[test]
    fn silent_room_membership_requires_current_channel_access_and_a_live_client() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        accounts::schema(&db)?;
        db.execute_batch(
            "INSERT INTO members(id,display_name,rank,joined_at) VALUES (10,'A','member',0),(11,'B','owner',0);
            INSERT INTO channels(id,name,kind,private) VALUES (20,'Practice','voice',1);
            INSERT INTO roles(id,name) VALUES (30,'Players');
            INSERT INTO channel_grants(role_id,channel_id) VALUES (30,20);",
        )?;
        let token = "s".repeat(48);
        db.execute(
            "INSERT INTO sessions VALUES (?1,10,0)",
            [hash(SESSION, &token)],
        )?;
        let host = "h".repeat(48);
        db.execute(
            "INSERT INTO sessions VALUES (?1,11,0)",
            [hash(SESSION, &host)],
        )?;
        let pulse = |db: &mut Connection, ch| {
            accounts::execute(
                db,
                Some(&token),
                accounts::Command::OnlineMembers {
                    client_id: "browser".into(),
                    voice_channel: ch,
                    takeover: None,
                },
            )
        };
        assert!(pulse(&mut db, Some(20)).is_err());
        db.execute("INSERT INTO member_roles VALUES (30,10)", [])?;
        pulse(&mut db, Some(20))?;
        assert_eq!(voice_members(&db, 20)?, BTreeSet::from([10]));
        pulse(&mut db, None)?;
        assert!(voice_members(&db, 20)?.is_empty());
        pulse(&mut db, Some(20))?;
        accounts::execute(
            &mut db,
            Some(&host),
            accounts::Command::UnassignRole {
                role_id: 30,
                member_id: 10,
            },
        )?;
        assert!(voice_members(&db, 20)?.is_empty());
        db.execute("INSERT INTO member_roles VALUES (30,10)", [])?;
        // A later grant never silently rejoins a previously revoked room.
        assert!(voice_members(&db, 20)?.is_empty());
        pulse(&mut db, Some(20))?;
        db.execute("UPDATE workspace_presence SET seen_at=0", [])?;
        assert!(voice_members(&db, 20)?.is_empty());
        Ok(())
    }
}
