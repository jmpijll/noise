use super::*;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ORIGIN: &str = "https://noise.example.com";
const UA: &str =
    "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";

fn token(c: char) -> String {
    c.to_string().repeat(43)
}
fn hash(c: char) -> Vec<u8> {
    accounts::session_token_hash(&token(c))
}

fn seed(db: &Db) -> Result<()> {
    db.execute_batch(
        "INSERT INTO members(id,display_name,rank,joined_at)
          VALUES(10,'River','owner',0),(11,'Sky','member',0),(12,'Cloud','member',0);
         INSERT INTO channels(id,name,kind,private) VALUES(3,'peer','text',1);
         INSERT INTO dm_channels VALUES(3,10,11);
         INSERT INTO server_profile(id,name) VALUES(1,'Garden');",
    )?;
    for (c, id) in [('a', 10), ('b', 11), ('c', 11), ('d', 12)] {
        db.execute("INSERT INTO sessions VALUES(?1,?2,0)", params![hash(c), id])?;
    }
    Ok(())
}

fn registration(key: &str, n: usize) -> Value {
    json!({"op":"subscribe","public_key":key,"endpoint":format!("https://web.push.apple.com/Q{n}"),"p256dh":UA,"auth":AUTH})
}

fn register(db: &Db, service: &Service, c: char, n: usize) -> Result<String> {
    let tx = db.unchecked_transaction()?;
    let key = &service.identity.public;
    let member = accounts::authenticate(&tx, &token(c))?;
    let reply = subscribe(
        &tx,
        member,
        &hash(c),
        key,
        serde_json::from_value(registration(key, n))?,
    )?;
    tx.commit()?;
    Ok(reply["binding"].as_str().unwrap().to_owned())
}

fn fixture() -> Result<(Db, Arc<Service>, String)> {
    let dir = tempfile::tempdir()?;
    let db = Db::open_in_memory()?;
    super::super::db::migrate(&db)?;
    seed(&db)?;
    let (service, _) = start(dir.path(), &[ORIGIN.into()], &PresenceHooks::default());
    let service = service.unwrap();
    let binding = register(&db, &service, 'b', 0)?;
    Ok((db, service, binding))
}

fn send(db: &mut Db, channel: i64, id: &str, text: &str) -> Result<Job> {
    let command = serde_json::from_value(
        json!({"op":"send_message","channel_id":channel,"client_message_id":id,"body":text}),
    )?;
    let result = history::execute(db, Some(&token('a')), command)?;
    Ok(Job::Message(
        result["message"]["message_id"].as_i64().unwrap(),
    ))
}

fn batch(db: &Db, jobs: Vec<Job>) -> Result<Vec<delivery::Candidate>> {
    delivery::batch(
        db,
        &mut jobs.into_iter().map(Into::into).collect(),
        [256; 4],
    )
}

fn one(db: &Db, jobs: Vec<Job>) -> Result<delivery::Pending> {
    let mut batch = batch(db, jobs)?;
    ensure!(
        batch.len() == 1,
        "expected one pending delivery, got {}",
        batch.len()
    );
    Ok(batch.pop().unwrap().item)
}

fn payload(db: &Db, service: &Service, item: delivery::Pending) -> Result<Value> {
    let (device, notice) = delivery::snapshot(db, service, item, now_ms(), |_, _| Ok(false))?;
    let mut fields = notice.fields();
    fields["binding"] = json!(device.binding);
    Ok(fields)
}

#[test]
fn no_https_means_no_offer_and_no_dispatcher() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let local: Vec<String> = [
        "https://127.0.0.1",
        "https://[::1]",
        "https://192.168.1.10:8443",
        "https://100.64.1.2",
        "https://noise",
        "https://noise.local",
        "https://home.lan",
        "https://noise.home.arpa",
        "https://noise.internal",
        "https://localhost",
        "https://noise.localhost",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let mut mixed = local.clone();
    mixed.push(ORIGIN.to_owned());
    assert_eq!(transport::contact(&mixed), Some(ORIGIN));
    assert_eq!(
        transport::contact(&["https://8.8.8.8".to_owned()]),
        Some("https://8.8.8.8")
    );
    for origins in [vec![], vec!["http://example.test".into()], local] {
        let (service, queue) = start(dir.path(), &origins, &PresenceHooks::default());
        assert!(service.is_none() && queue.is_none());
        assert!(!dir.path().join("vapid.der").exists());
    }
    Ok(())
}

#[test]
fn subscription_cap_belongs_to_the_member_and_edits_to_the_session() -> Result<()> {
    let (db, service, binding) = fixture()?;
    let key = &service.identity.public;
    assert_eq!(remove(&db, &hash('c'), &binding)?, 0);
    assert!(register(&db, &service, 'c', 0).is_err());
    assert!(register(&db, &service, 'd', 0).is_err());
    for n in 1..8 {
        register(&db, &service, 'c', n)?;
    }
    assert!(register(&db, &service, 'b', 8).is_err());
    register(&db, &service, 'd', 8)?;
    let mut rotated = registration(key, 9);
    rotated["previous"] = json!(binding);
    assert!(
        subscribe(
            &db,
            11,
            &hash('c'),
            key,
            serde_json::from_value(rotated.clone())?
        )
        .is_err()
    );
    assert!(valid_binding(&db, &binding, key)?);
    let address = || {
        db.query_row(
            "SELECT id,endpoint FROM push_subscriptions WHERE binding=?1",
            [&binding],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
    };
    let (old_id, _) = address()?;
    for _ in 0..2 {
        let next = subscribe(
            &db,
            11,
            &hash('b'),
            key,
            serde_json::from_value(rotated.clone())?,
        )?;
        assert_eq!(next["binding"], binding);
        assert_eq!(address()?.1, rotated["endpoint"]);
    }
    assert_ne!(old_id, address()?.0);
    delivery::retire(&db, old_id)?;
    assert!(valid_binding(&db, &binding, key)?);
    assert!(!valid_binding(&db, &binding, "other")?);
    Ok(())
}

#[test]
fn first_enrollment_retries_belong_to_one_installation_and_session() -> Result<()> {
    let (db, service, _) = fixture()?;
    let key = &service.identity.public;
    let id = URL_SAFE_NO_PAD.encode([7; 32]);
    let enroll = |owner, n, enrollment: &str| -> Result<Value> {
        let tx = db.unchecked_transaction()?;
        let mut command = registration(key, n);
        command["enrollment"] = json!(enrollment);
        let reply = subscribe(&tx, 11, &hash(owner), key, serde_json::from_value(command)?)?;
        tx.commit()?;
        Ok(reply)
    };
    assert!(enroll('b', 1, "invalid").is_err());
    for n in 1..=10 {
        assert_eq!(enroll('b', n, &id)?["binding"], id);
    }
    assert!(enroll('c', 11, &id).is_err());
    assert!(valid_binding(&db, &id, key)?);
    db.execute("DELETE FROM push_subscriptions WHERE binding=?1", [&id])?;
    assert!(enroll('c', 11, &id).is_err());
    assert_eq!(enroll('b', 12, &id)?["binding"], id);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM push_consents", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    assert_eq!(remove(&db, &hash('b'), &id)?, 1);
    Ok(())
}

#[test]
fn invalid_keys_and_hosts_are_refused_before_storage() -> Result<()> {
    let (db, service, _) = fixture()?;
    let key = &service.identity.public;
    for (field, bad) in [
        ("auth", "invalid".into()),
        ("p256dh", URL_SAFE_NO_PAD.encode([0; 65])),
        ("endpoint", "https://127.0.0.1/".into()),
        ("public_key", "old".into()),
    ] {
        let mut command = registration(key, 1);
        command[field] = json!(bad);
        assert!(subscribe(&db, 11, &hash('b'), key, serde_json::from_value(command)?).is_err());
    }
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM push_subscriptions", [], |r| r
            .get::<_, usize>(0))?,
        1
    );
    Ok(())
}

#[test]
fn guest_sign_out_kick_ban_and_password_revoke() -> Result<()> {
    for op in ["sign_out", "kick_member", "ban_member", "password", "reset"] {
        let (mut db, service, binding) = fixture()?;
        let key = &service.identity.public;
        assert!(valid_binding(&db, &binding, key)?);
        if matches!(op, "password" | "reset") {
            db.execute("INSERT INTO accounts VALUES(11,'sky','old',x'00')", [])?;
            let other = register(&db, &service, 'c', 1)?;
            db.execute(
                "UPDATE accounts SET password_hash='changed' WHERE member_id=11",
                [],
            )?;
            if op == "reset" {
                db.execute("DELETE FROM sessions WHERE member_id=11", [])?;
            }
            assert!(!valid_binding(&db, &other, key)?);
        } else if op == "sign_out" {
            accounts::execute(&mut db, Some(&token('b')), accounts::Command::SignOut)?;
        } else {
            let cmd = serde_json::from_value(json!({"op":op,"member_id":11}))?;
            accounts::execute(&mut db, Some(&token('a')), cmd)?;
        }
        assert!(!valid_binding(&db, &binding, key)?);
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM push_subscriptions", [], |r| r
                .get::<_, usize>(0))?,
            0
        );
    }
    Ok(())
}

#[test]
fn focused_input_has_a_short_lease_idle_polling_and_expired_sessions_do_not() -> Result<()> {
    let (db, service, _) = fixture()?;
    let time = Instant::now();
    db.execute(
        "INSERT INTO workspace_presence(token_hash,client_id,seen_at) VALUES(?1,'desktop',?2)",
        params![hash('c'), accounts::workspace_presence::clock_ms()],
    )?;
    let suppressed = |at| service.active(&db, 11, at);
    assert!(!suppressed(time)?);
    service.activity(hash('b'), "phone".into(), true, time);
    assert!(suppressed(time)?);
    service.activity(hash('b'), "tab".into(), true, time);
    service.activity(hash('b'), "tab".into(), false, time);
    assert!(suppressed(time)?);
    service.activity(hash('b'), "phone".into(), false, time);
    assert!(!suppressed(time)?);
    service.activity(hash('c'), "desktop".into(), true, time);
    assert!(suppressed(time + Duration::from_secs(29))?);
    assert!(!suppressed(time + Duration::from_secs(30))?);
    service.activity(hash('c'), "desktop".into(), false, time);
    assert!(!suppressed(time)?);
    service.activity(hash('c'), "desktop".into(), true, time);
    db.execute(
        "INSERT INTO session_expiries VALUES(?1,unixepoch())",
        [hash('c')],
    )?;
    assert!(!suppressed(time)?);
    Ok(())
}

#[test]
fn only_fresh_commits_can_fill_the_bounded_queue() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (service, queue) = start(dir.path(), &[ORIGIN.into()], &PresenceHooks::default());
    let (service, queue) = (service.unwrap(), queue.unwrap());
    service.message(&json!({"deduplicated":true,"message":{"message_id":1}}));
    assert!(queue.is_empty());
    for i in 0..500 {
        service.message(&json!({"deduplicated":false,"message":{"message_id":i}}));
        service.invite(i);
    }
    assert_eq!(queue.len(), QUEUE_SIZE);
    Ok(())
}

#[test]
fn large_mentions_yield_to_another_providers_invite_and_resume() -> Result<()> {
    let (mut db, _service, _) = fixture()?;
    let message = send(&mut db, 1, "fanout", "large room")?;
    db.execute_batch(
        "WITH RECURSIVE people(n) AS (SELECT 20 UNION ALL SELECT n+1 FROM people WHERE n<52)
         INSERT INTO members(id,display_name,rank,joined_at) SELECT n,'User'||n,'member',0 FROM people;
         INSERT INTO sessions SELECT randomblob(32),id,0 FROM members WHERE id>=20;
         INSERT INTO history_mentions SELECT m.id,h.channel_id,h.seq,h.id,NULL
            FROM members m, history_messages h WHERE m.id>=20;
         WITH devices(n) AS (VALUES(1),(2),(3),(4),(5),(6),(7),(8))
         INSERT INTO push_subscriptions(token_hash,binding,endpoint,p256dh,auth,vapid)
            SELECT s.token_hash, s.member_id||'-'||n, 'https://fcm.googleapis.com/wp/'||s.member_id||'-'||n,
                zeroblob(65),zeroblob(16),'key' FROM sessions s, devices WHERE s.member_id>=20;"
    )?;
    db.execute(
        "INSERT INTO voice_invites VALUES(123,2,10,11,0,?1,1,1)",
        [now_ms() + 60000],
    )?;
    let mut jobs = VecDeque::from([delivery::Fanout::from(message); 4]);
    jobs.push_back(Job::Invite(123).into());
    for _ in 0..4 {
        assert_eq!(delivery::batch(&db, &mut jobs, [256; 4])?.len(), 256);
    }
    let rest = delivery::batch(&db, &mut jobs, [256; 4])?;
    assert!(matches!(rest[0].item.job, Job::Invite(123)));
    assert_eq!(rest.len(), 1 + 4 * (33 * 8 - 256));
    assert!(jobs.is_empty());

    // Two sends start between pages. The remaining six Google addresses
    // wait for slots while an Apple invite goes through independently.
    jobs.push_back(message.into());
    let mut seen = BTreeSet::new();
    for (free, count) in [(256, 256), (2, 2), (0, 0), (1, 1), (5, 5)] {
        let mut room = [256; 4];
        room[transport::Provider::Google as usize] = free;
        if free == 0 {
            jobs.push_back(Job::Invite(123).into());
        }
        let page = delivery::batch(&db, &mut jobs, room)?;
        if free == 0 {
            assert_eq!(page.len(), 1);
            assert!(matches!(page[0].item.job, Job::Invite(123)));
            continue;
        }
        assert_eq!(page.len(), count);
        for candidate in page {
            assert!(seen.insert(candidate.item.id));
        }
    }
    assert_eq!(seen.len(), 33 * 8);
    assert!(jobs.is_empty());

    // The last eight recipients are on a different provider. Scanning
    // their page must not advance the paused cursor past the first 256.
    db.execute(
        "UPDATE push_subscriptions SET endpoint='https://web.push.apple.com/Q'||id
         WHERE id IN (SELECT id FROM push_subscriptions ORDER BY id DESC LIMIT 8)",
        [],
    )?;
    jobs.push_back(message.into());
    let mut room = [256; 4];
    room[transport::Provider::Google as usize] = 0;
    assert!(delivery::batch(&db, &mut jobs, room)?.is_empty());
    assert_eq!(delivery::batch(&db, &mut jobs, room)?.len(), 8);
    assert_eq!(delivery::batch(&db, &mut jobs, [256; 4])?.len(), 256);
    assert!(delivery::batch(&db, &mut jobs, [256; 4])?.is_empty());
    assert!(jobs.is_empty());
    Ok(())
}

#[test]
fn private_message_coalesces_without_text_and_is_rechecked() -> Result<()> {
    let (mut db, service, binding) = fixture()?;
    let m1 = send(&mut db, 3, "m1", "private text")?;
    let m2 = send(&mut db, 3, "m2", "other secret")?;
    let group = batch(&db, vec![m1, m2])?;
    let (_, _, item) = delivery::select(&db, &service, &group, now_ms(), |_, _| Ok(false))?;
    assert!(matches!((item.job, m2), (Job::Message(a), Job::Message(b)) if a == b));
    assert_eq!(
        payload(&db, &service, item)?,
        json!({"kind":"dm","sender":"River","place":"Garden","channel":3,"seq":2,"binding":binding})
    );
    db.execute("INSERT INTO history_read_state(member_id,channel_id,last_read_seq,updated_at_ms) VALUES(11,3,1,1)",[])?;
    assert!(payload(&db, &service, item).is_ok());
    for rule in [
        "last_read_seq=2",
        "last_read_seq=0,level='mentions'",
        "level='nothing'",
        "level='all',muted_until_ms=9999999999999",
    ] {
        db.execute(&format!("UPDATE history_read_state SET {rule}"), [])?;
        assert!(payload(&db, &service, item).is_err());
    }
    db.execute("UPDATE history_read_state SET muted_until_ms=1", [])?;
    assert!(payload(&db, &service, item).is_ok());
    db.execute(
        "INSERT INTO session_expiries VALUES(?1,unixepoch())",
        [hash('b')],
    )?;
    assert!(payload(&db, &service, item).is_err());
    assert!(!valid_binding(&db, &binding, &service.identity.public)?);
    Ok(())
}

#[test]
fn only_mentions_in_rooms_follow_live_permissions_and_thread_reads() -> Result<()> {
    let (mut db, service, _) = fixture()?;
    let ordinary = send(&mut db, 1, "m1", "ordinary")?;
    assert!(batch(&db, vec![ordinary])?.is_empty());
    let mentioned = send(&mut db, 1, "m2", "@Sky confidential")?;
    let item = one(&db, vec![mentioned])?;
    assert_eq!(payload(&db, &service, item)?["kind"], "mention");
    let cmd = serde_json::from_value(
        json!({"op":"send_message","channel_id":1,"client_message_id":"thread","body":"@Sky hidden","thread_root_seq":1}),
    )?;
    let reply = history::execute(&mut db, Some(&token('a')), cmd)?;
    let thread = one(
        &db,
        vec![Job::Message(
            reply["message"]["message_id"].as_i64().unwrap(),
        )],
    )?;
    db.execute("INSERT INTO history_read_state(member_id,channel_id,last_read_seq,level,updated_at_ms) VALUES(11,1,3,'mentions',1)",[])?;
    assert_eq!(payload(&db, &service, thread)?["kind"], "mention");
    db.execute("INSERT INTO history_thread_read(member_id,channel_id,root_seq,last_read_seq) VALUES(11,1,1,3) ON CONFLICT DO UPDATE SET last_read_seq=3",[])?;
    assert!(payload(&db, &service, thread).is_err());
    db.execute(
        "UPDATE history_read_state SET last_read_seq=0 WHERE member_id=11",
        [],
    )?;
    assert!(payload(&db, &service, item).is_ok());
    db.execute("INSERT INTO channel_overrides(channel_id,target_type,target_id,deny_bits) VALUES(1,'member',11,?1)",[accounts::permissions::PERM_VIEW_CHANNELS])?;
    assert!(payload(&db, &service, item).is_err());
    Ok(())
}

#[test]
fn invites_use_dm_controls_and_recheck_occupancy_and_room_access() -> Result<()> {
    let (db, service, _) = fixture()?;
    db.execute(
        "INSERT INTO voice_invites VALUES(123,2,10,11,0,?1,1,1)",
        [now_ms() + 60000],
    )?;
    let item = one(&db, vec![Job::Invite(123)])?;
    assert!(payload(&db, &service, item).is_err());
    let permitted = || delivery::snapshot(&db, &service, item, now_ms(), |m, _| Ok(m == 10));
    let (device, notice) = permitted()?;
    let packet: Value =
        serde_json::from_slice(&delivery::content(&service, &device, &notice, item)?.0)?;
    assert_eq!(packet.as_object().unwrap().len(), 2);
    assert!(packet["receipt"].is_string() && packet["binding"].is_string());
    let content = notice.fields();
    assert_eq!(content["kind"], "invite");
    assert_eq!(content["channel"], 2);
    assert!(delivery::snapshot(&db, &service, item, now_ms(), |_, _| Ok(true)).is_err());
    db.execute("INSERT INTO history_read_state(member_id,channel_id,last_read_seq,level,updated_at_ms) VALUES(11,3,0,'mentions',1)",[])?;
    assert!(permitted().is_ok());
    db.execute("UPDATE history_read_state SET level='nothing'", [])?;
    assert!(permitted().is_err());
    db.execute(
        "UPDATE history_read_state SET level='all',muted_until_ms=9999999999999",
        [],
    )?;
    assert!(permitted().is_err());
    db.execute("UPDATE history_read_state SET muted_until_ms=NULL", [])?;
    db.execute("INSERT INTO channel_overrides(channel_id,target_type,target_id,deny_bits) VALUES(2,'member',11,?1)",[accounts::permissions::PERM_CONNECT_VOICE])?;
    assert!(permitted().is_err());
    Ok(())
}

#[test]
fn mentions_win_and_invalidated_newer_candidates_fall_back() -> Result<()> {
    let (mut db, service, _) = fixture()?;
    let old = send(&mut db, 3, "a", "@Sky first")?;
    let new = send(&mut db, 3, "b", "@Sky next")?;
    let ordinary = send(&mut db, 3, "c", "ordinary")?;
    let group = batch(&db, vec![old, new, ordinary])?;
    let best = || {
        delivery::select(&db, &service, &group, now_ms(), |_, _| Ok(false))
            .map(|(_, n, p)| (n.kind, p.job))
    };
    assert!(matches!((best()?,new), (("mention",Job::Message(a)),Job::Message(b)) if a==b));
    db.execute(
        "DELETE FROM history_messages WHERE channel_id=3 AND seq=2",
        [],
    )?;
    assert!(matches!((best()?,old), (("mention",Job::Message(a)),Job::Message(b)) if a==b));
    db.execute("DELETE FROM history_mentions", [])?;
    assert!(matches!((best()?,ordinary), (("dm",Job::Message(a)),Job::Message(b)) if a==b));
    db.execute(
        "UPDATE history_messages SET created_at_ms=?1",
        [now_ms() - 180_001],
    )?;
    assert!(best().is_err());
    assert!(batch(&db, vec![old, ordinary])?.is_empty());
    Ok(())
}

#[test]
fn delayed_receipts_use_the_exact_event_and_current_permissions_at_show_and_tap() -> Result<()> {
    for change in [
        "role",
        "deleted",
        "edited",
        "root",
        "dismissed",
        "expired",
        "replaced",
    ] {
        let (mut db, service, binding) = fixture()?;
        if change == "role" {
            db.execute_batch("UPDATE channels SET private=1 WHERE id=1;
                INSERT INTO roles(id,name) VALUES(30,'Players');
                INSERT INTO member_roles VALUES(30,11);
                INSERT INTO channel_overrides(channel_id,target_type,target_id,allow_bits,deny_bits)
                VALUES (1,'role',(SELECT id FROM roles WHERE is_everyone=1),0,1),(1,'role',30,1,0);")?;
        }
        let job = match change {
            "dismissed" | "expired" | "replaced" => {
                db.execute(
                    "INSERT INTO voice_invites VALUES(123,2,10,11,0,?1,0,1)",
                    [now_ms() + 60_000],
                )?;
                Job::Invite(123)
            }
            "root" => {
                send(&mut db, 1, "parent", "first")?;
                let cmd = serde_json::from_value(json!({"op":"send_message","channel_id":1,
                    "client_message_id":"child","body":"@Sky hidden","thread_root_seq":1}))?;
                let msg = history::execute(&mut db, Some(&token('a')), cmd)?;
                Job::Message(msg["message"]["message_id"].as_i64().unwrap())
            }
            _ => send(&mut db, 1, "alert", "@Sky private")?,
        };
        let item = one(&db, vec![job])?;
        let (device, notice) = delivery::snapshot(&db, &service, item, now_ms(), |_, _| Ok(false))?;
        let packet: Value =
            serde_json::from_slice(&delivery::content(&service, &device, &notice, item)?.0)?;
        let receipt = packet["receipt"].as_str().unwrap();
        assert_eq!(packet, json!({"binding":binding,"receipt":receipt}));
        let check = || {
            let ticket = service
                .receipts
                .lock()
                .unwrap()
                .lookup(&binding, receipt, Instant::now())
                .unwrap();
            delivery::checked_notice(&db, &service, ticket, &binding, |_, _| Ok(false))
        };
        assert_eq!(check()?, notice.fields());
        db.execute_batch(match change {
            "role" => "DELETE FROM member_roles WHERE role_id=30 AND member_id=11",
            "deleted" | "root" => "DELETE FROM history_messages WHERE channel_id=1 AND seq=1",
            "edited" => "DELETE FROM history_mentions",
            "dismissed" => "DELETE FROM voice_invites",
            "expired" => "UPDATE voice_invites SET expires_at_ms=1",
            "replaced" => "UPDATE voice_invites SET id=124",
            _ => unreachable!(),
        })?;
        assert!(check().is_err(), "{change}");
        assert!(valid_binding(&db, &binding, &service.identity.public)?);
    }
    Ok(())
}

async fn api(addr: SocketAddr, session: Option<char>, area: &str, command: Value) -> Result<Value> {
    let body =
        json!({"session":session.map(token),"request":{"area":area,"command":command}}).to_string();
    let mut socket = tokio::net::TcpStream::connect(addr).await?;
    let req = format!(
        "POST /api/v1/request HTTP/1.1\r\nHost: {addr}\r\nOrigin: {ORIGIN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(req.as_bytes()).await?;
    let mut response = String::new();
    socket.read_to_string(&mut response).await?;
    let reply: Value =
        serde_json::from_str(response.split_once("\r\n\r\n").context("HTTP reply")?.1)?;
    ensure!(reply["ok"] == true, "Noise API failure: {}", reply["error"]);
    Ok(reply["result"].clone())
}

fn tls() -> Result<(tokio_rustls::TlsAcceptor, tokio_rustls::TlsConnector)> {
    let cert = rcgen::generate_simple_self_signed(vec![
        "web.push.apple.com".into(),
        "fcm.googleapis.com".into(),
    ])?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone())?;
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok((
        tokio_rustls::TlsAcceptor::from(Arc::new(server)),
        tokio_rustls::TlsConnector::from(Arc::new(client)),
    ))
}

#[tokio::test]
async fn local_tls_delivery_and_revocation() -> Result<()> {
    timeout(Duration::from_secs(45), run_local()).await?
}

async fn run_local() -> Result<()> {
    use crate::{identity, transport::NativeTransport};
    use tokio::net::TcpListener;
    let loopback: SocketAddr = "127.0.0.1:0".parse()?;
    let (accept, connector) = tls()?;
    let local = TcpListener::bind(loopback).await?;
    let addr = TcpListener::bind(loopback).await?.local_addr()?;
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("host");
    identity::initialize(&state)?;
    {
        let db = super::super::open_store(&state, true)?;
        seed(&db)?;
        db.execute(
            "INSERT INTO members(id,display_name,rank,joined_at) VALUES(13,'Dawn','member',0)",
            [],
        )?;
        db.execute("INSERT INTO sessions VALUES(?1,13,0)", [hash('e')])?;
        // Distinct permitted inviters keep the real per-pair cooldown in
        // force without having to leave the fake transport open for a minute.
        db.execute(
            "INSERT INTO roles(id,name,permissions) VALUES(31,'Hosts',?1)",
            [accounts::permissions::PERM_MOVE_MEMBERS],
        )?;
        db.execute_batch("INSERT INTO member_roles VALUES(31,12),(31,13);")?;
        db.execute_batch(
            "INSERT INTO channels(id,name,kind,private) VALUES(20,'Private','text',1);
            INSERT INTO roles(id,name) VALUES(30,'Players');
            INSERT INTO member_roles VALUES(30,11);
            INSERT INTO channel_overrides(channel_id,target_type,target_id,allow_bits,deny_bits)
            VALUES (20,'role',(SELECT id FROM roles WHERE is_everyone=1),0,1),(20,'role',30,1,0);",
        )?;
    }
    let endpoint = NativeTransport::Udp.server(loopback, identity::server_config(&state)?)?;
    let mut web = crate::web::WebConfig::new(Some(addr), None);
    web.allowed_origins = vec![ORIGIN.into()];
    let hooks = PresenceHooks {
        push_relay: Some((local.local_addr()?, connector)),
        ..PresenceHooks::default().with_web(web)
    };
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    let host = tokio::spawn(async move {
        super::super::serve::serve_until_with_hooks(
            endpoint,
            NativeTransport::Udp,
            &state,
            None,
            async {
                shutdown.await?;
                Ok(())
            },
            hooks,
        )
        .await
    });
    for _ in 0..200 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        if host.is_finished() {
            return host.await?;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let state = api(addr, Some('b'), "push", json!({"op":"state"})).await?;
    let key = state["public_key"].as_str().context("missing key")?;
    let check = |binding: Value| {
        api(
            addr,
            Some('b'),
            "push",
            json!({"op":"state","binding":binding}),
        )
    };
    // Saturate Apple's slots with TCP sockets that never answer the TLS
    // handshake. The next batch must still send through Google, and neither
    // the chat write nor the call invitation may wait for a transport slot.
    for n in 10..12 {
        api(addr, Some('b'), "push", registration(key, n)).await?;
    }
    api(
        addr,
        Some('a'),
        "history",
        json!({"op":"send_message","channel_id":3,"client_message_id":"slow","body":"hello"}),
    )
    .await?;
    let stalled = [local.accept().await?.0, local.accept().await?.0];
    let mut google = registration(key, 13);
    google["endpoint"] = json!("https://fcm.googleapis.com/wp/healthy");
    api(addr, Some('b'), "push", google).await?;
    timeout(Duration::from_secs(5), async {
        let reply = api(
            addr,
            Some('d'),
            "account",
            json!({"op":"invite_to_voice","channel_id":2,"member_ids":[11]}),
        )
        .await?;
        api(
            addr,
            Some('a'),
            "history",
            json!({"op":"send_message","channel_id":3,"client_message_id":"fast","body":"next"}),
        )
        .await?;
        for _ in 0..2 {
            let mut socket = accept.accept(local.accept().await?.0).await?;
            let mut data = Vec::new();
            while !data.ends_with(b"\r\n\r\n") {
                data.push(socket.read_u8().await?);
                ensure!(data.len() < 8192, "header too large");
            }
            let headers = String::from_utf8(data)?.to_ascii_lowercase();
            assert!(headers.starts_with("post /wp/healthy http/1.1"));
            let len = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap();
            let mut body = vec![0; len.parse()?];
            socket.read_exact(&mut body).await?;
            socket
                .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
                .await?;
        }
        api(
            addr,
            Some('b'),
            "account",
            json!({"op":"decline_voice_invite","invite_id":reply["invites"][0]["invite_id"]}),
        )
        .await?;
        api(
            addr,
            Some('b'),
            "push",
            json!({"op":"unsubscribe","binding":null}),
        )
        .await?;
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    drop(stalled);
    for (n, status) in [201, 201, 302, 404, 410, 0].into_iter().enumerate() {
        let private = ring::agreement::EphemeralPrivateKey::generate(
            &ring::agreement::ECDH_P256,
            &ring::rand::SystemRandom::new(),
        )
        .unwrap();
        let mut registering = registration(key, n);
        registering["p256dh"] =
            json!(URL_SAFE_NO_PAD.encode(private.compute_public_key().unwrap().as_ref()));
        let binding = api(addr, Some('b'), "push", registering).await?["binding"].clone();
        assert_eq!(check(binding.clone()).await?["registered"], true);
        let invite = status == 410 || n == 1;
        let event = if invite {
            api(
                addr,
                Some(if status == 410 { 'e' } else { 'a' }),
                "account",
                json!({"op":"invite_to_voice","channel_id":2,"member_ids":[11]}),
            )
            .await?
        } else {
            api(addr,Some('a'),"history",json!({"op":"send_message","channel_id":if n==0 {20}else{3},"client_message_id":format!("m{n}"),"body":"@Sky private synthetic content"})).await?
        };
        // The send has returned before the relay even completes TLS.
        let (socket, _) = local.accept().await?;
        if status == 0 {
            api(addr, Some('b'), "account", json!({"op":"sign_out"})).await?;
        }
        let mut stream = accept.accept(socket).await?;
        if status == 0 {
            let mut first = [0; 1];
            assert!(matches!(stream.read(&mut first).await, Ok(0) | Err(_)));
            assert!(check(binding).await.is_err());
            break;
        }
        let mut data = Vec::new();
        while !data.ends_with(b"\r\n\r\n") {
            data.push(stream.read_u8().await?);
            ensure!(data.len() < 8192, "header too large");
        }
        let headers = String::from_utf8(data)?.to_ascii_lowercase();
        assert!(headers.starts_with(&format!("post /q{n} http/1.1")));
        assert!(headers.contains("authorization: vapid t="));
        assert!(headers.contains("content-encoding: aes128gcm"));
        assert!(headers.contains(if invite {
            "urgency: high"
        } else {
            "urgency: normal"
        }));
        let header = |name: &str| headers.lines().find_map(|s| s.strip_prefix(name)).unwrap();
        assert_eq!(header("topic: ").len(), 32);
        let mut encrypted = vec![0; header("content-length: ").parse()?];
        stream.read_exact(&mut encrypted).await?;
        assert_eq!(&encrypted[16..21], &[0, 0, 16, 0, 65]);
        assert!(!String::from_utf8_lossy(&encrypted).contains("private synthetic content"));
        // An oversized, stalled body must neither hold a worker nor be read.
        stream.write_all(format!("HTTP/1.1 {status} Test\r\nLocation: https://web.push.apple.com/Qredirect\r\nContent-Length: 9000000\r\n\r\n").as_bytes()).await?;
        if status == 201 {
            let packet = crypto::receive(private, &URL_SAFE_NO_PAD.decode(AUTH)?, &mut encrypted)?;
            assert_eq!(
                packet,
                json!({"binding":binding,"receipt":packet["receipt"]})
            );
            let validate = || {
                api(
                    addr,
                    None,
                    "push",
                    json!({"op":"check","binding":binding,"receipt":packet["receipt"]}),
                )
            };
            let before = validate().await?;
            assert_eq!(before["kind"], if invite { "invite" } else { "mention" });
            if invite {
                api(addr,Some('b'),"account",json!({"op":"decline_voice_invite","invite_id":event["invites"][0]["invite_id"]})).await?;
            } else {
                api(
                    addr,
                    Some('a'),
                    "account",
                    json!({"op":"unassign_role","role_id":30,"member_id":11}),
                )
                .await?;
            }
            assert!(validate().await?.is_null());
            assert_eq!(check(binding.clone()).await?["current"], true);
        } else if status == 302 {
            assert!(
                timeout(Duration::from_millis(250), local.accept())
                    .await
                    .is_err()
            );
            let packet = crypto::receive(private, &URL_SAFE_NO_PAD.decode(AUTH)?, &mut encrypted)?;
            let response = api(
                addr,
                None,
                "push",
                json!({"op":"check","binding":binding,"receipt":packet["receipt"]}),
            )
            .await?;
            assert!(response.is_null());
        }
        if matches!(status, 201 | 302) {
            assert_eq!(check(binding.clone()).await?["registered"], true);
            api(
                addr,
                Some('b'),
                "push",
                json!({"op":"unsubscribe","binding":binding}),
            )
            .await?;
        } else {
            for _ in 0..80 {
                if check(binding.clone()).await?["registered"] == false {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        let state = check(binding.clone()).await?;
        assert_eq!(state["registered"], false);
        assert_eq!(state["consent"], matches!(status, 404 | 410));
        if matches!(status, 404 | 410) {
            let mut replace = registration(key, n + 20);
            replace["previous"] = binding.clone();
            let renewed = api(addr, Some('b'), "push", replace).await?;
            assert_eq!(renewed["binding"], binding);
            assert_eq!(check(renewed["binding"].clone()).await?["current"], true);
            api(
                addr,
                Some('b'),
                "push",
                json!({"op":"unsubscribe","binding":renewed["binding"]}),
            )
            .await?;
        }
    }
    let _ = stop.send(());
    host.await?
}
