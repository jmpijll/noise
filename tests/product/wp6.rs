//! WP6 (threads and pins) through the real host: the ordered `events` stream
//! (live delivery and replay from a saved cursor), real sessions, roles,
//! private channels and DMs. The store-level cases are in tests/history.rs.
use std::{collections::BTreeSet, sync::Arc};

use super::*;

const GENERAL: i64 = accounts::GENERAL_TEXT;

/// A bootstrapped host whose maintenance loop never sweeps, so only the
/// requests a test makes run retention cleanup.
async fn quiet_host() -> Result<(TempDir, Host, Client, String)> {
    let (temp, dir, invite) = bootstrap()?;
    let hooks = product::PresenceHooks::default();
    hooks.set_pause_maintenance(true);
    let host = Host::start_with_hooks(&dir, None, hooks).await?;
    let owner = Client::connect(&host).await?;
    let session = random_secret();
    ok(owner
        .call(None, "account", join_command(&invite, &session, "Host"))
        .await?);
    Ok((temp, host, owner, session))
}

fn store(host: &Host) -> Result<rusqlite::Connection> {
    let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
    db.busy_timeout(Duration::from_secs(10))?;
    Ok(db)
}

fn keep_for(host: &Host, secs: i64) -> Result<()> {
    store(host)?.execute("UPDATE history_config SET retention_secs = ?1 WHERE id = 1", [secs])?;
    Ok(())
}

fn make_due(host: &Host, channel: i64, seq: i64) -> Result<()> {
    let n = store(host)?.execute(
        "UPDATE history_messages SET created_at_ms = 1 WHERE channel_id = ?1 AND seq = ?2",
        [channel, seq],
    )?;
    ensure!(n == 1, "no row at {channel}/{seq}");
    Ok(())
}

fn row_exists(host: &Host, channel: i64, seq: i64) -> Result<bool> {
    Ok(store(host)?.query_row(
        "SELECT EXISTS(SELECT 1 FROM history_messages WHERE channel_id = ?1 AND seq = ?2)",
        [channel, seq],
        |r| r.get(0),
    )?)
}

async fn history(client: &Client, session: &str, command: Value) -> Result<Value> {
    client.call(Some(session), "history", command).await
}

async fn send(client: &Client, session: &str, channel: i64, cid: &str, body: &str) -> Result<Value> {
    Ok(ok(history(
        client,
        session,
        json!({"op":"send_message","channel_id":channel,"client_message_id":cid,"body":body}),
    )
    .await?))
}

async fn reply(client: &Client, session: &str, channel: i64, cid: &str, body: &str, root: i64) -> Result<Value> {
    Ok(ok(history(
        client,
        session,
        json!({"op":"send_message","channel_id":channel,"client_message_id":cid,"body":body,"thread_root_seq":root}),
    )
    .await?))
}

fn seq(sent: &Value) -> i64 {
    sent["message"]["seq"].as_i64().expect("seq")
}

fn id(sent: &Value) -> i64 {
    sent["message"]["message_id"].as_i64().expect("message id")
}

/// The newest event cursor `session` can wait from (a cursor past the bus
/// returns it without a replay).
async fn cursor(client: &Client, session: &str) -> Result<u64> {
    let page = ok(client
        .call(Some(session), "events", json!({"op":"wait","since":u64::MAX,"timeout_ms":100}))
        .await?);
    page["seq"].as_u64().context("seq")
}

/// One wait from a saved cursor: the replay of everything since it.
async fn replay(client: &Client, session: &str, since: u64) -> Result<Vec<Value>> {
    let page = ok(client
        .call(Some(session), "events", json!({"op":"wait","since":since,"timeout_ms":100}))
        .await?);
    Ok(page["events"].as_array().context("events")?.clone())
}

type Done = Box<dyn Fn(&[Value]) -> bool + Send>;

/// Long-poll `session`'s events from `since` on its own connection until
/// `done` holds: live delivery. The bound only keeps a broken run from
/// hanging (WP14 item 31: a fixed 10 s end failed slow, loaded runs whose
/// events were on their way); callers check what arrived, so a run that
/// stops early on the bound still fails with the events it saw.
fn listen(host: &Host, session: &str, since: u64, done: Done) -> JoinHandle<Result<Vec<Value>>> {
    let (addr, pin, session) = (host.addr, host.fingerprint(), session.to_owned());
    tokio::spawn(async move {
        let client = Client::connect_pinned(addr, pin).await?;
        let (mut at, mut seen) = (since, Vec::new());
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&seen) && Instant::now() < end {
            let page = ok(client
                .call(Some(&session), "events", json!({"op":"wait","since":at,"timeout_ms":500}))
                .await?);
            at = page["seq"].as_u64().context("seq")?;
            seen.extend(page["events"].as_array().context("events")?.iter().cloned());
        }
        client.close();
        Ok(seen)
    })
}

/// Chat, expiry and read events for `channel`, in stream order.
fn channel_events(events: &[Value], channel: i64) -> Vec<Value> {
    events
        .iter()
        .filter(|e| e["channel_id"] == channel && matches!(e["kind"].as_str(), Some("chat" | "expired" | "read")))
        .cloned()
        .collect()
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events.iter().map(|e| e["kind"].as_str().unwrap_or("?")).collect()
}

fn count_kind(events: &[Value], channel: i64, kind: &str) -> usize {
    channel_events(events, channel).iter().filter(|e| e["kind"] == kind).count()
}

async fn sync_changes(client: &Client, session: &str, channel: i64, after_change_seq: i64) -> Result<Value> {
    Ok(ok(history(
        client,
        session,
        json!({"op":"sync","channel_id":channel,"after_seq":1_000_000,"after_change_seq":after_change_seq,"limit":100}),
    )
    .await?))
}

async fn current_change(client: &Client, session: &str, channel: i64) -> Result<i64> {
    sync_changes(client, session, channel, 0).await?["current_change_seq"]
        .as_i64()
        .context("current_change_seq")
}

fn tombstone_revision(sync: &Value, seq: i64) -> Option<i64> {
    sync["deletions"]
        .as_array()?
        .iter()
        .find(|d| d["seq"] == seq)
        .and_then(|d| d["change_seq"].as_i64())
}

/// A private text channel readable by a new role; returns (channel, role).
async fn private_channel(owner: &Client, owner_session: &str, name: &str) -> Result<(i64, i64)> {
    let channel = acct(owner, owner_session, json!({"op":"create_channel","name":name,"kind":"text","private":true}))
        .await?["channel_id"]
        .as_i64()
        .context("channel id")?;
    let role = acct(owner, owner_session, json!({"op":"create_role","name":format!("{name}-crew")}))
        .await?["role_id"]
        .as_i64()
        .context("role id")?;
    acct(owner, owner_session, json!({"op":"set_channel_overrides","channel_id":channel,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]})).await?;
    Ok((channel, role))
}

async fn mod_role(owner: &Client, owner_session: &str) -> Result<i64> {
    let roles = acct(owner, owner_session, json!({"op":"list_roles"})).await?;
    roles["roles"]
        .as_array()
        .context("roles")?
        .iter()
        .find(|r| r["builtin"] == "moderator")
        .and_then(|r| r["role_id"].as_i64())
        .context("moderator role")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cleanup_events_precede_write_at_commit_revision() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (bob, _) = new_member(&host, &owner, &os, "Bob").await?;
        keep_for(&host, 3600)?;
        let root = send(&owner, &os, GENERAL, "root", "root").await?;
        let target = send(&owner, &os, GENERAL, "target", "pin target").await?;
        let doomed = send(&owner, &os, GENERAL, "doomed", "to delete").await?;
        let mut n = 0;
        let mut checked = Vec::new();
        for (actor, command, kind) in [
            (os.clone(), json!({"op":"send_message","channel_id":GENERAL,"client_message_id":"main","body":"main"}), "chat"),
            (os.clone(), json!({"op":"send_message","channel_id":GENERAL,"client_message_id":"reply","body":"hi @Bob","thread_root_seq":seq(&root)}), "chat"),
            (os.clone(), json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&target),"pinned":true}), "chat"),
            (os.clone(), json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&target),"pinned":false}), "chat"),
            (os.clone(), json!({"op":"delete_message","channel_id":GENERAL,"message_id":id(&doomed)}), "chat"),
            (bob.clone(), json!({"op":"mark_thread_read","channel_id":GENERAL,"root_seq":seq(&root),"seq":1_000_000}), "read"),
        ] {
            n += 1;
            let filler = seq(&send(&owner, &os, GENERAL, &format!("filler-{n}"), "unrelated").await?);
            let before = current_change(&owner, &os, GENERAL).await?;
            let start = cursor(&owner, &bob).await?;
            // Due only now: the sync above would otherwise have swept it.
            make_due(&host, GENERAL, filler)?;
            let listener = listen(&host, &bob, start, Box::new(move |seen: &[Value]| {
                channel_events(seen, GENERAL).iter().any(|e| e["kind"] == kind)
            }));
            ok(history(&owner, &actor, command.clone()).await?);
            let delivered = listener.await??;
            let replayed = replay(&owner, &bob, start).await?;
            let sync = sync_changes(&owner, &os, GENERAL, before).await?;
            let tomb = tombstone_revision(&sync, filler).context("filler tombstone")?;
            for (how, events) in [("delivery", delivered), ("replay", replayed)] {
                let events = channel_events(&events, GENERAL);
                assert_eq!(kinds(&events), vec!["expired", kind], "{how} of {command}: {events:?}");
                assert_eq!(events[0]["seqs"], json!([filler]));
                assert_eq!(events[0]["change_seq"], events[1]["change_seq"], "{how}: one final revision");
                assert_eq!(events[0]["change_seq"], tomb, "{how}: the sync tombstone's revision");
                assert_eq!(events[1]["change_seq"], sync["current_change_seq"], "{how}: the final channel revision");
            }
            assert!(!row_exists(&host, GENERAL, filler)?);
            checked.push(kind);
        }
        assert_eq!(checked.len(), 6);
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_and_replay_preserve_commit_order() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (bob, _) = new_member(&host, &owner, &os, "Bob").await?;
        let side = acct(&owner, &os, json!({"op":"create_channel","name":"side","kind":"text","private":false}))
            .await?["channel_id"]
            .as_i64()
            .context("side")?;
        keep_for(&host, 3600)?;
        let filler = seq(&send(&owner, &os, GENERAL, "filler", "expires on its own").await?);
        let start = cursor(&owner, &bob).await?;
        let listener = listen(&host, &bob, start, Box::new(|seen: &[Value]| channel_events(seen, GENERAL).len() >= 4));

        let m1 = send(&owner, &os, GENERAL, "m1", "first").await?;
        let r1 = current_change(&owner, &os, GENERAL).await?;
        // An independent sweep: cleanup run by a request in another channel.
        make_due(&host, GENERAL, filler)?;
        ok(history(&owner, &os, json!({"op":"sync","channel_id":side,"after_seq":0})).await?);
        assert!(!row_exists(&host, GENERAL, filler)?);
        let r2 = current_change(&owner, &os, GENERAL).await?;
        let marked = ok(history(&owner, &bob, json!({"op":"mark_read","channel_id":GENERAL,"seq":seq(&m1)})).await?);
        assert_eq!(marked["moved"], true);
        send(&owner, &os, GENERAL, "m2", "second").await?;

        let delivered = listener.await??;
        let replayed = replay(&owner, &bob, start).await?;
        let tombs = sync_changes(&owner, &os, GENERAL, r1).await?;
        assert_eq!(tombstone_revision(&tombs, filler), Some(r2));
        assert!(r2 > r1);
        for (how, events) in [("delivery", delivered), ("replay", replayed)] {
            let events = channel_events(&events, GENERAL);
            assert_eq!(kinds(&events), vec!["chat", "expired", "read", "chat"], "{how}: {events:?}");
            let revisions: Vec<i64> = events.iter().map(|e| e["change_seq"].as_i64().unwrap()).collect();
            assert_eq!(revisions, vec![r1, r2, r2, r2], "{how}: the original revisions");
            assert_eq!(events[1]["seqs"], json!([filler]));
            assert_eq!(events[2]["read"]["last_read_seq"], seq(&m1));
        }
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expiry_envelope_and_visibility() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (crew, role) = private_channel(&owner, &os, "crew").await?;
        let owner_id = acct(&owner, &os, json!({"op":"whoami"})).await?["member_id"].as_i64().context("owner id")?;
        let (idle, idle_id) = new_member(&host, &owner, &os, "Idle").await?;
        let (revoked, revoked_id) = new_member(&host, &owner, &os, "Revoked").await?;
        let (outsider, _) = new_member(&host, &owner, &os, "Outsider").await?;
        for member in [owner_id, idle_id, revoked_id] {
            acct(&owner, &os, json!({"op":"assign_role","role_id":role,"member_id":member})).await?;
        }
        keep_for(&host, 3600)?;
        // Seqs: T1, D, S, S1, fillers, T2, Dr, S2, S3. Due: all but S, Dr
        // (a younger reply of the doomed root D) and S3: 501 seqs once Dr
        // goes with D, so the chunks are 500 + 1.
        let t1 = send(&owner, &os, crew, "t1", "pinned one").await?;
        let d = seq(&send(&owner, &os, crew, "d", "doomed root").await?);
        let s = seq(&send(&owner, &os, crew, "s", "surviving root").await?);
        let s1 = seq(&reply(&owner, &os, crew, "s1", "early reply", s).await?);
        let mut fillers = Vec::new();
        for i in 0..495 {
            fillers.push(seq(&send(&owner, &os, crew, &format!("f{i}"), "filler").await?));
        }
        let t2 = send(&owner, &os, crew, "t2", "pinned two").await?;
        let dr = seq(&reply(&owner, &os, crew, "dr", "younger reply", d).await?);
        let s2 = seq(&reply(&owner, &os, crew, "s2", "late reply", s).await?);
        let s3 = reply(&owner, &os, crew, "s3", "surviving reply", s).await?;
        for t in [&t1, &t2] {
            ok(history(&owner, &os, json!({"op":"pin_message","channel_id":crew,"message_id":id(t),"pinned":true})).await?);
        }
        let pin_rows: Vec<i64> = {
            let db = store(&host)?;
            let mut stmt = db.prepare("SELECT seq FROM history_messages WHERE channel_id = ?1 AND kind = 'pin'")?;
            stmt.query_map([crew], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        assert_eq!(pin_rows.len(), 2);
        let start = cursor(&owner, &idle).await?;
        let idle_listener = listen(&host, &idle, start, Box::new(move |seen: &[Value]| count_kind(seen, crew, "expired") >= 2));
        // Revoked before the sweep commits.
        acct(&owner, &os, json!({"op":"unassign_role","role_id":role,"member_id":revoked_id})).await?;
        {
            let db = store(&host)?;
            let mut due = vec![seq(&t1), d, s1, seq(&t2), s2];
            due.extend(&fillers);
            for at in due {
                db.execute("UPDATE history_messages SET created_at_ms = 1 WHERE channel_id = ?1 AND seq = ?2", [crew, at])?;
            }
        }
        // Any request's cleanup is the sweep; this one is in another channel.
        ok(history(&owner, &os, json!({"op":"sync","channel_id":GENERAL,"after_seq":0})).await?);

        let delivered = idle_listener.await??;
        let replayed = replay(&owner, &idle, start).await?;
        let mut all = vec![seq(&t1), d, s1];
        all.extend(&fillers);
        all.extend([seq(&t2), dr, s2]);
        assert_eq!(all.len(), 501);
        let revision = current_change(&owner, &os, crew).await?;
        for (how, events) in [("idle delivery", delivered), ("idle replay", replayed)] {
            let chunks: Vec<Value> = channel_events(&events, crew).into_iter().filter(|e| e["kind"] == "expired").collect();
            assert_eq!(chunks.len(), 2, "{how}");
            for chunk in &chunks {
                let keys: BTreeSet<&str> = chunk.as_object().unwrap().keys().map(String::as_str).collect();
                assert_eq!(
                    keys,
                    BTreeSet::from(["kind", "channel_id", "change_seq", "seqs", "pins_removed", "thread_roots_changed"]),
                    "{how}: content-free"
                );
                assert_eq!(chunk["change_seq"], revision, "{how}: the final revision");
            }
            let seqs: Vec<Vec<i64>> = chunks
                .iter()
                .map(|c| c["seqs"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect())
                .collect();
            assert_eq!(seqs[0], all[..500].to_vec(), "{how}: distinct, ascending");
            assert_eq!(seqs[1], vec![s2], "{how}: 500 + 1");
            assert_eq!(chunks[0]["pins_removed"], json!([seq(&t1), seq(&t2)]), "{how}");
            assert_eq!(chunks[1]["pins_removed"], json!([]), "{how}");
            assert_eq!(chunks[0]["thread_roots_changed"], json!([]), "{how}: D was removed, S's highest removed reply is in chunk 2");
            assert_eq!(
                chunks[1]["thread_roots_changed"],
                json!([{"root_seq": s, "thread": {
                    "reply_count": 1,
                    "last_reply_seq": seq(&s3),
                    "last_reply_at_ms": s3["message"]["created_at_ms"],
                    "last_author_id": owner_id,
                }}]),
                "{how}"
            );
        }
        for (who, session) in [("revoked", &revoked), ("outsider", &outsider)] {
            let events = replay(&owner, session, start).await?;
            assert_eq!(count_kind(&events, crew, "expired"), 0, "{who} reader misses the chunks");
        }
        // An empty sweep emits nothing.
        let after = cursor(&owner, &idle).await?;
        ok(history(&owner, &os, json!({"op":"sync","channel_id":GENERAL,"after_seq":0})).await?);
        ok(history(&owner, &os, json!({"op":"sync","channel_id":crew,"after_seq":0})).await?);
        let events = replay(&owner, &idle, after).await?;
        assert!(events.iter().all(|e| e["kind"] != "expired"), "{events:?}");
        assert!(pin_rows.iter().all(|&p| row_exists(&host, crew, p).unwrap()), "pin rows stay as history");
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipt_and_read_state_surfaces() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (bob, bob_id) = new_member(&host, &owner, &os, "Bob").await?;
        keep_for(&host, 3600)?;
        let receipt = |cid: &str| json!({"op":"get_receipt","channel_id":GENERAL,"client_message_id":cid});
        let resend = |cid: &str, body: &str, root: Option<i64>| {
            let mut w = json!({"op":"send_message","channel_id":GENERAL,"client_message_id":cid,"body":body});
            if let Some(r) = root {
                w["thread_root_seq"] = json!(r);
            }
            w
        };
        // Delivered, then edited.
        let sent = send(&owner, &bob, GENERAL, "main", "main text").await?;
        let again = ok(history(&owner, &bob, resend("main", "main text", None)).await?);
        assert_eq!(again["deduplicated"], true);
        assert_eq!(again["message"], sent["message"]);
        assert_eq!(again["storage"], sent["storage"], "the same storage summary");
        let r = ok(history(&owner, &bob, receipt("main")).await?);
        assert_eq!((r["status"].as_str(), &r["message"]), (Some("delivered"), &sent["message"]));
        ok(history(&owner, &bob, json!({"op":"edit_message","channel_id":GENERAL,"message_id":id(&sent),"body":"main text, edited"})).await?);
        let again = ok(history(&owner, &bob, resend("main", "main text", None)).await?);
        let r = ok(history(&owner, &bob, receipt("main")).await?);
        assert_eq!(again["message"]["body"], "main text, edited");
        assert_eq!(r["message"], again["message"], "the same current record");
        // Deleted and expired replies: the same removal on both surfaces.
        let root = seq(&send(&owner, &os, GENERAL, "root", "root").await?);
        let gone = reply(&owner, &bob, GENERAL, "gone", "deleted reply", root).await?;
        ok(history(&owner, &bob, json!({"op":"delete_message","channel_id":GENERAL,"message_id":id(&gone)})).await?);
        let expiring = reply(&owner, &bob, GENERAL, "expiring", "expired reply", root).await?;
        make_due(&host, GENERAL, seq(&expiring))?;
        ok(history(&owner, &os, json!({"op":"sync","channel_id":GENERAL,"after_seq":0})).await?);
        for (cid, body, original, reason) in [("gone", "deleted reply", &gone, "deleted"), ("expiring", "expired reply", &expiring, "expired")] {
            let again = ok(history(&owner, &bob, resend(cid, body, Some(root))).await?);
            let r = ok(history(&owner, &bob, receipt(cid)).await?);
            assert_eq!(again["deduplicated"], true);
            assert!(again["message"].is_null());
            assert_eq!(r["status"], "deleted");
            for (field, value) in [("message_id", id(original)), ("seq", seq(original))] {
                assert_eq!(again["deleted"][field], value);
                assert_eq!(r[field], value);
            }
            assert_eq!((again["deleted"]["reason"].as_str(), r["reason"].as_str()), (Some(reason), Some(reason)));
            assert_eq!(again["deleted"]["deleted_at_ms"], r["deleted_at_ms"]);
        }

        // Read state: one shape on every surface, with independent markers.
        let mention = reply(&owner, &os, GENERAL, "mention", "hey @Bob", root).await?;
        let latest_main = seq(&send(&owner, &os, GENERAL, "tail", "main tail").await?);
        // Each read event carries Bob's state as of its delivery (WP4), so
        // each is collected before the next mark is made: the listener's
        // first wait could otherwise land after both marks and see the
        // second state on both.
        let start = cursor(&owner, &bob).await?;
        let listener = listen(&host, &bob, start, Box::new(|seen: &[Value]| count_kind(seen, GENERAL, "read") >= 1));
        let channel_mark = ok(history(&owner, &bob, json!({"op":"mark_read","channel_id":GENERAL,"seq":latest_main})).await?);
        let first_delivered = listener.await??;
        let start = cursor(&owner, &bob).await?;
        let listener = listen(&host, &bob, start, Box::new(|seen: &[Value]| count_kind(seen, GENERAL, "read") >= 1));
        let first = &channel_mark["read"];
        assert_eq!((first["latest_main_seq"].as_i64(), first["last_read_seq"].as_i64()), (Some(latest_main), Some(latest_main)));
        assert_eq!(first["latest_seq"], latest_main, "the newest seq the channel issued");
        assert_eq!(first["thread_mentions_total"], 1, "the channel marker leaves the thread unread");
        assert_eq!(first["last_thread_mention_seq"], seq(&mention));
        let thread_mark = ok(history(&owner, &bob, json!({"op":"mark_thread_read","channel_id":GENERAL,"root_seq":root,"seq":seq(&mention)})).await?);
        let second = &thread_mark["read"];
        assert_eq!(thread_mark["member_id"], bob_id);
        assert_eq!(second["last_read_seq"], latest_main, "the thread marker leaves the channel marker");
        assert_eq!((second["thread_mentions_total"].as_i64(), second["last_thread_mention_seq"].as_i64()), (Some(0), Some(0)));
        assert_eq!(thread_mark["thread"]["last_read_seq"], seq(&mention));
        assert!(second["version"].as_i64() > first["version"].as_i64());
        let asked = ok(history(&owner, &bob, json!({"op":"read_state","channel_ids":[GENERAL]})).await?)["read"][0].clone();
        let listed = acct(&owner, &bob, json!({"op":"list_channels"})).await?["read_state"]
            .as_array()
            .context("read_state")?
            .iter()
            .find(|s| s["channel_id"] == GENERAL)
            .cloned()
            .context("general")?;
        let delivered = [first_delivered, listener.await??].concat();
        let reads: Vec<Value> = channel_events(&delivered, GENERAL).into_iter().filter(|e| e["kind"] == "read").collect();
        assert_eq!(reads.len(), 2);
        // A chat after both marks carries the same state for Bob.
        let chat_start = cursor(&owner, &bob).await?;
        let chat_listener = listen(&host, &bob, chat_start, Box::new(|seen: &[Value]| count_kind(seen, GENERAL, "chat") >= 1));
        ok(history(&owner, &os, json!({"op":"toggle_reaction","channel_id":GENERAL,"message_id":id(&sent),"emoji":"👍"})).await?);
        let chat = channel_events(&chat_listener.await??, GENERAL).into_iter().find(|e| e["kind"] == "chat").context("chat")?;
        let fields = [
            "latest_seq", "latest_main_seq", "last_read_seq", "unread", "mentions", "last_other_seq", "last_mention_seq",
            "threads", "threads_more", "thread_unread_total", "thread_mentions_total", "last_thread_mention_seq", "version",
        ];
        for field in fields {
            assert_eq!(first[field], reads[0]["read"][field], "mark_read reply vs its read event: {field}");
            for (surface, state) in [("read_state", &asked), ("list_channels", &listed), ("read event", &reads[1]["read"]), ("chat", &chat["read"])] {
                assert_eq!(second[field], state[field], "mark_thread_read reply vs {surface}: {field}");
            }
        }
        owner.close();
        host.stop().await
    })
    .await
}

/// The six WP6 commands with arguments that would fail validation.
fn six_commands(channel: i64, malformed: bool) -> Vec<Value> {
    if malformed {
        vec![
            json!({"op":"send_message","channel_id":channel,"client_message_id":5,"body":7,"thread_root_seq":"x","reply_to_seq":"y"}),
            json!({"op":"pin_message","channel_id":channel,"message_id":"x","pinned":"maybe"}),
            json!({"op":"list_pins","channel_id":channel}),
            json!({"op":"mark_thread_read","channel_id":channel,"root_seq":"x","seq":1.5}),
            json!({"op":"thread_state","channel_id":channel,"root_seq":-1}),
            json!({"op":"message_context","channel_id":channel,"seq":"x","before":-1,"after":99}),
        ]
    } else {
        vec![
            json!({"op":"send_message","channel_id":channel,"client_message_id":"six","body":"reply","thread_root_seq":1}),
            json!({"op":"pin_message","channel_id":channel,"message_id":1,"pinned":true}),
            json!({"op":"list_pins","channel_id":channel}),
            json!({"op":"mark_thread_read","channel_id":channel,"root_seq":1,"seq":1}),
            json!({"op":"thread_state","channel_id":channel,"root_seq":1}),
            json!({"op":"message_context","channel_id":channel,"seq":1}),
        ]
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_authentication_and_authorization_precede_validation() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (crew, role) = private_channel(&owner, &os, "crew").await?;
        let (insider, insider_id) = new_member(&host, &owner, &os, "Insider").await?;
        let (outsider, outsider_id) = new_member(&host, &owner, &os, "Outsider").await?;
        let (left, _) = new_member(&host, &owner, &os, "Leaver").await?;
        acct(&owner, &os, json!({"op":"assign_role","role_id":role,"member_id":insider_id})).await?;
        // The outsider once had access and holds a receipt there.
        acct(&owner, &os, json!({"op":"assign_role","role_id":role,"member_id":outsider_id})).await?;
        let collision = send(&owner, &outsider, crew, "collide", "before losing access").await?;
        acct(&owner, &os, json!({"op":"unassign_role","role_id":role,"member_id":outsider_id})).await?;
        // A DM between the owner and the insider: the outsider is no participant.
        let dm = acct(&owner, &os, json!({"op":"open_dm","member_id":insider_id})).await?["channel_id"]
            .as_i64()
            .context("dm")?;
        let root = seq(&send(&owner, &insider, crew, "root", "root").await?);
        keep_for(&host, 3600)?;
        let due = seq(&send(&owner, &insider, crew, "due", "due row").await?);
        make_due(&host, crew, due)?;
        let start = cursor(&owner, &insider).await?;
        ok(owner.call(Some(&left), "account", json!({"op":"sign_out"})).await?);

        // Missing, unknown (the host keeps no session past its life: an
        // expired token is one it no longer holds) and signed-out sessions.
        let unknown = random_secret();
        for malformed in [true, false] {
            for command in six_commands(crew, malformed) {
                for session in [None, Some(unknown.as_str()), Some(left.as_str()), Some("not a token")] {
                    denied(&owner.call(session, "history", command.clone()).await?, "unauthenticated");
                }
            }
        }
        // Denied channel access precedes receipts, targets and arguments.
        let mut collide = json!({"op":"send_message","channel_id":crew,"client_message_id":"collide","body":"changed","thread_root_seq":root});
        for (channel, expect_send) in [(crew, "forbidden"), (dm, "forbidden"), (987_654, "not_found")] {
            for malformed in [true, false] {
                let commands = six_commands(channel, malformed);
                let response = history(&owner, &outsider, commands[0].clone()).await?;
                denied(&response, expect_send);
                for command in &commands[1..] {
                    let response = history(&owner, &outsider, command.clone()).await?;
                    assert_eq!(response["error"], "not_found", "{command}: {response}");
                }
            }
            collide["channel_id"] = json!(channel);
            denied(&history(&owner, &outsider, collide.clone()).await?, expect_send);
        }
        assert_eq!(collision["deduplicated"], false);
        // Pin permission precedes the target: a plain member, a bad target.
        for target in [json!("x"), json!(999_999), json!(id(&collision))] {
            let response = history(&owner, &insider, json!({"op":"pin_message","channel_id":crew,"message_id":target,"pinned":true})).await?;
            assert_eq!(response["error"], "forbidden", "{response}");
        }
        // None of it ran cleanup.
        assert!(row_exists(&host, crew, due)?, "the due row is still there");
        let events = replay(&owner, &insider, start).await?;
        assert_eq!(count_kind(&events, crew, "expired"), 0);
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_preserves_member_removed() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (gone, gone_id) = new_member(&host, &owner, &os, "Gone").await?;
        let root = seq(&send(&owner, &gone, GENERAL, "root", "root").await?);
        acct(&owner, &os, json!({"op":"kick_member","member_id":gone_id})).await?;
        for malformed in [false, true] {
            let mut commands = six_commands(GENERAL, malformed);
            if !malformed {
                commands[0]["thread_root_seq"] = json!(root);
            }
            for command in commands {
                let response = history(&owner, &gone, command.clone()).await?;
                assert_eq!(response["ok"], false);
                assert_eq!(response["error"], "member_removed", "{command}: {response}");
            }
        }
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn search_and_permission_events() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (mia, mia_id) = new_member(&host, &owner, &os, "Mia").await?;
        let (ned, _) = new_member(&host, &owner, &os, "Ned").await?;
        let root = send(&owner, &os, GENERAL, "root", "root").await?;
        let answer = reply(&owner, &mia, GENERAL, "answer", "needle in a reply", seq(&root)).await?;
        let target = send(&owner, &ned, GENERAL, "target", "pin target").await?;
        let pin = |message: i64, pinned: bool| json!({"op":"pin_message","channel_id":GENERAL,"message_id":message,"pinned":pinned});
        ok(history(&owner, &os, pin(id(&target), true)).await?);
        // What a search index reads: the reply is an ordinary record that
        // carries its root; the pin row is a system row (kind "pin") with no
        // text of its own to index.
        let feed = ok(history(&owner, &ned, json!({"op":"sync","channel_id":GENERAL,"after_seq":0})).await?);
        let messages = feed["messages"].as_array().context("messages")?;
        let found: Vec<&Value> = messages.iter().filter(|m| m["body"].as_str().is_some_and(|b| b.contains("needle"))).collect();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0]["seq"].as_i64(), found[0]["thread_root_seq"].as_i64()), (Some(seq(&answer)), Some(seq(&root))));
        assert!(found[0].get("kind").is_none());
        let row = messages.iter().find(|m| m["kind"] == "pin").context("pin row")?;
        assert_eq!(row["event"], json!({"message_id": id(&target), "seq": seq(&target)}));

        // A role change and a new DM ride the existing notifications, and pin
        // permission follows them on the next call.
        let start = cursor(&owner, &mia).await?;
        let listener = listen(&host, &mia, start, Box::new(|seen: &[Value]| {
            seen.iter().filter(|e| e["kind"] == "members").count() >= 2 && seen.iter().any(|e| e["kind"] == "channels")
        }));
        let mod_id = mod_role(&owner, &os).await?;
        denied(&history(&owner, &mia, pin(id(&target), false)).await?, "forbidden");
        acct(&owner, &os, json!({"op":"assign_role","role_id":mod_id,"member_id":mia_id})).await?;
        let unpinned = ok(history(&owner, &mia, pin(id(&target), false)).await?);
        assert_eq!(unpinned["pin_count"], 0);
        acct(&owner, &os, json!({"op":"unassign_role","role_id":mod_id,"member_id":mia_id})).await?;
        denied(&history(&owner, &mia, pin(id(&target), true)).await?, "forbidden");
        let dm = acct(&owner, &ned, json!({"op":"open_dm","member_id":mia_id})).await?["channel_id"]
            .as_i64()
            .context("dm")?;
        let note = send(&owner, &ned, dm, "note", "dm note").await?;
        let pinned = ok(history(&owner, &mia, json!({"op":"pin_message","channel_id":dm,"message_id":id(&note),"pinned":true})).await?);
        assert_eq!((pinned["pinned"]["by"].as_i64(), pinned["pin_count"].as_i64()), (Some(mia_id), Some(1)));
        let either = ok(history(&owner, &ned, json!({"op":"pin_message","channel_id":dm,"message_id":id(&note),"pinned":false})).await?);
        assert_eq!(either["pin_count"], 0, "either participant of a DM");
        let seen = listener.await??;
        assert!(seen.iter().filter(|e| e["kind"] == "members").count() >= 2, "{seen:?}");
        assert!(seen.iter().any(|e| e["kind"] == "channels"), "{seen:?}");
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_replies_pins_and_reads_reach_sessions() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (bob, _) = new_member(&host, &owner, &os, "Bob").await?;
        let (cleo, _) = new_member(&host, &owner, &os, "Cleo").await?;
        let me = acct(&owner, &bob, json!({"op":"whoami"})).await?;
        let features: Vec<&str> = me["features"].as_array().context("features")?.iter().filter_map(Value::as_str).collect();
        assert!(features.contains(&"threads") && features.contains(&"pins"), "{features:?}");

        let root = send(&owner, &os, GENERAL, "root", "root").await?;
        let target = send(&owner, &os, GENERAL, "target", "target").await?;
        let (after_seq, after_change) = {
            let s = ok(history(&owner, &bob, json!({"op":"sync","channel_id":GENERAL,"after_seq":0})).await?);
            (s["latest_seq"].as_i64().unwrap(), s["current_change_seq"].as_i64().unwrap())
        };
        // A reply, a pin and an unpin reach another member's session as chat.
        let start = cursor(&owner, &bob).await?;
        let listener = listen(&host, &bob, start, Box::new(|seen: &[Value]| count_kind(seen, GENERAL, "chat") >= 3));
        let answer = reply(&owner, &os, GENERAL, "answer", "hi @Bob", seq(&root)).await?;
        ok(history(&owner, &os, json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&target),"pinned":true})).await?);
        let s = ok(history(&owner, &bob, json!({"op":"sync","channel_id":GENERAL,"after_seq":after_seq,"after_change_seq":after_change})).await?);
        let new: Vec<i64> = s["messages"].as_array().unwrap().iter().map(|m| m["seq"].as_i64().unwrap()).collect();
        assert_eq!(new.len(), 2, "the reply and the pin row: {s}");
        assert_eq!(new[0], seq(&answer));
        let updates = s["updates"].as_array().unwrap();
        let bumped = updates.iter().find(|m| m["seq"] == seq(&root)).context("root update")?;
        assert_eq!(bumped["thread"]["reply_count"], 1);
        assert!(updates.iter().find(|m| m["seq"] == seq(&target)).context("target update")?["pinned"].is_object());
        let mid_change = s["current_change_seq"].as_i64().unwrap();
        ok(history(&owner, &os, json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&target),"pinned":false})).await?);
        let s = sync_changes(&owner, &bob, GENERAL, mid_change).await?;
        assert!(s["updates"].as_array().unwrap().iter().find(|m| m["seq"] == seq(&target)).context("unpinned")?.get("pinned").is_none());
        let delivered = listener.await??;
        assert_eq!(count_kind(&delivered, GENERAL, "chat"), 3);
        let read = channel_events(&delivered, GENERAL).into_iter().rev().find(|e| e["kind"] == "chat").context("chat")?;
        assert_eq!(read["read"]["thread_mentions_total"], 1, "the attached read carries the thread fields");

        // A thread read reaches the member's other sessions, never others.
        let start = cursor(&owner, &bob).await?;
        let bob_listener = listen(&host, &bob, start, Box::new(|seen: &[Value]| count_kind(seen, GENERAL, "read") >= 1));
        // Cleo listens until a chat sent after the read: the bus delivers in
        // commit order, so a leaked read would have reached her first.
        let cleo_listener = listen(&host, &cleo, start, Box::new(|seen: &[Value]| count_kind(seen, GENERAL, "chat") >= 1));
        ok(history(&owner, &bob, json!({"op":"mark_thread_read","channel_id":GENERAL,"root_seq":seq(&root),"seq":seq(&answer)})).await?);
        let bob_seen = bob_listener.await??;
        send(&owner, &os, GENERAL, "after-read", "after the read").await?;
        let reads: Vec<Value> = channel_events(&bob_seen, GENERAL).into_iter().filter(|e| e["kind"] == "read").collect();
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0]["read"]["thread_mentions_total"], 0);
        assert_eq!(reads[0]["read"]["threads"], json!([]));
        let cleo_seen = cleo_listener.await??;
        assert_eq!(count_kind(&cleo_seen, GENERAL, "chat"), 1, "the marker arrived: {cleo_seen:?}");
        assert!(cleo_seen.iter().all(|e| e["kind"] != "read"), "{cleo_seen:?}");

        // Deduplicated sends (omitted, null and explicit roots, and a legacy
        // main-feed receipt) emit nothing.
        {
            let db = store(&host)?;
            let legacy: String = db.query_row(
                "SELECT payload_hash FROM history_receipts WHERE client_message_id = 'target'",
                [],
                |r| r.get(0),
            )?;
            db.execute("UPDATE history_receipts SET payload_hash = ?1, thread_root_seq = NULL WHERE client_message_id = 'target'", [legacy])?;
        }
        let start = cursor(&owner, &bob).await?;
        for command in [
            json!({"op":"send_message","channel_id":GENERAL,"client_message_id":"root","body":"root"}),
            json!({"op":"send_message","channel_id":GENERAL,"client_message_id":"root","body":"root","thread_root_seq":null}),
            json!({"op":"send_message","channel_id":GENERAL,"client_message_id":"target","body":"target"}),
            json!({"op":"send_message","channel_id":GENERAL,"client_message_id":"answer","body":"hi @Bob","thread_root_seq":seq(&root)}),
        ] {
            assert_eq!(ok(history(&owner, &os, command.clone()).await?)["deduplicated"], true, "{command}");
        }
        sleep(Duration::from_millis(200)).await;
        let events = replay(&owner, &bob, start).await?;
        assert!(channel_events(&events, GENERAL).is_empty(), "replays publish nothing: {events:?}");
        owner.close();
        host.stop().await
    })
    .await
}

/// A replay longer than one response is cut to fit the wire and resumes from
/// the returned cursor with nothing lost or repeated; a client without a
/// cursor (`since` 0) replays the ring the same way, one page at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_pages_fit_the_wire_and_resume_in_order() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let start = cursor(&owner, &os).await?;
        const SENDS: usize = 600;
        for i in 0..SENDS {
            send(&owner, &os, GENERAL, &format!("bulk-{i}"), "bulk").await?;
        }
        let head = cursor(&owner, &os).await?;
        assert!(head >= start + SENDS as u64);
        let fresh = ok(owner.call(Some(&os), "events", json!({"op":"wait","since":0,"timeout_ms":100})).await?);
        let first = fresh["seq"].as_u64().context("seq")?;
        assert!(!fresh["events"].as_array().context("events")?.is_empty(), "since 0 replays the ring");
        assert!(first > 0 && first < head, "the ring's replay is cut to fit the wire");
        let (mut at, mut chats, mut pages) = (start, 0, 0);
        while at < head {
            let page = ok(owner.call(Some(&os), "events", json!({"op":"wait","since":at,"timeout_ms":100})).await?);
            let next = page["seq"].as_u64().context("seq")?;
            assert!(next > at && next <= head, "each page moves the cursor forward");
            at = next;
            pages += 1;
            chats += page["events"].as_array().context("events")?.iter().filter(|e| e["kind"] == "chat").count();
        }
        assert!(pages > 1, "the replay did not fit one response");
        assert_eq!(chats, SENDS, "every event once, none lost or repeated");
        owner.close();
        host.stop().await
    })
    .await
}

/// More due rows, in more channels, than the host's event ring holds
/// (1,024): one retention commit then publishes more chunks than the ring
/// keeps. The rows are written straight to the store (sends through the
/// history API, without events), as a long-lived host would hold them.
fn seed_overrun(host: &Host, session: &str, channels: i64) -> Result<()> {
    let mut db = store(host)?;
    let tx = db.transaction()?;
    for c in 0..channels {
        tx.execute(
            "INSERT INTO channels (id, name, kind, private) VALUES (?1, ?2, 'text', 0)",
            rusqlite::params![10_000 + c, format!("bulk-{c}")],
        )?;
    }
    tx.commit()?;
    for c in 0..channels {
        let command: noise_relay::history::Command = serde_json::from_value(json!({
            "op": "send_message", "channel_id": 10_000 + c, "client_message_id": format!("due-{c}"), "body": "due"
        }))?;
        noise_relay::history::execute(&mut db, Some(session), command)?;
    }
    db.execute("UPDATE history_messages SET created_at_ms = 1 WHERE channel_id >= 10000", [])?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_large_sweep_does_not_skip_an_idle_waiter_to_head() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        keep_for(&host, 3600)?;
        const CHANNELS: i64 = 1_100;
        seed_overrun(&host, &os, CHANNELS)?;
        let saved = cursor(&owner, &os).await?;

        // An idle reader parked on the live wait from its saved cursor.
        let (addr, pin, session) = (host.addr, host.fingerprint(), os.clone());
        let parked = tokio::spawn(async move {
            let client = Client::connect_pinned(addr, pin).await?;
            // Warm the connection so the wait below is parked promptly.
            ok(client.call(Some(&session), "events", json!({"op":"wait","since":u64::MAX,"timeout_ms":100})).await?);
            let page = ok(client
                .call(Some(&session), "events", json!({"op":"wait","since":saved,"timeout_ms":10_000}))
                .await?);
            client.close();
            anyhow::Ok(page)
        });
        sleep(Duration::from_millis(400)).await;

        // One request-triggered sweep: every due row in one commit.
        send(&owner, &os, GENERAL, "trigger", "trigger").await?;
        let head = cursor(&owner, &os).await?;
        assert!(head >= saved + CHANNELS as u64, "one expiry chunk per channel was published");

        // The parked reader is never moved past the lost events silently:
        // it either receives the expiry from its cursor on, or an explicit
        // `resync` (the ring no longer holds what it missed).
        let page = parked.await??;
        let events = page["events"].as_array().context("events")?;
        let next = page["seq"].as_u64().context("seq")?;
        let resynced = events.iter().any(|e| e["kind"] == "resync");
        assert!(
            resynced || (!events.is_empty() && next < head),
            "the parked wait jumped from {saved} to {next} (head {head}) with {} events and no resync",
            events.len()
        );
        assert!(resynced, "the ring overran this reader: it must be told to resync");
        assert_eq!(events.len(), 1, "resync stands alone: {events:?}");
        assert_eq!(next, head, "after a resync the reader continues from the head");

        // A reader resuming later from the same saved cursor is told too,
        // never handed the ring's tail as if nothing were missing.
        let replayed = replay(&owner, &os, saved).await?;
        assert_eq!(kinds(&replayed), vec!["resync"], "replay from an evicted cursor");

        // From the head it goes on as usual.
        let after = cursor(&owner, &os).await?;
        send(&owner, &os, GENERAL, "after", "after").await?;
        let more = replay(&owner, &os, after).await?;
        assert_eq!(count_kind(&more, GENERAL, "chat"), 1);
        owner.close();
        host.stop().await
    })
    .await
}

/// (thread marker rows, scan floors) `member` holds in `channel`.
fn thread_rows(host: &Host, member: i64, channel: i64) -> Result<(i64, i64)> {
    let db = store(host)?;
    let count = |table: &str| -> Result<i64> {
        Ok(db.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE member_id = ?1 AND channel_id = ?2"),
            [member, channel],
            |r| r.get(0),
        )?)
    };
    Ok((count("history_thread_read")?, count("history_thread_scan")?))
}

/// One thread in `channel`: a root by `author`, a reply by `replier`, read
/// by `reader`. Returns (root message, reply seq).
async fn read_thread(owner: &Client, channel: i64, author: &str, replier: &str, reader: &str, tag: &str) -> Result<(Value, i64)> {
    let root = send(owner, author, channel, &format!("{tag}-root"), "root").await?;
    let reply = seq(&reply(owner, replier, channel, &format!("{tag}-reply"), "reply", seq(&root)).await?);
    let read = history(owner, reader, json!({"op":"mark_thread_read","channel_id":channel,"root_seq":seq(&root),"seq":reply})).await?;
    assert_eq!(ok(read)["thread"]["last_read_seq"], reply);
    Ok((root, reply))
}

/// The six WP6 commands with valid targets, by members who may run them.
async fn six_valid(owner: &Client, channel: i64, writer: &str, pinner: &str, reader: &str, tag: &str) -> Result<()> {
    let root = send(owner, writer, channel, &format!("{tag}-six-root"), "six root").await?;
    let answer = reply(owner, reader, channel, &format!("{tag}-six-reply"), "six reply", seq(&root)).await?;
    assert_eq!(answer["message"]["thread_root_seq"], seq(&root));
    let pinned = ok(history(owner, pinner, json!({"op":"pin_message","channel_id":channel,"message_id":id(&root),"pinned":true})).await?);
    assert!(pinned["pinned"].is_object(), "{pinned}");
    let pins = ok(history(owner, reader, json!({"op":"list_pins","channel_id":channel})).await?);
    assert!(pins["pins"].as_array().context("pins")?.iter().any(|m| m["seq"] == seq(&root)));
    let marked = ok(history(owner, writer, json!({"op":"mark_thread_read","channel_id":channel,"root_seq":seq(&root),"seq":seq(&answer)})).await?);
    assert_eq!(marked["thread"]["unread"], 0);
    let state = ok(history(owner, writer, json!({"op":"thread_state","channel_id":channel,"root_seq":seq(&root)})).await?);
    assert_eq!(state["last_read_seq"], seq(&answer));
    let context = ok(history(owner, reader, json!({"op":"message_context","channel_id":channel,"seq":seq(&root)})).await?);
    assert!(context["messages"].as_array().context("messages")?.iter().any(|m| m["seq"] == seq(&root)));
    // Unpin again: the pin limit is not what this checks.
    ok(history(owner, pinner, json!({"op":"pin_message","channel_id":channel,"message_id":id(&root),"pinned":false})).await?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_real_private_and_dm_access_lifecycle() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (crew, role) = private_channel(&owner, &os, "crew").await?;
        let (ana, ana_id) = new_member(&host, &owner, &os, "Ana").await?;
        let (ben, ben_id) = new_member(&host, &owner, &os, "Ben").await?;
        for member in [ana_id, ben_id] {
            acct(&owner, &os, json!({"op":"assign_role","role_id":role,"member_id":member})).await?;
        }
        // Ana pins in the private channel as a moderator; the owner always has
        // server channel access, while an ungranted member is outside and the
        // owner is still outside Ana & Ben's DM.
        let (outsider, _) = new_member(&host, &owner, &os, "Outsider").await?;
        let mod_id = mod_role(&owner, &os).await?;
        acct(&owner, &os, json!({"op":"assign_role","role_id":mod_id,"member_id":ana_id})).await?;
        ok(history(&owner, &os, json!({"op":"list_pins","channel_id":crew})).await?);
        assert_eq!(history(&owner, &outsider, json!({"op":"list_pins","channel_id":crew})).await?["error"], "not_found", "outsider is outside");
        let dm = acct(&owner, &ana, json!({"op":"open_dm","member_id":ben_id})).await?["channel_id"]
            .as_i64()
            .context("dm")?;
        assert_eq!(history(&owner, &os, json!({"op":"list_pins","channel_id":dm})).await?["error"], "not_found", "owner cannot read others' DM");

        // The six commands for granted private members and both DM members.
        six_valid(&owner, crew, &ben, &ana, &ben, "crew").await?;
        six_valid(&owner, dm, &ana, &ben, &ben, "dm-ben-pins").await?;
        six_valid(&owner, dm, &ben, &ana, &ana, "dm-ana-pins").await?;

        // Losing the last grant drops the thread markers and scan floors,
        // and regaining access does not bring them back.
        read_thread(&owner, crew, &ana, &ana, &ben, "unassign").await?;
        assert!(thread_rows(&host, ben_id, crew)?.0 > 0 && thread_rows(&host, ben_id, crew)?.1 == 1);
        acct(&owner, &os, json!({"op":"unassign_role","role_id":role,"member_id":ben_id})).await?;
        assert_eq!(thread_rows(&host, ben_id, crew)?, (0, 0), "unassign_role");
        assert!(thread_rows(&host, ana_id, crew)?.0 > 0, "Ana keeps hers");
        acct(&owner, &os, json!({"op":"assign_role","role_id":role,"member_id":ben_id})).await?;
        assert_eq!(thread_rows(&host, ben_id, crew)?, (0, 0), "still gone after regrant");

        let (root, reply_seq) = read_thread(&owner, crew, &ana, &ana, &ben, "revoke").await?;
        acct(&owner, &os, json!({"op":"set_channel_overrides","channel_id":crew,"target_type":"role","target_id":role,"allow":[],"deny":[]})).await?;
        assert_eq!(thread_rows(&host, ben_id, crew)?, (0, 0), "set_channel_overrides revoke: Ben");
        assert_eq!(thread_rows(&host, ana_id, crew)?, (0, 0), "set_channel_overrides revoke: Ana");
        acct(&owner, &os, json!({"op":"set_channel_overrides","channel_id":crew,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]})).await?;
        assert_eq!(thread_rows(&host, ben_id, crew)?, (0, 0), "still gone after the grant returns");
        let state = ok(history(&owner, &ben, json!({"op":"thread_state","channel_id":crew,"root_seq":seq(&root)})).await?);
        assert!(state["last_read_seq"].as_i64().context("marker")? < reply_seq, "the old marker is not back: {state}");

        // The cascade in the private channel, with the owner outside it:
        // only the requester's session is involved.
        let (doomed, doomed_reply) = read_thread(&owner, crew, &ana, &ben, &ben, "cascade").await?;
        ok(history(&owner, &ana, json!({"op":"pin_message","channel_id":crew,"message_id":id(&doomed),"pinned":true})).await?);
        let deleted = history(&owner, &ana, json!({"op":"delete_message","channel_id":crew,"message_id":id(&doomed)})).await?;
        ok(deleted);
        let receipt = ok(history(&owner, &ben, json!({"op":"get_receipt","channel_id":crew,"client_message_id":"cascade-reply"})).await?);
        assert_eq!(receipt["status"], "deleted", "{receipt}");
        let pins = ok(history(&owner, &ana, json!({"op":"list_pins","channel_id":crew})).await?);
        assert!(pins["pins"].as_array().context("pins")?.iter().all(|m| m["seq"] != seq(&doomed)));
        assert_eq!(
            store(&host)?.query_row(
                "SELECT COUNT(*) FROM history_thread_read WHERE channel_id = ?1 AND root_seq = ?2",
                [crew, seq(&doomed)],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        assert!(!row_exists(&host, crew, doomed_reply)?);

        // Removal from the server drops the member's markers everywhere:
        // the private channel, a DM and a public channel.
        let (cy, cy_id) = new_member(&host, &owner, &os, "Cy").await?;
        acct(&owner, &os, json!({"op":"assign_role","role_id":role,"member_id":cy_id})).await?;
        let cy_dm = acct(&owner, &cy, json!({"op":"open_dm","member_id":ana_id})).await?["channel_id"]
            .as_i64()
            .context("dm")?;
        for (channel, tag) in [(crew, "cy-crew"), (cy_dm, "cy-dm"), (GENERAL, "cy-general")] {
            read_thread(&owner, channel, &ana, &ana, &cy, tag).await?;
            assert!(thread_rows(&host, cy_id, channel)?.0 > 0, "{tag}");
        }
        acct(&owner, &os, json!({"op":"kick_member","member_id":cy_id})).await?;
        for channel in [crew, cy_dm, GENERAL] {
            assert_eq!(thread_rows(&host, cy_id, channel)?, (0, 0), "kick_member: {channel}");
        }

        // The public cascade after the owner has signed out: delete, then
        // expiry of a root whose younger reply's author signed out too.
        let (public_root, _) = read_thread(&owner, GENERAL, &ana, &ben, &ben, "public").await?;
        let (expiring, expiring_reply) = read_thread(&owner, GENERAL, &ana, &ben, &ana, "expiring").await?;
        keep_for(&host, 3600)?;
        ok(owner.call(Some(&os), "account", json!({"op":"sign_out"})).await?);
        ok(history(&owner, &ana, json!({"op":"delete_message","channel_id":GENERAL,"message_id":id(&public_root)})).await?);
        let receipt = ok(history(&owner, &ben, json!({"op":"get_receipt","channel_id":GENERAL,"client_message_id":"public-reply"})).await?);
        assert_eq!(receipt["status"], "deleted");
        ok(owner.call(Some(&ben), "account", json!({"op":"sign_out"})).await?);
        make_due(&host, GENERAL, seq(&expiring))?;
        send(&owner, &ana, GENERAL, "sweeper", "sweeps").await?;
        assert!(!row_exists(&host, GENERAL, seq(&expiring))? && !row_exists(&host, GENERAL, expiring_reply)?);
        assert_eq!(
            store(&host)?.query_row(
                "SELECT COUNT(*) FROM history_thread_read WHERE channel_id = ?1 AND root_seq = ?2",
                [GENERAL, seq(&expiring)],
                |r| r.get::<_, i64>(0)
            )?,
            0,
            "the expired thread's markers went too"
        );

        owner.close();
        host.stop().await
    })
    .await
}

/// Named points in the host (history hooks, the live wait's subscription)
/// a test can hold (`arm`, then `release`) and watch (`reached`).
#[derive(Default)]
struct Gates {
    state: std::sync::Mutex<GateState>,
    changed: std::sync::Condvar,
}

#[derive(Default)]
struct GateState {
    armed: BTreeSet<String>,
    released: BTreeSet<String>,
    hits: Vec<String>,
}

impl Gates {
    /// Called by the host at `point`; blocks while that point is armed.
    fn hit(&self, point: &str) {
        let mut state = self.state.lock().unwrap();
        state.hits.push(point.to_owned());
        self.changed.notify_all();
        if state.armed.remove(point) {
            while !state.released.remove(point) {
                state = self.changed.wait(state).unwrap();
            }
        }
    }

    fn arm(&self, point: &str) {
        self.state.lock().unwrap().armed.insert(point.to_owned());
    }

    fn release(&self, point: &str) {
        self.state.lock().unwrap().released.insert(point.to_owned());
        self.changed.notify_all();
    }

    fn count(&self, point: &str) -> usize {
        self.state.lock().unwrap().hits.iter().filter(|p| *p == point).count()
    }

    /// Waits until `point` was hit more than `seen` times.
    async fn reached(&self, point: &str, seen: usize) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.count(point) <= seen {
            ensure!(Instant::now() < deadline, "{point} was never reached");
            sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }
}

/// A host whose maintenance runs only when the test ticks it, with every
/// history hook point and live-wait subscription passing through `gates`.
async fn gated_host() -> Result<(TempDir, Host, Client, String, Arc<Gates>, product::PresenceHooks)> {
    let (temp, dir, invite) = bootstrap()?;
    let gates = Arc::new(Gates::default());
    let (g1, g2) = (gates.clone(), gates.clone());
    let hooks = product::PresenceHooks::default()
        .with_history_hook(Arc::new(move |at: &str| g1.hit(at)))
        .with_wait_subscribed(Arc::new(move || g2.hit("wait_subscribed")));
    hooks.set_pause_maintenance(true);
    let host = Host::start_with_hooks(&dir, None, hooks.clone()).await?;
    let owner = Client::connect(&host).await?;
    let session = random_secret();
    ok(owner.call(None, "account", join_command(&invite, &session, "Host")).await?);
    Ok((temp, host, owner, session, gates, hooks))
}

/// One live wait from `since`, parked until the host has subscribed it.
async fn park(host: &Host, gates: &Gates, session: &str, since: u64) -> Result<JoinHandle<Result<Value>>> {
    let (addr, pin, session) = (host.addr, host.fingerprint(), session.to_owned());
    let client = Client::connect_pinned(addr, pin).await?;
    // A first request opens the connection's stream machinery.
    ok(client.call(Some(&session), "events", json!({"op":"wait","since":u64::MAX,"timeout_ms":100})).await?);
    let seen = gates.count("wait_subscribed");
    let parked = tokio::spawn(async move {
        let page = ok(client.call(Some(&session), "events", json!({"op":"wait","since":since,"timeout_ms":10_000})).await?);
        client.close();
        Ok(page)
    });
    gates.reached("wait_subscribed", seen).await?;
    Ok(parked)
}

/// Runs one maintenance pass and waits for it to finish.
async fn tick(hooks: &product::PresenceHooks) -> Result<()> {
    let runs = hooks.maintenance_runs();
    hooks.tick_maintenance();
    let deadline = Instant::now() + Duration::from_secs(10);
    while hooks.maintenance_runs() == runs {
        ensure!(Instant::now() < deadline, "maintenance never ran");
        sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

/// A history request on its own connection, to hold at a gate.
fn spawn_history(host: &Host, session: &str, command: Value) -> JoinHandle<Result<Value>> {
    let (addr, pin, session) = (host.addr, host.fingerprint(), session.to_owned());
    tokio::spawn(async move {
        let client = Client::connect_pinned(addr, pin).await?;
        let response = client.call(Some(&session), "history", command).await;
        client.close();
        response
    })
}

/// (kind, change_seq) of a channel's chat, expiry and read events.
fn revisions(events: &[Value], channel: i64) -> Vec<(String, i64)> {
    channel_events(events, channel)
        .iter()
        .map(|e| (e["kind"].as_str().unwrap_or("?").to_owned(), e["change_seq"].as_i64().unwrap_or(-1)))
        .collect()
}

fn expired_seqs(events: &[Value], channel: i64) -> Vec<i64> {
    channel_events(events, channel)
        .iter()
        .filter(|e| e["kind"] == "expired")
        .flat_map(|e| e["seqs"].as_array().cloned().unwrap_or_default())
        .filter_map(|s| s.as_i64())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_gated_maintenance_and_event_replay() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os, gates, hooks) = gated_host().await?;
        let (mia, mia_id) = new_member(&host, &owner, &os, "Mia").await?;
        let mod_id = mod_role(&owner, &os).await?;
        acct(&owner, &os, json!({"op":"assign_role","role_id":mod_id,"member_id":mia_id})).await?;
        keep_for(&host, 3600)?;

        // 1. An idle maintenance pass reaches both authorized readers live,
        // and their replay and sync agree on its revision.
        let idle = seq(&send(&owner, &mia, GENERAL, "idle", "idle row").await?);
        make_due(&host, GENERAL, idle)?;
        let saved = cursor(&owner, &os).await?;
        let owner_wait = park(&host, &gates, &os, saved).await?;
        let mia_wait = park(&host, &gates, &mia, saved).await?;
        tick(&hooks).await?;
        let (live_owner, live_mia) = (owner_wait.await??, mia_wait.await??);
        let delivered = |page: &Value| page["events"].as_array().cloned().unwrap_or_default();
        for page in [&live_owner, &live_mia] {
            assert_eq!(expired_seqs(&delivered(page), GENERAL), vec![idle], "live: {page}");
        }
        let replayed = replay(&owner, &mia, saved).await?;
        assert_eq!(revisions(&replayed, GENERAL), revisions(&delivered(&live_mia), GENERAL), "replay matches live");
        let revision = revisions(&replayed, GENERAL)[0].1;
        let synced = ok(history(&owner, &mia, json!({"op":"sync","channel_id":GENERAL,"after_seq":0,"after_change_seq":revision - 1})).await?);
        assert_eq!(tombstone_revision(&synced, idle), Some(revision), "sync tombstone revision");

        // 2. A grant revoked after publication and before replay: the
        // replay leaves the private expiry out, the cursor still moves.
        let (crew, role) = private_channel(&owner, &os, "crew").await?;
        acct(&owner, &os, json!({"op":"assign_role","role_id":role,"member_id":mia_id})).await?;
        let secret = seq(&send(&owner, &mia, crew, "secret", "private row").await?);
        make_due(&host, crew, secret)?;
        let saved = cursor(&owner, &mia).await?;
        tick(&hooks).await?;
        let head = cursor(&owner, &os).await?;
        acct(&owner, &os, json!({"op":"unassign_role","role_id":role,"member_id":mia_id})).await?;
        let page = ok(owner.call(Some(&mia), "events", json!({"op":"wait","since":saved,"timeout_ms":100})).await?);
        let events = page["events"].as_array().context("events")?;
        assert!(channel_events(events, crew).is_empty(), "revoked before replay: {events:?}");
        assert!(page["seq"].as_u64().context("seq")? >= head, "the cursor moves past what was filtered");

        // 3. Cleanup plus a write in one commit, its expiry in more than
        // one chunk: live and replay give every chunk, then the chat, all
        // at the commit's revision, which the sync tombstones carry too.
        let mut due = Vec::new();
        {
            let mut db = store(&host)?;
            for i in 0..520 {
                let command: noise_relay::history::Command = serde_json::from_value(json!({
                    "op":"send_message","channel_id":GENERAL,"client_message_id":format!("bulk-{i}"),"body":"bulk"
                }))?;
                due.push(noise_relay::history::execute(&mut db, Some(&mia), command)?["message"]["seq"].as_i64().context("seq")?);
            }
            db.execute("UPDATE history_messages SET created_at_ms = 1 WHERE channel_id = ?1 AND client_message_id LIKE 'bulk-%'", [GENERAL])?;
        }
        let saved = cursor(&owner, &mia).await?;
        let mia_wait = park(&host, &gates, &mia, saved).await?;
        let write = send(&owner, &os, GENERAL, "write", "the write").await?;
        let live = delivered(&mia_wait.await??);
        let replayed = replay(&owner, &mia, saved).await?;
        for events in [&live, &replayed] {
            let revs = revisions(events, GENERAL);
            assert_eq!(revs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec!["expired", "expired", "chat"], "{revs:?}");
            assert!(revs.iter().all(|(_, r)| *r == revs[2].1), "one commit revision: {revs:?}");
            assert_eq!(expired_seqs(events, GENERAL), due);
        }
        let chat = revisions(&replayed, GENERAL)[2].1;
        let synced = ok(history(&owner, &mia, json!({"op":"sync","channel_id":GENERAL,"after_seq":0,"after_change_seq":chat - 1})).await?);
        // (One sync page holds part of the 520 tombstones; each it holds
        // carries the commit's revision.)
        let found: Vec<i64> = due.iter().filter_map(|&s| tombstone_revision(&synced, s)).collect();
        assert!(!found.is_empty() && found.iter().all(|&r| r == chat), "{found:?} vs {chat}");
        assert!(seq(&write) > 0);

        // 4. One wait spanning four ordered commits: root, reply, pin, read.
        let saved = cursor(&owner, &mia).await?;
        let root = send(&owner, &os, GENERAL, "four-root", "four").await?;
        let answer = seq(&reply(&owner, &os, GENERAL, "four-reply", "answer", seq(&root)).await?);
        ok(history(&owner, &mia, json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&root),"pinned":true})).await?);
        ok(history(&owner, &mia, json!({"op":"mark_thread_read","channel_id":GENERAL,"root_seq":seq(&root),"seq":answer})).await?);
        let page = ok(owner.call(Some(&mia), "events", json!({"op":"wait","since":saved,"timeout_ms":100})).await?);
        let revs = revisions(page["events"].as_array().context("events")?, GENERAL);
        assert_eq!(revs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec!["chat", "chat", "chat", "read"], "{revs:?}");
        assert!(revs.windows(2).take(2).all(|w| w[0].1 < w[1].1), "commit order: {revs:?}");

        // 5. Races, each against a saved cursor.
        // 5a. A reply held before its transaction; a sweep expires its
        // root meanwhile: not_found-class conflict, only the sweep publishes.
        let doomed = seq(&send(&owner, &os, GENERAL, "doomed", "doomed root").await?);
        let saved = cursor(&owner, &mia).await?;
        gates.arm("before_send_tx");
        let held = spawn_history(&host, &mia, json!({"op":"send_message","channel_id":GENERAL,"client_message_id":"late","body":"late","thread_root_seq":doomed}));
        gates.reached("before_send_tx", gates.count("before_send_tx").saturating_sub(1)).await?;
        make_due(&host, GENERAL, doomed)?;
        tick(&hooks).await?;
        gates.release("before_send_tx");
        let response = held.await??;
        assert_eq!((response["error"].as_str(), response["detail"].as_str()), (Some("conflict:thread_root_gone"), Some("expired")), "{response}");
        let events = replay(&owner, &mia, saved).await?;
        assert_eq!(kinds(&channel_events(&events, GENERAL)), vec!["expired"]);
        assert_eq!(expired_seqs(&events, GENERAL), vec![doomed]);

        // 5b. A pin held after its target lookup (it holds the writer). Under
        // WP4's single writer, background maintenance never queues behind an
        // interactive write: a pass started then is deferred without reaching
        // the write lock. The next pass, after the pin commits, expires the
        // pinned target and reports it after the pin's chat.
        // Live (just sent, retention is an hour) at the pin's own cleanup and
        // lookup, which it reaches however slowly; made due once the pin has
        // committed (the writer is the pin's until then), so the next pass
        // finds it due. The deferral is the writer slot's, not the work's.
        let target = send(&owner, &os, GENERAL, "target", "pinned then due").await?;
        let saved = cursor(&owner, &mia).await?;
        let lookups = gates.count("after_pin_target_lookup");
        gates.arm("after_pin_target_lookup");
        let held = spawn_history(&host, &mia, json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&target),"pinned":true}));
        gates.reached("after_pin_target_lookup", lookups).await?;
        let (attempts, locked) = (gates.count("sweep_lock_attempt"), gates.count("sweep_locked"));
        tick(&hooks).await?;
        assert_eq!(
            (gates.count("sweep_lock_attempt"), gates.count("sweep_locked")),
            (attempts, locked),
            "the sweep is deferred while the pin holds the writer (WP4)"
        );
        gates.release("after_pin_target_lookup");
        let pinned = ok(held.await??);
        assert!(pinned["pinned"].is_object());
        make_due(&host, GENERAL, seq(&target))?; // the target is now due
        tick(&hooks).await?;
        assert_eq!(gates.count("sweep_locked"), locked + 1, "the next pass runs");
        let events = replay(&owner, &mia, saved).await?;
        let ordered = channel_events(&events, GENERAL);
        assert_eq!(kinds(&ordered), vec!["chat", "expired"], "{ordered:?}");
        assert_eq!(ordered[1]["seqs"], json!([seq(&target)]));
        assert_eq!(ordered[1]["pins_removed"], json!([seq(&target)]));
        assert!(ordered[1]["change_seq"].as_i64() > ordered[0]["change_seq"].as_i64());

        // 5c. Cleanup-only outcomes: a repeat unpin and a read that does
        // not advance commit their cleanup and publish only its expiry.
        for (tag, command) in [
            ("unpin", json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&root),"pinned":false})),
            ("unpin-again", json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&root),"pinned":false})),
            ("read-again", json!({"op":"mark_thread_read","channel_id":GENERAL,"root_seq":seq(&root),"seq":answer})),
        ] {
            let filler = seq(&send(&owner, &os, GENERAL, &format!("filler-{tag}"), "filler").await?);
            make_due(&host, GENERAL, filler)?;
            let saved = cursor(&owner, &mia).await?;
            ok(history(&owner, &mia, command).await?);
            let events = replay(&owner, &mia, saved).await?;
            let expected: Vec<&str> = if tag == "unpin" { vec!["expired", "chat"] } else { vec!["expired"] };
            assert_eq!(kinds(&channel_events(&events, GENERAL)), expected, "{tag}");
            assert_eq!(expired_seqs(&events, GENERAL), vec![filler], "{tag}");
        }
        owner.close();
        host.stop().await
    })
    .await
}

/// Search over WP6 rows through the real `search` op (WP5): replies are
/// indexed on send and edit and name their root; pin rows are not indexed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_search_indexes_replies_and_excludes_pin_rows() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (mia, mia_id) = new_member(&host, &owner, &os, "Mia").await?;
        let mod_id = mod_role(&owner, &os).await?;
        acct(&owner, &os, json!({"op":"assign_role","role_id":mod_id,"member_id":mia_id})).await?;
        let root = send(&owner, &os, GENERAL, "root", "an ordinary root").await?;
        let answer = reply(&owner, &mia, GENERAL, "answer", "zebracorn sighting in the thread", seq(&root)).await?;
        ok(history(&owner, &mia, json!({"op":"pin_message","channel_id":GENERAL,"message_id":id(&root),"pinned":true})).await?);
        let search = |text: &'static str| {
            let (owner, os) = (&owner, os.clone());
            async move {
                let page = ok(history(owner, &os, json!({"op":"search","text":text})).await?);
                anyhow::Ok(page["results"].as_array().context("results")?.clone())
            }
        };
        // The reply is found and points at its root.
        let hits = search("zebracorn").await?;
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0]["seq"], seq(&answer));
        assert_eq!(hits[0]["thread_root_seq"], seq(&root), "a reply hit opens its thread");
        // The pin row ("pinned a message") is not indexed.
        assert!(search("pinned").await?.is_empty(), "pin rows are not searchable");
        // An edit re-indexes the reply.
        ok(history(&owner, &mia, json!({"op":"edit_message","channel_id":GENERAL,"message_id":id(&answer),"body":"quokkafest instead"})).await?);
        assert!(search("zebracorn").await?.is_empty(), "the old text is gone");
        let hits = search("quokkafest").await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["thread_root_seq"], seq(&root));
        // A root's removal takes its replies out of search with it.
        ok(history(&owner, &os, json!({"op":"delete_message","channel_id":GENERAL,"message_id":id(&root)})).await?);
        assert!(search("quokkafest").await?.is_empty(), "a removed thread is not found");
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wp6_many_channels_keep_sidebar_and_read_state_available() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        let (reader, _) = new_member(&host, &owner, &os, "Reader").await?;
        // 45 channels, each with 50 threads the reader has not read: the
        // WP4 envelope for these channels fits a reply, 50 thread entries
        // each do not.
        const CHANNELS: i64 = 45;
        const THREADS: i64 = 50;
        {
            let mut db = store(&host)?;
            let tx = db.transaction()?;
            for c in 0..CHANNELS {
                tx.execute(
                    "INSERT INTO channels (id, name, kind, private) VALUES (?1, ?2, 'text', 0)",
                    rusqlite::params![20_000 + c, format!("busy-{c}")],
                )?;
            }
            tx.commit()?;
            let mut run = |command: Value| -> Result<Value> {
                let command: noise_relay::history::Command = serde_json::from_value(command)?;
                noise_relay::history::execute(&mut db, Some(&os), command)
            };
            for c in 0..CHANNELS {
                let channel = 20_000 + c;
                for t in 0..THREADS {
                    let root = run(json!({"op":"send_message","channel_id":channel,"client_message_id":format!("r{t}"),"body":"root"}))?;
                    let root_seq = root["message"]["seq"].as_i64().context("seq")?;
                    run(json!({"op":"send_message","channel_id":channel,"client_message_id":format!("a{t}"),"body":"answer","thread_root_seq":root_seq}))?;
                }
            }
        }

        // The whole-workspace read state and the channel list both load.
        let bulk = history(&owner, &reader, json!({"op":"read_state"})).await?;
        assert_eq!(bulk["ok"], true, "read_state: {}", bulk["error"]);
        let busy = |states: &Value| -> Result<Vec<Value>> {
            Ok(states.as_array().context("states")?.iter().filter(|s| s["channel_id"].as_i64() >= Some(20_000)).cloned().collect())
        };
        let states = busy(&bulk["result"]["read"])?;
        assert_eq!(states.len(), CHANNELS as usize, "every channel's state");
        let listed = owner.call(Some(&reader), "account", json!({"op":"list_channels"})).await?;
        assert_eq!(listed["ok"], true, "list_channels: {}", listed["error"]);
        let sidebar = busy(&listed["result"]["read_state"])?;
        assert_eq!(sidebar.len(), CHANNELS as usize);
        for states in [&states, &sidebar] {
            // Counts and totals stay exact; entries that did not fit are
            // marked, never silently missing.
            for s in states.iter() {
                assert_eq!(s["thread_unread_total"], THREADS, "{s}");
                assert_eq!(s["unread"], THREADS, "{s}");
                let entries = s["threads"].as_array().context("threads")?.len();
                if s["threads_trimmed"] == true {
                    assert_eq!((entries, s["threads_more"].as_bool()), (0, Some(true)), "{s}");
                } else {
                    assert_eq!(entries, THREADS as usize, "{s}");
                }
            }
            assert!(states.iter().any(|s| s["threads_trimmed"] == true), "some entries had to go");
            assert!(states.iter().any(|s| s["threads_trimmed"] != true), "as many as fit stay");
        }
        // One channel's state alone always carries its entries.
        let trimmed = states.iter().find(|s| s["threads_trimmed"] == true).context("a trimmed state")?;
        let one = ok(history(&owner, &reader, json!({"op":"read_state","channel_ids":[trimmed["channel_id"]]})).await?);
        let one = &one["read"][0];
        assert_eq!(one["threads"].as_array().context("threads")?.len(), THREADS as usize);
        assert!(one.get("threads_trimmed").is_none() && one["threads_more"] == false, "{one}");
        owner.close();
        host.stop().await
    })
    .await
}

/// WP7 C3 on the WP6 ring gap: the `resync` reply is delivered like every
/// other wait page, so a reader whose session ended while its wait was
/// parked gets the ordinary denial at delivery, never a resync envelope.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ring_gap_reply_checks_the_session_at_delivery() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, os) = quiet_host().await?;
        keep_for(&host, 3600)?;
        const CHANNELS: i64 = 1_100;
        seed_overrun(&host, &os, CHANNELS)?;
        let (reader, reader_id) = new_member(&host, &owner, &os, "Reader").await?;
        let saved = cursor(&owner, &reader).await?;

        // The reader parked on the live wait from its saved cursor.
        let (addr, pin, session) = (host.addr, host.fingerprint(), reader.clone());
        let parked = tokio::spawn(async move {
            let client = Client::connect_pinned(addr, pin).await?;
            ok(client.call(Some(&session), "events", json!({"op":"wait","since":u64::MAX,"timeout_ms":100})).await?);
            let page = client
                .call(Some(&session), "events", json!({"op":"wait","since":saved,"timeout_ms":10_000}))
                .await?;
            client.close();
            anyhow::Ok(page)
        });
        sleep(Duration::from_millis(400)).await;

        // Its session ends while the wait is parked (straight in the store:
        // no event wakes the wait), then one sweep overruns the ring.
        let ended = store(&host)?.execute("DELETE FROM sessions WHERE member_id = ?1", [reader_id])?;
        ensure!(ended >= 1, "the reader had a session");
        send(&owner, &os, GENERAL, "trigger", "trigger").await?;
        let head = cursor(&owner, &os).await?;
        assert!(head >= saved + CHANNELS as u64, "one expiry chunk per channel was published");

        let page = parked.await??;
        denied(&page, "unauthenticated");
        // A valid session from the same cursor is still told to resync.
        let replayed = replay(&owner, &os, saved).await?;
        assert_eq!(kinds(&replayed), vec!["resync"], "replay from an evicted cursor");
        owner.close();
        host.stop().await
    })
    .await
}
