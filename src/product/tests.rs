use super::*;

fn reply(error: anyhow::Error) -> Value {
    let request = br#"{"session":"s","request":{"area":"history","command":{"op":"send_message","body":"secret"}}}"#;
    serde_json::from_slice(&response_bytes(Err(error), request)).unwrap()
}

/// A busy or locked database (a writer that waited out the busy
/// timeout) is the retryable `server_busy`, never `request_failed`:
/// its transaction rolled back. Other storage errors stay
/// `request_failed` (and are logged).
#[test]
fn busy_storage_is_server_busy() {
    for code in [5, 6] {
        let error = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        let error = anyhow::Error::from(error).context("send");
        assert_eq!(reply(error)["error"], "server_busy", "code {code}");
    }
    let corrupt = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(11), None);
    assert_eq!(reply(corrupt.into())["error"], "request_failed");
    assert_eq!(reply(anyhow!("server stopping"))["error"], "server_stopping");
    assert_eq!(request_label(br#"{"request":{"area":"history","command":{"op":"send_message","body":"x"}}}"#), "history.send_message");
    assert_eq!(request_label(b"not json"), "unparsed");
}

/// Host events and room preview invalidations share one page budget
/// (WP6 with WP7): each stream alone fits a page, both together do not.
/// Every page stays within the wire limit, and resuming both cursors
/// delivers each stream whole, in order, nothing repeated.
#[test]
fn host_and_preview_events_share_one_page_budget() -> Result<()> {
    // Chat events as delivered, each with the member's read state.
    let read = json!({"channel_id": 7, "last_read_seq": 10, "unread": 3, "mentions": 0,
        "last_other_seq": 12, "threads": [], "note": "x".repeat(180)});
    let host: Vec<(u64, Value)> = (1..=260u64)
        .map(|seq| {
            let mut value = serde_json::to_value(ServerEvent::Chat {
                channel_id: 7,
                change_seq: seq as i64,
            })
            .unwrap();
            value["read"] = read.clone();
            (seq, value)
        })
        .collect();
    // Readable rooms in cursor order, each with its first invalidation.
    let rooms: Vec<(u64, i64)> = (0..1_500u64).map(|i| (100 + 2 * i, 20_000 + i as i64)).collect();
    let size = |v: &Value| serde_json::to_vec(v).unwrap().len() + 1;
    let host_bytes: usize = host.iter().map(|(_, v)| size(v)).sum();
    let preview_bytes: usize = rooms
        .iter()
        .map(|(_, room)| size(&json!({"kind": "presence", "channel_id": room, "preview": true})))
        .sum();
    assert!(host_bytes < EVENT_PAGE_BYTES && preview_bytes < EVENT_PAGE_BYTES);
    assert!(host_bytes + preview_bytes > MAX_REQUEST, "together they exceed one response");

    let request = br#"{"session":"s","request":{"area":"events","command":{"op":"wait","since":0}}}"#;
    let (top, latest) = (rooms.last().unwrap().0, host.last().unwrap().0);
    let (mut since, mut preview_since) = (0u64, 99u64);
    let (mut got_host, mut got_rooms) = (Vec::new(), Vec::new());
    for _ in 0..10 {
        if since >= latest && preview_since >= top {
            break;
        }
        let batch: Vec<Result<(u64, Value)>> =
            host.iter().filter(|(seq, _)| *seq > since).cloned().map(Ok).collect();
        let pending: Vec<(u64, i64)> =
            rooms.iter().copied().filter(|(seq, _)| *seq > preview_since).collect();
        let (events, cut, preview_cut) = assemble_event_page(batch, &pending, false, EVENT_PAGE_BYTES)?;
        let page = json!({"seq": cut.unwrap_or(latest), "events": events,
            "preview_seq": preview_cut.unwrap_or(top)});
        // What goes on the wire: the page itself, within the limit.
        let bytes = response_bytes(Ok(page), request);
        assert!(bytes.len() <= crate::history::MAX_RESPONSE_JSON_BYTES, "page of {} bytes", bytes.len());
        let sent: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(sent["ok"], true, "the page was refused: {sent}");
        let page = &sent["result"];
        for event in page["events"].as_array().unwrap() {
            if event["preview"] == true {
                got_rooms.push(event["channel_id"].as_i64().unwrap());
            } else {
                got_host.push(event["change_seq"].as_i64().unwrap());
            }
        }
        since = page["seq"].as_u64().unwrap();
        preview_since = page["preview_seq"].as_u64().unwrap();
    }
    assert_eq!(got_host, (1..=260).collect::<Vec<i64>>(), "host events whole and in order");
    assert_eq!(
        got_rooms,
        rooms.iter().map(|(_, room)| *room).collect::<Vec<_>>(),
        "preview rooms whole and in order"
    );
    // A trimmed preview cursor's `channels` always fits beside a full page.
    let batch: Vec<Result<(u64, Value)>> = host.iter().cloned().map(Ok).collect();
    let (events, _, _) = assemble_event_page(batch, &[], true, EVENT_PAGE_BYTES)?;
    assert_eq!(events.last().unwrap()["kind"], "channels");
    let total: usize = events.iter().map(size).sum();
    assert!(total <= EVENT_PAGE_BYTES);
    Ok(())
}

#[test]
fn poisoned_presence_gate_and_changes_locks_recover() {
    let gate = Mutex::new(());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = gate.lock().unwrap();
        panic!("simulated panic while holding serialization gate");
    }));
    assert!(gate.is_poisoned());
    let _recovered = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
}

#[test]
fn read_only_connection_rejects_writes_loudly() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("state");
    crate::identity::initialize(&dir)?;
    let mut rw = open_store(&dir, true)?;
    accounts::bootstrap(&mut rw)?;
    let mut ro = database_read_only(&dir.join("noise.sqlite3"))?;
    // Deferred WAL read transaction succeeds cleanly.
    {
        let tx = ro.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let count: i64 =
            tx.query_row("SELECT count(*) FROM channels", [], |r| r.get(0))?;
        assert!(count >= 2);
        tx.commit()?;
    }
    // Any write (INSERT, UPDATE, DELETE, or BEGIN IMMEDIATE) fails loudly
    // with SQLITE_READONLY.
    let insert_err = ro
        .execute(
            "INSERT INTO channels(name, kind, private) VALUES ('ro-test', 'text', 0)",
            [],
        )
        .unwrap_err();
    assert!(
        matches!(
            insert_err,
            rusqlite::Error::SqliteFailure(f, _)
                if f.code == rusqlite::ErrorCode::ReadOnly
        ),
        "expected SQLITE_READONLY on INSERT, got {insert_err:?}"
    );
    let imm_err = ro
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap_err();
    assert!(
        matches!(
            imm_err,
            rusqlite::Error::SqliteFailure(f, _)
                if f.code == rusqlite::ErrorCode::ReadOnly
        ),
        "expected SQLITE_READONLY on BEGIN IMMEDIATE, got {imm_err:?}"
    );
    drop(ro);
    drop(rw);
    Ok(())
}

#[test]
#[ignore = "10,000-room PresenceTracker all-room reconciliation benchmark; run with -- --ignored --nocapture"]
fn benchmark_presence_tracker_10k_rooms_one_tick() -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("state");
        crate::identity::initialize(&dir)?;
        let server = crate::transport::server(
            "127.0.0.1:0".parse()?,
            crate::identity::server_config(&dir)?,
        )?;
        let addr = server.local_addr()?;
        let fp = crate::identity::fingerprint(&dir.join("client"))?;
        let client = crate::transport::NativeTransport::Udp.client(
            addr,
            crate::identity::pinned_client_config_for(
                fp,
                crate::transport::NativeTransport::Udp,
            )?,
        )?;
        let accept_task = tokio::spawn(async move {
            let incoming = server.accept().await.context("incoming")?;
            let conn = incoming.await?;
            Ok::<_, anyhow::Error>((server, conn))
        });
        let client_conn = client.connect(addr, crate::identity::SERVER_NAME)?.await?;
        let (server, server_conn) = accept_task.await??;

        let n = 10_000i64;
        let mut listed = accounts::workspace_presence::Rosters::new();
        let mut live_inner: HashMap<usize, Live> = HashMap::with_capacity((n * 2) as usize);
        let mut next_id = 1usize;
        for room in 100..(100 + n) {
            listed.insert(room, vec![(room, Some(room)), (room + n, Some(room + n))]);
            for (offset, is_mic) in [(0i64, true), (n, false)] {
                let member = room + offset;
                let id = next_id;
                next_id += 1;
                live_inner.insert(
                    id,
                    Live {
                        connection: server_conn.clone(),
                        reporting_id: id as u64,
                        source_registration: None,
                        watched_registrations: Vec::new(),
                        generation: id as u64,
                        session: String::new(),
                        channel: room,
                        member,
                        track: Some((if is_mic { 1 } else { 2 }, "audio")),
                        codec: Some("opus"),
                        format: None,
                        rendition_of: None,
                        audio_source: is_mic.then_some(crate::rtc::AudioSource::Microphone),
                        joined_us: member,
                        receiving: true,
                        watching: Vec::new(),
                        voice_receiver: false,
                        worker: false,
                        title: None,
                        paused: false,
                        audio_lane: None,
                    },
                );
            }
        }
        let live_map = Mutex::new(live_inner);
        let mut tracker = PresenceTracker::default();

        let initial_live = {
            let live = live_map.lock().unwrap();
            snapshot_live_by_room(&live)
        };
        let (initial, _) = tracker.reconcile_all(&listed, initial_live);
        assert_eq!(initial.len(), n as usize);

        let t0 = Instant::now();
        let live_by_room = {
            let live = live_map.lock().unwrap();
            snapshot_live_by_room(&live)
        };
        let t_snapshot = t0.elapsed();
        let t1 = Instant::now();
        let (changed, _) = tracker.reconcile_all(&listed, live_by_room);
        let t_reconcile = t1.elapsed();
        let total = t0.elapsed();
        assert!(changed.is_empty());
        eprintln!(
            "PresenceTracker 10,000 rooms (20,000 live entries in Mutex<HashMap<usize, Live>>): snapshot_live_by_room={t_snapshot:?}, reconcile_all={t_reconcile:?}, total={total:?}"
        );

        client_conn.close(0u8.into(), b"done");
        server_conn.close(0u8.into(), b"done");
        client.close(0u8.into(), b"done");
        server.close(0u8.into(), b"done");
        Ok(())
    })
}

#[test]
fn db_synchronous_mode_selects_normal_or_full() -> Result<()> {
    assert_eq!(parse_db_synchronous(None)?, "NORMAL");
    assert_eq!(parse_db_synchronous(Some(""))?, "NORMAL");
    assert_eq!(parse_db_synchronous(Some("  normal  "))?, "NORMAL");
    assert_eq!(parse_db_synchronous(Some("NORMAL"))?, "NORMAL");
    assert_eq!(parse_db_synchronous(Some("full"))?, "FULL");
    assert_eq!(parse_db_synchronous(Some("FULL"))?, "FULL");
    assert!(parse_db_synchronous(Some("off")).is_err());

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("sync.sqlite3");
    let normal_db = database_with_mode(&path, true, "NORMAL", DB_BUSY_WAIT)?;
    let normal_level: i64 = normal_db.pragma_query_value(None, "synchronous", |r| r.get(0))?;
    assert_eq!(normal_level, 1, "SQLite NORMAL synchronous level is 1");
    drop(normal_db);

    let full_db = database_with_mode(&path, false, "FULL", DB_BUSY_WAIT)?;
    let full_level: i64 = full_db.pragma_query_value(None, "synchronous", |r| r.get(0))?;
    assert_eq!(full_level, 2, "SQLite FULL synchronous level is 2");
    Ok(())
}

#[test]
fn post_commit_access_check_handles_interrupt_and_transient_errors() {
    let mut calls = 0usize;
    let (decision, err) = check_post_commit_access(|| false, || {
        calls += 1;
        Ok(7)
    });
    assert_eq!((decision, err.is_none(), calls), (AccessClose::Keep, true, 1));

    // Explicit Denied closes with code 4 (LostAccess) without retry.
    calls = 0;
    let (decision, err) = check_post_commit_access(|| false, || {
        calls += 1;
        Err(accounts::Denied::Forbidden.into())
    });
    assert_eq!(
        (decision, err.is_none(), calls),
        (AccessClose::LostAccess, true, 1)
    );

    // Interrupted read closes with code 5 (Stopping) without retry or code 4.
    calls = 0;
    let (decision, err) = check_post_commit_access(|| false, || {
        calls += 1;
        Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::OperationInterrupted,
                extended_code: rusqlite::ffi::SQLITE_INTERRUPT,
            },
            None,
        )
        .into())
    });
    assert_eq!(
        (decision, err.is_none(), calls),
        (AccessClose::Stopping { log: false }, true, 1)
    );

    // Stopping flag also maps non-denial read errors to code 5 without retry.
    calls = 0;
    let (decision, err) = check_post_commit_access(|| true, || {
        calls += 1;
        Err(anyhow!("transient io failure"))
    });
    assert_eq!(
        (decision, err.is_none(), calls),
        (AccessClose::Stopping { log: false }, true, 1)
    );

    // Transient error that succeeds on single retry keeps the peer connected.
    calls = 0;
    let (decision, err) = check_post_commit_access(|| false, || {
        calls += 1;
        if calls == 1 {
            Err(anyhow!("transient busy"))
        } else {
            Ok(7)
        }
    });
    assert_eq!((decision, err.is_none(), calls), (AccessClose::Keep, true, 2));

    // Transient error followed by Denied on retry closes with code 4.
    calls = 0;
    let (decision, err) = check_post_commit_access(|| false, || {
        calls += 1;
        if calls == 1 {
            Err(anyhow!("transient busy"))
        } else {
            Err(accounts::Denied::Unauthenticated.into())
        }
    });
    assert_eq!(
        (decision, err.is_none(), calls),
        (AccessClose::LostAccess, true, 2)
    );

    // Persistent non-denial error retries once, logs, and closes with code 5 (never 4).
    calls = 0;
    let (decision, err) = check_post_commit_access(|| false, || {
        calls += 1;
        Err(anyhow!("persistent io error #{calls}"))
    });
    assert_eq!(
        (decision, err.is_some(), calls),
        (AccessClose::Stopping { log: true }, true, 2)
    );
}

#[test]
fn etag_matches_handles_lists_weak_tags_and_wildcard() {
    let expected = "\"abc123\"";
    assert!(etag_matches("\"abc123\"", expected));
    assert!(etag_matches("W/\"abc123\"", expected));
    assert!(etag_matches("*", expected));
    assert!(etag_matches("\"other\", \"abc123\"", expected));
    assert!(etag_matches("\"other\", W/\"abc123\"", expected));
    assert!(etag_matches("\"other\", *", expected));
    assert!(!etag_matches("\"other1\", \"other2\"", expected));
    assert!(!etag_matches("", expected));
}

#[test]
fn upload_pacer_floor_share_fits_chunk_within_max_queue_wait_and_caps_map() {
    // One full 64 KiB chunk at the floor share must take strictly less than
    // MAX_QUEUE_WAIT so back-to-back chunks never get false `server_busy`.
    let pacer = UploadPacer::new(32_000);
    for member in 1..=(UploadPacer::MAX_ACTIVE_UPLOADERS as i64) {
        assert!(
            pacer.reserve(member, history::MAX_CHUNK_BYTES).is_ok(),
            "member {member} within cap should reserve"
        );
    }
    // Beyond MAX_ACTIVE_UPLOADERS, a new member is rejected immediately.
    assert!(
        pacer
            .reserve(
                (UploadPacer::MAX_ACTIVE_UPLOADERS as i64) + 1,
                history::MAX_CHUNK_BYTES,
            )
            .is_err(),
        "map size must be capped at MAX_ACTIVE_UPLOADERS"
    );
    // Existing member at the floor share (1024 active uploaders) can
    // immediately queue a second 64 KiB chunk without exceeding MAX_QUEUE_WAIT.
    let second = pacer.reserve(1, history::MAX_CHUNK_BYTES);
    assert!(
        second.is_ok(),
        "second chunk at floor share must fit within MAX_QUEUE_WAIT, got {second:?}"
    );
}

fn read_event(member_id: i64) -> ServerEvent {
    ServerEvent::Read {
        member_id,
        channel_id: 1,
        change_seq: 0,
    }
}

fn seqs(replay: Replay) -> Option<Vec<u64>> {
    match replay {
        Replay::Events(events) => Some(events.iter().map(|(seq, _)| *seq).collect()),
        Replay::Gap => None,
    }
}

/// `replay` slices the ring by arithmetic on its oldest seq: for every
/// cursor it returns exactly the events after it, or a gap once the
/// event right after it was evicted.
#[test]
fn event_bus_replay_o1_slice_exactness() {
    let bus = EventBus::new(8);
    assert_eq!(bus.latest(), INITIAL_EVENT_SEQ);
    assert!(bus.latest() > 0, "fresh bus must start at a non-zero cursor");
    assert_eq!(seqs(bus.replay(0)), Some(vec![]));
    assert_eq!(seqs(bus.replay(INITIAL_EVENT_SEQ)), Some(vec![]));
    let (head, replay) = bus.replay_with_head(0);
    assert_eq!(head, INITIAL_EVENT_SEQ);
    assert_eq!(seqs(replay), Some(vec![]));
    // First 5 published events occupy seqs 2..=6.
    assert_eq!(bus.emit_batch((0..5).map(|_| ServerEvent::Channels)), 6);
    for after in 0..=8 {
        let from = if after == 0 { 2 } else { after + 1 };
        let want: Vec<u64> = (from..=6).collect();
        assert_eq!(seqs(bus.replay(after)), Some(want), "after {after}");
    }
    // A cursor past the head (another run's, or `u64::MAX`) has nothing.
    let (head, replay) = bus.replay_with_head(u64::MAX);
    assert_eq!(head, 6);
    assert_eq!(seqs(replay), Some(vec![]));
    assert_eq!(bus.probe(u64::MAX, |_| true), Probe::Quiet(u64::MAX));
    // 20 published (seqs 2..=21), 8 kept: seqs 14..=21.
    assert_eq!(bus.emit_batch((0..15).map(|_| ServerEvent::Members)), 21);
    for after in 0..=25 {
        let got = seqs(bus.replay(after));
        if after == 0 || after >= 13 {
            let from = if after == 0 { 14 } else { after + 1 };
            assert_eq!(got, Some((from..=21).collect()), "after {after}");
        } else {
            assert_eq!(got, None, "after {after} must be a gap");
        }
    }
    // Every event is the one published at its seq.
    let Replay::Events(events) = bus.replay(13) else {
        panic!("no gap at 13");
    };
    assert!(events.iter().all(|(_, e)| matches!(**e, ServerEvent::Members)));
}

/// `probe` judges only what follows the cursor, sees a gap like
/// `replay`, and reports the seq it judged up to.
#[test]
fn event_bus_probe_judges_only_new_events() {
    let bus = EventBus::new(4);
    let mine = |e: &ServerEvent| e.may_concern(7, false);
    assert_eq!(bus.probe(0, mine), Probe::Quiet(INITIAL_EVENT_SEQ));
    assert_eq!(bus.probe(INITIAL_EVENT_SEQ, mine), Probe::Quiet(INITIAL_EVENT_SEQ));
    bus.emit(read_event(8)); // seq 2
    bus.emit(read_event(9)); // seq 3
    assert_eq!(bus.probe(0, mine), Probe::Quiet(3));
    assert_eq!(bus.probe(INITIAL_EVENT_SEQ, mine), Probe::Quiet(3));
    bus.emit(read_event(7)); // seq 4
    assert_eq!(bus.probe(3, mine), Probe::Relevant);
    assert_eq!(bus.probe(4, mine), Probe::Quiet(4));
    for _ in 0..4 {
        bus.emit(read_event(8)); // seqs 5..=8
    }
    // Seqs 5..=8 kept: a waiter that judged up to 3 lost seq 4.
    assert_eq!(bus.probe(3, mine), Probe::Gap);
    assert_eq!(bus.probe(4, mine), Probe::Quiet(8));
}

#[test]
fn events_addressed_to_others_do_not_concern_a_member() {
    let (me, other) = (7, 8);
    for (event, mine) in [
        (read_event(other), false),
        (read_event(me), true),
        (ServerEvent::Superseded { member_id: other }, false),
        (ServerEvent::Reachability { member_id: other }, false),
        (ServerEvent::Permissions { member_id: Some(other) }, false),
        (ServerEvent::Permissions { member_id: Some(me) }, true),
        (ServerEvent::Permissions { member_id: None }, true),
        (ServerEvent::VoiceInviteDeclined { invite_id: 1, channel_id: 1, target_id: me, inviter_id: other }, false),
        (ServerEvent::Health, false),
        (ServerEvent::Chat { channel_id: 1, change_seq: 1 }, true),
        (ServerEvent::Typing { channel_id: 1, member_id: other, at_ms: 0, ttl_ms: 1 }, true),
        (ServerEvent::Channels, true),
        (ServerEvent::Members, true),
    ] {
        assert_eq!(event.may_concern(me, false), mine, "{event:?}");
    }
    assert!(ServerEvent::Health.may_concern(me, true));
}

/// A waiter subscribes, then looks at the ring, then waits for a change:
/// every publish racing with that sequence is either in what it looked
/// at or wakes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_bus_loses_no_wake_between_subscribe_and_look() {
    let bus = Arc::new(EventBus::new(EVENT_RING_CAPACITY));
    for _ in 0..200 {
        let cursor = bus.latest();
        let waiter = {
            let bus = bus.clone();
            tokio::spawn(async move {
                let mut rx = bus.subscribe();
                let mut judged = cursor;
                loop {
                    match bus.probe(judged, |e| e.may_concern(7, false)) {
                        Probe::Relevant => return true,
                        Probe::Gap => return false,
                        Probe::Quiet(upto) => judged = upto,
                    }
                    if timeout(Duration::from_secs(5), rx.changed()).await.is_err() {
                        return false;
                    }
                }
            })
        };
        let publisher = {
            let bus = bus.clone();
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                bus.emit(read_event(8));
                bus.emit(read_event(7));
            })
        };
        publisher.await.unwrap();
        assert!(waiter.await.unwrap(), "the waiter missed its event");
    }
}

#[test]
fn env_parsing_defaults_on_unless_exactly_zero() {
    use std::ffi::OsStr;
    assert!(env_enabled_for_value(None));
    assert!(!env_enabled_for_value(Some(OsStr::new("0"))));
    assert!(env_enabled_for_value(Some(OsStr::new("1"))));
    assert!(env_enabled_for_value(Some(OsStr::new(""))));
    assert!(env_enabled_for_value(Some(OsStr::new("false"))));
    assert!(env_enabled_for_value(Some(OsStr::new("00"))));
    assert!(env_enabled_for_value(Some(OsStr::new(" 0 "))));
}

#[test]
fn accounts_rate_limited_maps_directly_to_retry_after_and_wire_payload() {
    let err: anyhow::Error = accounts::RateLimited {
        retry_after_ms: 4_250,
    }
    .into();
    assert_eq!(rate_limited_retry_after_ms(&err), Some(4_250));
    assert_eq!(
        reply(err),
        json!({"ok": false, "error": "rate_limited", "retry_after_ms": 4_250})
    );
    let cred_err: anyhow::Error = accounts::Denied::InvalidCredentials.into();
    assert_eq!(rate_limited_retry_after_ms(&cred_err), None);
}
