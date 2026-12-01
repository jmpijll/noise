//! Device-local native history and outbox. The database can hold multiple pinned servers.
use crate::{client::Login, history::MAX_CHUNK_BYTES};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
mod sync;
pub use sync::fetch_inline;

pub fn now_ms() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}
pub(super) fn number(v: &Value, field: &str) -> Result<i64> {
    v[field]
        .as_i64()
        .with_context(|| format!("missing numeric field {field}"))
}
fn session_key(login: &Login) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(ring::digest::digest(
        &ring::digest::SHA256,
        login.session.as_bytes(),
    ))
}
/// Local file to copy into the durable outbox before reporting it queued.
pub struct DraftFile<'a> {
    pub path: &'a Path,
    pub content_type: &'a str,
    pub inline: bool,
}

pub struct Device {
    db: Connection,
    lock_path: std::path::PathBuf,
}
impl Device {
    pub fn open(path: &Path) -> Result<Self> {
        let mut lockpath = path.as_os_str().to_owned();
        lockpath.push(".lock");
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // SQLite inherits the database mode for its journal and WAL files.
            OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(path)?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        const APPLICATION_ID: i64 = 0x4e4f4646; // NOFF, the local device store.
        let application_id: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        if application_id == 0 {
            let tx = rusqlite::Transaction::new_unchecked(
                &db,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            let current: i64 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
            if current == 0 {
                let empty: bool = tx.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
                    [],
                    |r| r.get(0),
                )?;
                ensure!(empty, "expected an empty device database");
                tx.execute_batch(include_str!("offline/schema.sql"))?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", 1)?;
            } else {
                ensure!(current == APPLICATION_ID, "unexpected database type");
            }
            tx.commit()?;
        } else {
            ensure!(application_id == APPLICATION_ID, "unexpected database type");
        }
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(version == 1, "unsupported device database version");
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON;",
        )?;
        db.execute("DELETE FROM messages WHERE expires<=?1", [now_ms()?])?;
        Ok(Self {
            db,
            lock_path: lockpath.into(),
        })
    }

    // Only one reconciliation, destructive outbox edit or session transition can run at once.
    // A second reader or a newly queued reply can proceed while the network is slow.
    fn exclusive(&self) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lock_path)?;
        file.try_lock()
            .context("another device sync or account operation is active")?;
        Ok(file)
    }
    fn profile(&self, login: &Login) -> Result<i64> {
        self.db
            .query_row(
                "SELECT id FROM profiles WHERE pin=?1 AND session_key=?2",
                params![login.pin, session_key(login)],
                |r| r.get(0),
            )
            .optional()?
            .context("unknown device session; sync with the pinned host first")
    }

    fn bind(&self, login: &Login, member: i64) -> Result<i64> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO profiles(pin,member,session_key) VALUES(?,?,?)",
            params![login.pin, member, session_key(login)],
        )?;
        let (id, key, locked): (i64, String, bool) = tx.query_row(
            "SELECT id,session_key,locked FROM profiles WHERE pin=? AND member=?",
            params![login.pin, member],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if key != session_key(login) || locked {
            tx.execute(
                "UPDATE pending SET state='review' WHERE profile=? AND state='pending'",
                [id],
            )?;
            tx.execute(
                "UPDATE profiles SET session_key=?,locked=0 WHERE id=?",
                params![session_key(login), id],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    fn readable(&self, id: i64, channel: i64) -> Result<()> {
        let now = now_ms()?;
        self.db
            .execute("DELETE FROM messages WHERE expires<=?", [now])?;
        let allowed: bool = self.db.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM channels AS c JOIN profiles AS p ON p.id=c.profile
                 WHERE c.profile=? AND c.channel=? AND p.locked=0
                   AND (c.deadline IS NULL OR c.deadline>?)
             )",
            params![id, channel, now],
            |r| r.get(0),
        )?;
        ensure!(
            allowed,
            "offline access unavailable; reconnect to check permission"
        );
        Ok(())
    }

    pub fn history(&self, login: &Login, channel: i64, after: i64) -> Result<Value> {
        let tx = self.db.unchecked_transaction()?;
        let id = self.profile(login)?;
        self.readable(id, channel)?;
        let mut stmt = self.db.prepare(
            "SELECT value,expires FROM messages WHERE profile=? AND channel=? AND seq>?
               AND (expires IS NULL OR expires>?) ORDER BY seq LIMIT 100",
        )?;
        let mut messages = Vec::new();
        for row in stmt.query_map(params![id, channel, after, now_ms()?], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
        })? {
            let (value, expires) = row?;
            let mut v: Value = serde_json::from_str(&value)?;
            v["expires_at_ms"] = json!(expires);
            for file in v["attachments"]
                .as_array_mut()
                .context("invalid message attachments")?
            {
                let ready: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM files WHERE profile=? AND attachment=? AND ready)",
                    params![id, file["attachment_id"].as_str()],
                    |r| r.get(0),
                )?;
                file["available_offline"] = ready.into();
            }
            messages.push(v);
        }
        let (checked, synced, max_file,deadline): (i64, Option<i64>, Option<i64>, Option<i64>) = self.db.query_row(
            "SELECT checked,synced,max_file,deadline FROM channels WHERE profile=? AND channel=?",
            params![id, channel],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?,r.get(3)?)),
        )?;
        drop(stmt);
        tx.commit()?;
        Ok(
            json!({"last_permission_check_ms":checked,"offline_until_ms":deadline,"last_sync_ms":synced,"max_file_bytes":max_file,"messages":messages}),
        )
    }

    pub fn enqueue(&self, login: &Login, channel: i64, body: &str, paths: &[&Path]) -> Result<i64> {
        let files = paths
            .iter()
            .map(|path| DraftFile {
                path,
                content_type: "application/octet-stream",
                inline: false,
            })
            .collect::<Vec<_>>();
        self.queue_files(login, channel, body, &files)
    }

    pub fn queue_files(
        &self,
        login: &Login,
        channel: i64,
        body: &str,
        files: &[DraftFile<'_>],
    ) -> Result<i64> {
        ensure!(
            !body.trim().is_empty() || !files.is_empty(),
            "empty message"
        );
        ensure!(
            body.len() <= crate::history::MAX_MESSAGE_BODY_BYTES
                && files.len() <= crate::history::MAX_ATTACHMENTS_PER_MESSAGE,
            "message exceeds protocol limits"
        );
        let id = self.profile(login)?;
        self.readable(id, channel)?;
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        self.readable(id, channel)?;
        let paused: bool =
            tx.query_row("SELECT signing_out FROM profiles WHERE id=?", [id], |r| {
                r.get(0)
            })?;
        ensure!(!paused, "sign-out pending");
        tx.execute("INSERT INTO pending(profile,channel,body,created,nonce) VALUES(?,?,?,?,lower(hex(randomblob(16))))",params![id,channel,body,now_ms()?])?;
        let item = tx.last_insert_rowid();
        let limit: Option<i64> = tx.query_row(
            "SELECT max_file FROM channels WHERE profile=? AND channel=?",
            params![id, channel],
            |r| r.get(0),
        )?;
        for f in files {
            let path = f.path;
            ensure!(
                !f.inline
                    || matches!(
                        f.content_type,
                        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif"
                    ),
                "unsupported inline image type"
            );
            let mut source = File::open(path)?;
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid attachment filename")?;
            ensure!(source.metadata()?.is_file(), "expected a regular file");
            ensure!(
                limit.is_none_or(|n| source.metadata().is_ok_and(|m| m.len() <= n as u64)),
                "file exceeds last known host limit"
            );
            tx.execute(
                "INSERT INTO drafts(item,name,mime,inline) VALUES(?,?,?,?)",
                params![item, name, f.content_type, f.inline],
            )?;
            let draft = tx.last_insert_rowid();
            let mut offset = 0i64;
            let mut buf = vec![0u8; MAX_CHUNK_BYTES];
            loop {
                let n = source.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                tx.execute(
                    "INSERT INTO draft_bytes(file,offset,data) VALUES(?,?,?)",
                    params![draft, offset, &buf[..n]],
                )?;
                offset += n as i64;
                ensure!(
                    limit.is_none_or(|n| offset <= n),
                    "file exceeds last known host limit"
                );
            }
            tx.execute(
                "UPDATE drafts SET size=? WHERE id=?",
                params![offset, draft],
            )?;
        }
        tx.commit()?;
        Ok(item)
    }

    pub fn pause_sign_out(&self, login: &Login, pause: bool) -> Result<Value> {
        let _exclusive = self.exclusive()?;
        self.db.execute(
            "UPDATE profiles SET signing_out=? WHERE id=?",
            params![pause, self.profile(login)?],
        )?;
        self.outbox(login)
    }

    pub fn usage(&self) -> Result<Value> {
        let mut stmt = self.db.prepare(
            "WITH accounts AS (
                 SELECT p.pin,
                     COALESCE((SELECT SUM(length(CAST(value AS BLOB))) FROM messages
                               WHERE profile=p.id),0) AS history_bytes,
                     COALESCE((SELECT SUM(size) FROM files WHERE profile=p.id AND ready),0)
                         AS attachment_bytes
                 FROM profiles p
             )
             SELECT pin,SUM(history_bytes),SUM(attachment_bytes) FROM accounts GROUP BY pin ORDER BY pin",
        )?;
        let servers = stmt
            .query_map([], |r| {
                Ok(json!({
                    "server_pin": r.get::<_,String>(0)?,
                    "history_bytes": r.get::<_,i64>(1)?,
                    "attachment_bytes": r.get::<_,i64>(2)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let budget: i64 = self
            .db
            .query_row("SELECT budget FROM settings", [], |r| r.get(0))?;
        Ok(json!({"budget_bytes":budget,"servers":servers}))
    }
    pub fn outbox(&self, login: &Login) -> Result<Value> {
        let id = self.profile(login)?;
        let mut stmt = self.db.prepare(
            "SELECT id,channel,body,created,state,reason FROM pending WHERE profile=? ORDER BY id",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok(json!({
                "id":r.get::<_,i64>(0)?, "channel":r.get::<_,i64>(1)?, "body":r.get::<_,String>(2)?,
                "queued_at_ms":r.get::<_,i64>(3)?, "state":r.get::<_,String>(4)?,
                "reason":r.get::<_,Option<String>>(5)?
            }))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let mut row = row?;
            let mut files = self
                .db
                .prepare("SELECT id,name,size FROM drafts WHERE item=? ORDER BY id")?;
            row["files"] = files.query_map([number(&row,"id")?], |r| Ok(json!({
                "id": r.get::<_,i64>(0)?, "name": r.get::<_,String>(1)?, "size": r.get::<_,i64>(2)?
            })))?.collect::<rusqlite::Result<Vec<_>>>()?.into();
            items.push(row);
        }
        Ok(items.into())
    }

    pub fn discard(&self, login: &Login, item: i64) -> Result<()> {
        let _exclusive = self.exclusive()?;
        ensure!(
            self.db.execute(
                "DELETE FROM pending WHERE profile=? AND id=?",
                params![self.profile(login)?, item]
            )? == 1,
            "unknown item"
        );
        Ok(())
    }
    pub fn export(&self, login: &Login, channel: i64, attachment: &str, path: &Path) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let id = self.profile(login)?;
        self.readable(id, channel)?;
        let file = self.db.query_row(
            "SELECT f.id FROM files f JOIN messages m ON m.id=f.message
             WHERE f.profile=? AND m.channel=? AND f.attachment=? AND f.ready
               AND (m.expires IS NULL OR m.expires>?)",
            params![id, channel, attachment, now_ms()?],
            |r| r.get(0),
        )?;
        self.copy_to_path(
            "SELECT data FROM chunks WHERE file=? ORDER BY offset",
            file,
            path,
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn export_draft(&self, login: &Login, file: i64, path: &Path) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let owned: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM drafts JOIN pending ON drafts.item=pending.id
                           WHERE drafts.id=? AND pending.profile=?)",
            params![file, self.profile(login)?],
            |r| r.get(0),
        )?;
        ensure!(owned, "unknown draft");
        self.copy_to_path(
            "SELECT data FROM draft_bytes WHERE file=? ORDER BY offset",
            file,
            path,
        )?;
        tx.commit()?;
        Ok(())
    }
    fn copy_to_path(&self, query: &str, file: i64, path: &Path) -> Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        let mut stmt = self.db.prepare(query)?;
        for row in stmt.query_map([file], |r| r.get::<_, Vec<u8>>(0))? {
            temp.write_all(&row?)?
        }
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(path)?;
        Ok(())
    }
    pub fn set_budget(&self, bytes: i64) -> Result<()> {
        let _exclusive = self.exclusive()?;
        ensure!(bytes >= 0, "budget must be nonnegative");
        let tx = self.db.unchecked_transaction()?;
        let old: i64 = tx.query_row("SELECT budget FROM settings", [], |r| r.get(0))?;
        tx.execute("UPDATE settings SET budget=?", [bytes])?;
        if bytes > old {
            tx.execute("UPDATE channels SET seq=0", [])?;
        }
        Self::trim(&tx)?;
        tx.commit()?;
        Ok(())
    }
    fn trim(db: &Connection) -> Result<()> {
        let (metadata, attachments, budget): (i64, i64, i64) = db.query_row(
            "SELECT COALESCE((SELECT SUM(length(CAST(value AS BLOB))) FROM messages),0),
                    COALESCE((SELECT SUM(size) FROM files WHERE ready),0), budget
             FROM settings",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let excess = metadata + attachments - budget;
        if excess <= 0 {
            return Ok(());
        }
        // Selecting victims before changing their rows keeps the eviction order stable
        // and sorts the cache just once even when the budget drops to zero.
        let mut stmt = db.prepare(
            "SELECT f.id, f.size FROM files f JOIN messages m ON m.id=f.message
             WHERE f.ready ORDER BY m.created, f.id",
        )?;
        let mut remaining = excess;
        let mut evict = Vec::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
            let (id, size) = row?;
            evict.push(id);
            remaining -= size;
            if remaining <= 0 {
                break;
            }
        }
        let mut clear = db.prepare("DELETE FROM chunks WHERE file=?")?;
        let mut mark = db.prepare("UPDATE files SET ready=0 WHERE id=?")?;
        for id in evict {
            clear.execute([id])?;
            mark.execute([id])?;
        }
        if remaining > 0 {
            db.execute(
                "WITH ordered AS (
                     SELECT id, SUM(length(CAST(value AS BLOB))) OVER (
                         ORDER BY created,id ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING
                     ) AS earlier_bytes FROM messages
                 )
                 DELETE FROM messages WHERE id IN (
                     SELECT id FROM ordered WHERE COALESCE(earlier_bytes, 0) < ?
                 )",
                [remaining],
            )?;
        }
        Ok(())
    }
}
