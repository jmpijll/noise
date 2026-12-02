use super::*;
use crate::{client, invite, product};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::collections::BTreeSet;

#[derive(Debug)]
struct Rejected(String);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "server rejected request: {}", self.0)
    }
}
impl std::error::Error for Rejected {}
fn denial(error: &anyhow::Error) -> Option<&str> {
    error.downcast_ref::<Rejected>().map(|e| e.0.as_str())
}

fn upload_size(reply: &Value) -> Result<i64> {
    let max = crate::history::MAX_CHUNK_BYTES as i64;
    let size = reply
        .get("max_chunk_bytes")
        .map(|_| number(reply, "max_chunk_bytes"))
        .transpose()?
        .unwrap_or(max);
    ensure!((1..=max).contains(&size), "invalid host upload chunk limit");
    Ok(size)
}

struct Host<'a> {
    login: &'a Login,
    _endpoint: quinn::Endpoint,
    conn: quinn::Connection,
}
impl<'a> Host<'a> {
    async fn open(login: &'a Login) -> Result<Self> {
        let (_endpoint, conn) = client::connect_with(
            &login.address,
            invite::parse_pin(&login.pin)?,
            login.transport.with_env_override()?,
        )
        .await?;
        Ok(Self {
            login,
            _endpoint,
            conn,
        })
    }
    async fn call(&self, area: &str, command: Value) -> Result<Value> {
        let wire = serde_json::to_vec(
            &json!({"session":self.login.session,"request":{"area":area,"command":command}}),
        )?;
        let msg: Value = serde_json::from_slice(&product::request(&self.conn, &wire).await?)?;
        if msg["ok"] == false {
            return Err(Rejected(
                msg["error"]
                    .as_str()
                    .context("invalid server error")?
                    .to_owned(),
            )
            .into());
        }
        ensure!(msg["ok"] == true, "invalid host response");
        Ok(msg["result"].clone())
    }
    async fn history(&self, command: Value) -> Result<Value> {
        self.call("history", command).await
    }
}

impl Device {
    fn revoke(db: &Connection, id: i64, channel: i64) -> Result<()> {
        db.execute(
            "DELETE FROM channels WHERE profile=? AND channel=?",
            params![id, channel],
        )?;
        db.execute("UPDATE pending SET state='failed',reason='channel_access_removed' WHERE profile=? AND channel=?",params![id,channel])?;
        Ok(())
    }
    fn revoked_session(&self, login: &Login, removed: bool) -> Result<()> {
        if let Ok(id) = self.profile(login) {
            let tx = self.db.unchecked_transaction()?;
            tx.execute("UPDATE profiles SET locked=1 WHERE id=?", [id])?;
            if removed {
                tx.execute("DELETE FROM channels WHERE profile=?", [id])?;
                tx.execute(
                    "UPDATE pending SET state='failed',reason='member_removed' WHERE profile=?",
                    [id],
                )?;
            } else {
                tx.execute(
                    "UPDATE pending SET state='review' WHERE profile=? AND state='pending'",
                    [id],
                )?;
            }
            tx.commit()?;
        }
        Ok(())
    }
    /// Forget local state even when the host is offline. Returns whether the pinned host
    /// confirmed the session is unusable. Keep only its hash to prevent accidental reuse locally.
    pub async fn sign_out(&self, login: &Login) -> Result<bool> {
        let _exclusive = self.exclusive()?;
        let tx = self.db.unchecked_transaction()?;
        if let Some(id) = tx
            .query_row(
                "SELECT id FROM profiles WHERE pin=? AND session_key=?",
                params![login.pin, session_key(login)],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            tx.execute("DELETE FROM profiles WHERE id=?", [id])?;
            tx.execute(
                "INSERT OR IGNORE INTO signed_out VALUES(?,?)",
                params![login.pin, session_key(login)],
            )?;
        } else {
            ensure!(self.signed_out(login)?, "unknown device session");
        }
        tx.commit()?;
        let Ok(host) = Host::open(login).await else {
            return Ok(false);
        };
        Ok(match host.call("account", json!({"op":"sign_out"})).await {
            Ok(_) => true,
            Err(e) => matches!(denial(&e), Some("unauthenticated" | "member_removed")),
        })
    }
    fn signed_out(&self, login: &Login) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM signed_out WHERE pin=? AND session_key=?)",
            params![login.pin, session_key(login)],
            |r| r.get(0),
        )?)
    }
    /// Sync authorized text channels and reconcile receipts before automatically sending.
    /// A supplied item ID explicitly authorizes sending that particular held message.
    pub async fn sync(&self, login: &Login, confirm: Option<i64>) -> Result<Value> {
        let _exclusive = self.exclusive()?;
        ensure!(
            !self.signed_out(login)?,
            "session signed out on this device"
        );
        let host = Host::open(login).await?;
        let result = self.synchronize(login, &host, confirm).await;
        if let Err(e) = &result
            && let Some(code @ ("unauthenticated" | "member_removed")) = denial(e)
        {
            self.revoked_session(login, code == "member_removed")?;
        }
        result
    }
    async fn synchronize(
        &self,
        login: &Login,
        host: &Host<'_>,
        confirm: Option<i64>,
    ) -> Result<Value> {
        let who = host.call("account", json!({"op":"whoami"})).await?;
        let id = self.bind(login, number(&who, "member_id")?)?;
        let paused: bool =
            self.db
                .query_row("SELECT signing_out FROM profiles WHERE id=?", [id], |r| {
                    r.get(0)
                })?;
        ensure!(!paused, "sign-out pending; cancel sign-out before syncing");
        let listed = host.call("account", json!({"op":"list_channels"})).await?;
        let mut channel_kinds = std::collections::BTreeMap::new();
        for v in listed["channels"]
            .as_array()
            .context("missing channel list")?
        {
            if v["accessible"] == true
                && let Some(kind) = v["kind"].as_str()
                && (kind == "text" || kind == "voice")
            {
                channel_kinds.insert(number(v, "channel_id")?, kind.to_owned());
            }
        }
        if let Some(dms) = listed["dms"].as_array() {
            for d in dms {
                if let Ok(cid) = number(d, "channel_id") {
                    channel_kinds.insert(cid, "text".to_owned());
                }
            }
        }
        let allowed: BTreeSet<i64> = channel_kinds.keys().copied().collect();
        let mut removed=self.db.prepare("SELECT channel FROM channels WHERE profile=? UNION SELECT channel FROM pending WHERE profile=?")?;
        let known = removed
            .query_map(params![id, id], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let tx = self.db.unchecked_transaction()?;
        for c in known {
            if !allowed.contains(&c) {
                Self::revoke(&tx, id, c)?;
            }
        }
        tx.commit()?;
        if let Some(item) = confirm {
            let state: Option<String> = self
                .db
                .query_row(
                    "SELECT state FROM pending WHERE profile=? AND id=?",
                    params![id, item],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                matches!(state.as_deref(), Some("pending" | "review" | "rejected")),
                "item unavailable for sending"
            );
        }
        for (&channel, kind) in &channel_kinds {
            if let Err(error) = self.sync_channel(host, id, channel, kind, confirm).await {
                if matches!(denial(&error), Some("forbidden" | "channel_access_denied")) {
                    let tx = self.db.unchecked_transaction()?;
                    Self::revoke(&tx, id, channel)?;
                    tx.commit()?;
                } else {
                    return Err(error);
                }
            }
        }
        self.backfill(host, id).await?;
        Ok(
            json!({"member_id":who["member_id"],"text_channels":allowed,"outbox":self.outbox(login)?}),
        )
    }
    async fn sync_channel(
        &self,
        host: &Host<'_>,
        id: i64,
        c: i64,
        kind: &str,
        confirm: Option<i64>,
    ) -> Result<()> {
        let checked_locally = now_ms()?;
        let permit = host
            .call(
                "account",
                json!({"op":"check_channel","kind":kind,"channel_id":c}),
            )
            .await?;
        let checked = number(&permit, "verified_at_ms")?;
        let deadline = match permit["private"]
            .as_bool()
            .context("missing channel privacy")?
        {
            true => Some(
                checked_locally
                    + number(&permit, "offline_until_ms")?
                        .saturating_sub(checked)
                        .clamp(0, 86_400_000),
            ),
            false => None,
        };
        self.db.execute("INSERT INTO channels(profile,channel,checked,deadline) VALUES(?,?,?,?) ON CONFLICT(profile,channel) DO UPDATE SET checked=excluded.checked,deadline=excluded.deadline",params![id,c,checked_locally,deadline])?;
        let mut pending=self.db.prepare("SELECT id,nonce,body,state FROM pending WHERE profile=? AND channel=? AND state!='failed' ORDER BY id")?;
        let rows = pending
            .query_map(params![id, c], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (item, nonce, body, state) in rows {
            let receipt = host
                .history(json!({"op":"get_receipt","channel_id":c,"client_message_id":nonce}))
                .await?;
            match receipt["status"].as_str() {
                Some("delivered" | "deleted") => {
                    self.db.execute("DELETE FROM pending WHERE id=?", [item])?;
                    continue;
                }
                Some("not_found") => (),
                _ => anyhow::bail!("invalid delivery receipt"),
            }
            let confirmed = Some(item) == confirm;
            if !confirmed && (state != "pending" || self.hold_aged_item(item)?) {
                continue;
            }
            match self
                .send_item(host, item, c, &nonce, &body, confirmed)
                .await
            {
                Ok(false) => continue,
                Ok(true) => {
                    self.db.execute("DELETE FROM pending WHERE id=?", [item])?;
                }
                Err(e)
                    if denial(&e).is_some_and(|code| {
                        matches!(
                            code,
                            "insufficient_space" | "file_too_large" | "payload_too_large"
                        ) || code.starts_with("invalid_input:")
                            || code.starts_with("conflict:")
                    }) =>
                {
                    self.db.execute(
                        "UPDATE pending SET state='rejected',reason=? WHERE id=?",
                        params![denial(&e), item],
                    )?;
                }
                Err(e) => return Err(e),
            }
        }
        self.sync_pages(host, id, c).await
    }
    fn hold_aged_item(&self, item: i64) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE pending SET state='review' WHERE id=? AND created<=?",
            params![item, now_ms()?.saturating_sub(3_600_000)],
        )? != 0)
    }

    async fn send_item(
        &self,
        host: &Host<'_>,
        item: i64,
        c: i64,
        nonce: &str,
        body: &str,
        confirmed: bool,
    ) -> Result<bool> {
        let mut files = self
            .db
            .prepare("SELECT id,name,size,mime,inline FROM drafts WHERE item=? ORDER BY id")?;
        let files = files
            .query_map([item], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, bool>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut ids = Vec::new();
        for (file, name, size, mime, inline) in files {
            let staged=host.history(json!({"op":"start_upload","channel_id":c,"client_upload_id":format!("{nonce}-{file}"),"filename":name,"content_type":mime,"inline":inline,"size_bytes":size})).await?;
            let upload = staged["upload_id"].as_str().context("missing upload ID")?;
            let mut offset = number(&staged, "received_bytes")?;
            let mut max_chunk = upload_size(&staged)?;
            ensure!((0..=size).contains(&offset), "invalid upload position");
            while offset < size {
                let chunk: Vec<u8> = self.db.query_row(
                    "SELECT substr(data, ?2-offset+1, ?3) FROM draft_bytes WHERE file=?1 AND offset<=?2 ORDER BY offset DESC LIMIT 1",
                    params![file, offset, max_chunk],
                    |r| r.get(0),
                )?;
                ensure!(!chunk.is_empty(), "incomplete queued file");
                let reply=host.history(json!({"op":"upload_chunk","channel_id":c,"upload_id":upload,"offset":offset,"data_b64":STANDARD.encode(&chunk)})).await?;
                max_chunk = upload_size(&reply)?;
                offset += i64::try_from(chunk.len())?;
                ensure!(
                    number(&reply, "received_bytes")? == offset,
                    "invalid upload acknowledgement"
                );
            }
            ids.push(upload.to_owned());
        }
        // A slow upload may cross the review cutoff after the receipt check.
        // Its stable upload IDs remain resumable when the author confirms.
        if !confirmed && self.hold_aged_item(item)? {
            return Ok(false);
        }
        host.history(json!({"op":"send_message","body":body,"channel_id":c,"client_message_id":nonce,"upload_ids":ids})).await?;
        Ok(true)
    }
    async fn sync_pages(&self, host: &Host<'_>, id: i64, c: i64) -> Result<()> {
        let (mut seq, mut change): (i64, i64) = self.db.query_row(
            "SELECT seq,changes FROM channels WHERE profile=? AND channel=?",
            params![id, c],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        loop {
            let requested = now_ms()?;
            let page = host
                .history(
                    json!({"op":"sync","channel_id":c,"after_seq":seq,"after_change_seq":change}),
                )
                .await?;
            let tx = self.db.unchecked_transaction()?;
            if page["snapshot_required"] == true {
                tx.execute(
                    "DELETE FROM messages WHERE profile=? AND channel=?",
                    params![id, c],
                )?;
                seq = 0;
                change = number(&page, "current_change_seq")?;
            } else {
                let clock_offset = requested.saturating_sub(number(&page, "server_time_ms")?);
                let retention = page["policy"]["retention_secs"]
                    .as_i64()
                    .map(|s| s.saturating_mul(1000).saturating_add(clock_offset));
                tx.execute("UPDATE messages SET expires=created+? WHERE profile=? AND channel=? AND expires IS NOT (created+?)",params![retention,id,c,retention])?;
                for m in page["messages"]
                    .as_array()
                    .context("invalid history page")?
                {
                    let at = number(m, "seq")?;
                    let inserted=tx.execute("INSERT INTO messages(profile,channel,seq,created,expires,value) VALUES(?,?,?,?,?,?) ON CONFLICT(profile,channel,seq) DO NOTHING",params![id,c,at,number(m,"created_at_ms")?,m["expires_at_ms"].as_i64().map(|t|t.saturating_add(clock_offset)),m.to_string()])?;
                    if inserted == 0 {
                        continue;
                    }
                    let mid = tx.last_insert_rowid();
                    for f in m["attachments"].as_array().context("invalid attachments")? {
                        tx.execute(
                            "INSERT INTO files(message,profile,attachment,size) VALUES(?,?,?,?)",
                            params![
                                mid,
                                id,
                                f["attachment_id"].as_str(),
                                number(f, "size_bytes")?
                            ],
                        )?;
                    }
                }
                for d in page["deletions"].as_array().context("invalid deletions")? {
                    tx.execute(
                        "DELETE FROM messages WHERE profile=? AND channel=? AND seq=?",
                        params![id, c, number(d, "seq")?],
                    )?;
                }
                seq = number(&page, "next_after_seq")?;
                change = number(&page, "next_change_seq")?;
            }
            tx.execute(
                "UPDATE channels SET seq=?,changes=?,max_file=?,synced=? WHERE profile=? AND channel=?",
                params![seq, change,number(&page["policy"],"max_file_bytes")?,now_ms()?,id,c],
            )?;
            tx.execute("DELETE FROM messages WHERE expires<=?", [now_ms()?])?;
            Self::trim(&tx)?;
            tx.commit()?;
            if page["snapshot_required"] != true
                && page["has_more"] == false
                && page["has_more_deletions"] == false
            {
                break;
            }
        }
        Ok(())
    }

    async fn backfill(&self, host: &Host<'_>, id: i64) -> Result<()> {
        // Reserve space globally in descending message date so old evictions cannot displace newer downloads.
        let mut free:i64=self.db.query_row("SELECT budget-COALESCE((SELECT SUM(length(CAST(value AS BLOB))) FROM messages),0) FROM settings",[],|r|r.get(0))?;
        let mut stmt=self.db.prepare("SELECT f.id,f.profile,m.channel,f.attachment,f.size,f.ready FROM files f JOIN messages m ON m.id=f.message ORDER BY m.created DESC,f.id DESC")?;
        let candidates = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut wanted = Vec::new();
        let tx = self.db.unchecked_transaction()?;
        for (file, profile, channel, attachment, size, ready) in candidates {
            if size <= free && (profile == id || ready) {
                free -= size;
                if !ready {
                    wanted.push((file, channel, attachment, size));
                }
            } else if ready {
                tx.execute("DELETE FROM chunks WHERE file=?", [file])?;
                tx.execute("UPDATE files SET ready=0 WHERE id=?", [file])?;
            }
        }
        tx.commit()?;
        for (file, c, attachment, size) in wanted {
            if let Err(e) = self.download(host, file, c, &attachment, size).await {
                match denial(&e) {
                    Some("forbidden" | "channel_access_denied") => {
                        let tx = self.db.unchecked_transaction()?;
                        Self::revoke(&tx, id, c)?;
                        tx.commit()?;
                    }
                    Some("not_found" | "expired") => {}
                    _ => return Err(e),
                }
            }
        }
        Ok(())
    }
    async fn download(
        &self,
        host: &Host<'_>,
        file: i64,
        c: i64,
        attachment: &str,
        size: i64,
    ) -> Result<()> {
        use std::io::{Seek, SeekFrom};
        let mut staging = tempfile::tempfile()?;
        receive_file(host, c, attachment, size, None, &mut staging).await?;
        staging.seek(SeekFrom::Start(0))?;
        let tx = self.db.unchecked_transaction()?;
        // A concurrent local open may have expired the message during the download.
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE id=?)",
            [file],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(());
        }
        let mut stored = 0i64;
        let mut buffer = vec![0u8; MAX_CHUNK_BYTES];
        while stored < size {
            let n = staging.read(&mut buffer)?;
            ensure!(n != 0, "staged attachment ended early");
            tx.execute(
                "INSERT INTO chunks(file,offset,data) VALUES(?,?,?)",
                params![file, stored, &buffer[..n]],
            )?;
            stored += n as i64;
        }
        tx.execute("UPDATE files SET ready=1 WHERE id=?", [file])?;
        tx.commit()?;
        Ok(())
    }
}

async fn receive_file(
    host: &Host<'_>,
    c: i64,
    attachment: &str,
    size: i64,
    inline_sha: Option<&str>,
    output: &mut impl Write,
) -> Result<()> {
    let mut offset = 0;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    loop {
        let got = host.history(json!({
            "op": "download_chunk", "channel_id": c, "attachment_id": attachment, "offset": offset
        })).await?;
        ensure!(
            number(&got, "offset")? == offset && got["attachment_id"] == attachment,
            "unexpected attachment response"
        );
        if let Some(expected) = inline_sha {
            ensure!(
                got["inline"] == true
                    && got["sha256"] == expected
                    && number(&got, "total_size")? == size,
                "inline attachment changed"
            );
        }
        let bytes = STANDARD.decode(got["data_b64"].as_str().context("missing bytes")?)?;
        hash.update(&bytes);
        let next = offset + i64::try_from(bytes.len())?;
        ensure!(
            next <= size && (next > offset || next == size),
            "invalid file chunk"
        );
        output.write_all(&bytes)?;
        offset = next;
        if next == size {
            let digest = hash
                .finish()
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            ensure!(
                got["eof"] == true && got["sha256"] == digest,
                "attachment integrity check failed"
            );
            break;
        }
    }
    Ok(())
}

/// Fetch one visible inline attachment without backfilling unrelated channel history.
pub async fn fetch_inline(
    login: &Login,
    channel: i64,
    attachment: &str,
    size: i64,
    sha: &str,
    output: &mut impl Write,
) -> Result<()> {
    ensure!(size > 0 && sha.len() == 64, "invalid inline attachment");
    let host = Host::open(login).await?;
    receive_file(&host, channel, attachment, size, Some(sha), output).await
}
