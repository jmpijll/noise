//! Message search (UX work package 5, src/search.rs) through the real host:
//! access by role, grant, DM and removal; spoilers; edits and deletes;
//! filters and paging; migration of an existing database; bounded cost.
use super::*;
use noise_relay::{history, search};

async fn send(client: &Client, session: &str, channel: i64, id: &str, body: &str) -> Result<Value> {
    Ok(ok(client
        .call(
            Some(session),
            "history",
            json!({"op": "send_message", "channel_id": channel, "client_message_id": id, "body": body}),
        )
        .await?)["message"]
        .clone())
}

async fn find(client: &Client, session: &str, query: Value) -> Result<Value> {
    let mut cmd = query;
    cmd["op"] = json!("search");
    Ok(ok(client.call(Some(session), "history", cmd).await?))
}

/// The (channel, seq) pairs of a reply's results, in order.
fn hits(reply: &Value) -> Vec<(i64, i64)> {
    reply["results"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|r| (r["channel_id"].as_i64().unwrap(), r["seq"].as_i64().unwrap()))
                .collect()
        })
        .unwrap_or_default()
}

fn excerpt_text(result: &Value) -> String {
    result["excerpt"]
        .as_array()
        .map(|parts| parts.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Matched words of a result: the odd parts of its excerpt.
fn marks(result: &Value) -> Vec<String> {
    result["excerpt"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .skip(1)
                .step_by(2)
                .filter_map(|p| p.as_str().map(str::to_lowercase))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn search_returns_only_channels_the_member_can_read_now() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, owner_session) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let secret = acct(&owner, &owner_session, json!({"op": "create_channel", "name": "secret", "kind": "text", "private": true}))
            .await?["channel_id"]
            .as_i64()
            .context("channel")?;
        let crew = acct(&owner, &owner_session, json!({"op": "create_role", "name": "crew"})).await?["role_id"]
            .as_i64()
            .context("role")?;
        acct(&owner, &owner_session, json!({"op": "set_channel_overrides", "channel_id": secret, "target_type": "role", "target_id": crew, "allow": ["view_channels"], "deny": []})).await?;
        let (ada, ada_id) = new_member(&host, &owner, &owner_session, "Ada").await?;
        let (bo, bo_id) = new_member(&host, &owner, &owner_session, "Bo").await?;
        let (cy, cy_id) = new_member(&host, &owner, &owner_session, "Cy").await?;
        acct(&owner, &owner_session, json!({"op": "assign_role", "role_id": crew, "member_id": ada_id})).await?;
        let client = Client::connect(&host).await?;
        let ada_bo = ok(client.call(Some(&ada), "account", json!({"op": "open_dm", "member_id": bo_id})).await?)["channel_id"]
            .as_i64()
            .context("dm")?;
        let owner_cy = ok(owner.call(Some(&owner_session), "account", json!({"op": "open_dm", "member_id": cy_id})).await?)["channel_id"]
            .as_i64()
            .context("dm")?;
        // Join rows (WP11) come first in #general: its message lands after them.
        let g = send(&client, &owner_session, general, "g", "zephyr in general").await?["seq"].as_i64().context("seq")?;
        send(&client, &ada, secret, "s", "zephyr in the secret room").await?;
        send(&client, &ada, ada_bo, "d1", "zephyr between Ada and Bo").await?;
        send(&client, &cy, owner_cy, "d2", "zephyr between the owner and Cy").await?;

        let q = json!({"text": "zephyr"});
        let mut seen = hits(&find(&client, &ada, q.clone()).await?);
        seen.sort();
        let mut want = vec![(general, g), (secret, 1), (ada_bo, 1)];
        want.sort();
        assert_eq!(seen, want, "Ada: general, her role's channel, her DM");
        let mut seen = hits(&find(&client, &bo, q.clone()).await?);
        seen.sort();
        let mut want = vec![(general, g), (ada_bo, 1)];
        want.sort();
        assert_eq!(seen, want, "Bo: no private channel without the role");
        let mut seen = hits(&find(&client, &cy, q.clone()).await?);
        seen.sort();
        let mut want = vec![(general, g), (owner_cy, 1)];
        want.sort();
        assert_eq!(seen, want, "Cy: never another pair's DM");
        let mut seen = hits(&find(&client, &owner_session, q.clone()).await?);
        seen.sort();
        let mut want = vec![(general, g), (secret, 1), (owner_cy, 1)];
        want.sort();
        assert_eq!(seen, want, "owner sees all server channels and own DM, never another pair's DM");

        // in: a channel one cannot read is empty, the same as one that does
        // not exist (no existence oracle), never an error.
        for channel in [secret, owner_cy, 999_999] {
            let reply = find(&client, &bo, json!({"text": "zephyr", "in_channel": channel})).await?;
            assert_eq!(hits(&reply), vec![], "in:{channel}");
            assert_eq!(reply["cursor"], Value::Null);
        }
        // Filter-only queries follow the same rule.
        assert_eq!(hits(&find(&client, &bo, json!({"from_member": ada_id})).await?), vec![(ada_bo, 1)]);

        // Losing the role takes the channel out at once.
        acct(&owner, &owner_session, json!({"op": "unassign_role", "role_id": crew, "member_id": ada_id})).await?;
        let mut seen = hits(&find(&client, &ada, q.clone()).await?);
        seen.sort();
        let mut want = vec![(general, g), (ada_bo, 1)];
        want.sort();
        assert_eq!(seen, want, "a revoked grant leaves no result");
        // Given back, it is searchable again; the grant itself revoked too.
        acct(&owner, &owner_session, json!({"op": "assign_role", "role_id": crew, "member_id": ada_id})).await?;
        assert!(hits(&find(&client, &ada, q.clone()).await?).contains(&(secret, 1)));
        acct(&owner, &owner_session, json!({"op": "set_channel_overrides", "channel_id": secret, "target_type": "role", "target_id": crew, "allow": [], "deny": []})).await?;
        assert!(!hits(&find(&client, &ada, q.clone()).await?).contains(&(secret, 1)));

        // A removed member's session cannot search at all.
        acct(&owner, &owner_session, json!({"op": "kick_member", "member_id": cy_id})).await?;
        let reply = client.call(Some(&cy), "history", json!({"op": "search", "text": "zephyr"})).await?;
        assert_eq!(reply["ok"], false, "{reply}");
        let reply = client.call(None, "history", json!({"op": "search", "text": "zephyr"})).await?;
        denied(&reply, "unauthenticated");

        client.close();
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spoilers_edits_and_deletes_keep_the_index_to_what_shows() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, s) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let c = Client::connect(&host).await?;
        let first = send(&c, &s, general, "a", "the ending is ||rosebud|| honestly").await?;
        let id = first["message_id"].as_i64().context("id")?;
        // After the join row (WP11).
        let g = first["seq"].as_i64().context("seq")?;
        send(&c, &s, general, "b", "||\nrosebud in a block\n> rosebud quoted\n```\nrosebud code\n```\n||").await?;
        send(&c, &s, general, "c", "unclosed ||rosebud spoiler").await?;
        send(&c, &s, general, "d", "||https://rosebud.example/x|| and ||`rosebud`||").await?;
        for text in ["rosebud", "rose", "ROSEBUD"] {
            assert_eq!(hits(&find(&c, &s, json!({"text": text})).await?), vec![], "{text}: a spoiler is never found");
        }
        assert_eq!(hits(&find(&c, &s, json!({"has": ["link"]})).await?), vec![], "a link inside a spoiler is no has:link");
        assert_eq!(hits(&find(&c, &s, json!({"has": ["code"]})).await?), vec![], "nor code");
        let reply = find(&c, &s, json!({"text": "ending"})).await?;
        let result = &reply["results"][0];
        let text = excerpt_text(result);
        assert!(text.contains("ending") && !text.contains("rosebud") && text.contains('▒'), "{text}");
        assert_eq!(marks(result), vec!["ending"]);

        // Edited to show it: found. Edited back: gone again.
        let edit = |body: &str| json!({"op": "edit_message", "channel_id": general, "message_id": id, "body": body});
        ok(c.call(Some(&s), "history", edit("the ending is rosebud, honestly")).await?);
        assert_eq!(hits(&find(&c, &s, json!({"text": "rosebud"})).await?), vec![(general, g)]);
        ok(c.call(Some(&s), "history", edit("the ending is ||rosebud|| honestly")).await?);
        assert_eq!(hits(&find(&c, &s, json!({"text": "rosebud"})).await?), vec![]);
        // The edit's reply comes after the index changed: the very next
        // search shows the concealed excerpt, with or without words.
        for q in [json!({"text": "ending"}), json!({"in_channel": general})] {
            let reply = find(&c, &s, q.clone()).await?;
            let result = reply["results"]
                .as_array()
                .and_then(|list| list.iter().find(|r| r["message_id"] == id))
                .context("the edited message")?;
            let text = excerpt_text(result);
            assert!(!text.contains("rosebud") && text.contains('▒'), "{q}: {text}");
        }
        // An edit replaces the old words.
        ok(c.call(Some(&s), "history", edit("now about marmalade")).await?);
        assert_eq!(hits(&find(&c, &s, json!({"text": "ending"})).await?), vec![]);
        assert_eq!(hits(&find(&c, &s, json!({"text": "marmalade"})).await?), vec![(general, g)]);
        // Deleted: gone.
        ok(c.call(Some(&s), "history", json!({"op": "delete_message", "channel_id": general, "message_id": id})).await?);
        assert_eq!(hits(&find(&c, &s, json!({"text": "marmalade"})).await?), vec![]);

        c.close();
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn filters_paging_and_validation() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, s) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let builds = acct(&owner, &s, json!({"op": "create_channel", "name": "builds", "kind": "text", "private": false})).await?["channel_id"]
            .as_i64()
            .context("channel")?;
        let (jules, jules_id) = new_member(&host, &owner, &s, "Jules").await?;
        let c = Client::connect(&host).await?;
        // After the join rows (WP11).
        let g = send(&c, &jules, general, "1", "config that fixed my stutter:\n```toml\n[gpu]\nmode = \"discrete\"\n```").await?["seq"]
            .as_i64()
            .context("seq")?;
        send(&c, &s, general, "2", "stutter again, see https://example.com/notes").await?;
        send(&c, &jules, builds, "3", "repro for the stutter, run `bench --twice`").await?;
        // An image and a file, each with the word.
        let upload = |name: &str, content_type: &str, inline: bool| {
            json!({"op": "start_upload", "channel_id": builds, "filename": name, "content_type": content_type,
                   "size_bytes": 4, "inline": inline, "width": 1, "height": 1})
        };
        let image = ok(c.call(Some(&s), "history", upload("frame.png", "image/png", true)).await?)["upload_id"].clone();
        let file = ok(c.call(Some(&s), "history", upload("log.txt", "text/plain", false)).await?)["upload_id"].clone();
        for id in [&image, &file] {
            ok(c.call(Some(&s), "history", json!({"op": "upload_chunk", "channel_id": builds, "upload_id": id, "data_b64": "QUJDRA==", "offset": 0})).await?);
        }
        ok(c.call(Some(&s), "history", json!({"op": "send_message", "channel_id": builds, "client_message_id": "4", "body": "stutter frame", "upload_ids": [image]})).await?);
        ok(c.call(Some(&s), "history", json!({"op": "send_message", "channel_id": builds, "client_message_id": "5", "body": "stutter log", "upload_ids": [file]})).await?);

        let all = find(&c, &s, json!({"text": "stutter"})).await?;
        assert_eq!(hits(&all), vec![(builds, 3), (builds, 2), (builds, 1), (general, g + 1), (general, g)], "newest first");
        assert_eq!(marks(&all["results"][4]), vec!["stutter"]);
        assert_eq!(all["results"][4]["author_id"], jules_id);
        assert_eq!(all["results"][4]["has"], json!(["code"]));
        assert_eq!(all["cursor"], Value::Null);
        assert_eq!(all["indexing"], false);
        let q = |extra: Value| {
            let mut q = json!({"text": "stutter"});
            for (k, v) in extra.as_object().unwrap() {
                q[k] = v.clone();
            }
            q
        };
        assert_eq!(hits(&find(&c, &s, q(json!({"from_member": jules_id}))).await?), vec![(builds, 1), (general, g)]);
        assert_eq!(hits(&find(&c, &s, q(json!({"in_channel": builds}))).await?), vec![(builds, 3), (builds, 2), (builds, 1)]);
        assert_eq!(hits(&find(&c, &s, q(json!({"has": ["code"]}))).await?), vec![(builds, 1), (general, g)]);
        assert_eq!(hits(&find(&c, &s, q(json!({"has": ["link"]}))).await?), vec![(general, g + 1)]);
        assert_eq!(hits(&find(&c, &s, q(json!({"has": ["image"]}))).await?), vec![(builds, 2)]);
        assert_eq!(hits(&find(&c, &s, q(json!({"has": ["file"]}))).await?), vec![(builds, 3)]);
        assert_eq!(hits(&find(&c, &s, q(json!({"has": ["code"], "from_member": jules_id, "in_channel": general}))).await?), vec![(general, g)]);
        assert_eq!(hits(&find(&c, &s, q(json!({"order": "oldest"}))).await?)[0], (general, g));
        // Without words: the filters alone.
        assert_eq!(hits(&find(&c, &s, json!({"from_member": jules_id, "has": ["code"]})).await?), vec![(builds, 1), (general, g)]);
        // Prefix on the last word only; words anywhere in the message.
        assert_eq!(hits(&find(&c, &s, json!({"text": "stut"})).await?).len(), 5);
        assert_eq!(hits(&find(&c, &s, json!({"text": "stut "})).await?).len(), 0);
        assert_eq!(hits(&find(&c, &s, json!({"text": "gpu stutter"})).await?), vec![(general, g)]);
        // FTS syntax in the text is only text.
        for text in ["\" stutter", "stutter OR", "NEAR(stutter", "* stutter", "body:stutter", "-stutter", "stutter\"*"] {
            let reply = c.call(Some(&s), "history", json!({"op": "search", "text": text})).await?;
            assert_eq!(reply["ok"], true, "{text}: {reply}");
        }
        // during: posted today, but not before an hour ago or from tomorrow.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
        assert_eq!(hits(&find(&c, &s, q(json!({"after_ms": now - 3_600_000, "before_ms": now + 3_600_000}))).await?).len(), 5);
        assert_eq!(hits(&find(&c, &s, q(json!({"before_ms": now - 3_600_000}))).await?), vec![]);
        assert_eq!(hits(&find(&c, &s, q(json!({"after_ms": now + 86_400_000}))).await?), vec![]);
        assert_eq!(hits(&find(&c, &s, json!({"after_ms": now - 3_600_000, "in_channel": general})).await?).len(), 2);

        // Paging: 60 more, two at a time per page of 25, no gap, no repeat.
        for i in 0..60 {
            send(&c, &s, general, &format!("p{i}"), &format!("pager message {i}")).await?;
        }
        for order in ["newest", "oldest"] {
            let mut got = Vec::new();
            let mut cursor = Value::Null;
            loop {
                let mut q = json!({"text": "pager", "limit": 25, "order": order});
                if !cursor.is_null() {
                    q["cursor"] = cursor.clone();
                }
                let page = find(&c, &s, q).await?;
                assert!(page["results"].as_array().unwrap().len() <= 25);
                got.extend(hits(&page));
                cursor = page["cursor"].clone();
                if cursor.is_null() {
                    break;
                }
            }
            let mut want: Vec<(i64, i64)> = (g + 2..g + 62).map(|seq| (general, seq)).collect();
            if order == "newest" {
                want.reverse();
            }
            assert_eq!(got, want, "{order}");
        }

        for bad in [
            json!({"op": "search"}),
            json!({"op": "search", "text": "!!!"}),
            json!({"op": "search", "text": "x", "limit": 0}),
            json!({"op": "search", "text": "x", "limit": 51}),
            json!({"op": "search", "text": "x", "cursor": 0}),
            json!({"op": "search", "text": "x", "after_ms": 5, "before_ms": 5}),
            json!({"op": "search", "text": "a".repeat(257)}),
            json!({"op": "search", "text": "a b c d e f g h i j k l m n o p q"}),
        ] {
            denied(&c.call(Some(&s), "history", bad.clone()).await?, "invalid_input");
        }
        let reply = c.call(Some(&s), "history", json!({"op": "search", "text": "x", "has": ["video"]})).await?;
        assert_eq!(reply["ok"], false, "{reply}");
        let reply = c.call(Some(&s), "history", json!({"op": "search", "text": "x", "channel_id": 1})).await?;
        assert_eq!(reply["ok"], false, "unknown fields are refused: {reply}");

        c.close();
        owner.close();
        host.stop().await
    })
    .await
}

fn search_cmd(query: Value) -> Result<history::Command> {
    let mut cmd = query;
    cmd["op"] = json!("search");
    Ok(serde_json::from_value(cmd)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_existing_database_is_indexed_in_resumable_batches() -> Result<()> {
    let (_temp, dir, session) = bounded(async {
        let (temp, host, owner, s) = owned_host(None).await?;
        let c = Client::connect(&host).await?;
        for i in 0..25 {
            let body = if i % 5 == 0 { format!("legacy ||hidden{i}|| lantern {i}") } else { format!("legacy lantern {i}") };
            send(&c, &s, accounts::GENERAL_TEXT, &format!("m{i}"), &body).await?;
        }
        c.close();
        owner.close();
        let dir = host.dir.clone();
        host.stop().await?;
        Ok((temp, dir, s))
    })
    .await?;

    // A database from before search: no index, no cursor, no trigger.
    {
        let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
        db.execute_batch(
            "DROP TRIGGER history_search_removed; DROP TABLE history_search; DROP TABLE history_search_backfill;",
        )?;
    }
    let mut db = product::open_store(&dir, false)?;
    let newest: i64 = db.query_row("SELECT max(id) FROM history_messages", [], |r| r.get(0))?;
    let below: i64 = db.query_row("SELECT below_id FROM history_search_backfill", [], |r| r.get(0))?;
    assert_eq!(below, newest + 1, "the cursor starts above the newest message");
    let reply = history::execute(&mut db, Some(&session), search_cmd(json!({"text": "lantern"}))?)?;
    assert_eq!(hits(&reply), vec![], "nothing indexed yet");
    assert_eq!(reply["indexing"], true);
    // A message sent now is indexed at once.
    let new_seq = history::execute(
        &mut db,
        Some(&session),
        serde_json::from_value(json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "new", "body": "new lantern"}))?,
    )?["message"]["seq"]
        .as_i64()
        .context("seq")?;
    // The owner's join row (WP11) sits below the 25.
    let base = new_seq - 26;
    let reply = history::execute(&mut db, Some(&session), search_cmd(json!({"text": "lantern"}))?)?;
    assert_eq!(hits(&reply), vec![(accounts::GENERAL_TEXT, new_seq)]);

    // One batch, newest first, then the store is closed and reopened: it
    // resumes where it stopped.
    assert!(search::backfill(&mut db, 10)?);
    let reply = history::execute(&mut db, Some(&session), search_cmd(json!({"text": "lantern", "limit": 50}))?)?;
    assert_eq!(hits(&reply).len(), 11, "the newest ten and the new one");
    drop(db);
    let mut db = product::open_store(&dir, false)?;
    let below: i64 = db.query_row("SELECT below_id FROM history_search_backfill", [], |r| r.get(0))?;
    assert_eq!(below, newest - 9, "resumes below the ten it indexed");
    let mut steps = 0;
    while search::backfill(&mut db, 10)? {
        steps += 1;
        assert!(steps < 10);
    }
    assert!(!search::backfill(&mut db, 10)?, "done stays done");
    let reply = history::execute(&mut db, Some(&session), search_cmd(json!({"text": "lantern", "limit": 50}))?)?;
    assert_eq!(hits(&reply).len(), 26);
    assert_eq!(reply["indexing"], false);
    // Spoilers in old messages are not indexed either.
    let reply = history::execute(&mut db, Some(&session), search_cmd(json!({"text": "hidden0"}))?)?;
    assert_eq!(hits(&reply), vec![]);
    // The delete trigger is back: a purge or delete leaves the index.
    db.execute("DELETE FROM history_messages WHERE seq <= ?1", [base + 5])?;
    let reply = history::execute(&mut db, Some(&session), search_cmd(json!({"text": "lantern", "limit": 50}))?)?;
    assert_eq!(hits(&reply).len(), 21);
    let indexed: i64 = db.query_row("SELECT count(*) FROM history_search", [], |r| r.get(0))?;
    assert_eq!(indexed, 21);
    Ok(())
}

/// A long history costs a bounded amount per request: candidates come from
/// the index in id order, only from readable channels, and at most SCAN_CAP
/// are examined; 200,000 matches in a channel the caller cannot read cost
/// about as much as none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn search_stays_bounded_on_a_large_history() -> Result<()> {
    let (_temp, dir, session, secret, at) = bounded(async {
        let (temp, host, owner, s) = owned_host(None).await?;
        let (reader, _) = new_member(&host, &owner, &s, "Reader").await?;
        let secret = acct(&owner, &s, json!({"op": "create_channel", "name": "vault", "kind": "text", "private": true}))
            .await?["channel_id"]
            .as_i64()
            .context("channel")?;
        let c = Client::connect(&host).await?;
        // After the join row (WP11).
        let at = send(&c, &s, accounts::GENERAL_TEXT, "needle", "the needle in general").await?["seq"]
            .as_i64()
            .context("seq")?;
        c.close();
        owner.close();
        let dir = host.dir.clone();
        host.stop().await?;
        Ok((temp, dir, reader, secret, at))
    })
    .await?;
    const N: i64 = 200_000;
    let mut db = product::open_store(&dir, false)?;
    let owner_id: i64 = db.query_row("SELECT min(id) FROM members", [], |r| r.get(0))?;
    {
        let tx = db.transaction()?;
        tx.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO history_messages (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms)
             SELECT ?2, i, ?4, 'bulk' || i, '', 'the common word ' || i, 20, ?3 + i FROM n",
            rusqlite::params![N, secret, 1_700_000_000_000_i64, owner_id],
        )?;
        tx.execute(
            "INSERT INTO history_search (rowid, body, scope)
             SELECT id, body, 'all c' || channel_id || ' a' || author_id FROM history_messages WHERE channel_id = ?1",
            [secret],
        )?;
        tx.commit()?;
    }
    // The owner has no role for the vault: no match there is a candidate,
    // so the reply is the one for no match (or for the general needle) and
    // never carries a cursor.
    let run = |db: &mut rusqlite::Connection, q: Value| -> Result<(Value, Duration)> {
        let started = std::time::Instant::now();
        let reply = history::execute(db, Some(&session), search_cmd(q)?)?;
        Ok((reply, started.elapsed()))
    };
    let needle = vec![(accounts::GENERAL_TEXT, at)];
    for (q, want) in [
        (json!({"text": "common"}), vec![]),
        (json!({"text": "co"}), vec![]),
        (json!({"text": "absentword"}), vec![]),
        (json!({"text": "the"}), needle.clone()),
        (json!({"from_member": owner_id}), needle.clone()),
        (json!({"after_ms": 0}), needle.clone()),
        (json!({"text": "common", "order": "oldest"}), vec![]),
    ] {
        let (reply, took) = run(&mut db, q.clone())?;
        assert_eq!(hits(&reply), want, "{q}");
        assert_eq!(reply["cursor"], Value::Null, "{q}: no cursor from unreadable matches");
        eprintln!("{q}: {took:?}");
        assert!(took < Duration::from_secs(2), "{q}: {took:?}");
    }
    let (reply, took) = run(&mut db, json!({"text": "needle"}))?;
    assert_eq!(hits(&reply), vec![(accounts::GENERAL_TEXT, at)]);
    assert!(took < Duration::from_millis(500), "{took:?}");
    // in: a readable channel goes straight to its messages through the index.
    let (reply, took) = run(&mut db, json!({"text": "the", "in_channel": accounts::GENERAL_TEXT}))?;
    assert_eq!(hits(&reply), vec![(accounts::GENERAL_TEXT, at)]);
    assert_eq!(reply["cursor"], Value::Null);
    assert!(took < Duration::from_millis(500), "{took:?}");
    // Index size, for the record (docs/ux-hillclimb/IMPLEMENTATION.md).
    let pages: i64 = db.query_row(
        "SELECT count(*) FROM dbstat WHERE name LIKE 'history_search%'",
        [],
        |r| r.get(0),
    ).unwrap_or(-1);
    eprintln!("search index: {pages} pages for {N} short messages");
    Ok(())
}

/// Matches only in a channel the caller cannot read answer exactly as a
/// word found nowhere: the same reply (no result, no cursor) in about the
/// same time, with 10,000 of them interleaved with readable messages; the
/// same for an author whose messages are all unreadable. A readable match
/// on each side of them is found in one page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_matches_answer_exactly_as_no_match() -> Result<()> {
    let general = accounts::GENERAL_TEXT;
    let (_temp, dir, ada, owner_id, vee_id, vault, g) = bounded(async {
        let (temp, host, owner, s) = owned_host(None).await?;
        let vault = acct(&owner, &s, json!({"op": "create_channel", "name": "vault", "kind": "text", "private": true}))
            .await?["channel_id"]
            .as_i64()
            .context("channel")?;
        let crew = acct(&owner, &s, json!({"op": "create_role", "name": "crew"})).await?["role_id"]
            .as_i64()
            .context("role")?;
        acct(&owner, &s, json!({"op": "set_channel_overrides", "channel_id": vault, "target_type": "role", "target_id": crew, "allow": ["view_channels"], "deny": []})).await?;
        let (ada, _) = new_member(&host, &owner, &s, "Ada").await?;
        let (vee, vee_id) = new_member(&host, &owner, &s, "Vee").await?;
        acct(&owner, &s, json!({"op": "assign_role", "role_id": crew, "member_id": vee_id})).await?;
        let c = Client::connect(&host).await?;
        let first = send(&c, &s, general, "old", "pagerword readable and old").await?;
        send(&c, &vee, vault, "v", "vaultword pagerword from the vault").await?;
        let owner_id = first["author_id"].as_i64().context("author")?;
        // After the join rows (WP11).
        let g = first["seq"].as_i64().context("seq")?;
        c.close();
        owner.close();
        let dir = host.dir.clone();
        host.stop().await?;
        Ok((temp, dir, ada, owner_id, vee_id, vault, g))
    })
    .await?;
    const N: i64 = 10_000;
    let mut db = product::open_store(&dir, false)?;
    {
        // Odd rows in the vault (by Vee), even rows in general: every
        // vault match sits between readable messages.
        let tx = db.transaction()?;
        tx.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO history_messages (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms)
             SELECT CASE i % 2 WHEN 1 THEN ?2 ELSE ?3 END,
                    CASE i % 2 WHEN 1 THEN 1 ELSE ?7 END + (i + 1) / 2,
                    CASE i % 2 WHEN 1 THEN ?4 ELSE ?5 END,
                    'bulk' || i, '',
                    CASE i % 2 WHEN 1 THEN 'vaultword pagerword ' || i ELSE 'filler ' || i END,
                    20, ?6 + i FROM n",
            rusqlite::params![2 * N, vault, general, vee_id, owner_id, 1_700_000_000_000_i64, g],
        )?;
        tx.execute(
            "INSERT INTO history_search (rowid, body, scope)
             SELECT id, body, 'all c' || channel_id || ' a' || author_id FROM history_messages
             WHERE client_message_id LIKE 'bulk%'",
            [],
        )?;
        tx.execute(
            "UPDATE history_channel_state SET next_seq = 1 + (SELECT max(seq) FROM history_messages m WHERE m.channel_id = history_channel_state.channel_id)
             WHERE channel_id IN (?1, ?2)",
            [vault, general],
        )?;
        tx.commit()?;
    }
    let run = |db: &mut rusqlite::Connection, q: &Value| -> Result<(Value, Duration)> {
        let mut best = Duration::MAX;
        let mut reply = Value::Null;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            reply = history::execute(db, Some(&ada), search_cmd(q.clone())?)?;
            best = best.min(started.elapsed());
        }
        Ok((reply, best))
    };
    let nothing = json!({"results": [], "cursor": null, "indexing": false, "retention_secs": null});
    // Every reply carries the host's clock (for expiry): equal apart from it.
    let bare = |mut v: Value| -> Value {
        assert!(v["server_time_ms"].is_i64(), "{v}");
        v.as_object_mut().map(|o| o.remove("server_time_ms"));
        v
    };
    for (unreadable, absent) in [
        (json!({"text": "vaultword"}), json!({"text": "absentword"})),
        (json!({"text": "vaultw"}), json!({"text": "absentw"})),
        (json!({"text": "vaultword", "order": "oldest"}), json!({"text": "absentword", "order": "oldest"})),
        (json!({"text": "vaultword", "in_channel": vault}), json!({"text": "absentword", "in_channel": 999_999})),
        (json!({"from_member": vee_id}), json!({"from_member": 999_999})),
        (json!({"from_member": vee_id, "order": "oldest"}), json!({"from_member": 999_999, "order": "oldest"})),
        (json!({"from_member": vee_id, "after_ms": 0}), json!({"from_member": 999_999, "after_ms": 0})),
    ] {
        let (seen, took) = run(&mut db, &unreadable)?;
        let (none, base) = run(&mut db, &absent)?;
        eprintln!("{unreadable}: {took:?}; {absent}: {base:?}");
        let (seen, none) = (bare(seen), bare(none));
        assert_eq!(seen, none, "{unreadable}: the same reply as {absent}");
        assert_eq!(seen, nothing, "{unreadable}");
        assert!(
            took < base + Duration::from_millis(150),
            "{unreadable}: {took:?} against {base:?} for no match"
        );
    }

    // One readable match before the 10,000 and one after: both on the
    // first page, and nothing left to continue.
    history::execute(
        &mut db,
        Some(&ada),
        serde_json::from_value(json!({"op": "send_message", "channel_id": general, "client_message_id": "new", "body": "pagerword readable and new"}))?,
    )?;
    let (reply, took) = run(&mut db, &json!({"text": "pagerword"}))?;
    eprintln!("pagerword: {took:?}");
    assert_eq!(hits(&reply), vec![(general, g + N + 1), (general, g)]);
    assert_eq!(reply["cursor"], Value::Null);
    let (reply, _) = run(&mut db, &json!({"text": "pagerword", "order": "oldest"}))?;
    assert_eq!(hits(&reply), vec![(general, g), (general, g + N + 1)]);
    assert_eq!(reply["cursor"], Value::Null);
    Ok(())
}

/// The longest messages, each one word or long runs of multibyte text, fit
/// a full page: excerpts are clipped on character boundaries with their
/// marks paired, and the reply stays within the response limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_longest_messages_fit_one_page() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, s) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let c = Client::connect(&host).await?;
        let max = history::MAX_MESSAGE_BODY_BYTES;
        let mut bodies = vec![
            format!("longword{}", "a".repeat(max - 8)),
            format!("longword{}", "é".repeat((max - 8) / 2)),
            format!("{} longword {}", "ж".repeat(8_000), "中".repeat(5_500)),
            format!("{} longword", "word ".repeat((max - 9) / 5)),
            format!("longword {}", "😀".repeat((max - 9) / 4)),
            format!("{} longword", "中".repeat((max - 9) / 3)),
        ];
        bodies.extend(std::iter::repeat_n(bodies[0].clone(), 4));
        for (i, body) in bodies.iter().enumerate() {
            assert!(body.len() <= max, "{i}: {}", body.len());
            send(&c, &s, general, &format!("long{i}"), body).await?;
        }
        for q in [
            json!({"text": "longword", "limit": 50}),
            json!({"text": "longw", "limit": 50}),
            json!({"text": "word longword", "limit": 50}),
            json!({"in_channel": general, "limit": 50}),
        ] {
            let reply = c.call(Some(&s), "history", {
                let mut q = q.clone();
                q["op"] = json!("search");
                q
            }).await?;
            assert_eq!(reply["ok"], true, "{q}: {reply:.200}");
            let size = serde_json::to_vec(&reply["result"])?.len();
            assert!(size <= history::MAX_RESPONSE_JSON_BYTES, "{q}: {size}");
            let reply = &reply["result"];
            let results = reply["results"].as_array().context("results")?;
            let want = if q["text"] == "word longword" { 1 } else { bodies.len() };
            assert_eq!(results.len(), want, "{q}");
            assert_eq!(reply["cursor"], Value::Null, "{q}");
            for result in results {
                let parts: Vec<&str> = result["excerpt"].as_array().context("excerpt")?.iter().filter_map(Value::as_str).collect();
                let bytes: usize = parts.iter().map(|p| p.len()).sum();
                assert!(bytes <= search::EXCERPT_MAX_BYTES + '…'.len_utf8(), "{q}: {bytes} bytes");
                if q.get("text").is_some() {
                    let marks = marks(result);
                    assert!(!marks.is_empty(), "{q}: a match is marked");
                    for mark in marks {
                        assert!(mark.starts_with("longw") || mark == "word", "{q}: {mark:.40}");
                    }
                } else {
                    assert_eq!(parts.len(), 1, "{q}: no marks without words");
                }
            }
        }

        // Clipping by itself: each part to its share, whole characters,
        // matches never left without their text.
        let parts = search::clip_excerpt(vec!["é".repeat(500), "中".repeat(500), "ж".repeat(500), "x".repeat(500), "y".repeat(500)]);
        let bytes: usize = parts.iter().map(String::len).sum();
        assert!(bytes <= search::EXCERPT_MAX_BYTES + '…'.len_utf8(), "{bytes}");
        assert!(parts[0].starts_with('…') && parts[0].ends_with('é'), "the run before a match keeps its end");
        assert!(parts[1].starts_with('中') && parts[1].ends_with('…'));
        assert_eq!(parts.len(), 3, "the second match no longer fits: it is left out with its text");
        assert!(parts.iter().skip(1).step_by(2).all(|m| !m.is_empty()));
        let plain = search::clip_excerpt(vec!["ж".repeat(500)]);
        assert!(plain[0].starts_with('ж') && plain[0].ends_with('…') && plain[0].len() <= 160, "{}", plain[0].len());
        let short = vec!["a ".to_owned(), "b".to_owned(), " c".to_owned()];
        assert_eq!(search::clip_excerpt(short.clone()), short, "a short excerpt is left alone");

        c.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// A host clock that stepped back puts newer ids at older times: a time
/// window still finds every message in it, in both orders and across pages.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clock_rollback_loses_no_dated_result() -> Result<()> {
    let general = accounts::GENERAL_TEXT;
    let (_temp, dir, s, g) = bounded(async {
        let (temp, host, owner, s) = owned_host(None).await?;
        let c = Client::connect(&host).await?;
        // After the join row (WP11): r1 is seq g.
        let mut g = 0;
        for i in 1..=5 {
            let seq = send(&c, &s, general, &format!("r{i}"), &format!("rollback {i}")).await?["seq"]
                .as_i64()
                .context("seq")?;
            if i == 1 {
                g = seq;
            }
        }
        c.close();
        owner.close();
        let dir = host.dir.clone();
        host.stop().await?;
        Ok((temp, dir, s, g))
    })
    .await?;
    let mut db = product::open_store(&dir, false)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
    let minute = 60_000;
    // In id (send) order: now, an hour ago, half an hour ago, 90 minutes
    // ago, 20 minutes ago.
    for (seq, ago) in [(1, 0), (2, 60), (3, 30), (4, 90), (5, 20)] {
        db.execute(
            "UPDATE history_messages SET created_at_ms = ?1 WHERE channel_id = ?2 AND seq = ?3",
            rusqlite::params![now - ago * minute, general, g - 1 + seq],
        )?;
    }
    let window = json!({"after_ms": now - 45 * minute, "before_ms": now + minute});
    for base in [json!({"text": "rollback"}), json!({"in_channel": general})] {
        for (order, want) in [("newest", vec![5, 3, 1]), ("oldest", vec![1, 3, 5])] {
            let mut q = base.clone();
            for (k, v) in window.as_object().unwrap() {
                q[k] = v.clone();
            }
            q["order"] = json!(order);
            let reply = history::execute(&mut db, Some(&s), search_cmd(q.clone())?)?;
            let want: Vec<(i64, i64)> = want.iter().map(|&seq| (general, g - 1 + seq)).collect();
            assert_eq!(hits(&reply), want, "{q}");
            // One at a time, by cursor.
            let mut got = Vec::new();
            let mut cursor = Value::Null;
            loop {
                let mut page = q.clone();
                page["limit"] = json!(1);
                if !cursor.is_null() {
                    page["cursor"] = cursor.clone();
                }
                let reply = history::execute(&mut db, Some(&s), search_cmd(page)?)?;
                got.extend(hits(&reply));
                cursor = reply["cursor"].clone();
                if cursor.is_null() {
                    break;
                }
                assert!(got.len() <= 5, "{q}");
            }
            assert_eq!(got, want, "{q}: paged");
        }
    }
    Ok(())
}

async fn context(client: &Client, session: &str, query: Value) -> Result<Value> {
    let mut cmd = query;
    cmd["op"] = json!("context");
    client.call(Some(session), "history", cmd).await
}

fn seqs(reply: &Value) -> Vec<i64> {
    reply["messages"]
        .as_array()
        .map(|list| list.iter().filter_map(|m| m["seq"].as_i64()).collect())
        .unwrap_or_default()
}

/// The `context` op: a bounded window around a seq, oldest first, with
/// sync's access rule and errors; it never moves a read marker, leaves out
/// deleted and expired messages, and stops with the access.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_windows_follow_sync_access_and_bounds() -> Result<()> {
    let (_temp, dir, ada, vault) = bounded(async {
        let (temp, host, owner, s) = owned_host(None).await?;
        let vault = acct(&owner, &s, json!({"op": "create_channel", "name": "vault", "kind": "text", "private": true}))
            .await?["channel_id"]
            .as_i64()
            .context("channel")?;
        let crew = acct(&owner, &s, json!({"op": "create_role", "name": "crew"})).await?["role_id"]
            .as_i64()
            .context("role")?;
        acct(&owner, &s, json!({"op": "set_channel_overrides", "channel_id": vault, "target_type": "role", "target_id": crew, "allow": ["view_channels"], "deny": []})).await?;
        let (ada, ada_id) = new_member(&host, &owner, &s, "Ada").await?;
        let (bo, bo_id) = new_member(&host, &owner, &s, "Bo").await?;
        let (cy, cy_id) = new_member(&host, &owner, &s, "Cy").await?;
        for id in [ada_id, cy_id] {
            acct(&owner, &s, json!({"op": "assign_role", "role_id": crew, "member_id": id})).await?;
        }
        let c = Client::connect(&host).await?;
        for i in 1..=40 {
            send(&c, &ada, vault, &format!("v{i}"), &format!("vault line {i}")).await?;
        }

        let window = ok(context(&c, &ada, json!({"channel_id": vault, "seq": 20})).await?);
        assert_eq!(seqs(&window), (5..=35).collect::<Vec<_>>(), "15 on each side by default");
        assert_eq!(window["retention_secs"], Value::Null, "kept indefinitely");
        assert_eq!((window["channel_id"].as_i64(), window["seq"].as_i64()), (Some(vault), Some(20)));
        assert_eq!(window["messages"][15]["body"], "vault line 20");
        assert_eq!(window["messages"][15]["author_id"], ada_id);
        let window = ok(context(&c, &ada, json!({"channel_id": vault, "seq": 20, "before": 2, "after": 3})).await?);
        assert_eq!(seqs(&window), vec![18, 19, 20, 21, 22, 23]);
        let window = ok(context(&c, &ada, json!({"channel_id": vault, "seq": 20, "before": 0, "after": 0})).await?);
        assert_eq!(seqs(&window), vec![20]);
        assert_eq!(seqs(&ok(context(&c, &ada, json!({"channel_id": vault, "seq": 1})).await?)), (1..=16).collect::<Vec<_>>());
        assert_eq!(seqs(&ok(context(&c, &ada, json!({"channel_id": vault, "seq": 40, "after": 25})).await?)), (25..=40).collect::<Vec<_>>());
        assert_eq!(seqs(&ok(context(&c, &ada, json!({"channel_id": vault, "seq": 99, "before": 2})).await?)), vec![39, 40]);
        let widest = ok(context(&c, &ada, json!({"channel_id": vault, "seq": 20, "before": 25, "after": 25})).await?);
        assert_eq!(seqs(&widest), (1..=40).collect::<Vec<_>>());
        for bad in [
            json!({"channel_id": vault, "seq": 20, "before": 26}),
            json!({"channel_id": vault, "seq": 20, "after": 26}),
            json!({"channel_id": vault, "seq": 0}),
            json!({"channel_id": vault, "seq": -1}),
        ] {
            denied(&context(&c, &ada, bad).await?, "invalid_input");
        }

        // Reading a window moves no read marker.
        let marker = |who: String| {
            let c = &c;
            async move { Ok::<_, anyhow::Error>(ok(c.call(Some(&who), "history", json!({"op": "read_state", "channel_ids": [vault]})).await?)["read"].clone()).map(|mut read| {
                // `sampled_ms` is when the host read the state (WP4), not part of the marker.
                for row in read.as_array_mut().into_iter().flatten() {
                    row.as_object_mut().map(|o| o.remove("sampled_ms"));
                }
                read
            }) }
        };
        let before = marker(cy.clone()).await?;
        for seq in [1, 20, 40] {
            ok(context(&c, &cy, json!({"channel_id": vault, "seq": seq, "before": 25, "after": 25})).await?);
        }
        assert_eq!(marker(cy.clone()).await?, before, "the read marker stays");

        // Sync's access rule and its errors: no role, another pair's DM, a
        // channel that does not exist.
        let dm = ok(c.call(Some(&ada), "account", json!({"op": "open_dm", "member_id": bo_id})).await?)["channel_id"]
            .as_i64()
            .context("dm")?;
        send(&c, &bo, dm, "d1", "between Ada and Bo").await?;
        assert_eq!(seqs(&ok(context(&c, &bo, json!({"channel_id": dm, "seq": 1})).await?)), vec![1]);
        for (who, channel) in [(&bo, vault), (&cy, dm), (&bo, 999_999)] {
            let got = context(&c, who, json!({"channel_id": channel, "seq": 1})).await?;
            let sync = c.call(Some(who), "history", json!({"op": "sync", "channel_id": channel})).await?;
            assert_eq!(got["ok"], false, "{channel}: {got}");
            assert_eq!(got["error"], sync["error"], "{channel}: the same answer as sync");
        }
        denied(&c.call(None, "history", json!({"op": "context", "channel_id": vault, "seq": 1})).await?, "unauthenticated");

        // A deleted message leaves its place empty.
        ok(c.call(Some(&ada), "history", json!({"op": "delete_message", "channel_id": vault, "message_id": window["messages"][0]["message_id"]})).await?);
        let around = ok(context(&c, &ada, json!({"channel_id": vault, "seq": 20, "before": 1, "after": 1})).await?);
        assert_eq!(seqs(&around), vec![19, 21]);

        // Losing the role ends it at once.
        acct(&owner, &s, json!({"op": "unassign_role", "role_id": crew, "member_id": cy_id})).await?;
        denied(&context(&c, &cy, json!({"channel_id": vault, "seq": 20})).await?, "forbidden");

        c.close();
        owner.close();
        let dir = host.dir.clone();
        host.stop().await?;
        Ok((temp, dir, ada, vault))
    })
    .await?;

    // Expired messages are left out, as sync leaves them out.
    let mut db = product::open_store(&dir, false)?;
    db.execute("UPDATE history_config SET retention_secs = 3600 WHERE id = 1", [])?;
    db.execute(
        "UPDATE history_messages SET created_at_ms = created_at_ms - 7200000 WHERE channel_id = ?1 AND seq <= 10",
        [vault],
    )?;
    let cmd = |seq: i64| -> Result<history::Command> {
        Ok(serde_json::from_value(json!({"op": "context", "channel_id": vault, "seq": seq, "before": 5, "after": 2}))?)
    };
    let window = history::execute(&mut db, Some(&ada), cmd(12)?)?;
    assert_eq!(seqs(&window), vec![11, 12, 13, 14]);
    // With the host's clock and retention, so the client lets the window's
    // rows expire on time (as sync pages carry them).
    assert_eq!(window["retention_secs"], 3600);
    assert!(window["server_time_ms"].as_i64().is_some_and(|t| t > 0), "{window}");
    let found = history::execute(&mut db, Some(&ada), serde_json::from_value(json!({"op": "search", "text": "vault"}))?)?;
    assert_eq!(found["retention_secs"], 3600);
    assert!(found["server_time_ms"].as_i64().is_some_and(|t| t > 0), "{found}");
    let window = history::execute(&mut db, Some(&ada), cmd(9)?)?;
    assert_eq!(seqs(&window), vec![11], "only what is still kept");
    Ok(())
}

// ------------------------------------------------------------ summary
//
// Each result's `summary` (WP5 host contract, review rounds 11 and 20):
// counts of what the message shows, read with `mentions::visible`, and
// whether the excerpt's first mark is in a fenced code block.

/// Stage an upload of four bytes in `channel`: its id.
async fn staged(c: &Client, s: &str, channel: i64, name: &str, content_type: &str, inline: bool) -> Result<Value> {
    let mut start = json!({"op": "start_upload", "channel_id": channel, "filename": name, "content_type": content_type,
                           "size_bytes": 4, "inline": inline});
    if inline {
        start["width"] = json!(1);
        start["height"] = json!(1);
    }
    let id = ok(c.call(Some(s), "history", start).await?)["upload_id"].clone();
    ok(c.call(Some(s), "history", json!({"op": "upload_chunk", "channel_id": channel, "upload_id": id, "data_b64": "QUJDRA==", "offset": 0})).await?);
    Ok(id)
}

/// Send `body` with `files` (name, content type, inline) attached.
async fn send_with(c: &Client, s: &str, channel: i64, id: &str, body: &str, files: &[(&str, &str, bool)]) -> Result<Value> {
    let mut uploads = Vec::new();
    for (name, content_type, inline) in files {
        uploads.push(staged(c, s, channel, name, content_type, *inline).await?);
    }
    Ok(ok(c
        .call(
            Some(s),
            "history",
            json!({"op": "send_message", "channel_id": channel, "client_message_id": id, "body": body, "upload_ids": uploads}),
        )
        .await?)["message"]
        .clone())
}

/// The summary of the newest result for `text`.
async fn summary_for(c: &Client, s: &str, text: &str) -> Result<Value> {
    let reply = find(c, s, json!({"text": text})).await?;
    let result = reply["results"].as_array().and_then(|r| r.first()).with_context(|| format!("{text}: no result"))?;
    Ok(result["summary"].clone())
}

/// The summary with every field, from (code blocks, lines), (images, name),
/// (files, name), (links, host) and the first mark's place.
fn want(code: (u64, u64), images: (u64, Option<&str>), files: (u64, Option<&str>), links: (u64, Option<&str>), in_code: bool) -> Value {
    json!({
        "code_blocks": code.0, "code_lines": code.1,
        "images": images.0, "image_name": images.1,
        "files": files.0, "file_name": files.1,
        "links": links.0, "link_host": links.1,
        "first_mark_in_code": in_code,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn summaries_count_what_the_message_shows() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, s) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let c = Client::connect(&host).await?;
        let none = (0, None);
        // (word searched, body, attachments, expected summary).
        let long_name = format!("{}a.txt", "é".repeat(125));
        assert_eq!(long_name.len(), 255, "the longest name a host accepts");
        // (word, body, attachments as (name, type, spoiler), expected summary).
        type Case<'a> = (&'a str, String, Vec<(&'a str, &'a str, bool)>, Value);
        let cases: Vec<Case> = vec![
            // Code blocks.
            ("quotedblock", "quotedblock\n> intro\n> ```rust\n> let a = 1;\n> let b = 2;\n> ```".into(), vec![],
                want((1, 2), none, none, none, false)),
            ("spoiledblock", "spoiledblock\n||\n```\nsecret one\nsecret two\n```\n||".into(), vec![],
                want((0, 0), none, none, none, false)),
            ("unclosedblock", "unclosedblock ||rest\n```\nsecret\n```".into(), vec![],
                want((0, 0), none, none, none, false)),
            ("trailingblock", "trailingblock\n```\none\ntwo\n\n\n```".into(), vec![],
                want((1, 2), none, none, none, false)),
            ("emptyblock", "emptyblock\n```\n```".into(), vec![],
                want((1, 1), none, none, none, false)),
            ("blankblock", "blankblock\n```\n\n\n```".into(), vec![],
                want((1, 1), none, none, none, false)),
            ("severalblocks", "severalblocks\n```\na\n```\nbetween\n```py\nb\nc\n```\n```one line```".into(), vec![],
                want((3, 4), none, none, none, false)),
            ("inlinecode", "inlinecode `not a block`".into(), vec![],
                want((0, 0), none, none, none, false)),
            // Attachments: one and several of each kind.
            ("oneimage", "oneimage".into(), vec![("frame.png", "image/png", true)],
                want((0, 0), (1, Some("frame.png")), none, none, false)),
            ("imagenotinline", "imagenotinline".into(), vec![("shot.jpg", "image/jpeg", false)],
                want((0, 0), (1, Some("shot.jpg")), none, none, false)),
            ("twoimages", "twoimages".into(), vec![("a.png", "image/png", true), ("b.jpg", "image/jpeg", false)],
                want((0, 0), (2, None), none, none, false)),
            ("onefile", "onefile".into(), vec![("log.txt", "text/plain", false)],
                want((0, 0), none, (1, Some("log.txt")), none, false)),
            ("threefiles", "threefiles".into(), vec![("a.txt", "text/plain", false), ("b.zip", "application/zip", false), ("c.pdf", "application/pdf", false)],
                want((0, 0), none, (3, None), none, false)),
            ("mixedfiles", "mixedfiles".into(), vec![("a.png", "image/png", true), ("b.txt", "text/plain", false), ("c.gif", "image/gif", true)],
                want((0, 0), (2, None), (1, Some("b.txt")), none, false)),
            ("longname", "longname".into(), vec![(long_name.as_str(), "text/plain", false)],
                want((0, 0), none, (1, Some(long_name.as_str())), none, false)),
            // Links: what shows, never in code or a spoiler.
            ("onelink", "onelink see https://github.com/noise/pull/7.".into(), vec![],
                want((0, 0), none, none, (1, Some("github.com")), false)),
            ("autolink", "autolink <https://Example.COM:8443/x>".into(), vec![],
                want((0, 0), none, none, (1, Some("example.com:8443")), false)),
            ("twolinks", "twolinks https://a.example/ and <https://b.example/>".into(), vec![],
                want((0, 0), none, none, (2, None), false)),
            ("codelink", "codelink `https://a.example/`\n```\nhttps://b.example/\n```".into(), vec![],
                want((1, 1), none, none, none, false)),
            ("spoiledlink", "spoiledlink ||https://a.example/|| and ||<https://b.example/>||".into(), vec![],
                want((0, 0), none, none, none, false)),
            ("quotedlink", "quotedlink\n> https://c.example/x ||https://d.example/||".into(), vec![],
                want((0, 0), none, none, (1, Some("c.example")), false)),
        ];
        for (i, (_, body, files, _)) in cases.iter().enumerate() {
            send_with(&c, &s, general, &format!("sum{i}"), body, files).await?;
        }
        for (word, body, _, expected) in &cases {
            assert_eq!(&summary_for(&c, &s, word).await?, expected, "{word}: {body:?}");
        }

        // An edit that conceals a block changes the summary with the next
        // search, like the excerpt.
        let posted = send(&c, &s, general, "edit", "editedblock\n```\nshown\n```").await?;
        assert_eq!(summary_for(&c, &s, "editedblock").await?, want((1, 1), none, none, none, false));
        let id = posted["message_id"].as_i64().context("id")?;
        ok(c.call(Some(&s), "history", json!({"op": "edit_message", "channel_id": general, "message_id": id,
                                               "body": "editedblock\n||\n```\nshown\n```\n||"})).await?);
        assert_eq!(summary_for(&c, &s, "editedblock").await?, want((0, 0), none, none, none, false));

        c.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// A name past the limit is cut on a character boundary (the host refuses
/// longer upload names, so this is the function itself).
#[test]
fn summary_names_are_cut_on_a_character_boundary() {
    let long = format!("a{}", "中".repeat(200));
    let files = [
        search::Attached { filename: &long, content_type: "image/png", inline: true },
        search::Attached { filename: &long, content_type: "text/plain", inline: false },
    ];
    let s = search::summary("x", None, &files);
    for key in ["image_name", "file_name"] {
        let name = s[key].as_str().expect(key);
        assert!(name.len() <= search::SUMMARY_NAME_MAX_BYTES, "{key}: {}", name.len());
        assert_eq!(name.len(), 1 + 3 * 84, "{key}: as many whole characters as fit");
        assert!(long.starts_with(name), "{key}");
    }
    // A link's host is never cut: the whole host and its port, however
    // long (Sol's review, case 2: 258 bytes).
    let host = [63, 63, 63, 61].map(|n| "a".repeat(n)).join(".") + ":8443";
    assert_eq!(host.len(), 258);
    let s = search::summary(&format!("see https://{host}/"), None, &[]);
    assert_eq!(s["links"], 1);
    assert_eq!(s["link_host"], json!(host));
    let long = vec!["b".repeat(63); 5].join(".");
    let s = search::summary(&format!("see <https://{long}/x>"), None, &[]);
    assert_eq!(s["link_host"], json!(long));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_mark_in_code_follows_the_excerpts_first_mark() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, s) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let c = Client::connect(&host).await?;
        let prose = "lorem ipsum dolor sit amet ".repeat(20);
        // (word, body, whether the first mark is in a fenced block).
        let cases: Vec<(&str, String, bool)> = vec![
            ("fencedword", "see below\n```\nlet fencedword = 1;\n```".into(), true),
            ("proseword", "a proseword here\n```\nnothing\n```".into(), false),
            ("onelineword", "```onelineword()```".into(), true),
            ("inlineword", "run `inlineword --now` first".into(), false),
            ("quotedword", "> ```\n> quotedword\n> ```".into(), true),
            ("firstprose", "firstprose then\n```\nfirstprose again\n```".into(), false),
            ("firstcode", "```\nfirstcode\n```\nthen firstcode in prose".into(), true),
            // Far into a long message: the excerpt starts with an ellipsis.
            ("farcode", format!("{prose}\n```\n{prose} farcode {prose}\n```\n{prose}"), true),
            ("farprose", format!("```\n{prose}\n```\n{prose} farprose {prose}"), false),
            // The same words in prose and in code: the excerpt's own run.
            ("twinword", format!("{prose}\n```\n{prose}\n```\n{prose} twinword"), false),
            ("spoiledcode", "spoiledcode ||\n```\nspoiledcode\n```".into(), false),
            // Sol's review, case 1: the excerpt's text also ends earlier
            // inside a longer word (`needle` in `needlesuffix`, prose); the
            // only hit is in the fence.
            ("needle", {
                let run = format!("{}needle", "intro ".repeat(23));
                format!("{run}suffix {}\n```\n{run}\n```", "padding ".repeat(30))
            }, true),
            // The same 30 words in prose and then in a fence that starts a
            // sentence: FTS5's sentence-start bonus takes the later copy.
            ("bonusword", {
                let copy = (0..30).map(|i| if i == 5 { "bonusword".to_owned() } else { format!("w{i}") }).collect::<Vec<_>>().join(" ");
                format!("{}, {copy} end.\n```\n{copy}\n```", "lead ".repeat(30).trim_end())
            }, true),
            // And the reverse: the first copy in a fence, the later one in
            // prose that starts a sentence.
            ("bonusprose", {
                let copy = (0..30).map(|i| if i == 5 { "bonusprose".to_owned() } else { format!("v{i}") }).collect::<Vec<_>>().join(" ");
                format!("{}, \n```\n{copy}\n```\nend. {copy}", "lead ".repeat(30).trim_end())
            }, false),
        ];
        for (i, (_, body, _)) in cases.iter().enumerate() {
            send(&c, &s, general, &format!("mark{i}"), body).await?;
        }
        for (word, body, in_code) in &cases {
            // Whole words (a trailing space): `needle` must not match
            // `needlesuffix` as a prefix would.
            let reply = find(&c, &s, json!({"text": format!("{word} ")})).await?;
            let result = &reply["results"][0];
            assert_eq!(marks(result).first().map(String::as_str), Some(*word), "{word}: {}", result["excerpt"]);
            assert_eq!(result["summary"]["first_mark_in_code"], json!(in_code), "{word}: {body:.80?} {}", result["excerpt"]);
            if word.starts_with("far") || ["twinword", "needle", "bonusword", "bonusprose"].contains(word) {
                let lead = result["excerpt"][0].as_str().unwrap_or_default();
                assert!(lead.starts_with('…'), "{word}: the excerpt starts past the first token: {lead:?}");
            }
        }
        // Prefix matches mark too.
        let reply = find(&c, &s, json!({"text": "fencedwo"})).await?;
        assert_eq!(reply["results"][0]["summary"]["first_mark_in_code"], true);
        // No mark (a filter-only search): false, also for a message all code.
        let reply = find(&c, &s, json!({"in_channel": general, "limit": 50})).await?;
        let results = reply["results"].as_array().context("results")?;
        assert_eq!(results.len(), cases.len());
        for result in results {
            assert_eq!(result["excerpt"].as_array().map(Vec::len), Some(1));
            assert_eq!(result["summary"]["first_mark_in_code"], false, "{}", result["excerpt"]);
        }
        // Unit level: no snippet mark, no code.
        assert_eq!(search::summary("```\nx\n```", None, &[])["first_mark_in_code"], false);

        c.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// The summary counts toward the response limit: a page of the largest
/// summaries stops where the field takes it past the limit (without the
/// field the same results would all fit), and the cursor resumes after the
/// last result sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_page_budget_counts_the_summary() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, s) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let c = Client::connect(&host).await?;
        // Names of 255 bytes that JSON escapes to twice that, a host of
        // 255 bytes, and an excerpt of control characters (6 bytes each in
        // JSON) between the words.
        let quoted = "\"".repeat(255);
        let backslashed = format!("{}.png", "'".repeat(251));
        let host_name = format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(63));
        assert_eq!(host_name.len(), 255);
        let filler = "\u{3}".repeat(60);
        let total = 50;
        for i in 0..total {
            let body = format!("https://{host_name}/ {}", format!("budgetword{filler}").repeat(5));
            send_with(&c, &s, general, &format!("b{i}"), &body, &[(backslashed.as_str(), "image/png", true), (quoted.as_str(), "text/plain", false)]).await?;
        }
        let page = c.call(Some(&s), "history", json!({"op": "search", "text": "budgetword", "limit": 50})).await?;
        assert_eq!(page["ok"], true, "{page:.200}");
        let size = serde_json::to_vec(&page["result"])?.len();
        assert!(size <= history::MAX_RESPONSE_JSON_BYTES, "{size}");
        let first = page["result"]["results"].as_array().context("results")?.clone();
        assert!(first.len() < total, "the page stops early: {}", first.len());
        assert_eq!(page["result"]["cursor"], first.last().context("a result")?["message_id"], "resumes after the last sent");
        let mut all = first.clone();
        let mut cursor = page["result"]["cursor"].clone();
        while !cursor.is_null() {
            let next = find(&c, &s, json!({"text": "budgetword", "limit": 50, "cursor": cursor})).await?;
            all.extend(next["results"].as_array().context("results")?.iter().cloned());
            cursor = next["cursor"].clone();
        }
        assert_eq!(all.len(), total, "every result once across pages");
        for r in &all {
            assert_eq!(r["summary"]["link_host"], json!(host_name));
            assert_eq!(r["summary"]["file_name"], json!(quoted));
            assert_eq!(r["summary"]["image_name"], json!(backslashed));
            let bytes = serde_json::to_vec(&r["summary"])?.len();
            assert!(bytes > 1_000, "a large summary: {bytes}");
        }
        // Without the field the whole first request would have fit.
        let bare: usize = all
            .iter()
            .map(|r| {
                let mut r = r.clone();
                r.as_object_mut().unwrap().remove("summary");
                serde_json::to_vec(&r).unwrap().len() + 1
            })
            .sum();
        assert!(bare + 512 < history::MAX_RESPONSE_JSON_BYTES, "{bare}");

        c.close();
        owner.close();
        host.stop().await
    })
    .await
}

/// WP6 with WP5: a main-feed result's context window holds main-feed
/// messages only (a thread's replies never take its slots, so they never
/// reach the feed and never push its real neighbours out); a reply's window
/// is its own thread, its root included, so the result opens there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_keeps_to_the_conversation_its_message_is_in() -> Result<()> {
    bounded(async {
        let (_temp, host, owner, s) = owned_host(None).await?;
        let general = accounts::GENERAL_TEXT;
        let c = Client::connect(&host).await?;
        let seq_of = |m: &Value| m["seq"].as_i64().context("seq");
        let root = seq_of(&send(&c, &s, general, "root", "thread root").await?)?;
        for i in 0..3 {
            send(&c, &s, general, &format!("early{i}"), &format!("early {i}")).await?;
        }
        let hit = seq_of(&send(&c, &s, general, "hit", "the hit").await?)?;
        let mut replies = Vec::new();
        for i in 0..20 {
            let sent = ok(c
                .call(
                    Some(&s),
                    "history",
                    json!({"op": "send_message", "channel_id": general, "client_message_id": format!("r{i}"),
                        "body": format!("reply {i}"), "thread_root_seq": root}),
                )
                .await?);
            replies.push(seq_of(&sent["message"])?);
        }
        for i in 0..3 {
            send(&c, &s, general, &format!("late{i}"), &format!("late {i}")).await?;
        }
        let all = ok(c.call(Some(&s), "history", json!({"op": "sync", "channel_id": general})).await?);
        let main: Vec<i64> = all["messages"]
            .as_array()
            .context("messages")?
            .iter()
            .filter(|m| m["thread_root_seq"].is_null())
            .filter_map(|m| m["seq"].as_i64())
            .collect();
        let at = main.iter().position(|&x| x == hit).context("hit in feed")?;

        // A main-feed hit: its main-feed neighbours on both sides, the
        // replies between them left out (they would have filled `after`).
        let window = ok(context(&c, &s, json!({"channel_id": general, "seq": hit, "before": 5, "after": 5})).await?);
        let rows = window["messages"].as_array().context("messages")?;
        assert!(rows.iter().all(|m| m["thread_root_seq"].is_null()), "no reply in a main-feed window: {window}");
        let want: Vec<i64> = main[at.saturating_sub(5)..(at + 6).min(main.len())].to_vec();
        assert_eq!(seqs(&window), want, "the hit's main-feed neighbours");
        assert!(seqs(&window).iter().filter(|&&x| x > hit).count() == 3, "every later main-feed message");

        // A reply hit: its thread (root first), never the main feed.
        let reply = replies[10];
        let window = ok(context(&c, &s, json!({"channel_id": general, "seq": reply, "before": 3, "after": 3})).await?);
        let mut want = vec![root];
        want.extend_from_slice(&replies[7..=13]);
        assert_eq!(seqs(&window), want, "the reply's thread: {window}");
        for m in window["messages"].as_array().context("messages")? {
            if m["seq"] != root {
                assert_eq!(m["thread_root_seq"], root, "{m}");
            }
        }
        owner.close();
        host.stop().await
    })
    .await
}

/// rc.5 P6: the search leaves the channel restriction out when every
/// channel holding messages is readable, excludes a few unreadable ones
/// with `NOT`, and lists the readable ones past 16 unreadable. In each form
/// a member finds only what they can read, matches only in unreadable
/// channels (more of them than the scan budget) answer exactly as no match,
/// and a readable match past them is still found on the first page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_channel_restriction_keeps_unreadable_matches_out() -> Result<()> {
    let general = accounts::GENERAL_TEXT;
    let (_temp, dir, reader, owner_id, vault, others) = bounded(async {
        let (temp, host, owner, s) = owned_host(None).await?;
        let (reader, _) = new_member(&host, &owner, &s, "Reader").await?;
        let mut private = Vec::new();
        for i in 0..18 {
            private.push(
                acct(&owner, &s, json!({"op": "create_channel", "name": format!("p{i}"), "kind": "text", "private": true}))
                    .await?["channel_id"]
                    .as_i64()
                    .context("channel")?,
            );
        }
        let c = Client::connect(&host).await?;
        let owner_id = send(&c, &s, general, "g", "orchid in general").await?["author_id"]
            .as_i64()
            .context("author")?;
        c.close();
        owner.close();
        let dir = host.dir.clone();
        host.stop().await?;
        Ok((temp, dir, reader, owner_id, private[0], private[1..].to_vec()))
    })
    .await?;
    let mut db = product::open_store(&dir, false)?;
    let bulk = |db: &mut rusqlite::Connection, channel: i64, n: i64, body: &str, tag: &str| -> Result<()> {
        let tx = db.transaction()?;
        tx.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO history_messages (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms)
             SELECT ?2, 1000 + i, ?3, ?5 || i, '', ?4 || ' ' || i, 20, 1700000000000 + i FROM n",
            rusqlite::params![n, channel, owner_id, body, tag],
        )?;
        tx.execute(
            "INSERT INTO history_search (rowid, body, scope)
             SELECT id, body, 'all c' || channel_id || ' a' || author_id FROM history_messages
             WHERE client_message_id LIKE ?1 || '%'",
            [tag],
        )?;
        tx.commit()?;
        Ok(())
    };
    let run = |db: &mut rusqlite::Connection, q: Value| -> Result<Value> {
        let mut reply = history::execute(db, Some(&reader), search_cmd(q)?)?;
        reply.as_object_mut().map(|o| o.remove("server_time_ms"));
        Ok(reply)
    };
    let nothing = json!({"results": [], "cursor": null, "indexing": false, "retention_secs": null});
    let check = |db: &mut rusqlite::Connection, form: &str| -> Result<()> {
        for q in [
            json!({"text": "vaultword"}),
            json!({"text": "vaultw"}),
            json!({"text": "vaultword", "order": "oldest"}),
            json!({"text": "vaultword", "after_ms": 0}),
        ] {
            assert_eq!(run(db, q.clone())?, nothing, "{form}: {q}");
        }
        let reply = run(db, json!({"text": "orchid"}))?;
        let found = hits(&reply);
        assert!(!found.is_empty(), "{form}: {reply}");
        assert!(found.iter().all(|(c, _)| *c == general), "{form}: {reply}");
        assert_eq!(reply["cursor"], Value::Null, "{form}");
        Ok(())
    };

    // Readable channels only hold messages: nothing to restrict.
    bulk(&mut db, general, 3_000, "filler", "fill-")?;
    check(&mut db, "no restriction")?;
    // One unreadable channel, more matches in it than the scan budget.
    bulk(&mut db, vault, 2_500, "vaultword orchid", "vault-")?;
    check(&mut db, "one excluded")?;
    // Past 16 unreadable channels: the readable ones are listed.
    for (i, &channel) in others.iter().enumerate() {
        bulk(&mut db, channel, 1, "vaultword orchid", &format!("other{i}-"))?;
    }
    check(&mut db, "listed")?;
    // A readable match newer than all of them is the first result.
    history::execute(
        &mut db,
        Some(&reader),
        serde_json::from_value(json!({"op": "send_message", "channel_id": general, "client_message_id": "late", "body": "orchid late"}))?,
    )?;
    let reply = run(&mut db, json!({"text": "orchid", "limit": 1}))?;
    assert_eq!(reply["results"][0]["channel_id"], general, "{reply}");
    Ok(())
}
