//! WP14 release sweep: room preview regressions (WP7 items 7, 9–12 and 14;
//! item 13 is a unit test in `src/product/voice_preview.rs`).
use super::*;

/// The chat events of `room` after `since`, as (bus seq order) change
/// cursors, polled until `done` holds (bounded).
async fn chat_seqs_until(
    rig: &Rig,
    since: u64,
    room: i64,
    done: impl Fn(&[i64]) -> bool,
) -> Result<Vec<i64>> {
    let deadline = Instant::now() + WAIT;
    loop {
        let page = ok(rig.wait(&rig.owner_session, since, None, 200).await?);
        let seqs: Vec<i64> = page["events"]
            .as_array()
            .context("events")?
            .iter()
            .filter(|e| e["kind"] == "chat" && e["channel_id"] == room)
            .map(|e| e["change_seq"].as_i64().context("change_seq"))
            .collect::<Result<_>>()?;
        if done(&seqs) {
            return Ok(seqs);
        }
        ensure!(Instant::now() < deadline, "chat events never settled: {page}");
        sleep(Duration::from_millis(50)).await;
    }
}

/// WP14 item 7. A role, grant or profile change moves only the rooms whose
/// access it changes: a role's holders the rooms granted that role, a
/// grant its room, a profile none. (Before, every known room moved.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_changes_move_only_the_rooms_they_change() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (member, member_id) = rig.member("Member").await?;
        let (a, crew_a) = rig.private_room("crew-a").await?;
        let (b, crew_b) = rig.private_room("crew-b").await?;
        let revs = async || -> Result<[u64; 3]> {
            Ok([
                rev(&rig.presence(&owner, VOICE).await?),
                rev(&rig.presence(&owner, a).await?),
                rev(&rig.presence(&owner, b).await?),
            ])
        };
        let start = revs().await?;
        assert_eq!(revs().await?, start, "unchanged rooms");
        ok(rig
            .call(&member, "account", json!({"op":"set_profile","display_name":"Renamed"}))
            .await?);
        assert_eq!(revs().await?, start, "a profile changes no room's access");
        rig.assign(crew_a, member_id).await?;
        let assigned = revs().await?;
        assert!(assigned[1] > start[1], "the role's room moves: {assigned:?} after {start:?}");
        assert_eq!([assigned[0], assigned[2]], [start[0], start[2]], "only the role's room");
        // The owner keeps room b through crew-a once crew-b loses it.
        rig.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":b,"target_type":"role","target_id":crew_a,"allow":["view_channels"],"deny":[]}),
        )
        .await?;
        let granted = revs().await?;
        assert!(granted[2] > assigned[2], "the granted room moves: {granted:?}");
        assert_eq!([granted[0], granted[1]], [assigned[0], assigned[1]], "only that room");
        rig.owner(
            "account",
            json!({"op":"set_channel_overrides","channel_id":b,"target_type":"role","target_id":crew_b,"allow":[],"deny":[]}),
        )
        .await?;
        let revoked = revs().await?;
        assert!(revoked[2] > granted[2], "the revoked room moves: {revoked:?}");
        assert_eq!([revoked[0], revoked[1]], [granted[0], granted[1]], "only that room");
        // A session going may change any room: every room moves.
        let (gone, _) = rig.member("Gone").await?;
        ok(rig.call(&gone, "account", json!({"op":"sign_out"})).await?);
        let signed_out = revs().await?;
        assert!(
            signed_out.iter().zip(revoked).all(|(after, before)| *after > before),
            "{signed_out:?} after {revoked:?}"
        );
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP14 round 2 (blocker 5). Deleting a role moves only the rooms it was
/// granted; a role with no grants moves none. (Round 1 moved every room.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_role_moves_only_its_rooms() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (a, crew_a) = rig.private_room("crew-a").await?;
        let (b, _) = rig.private_room("crew-b").await?;
        // The owner keeps room a through a second role once crew-a goes.
        let keep = rig.role("keep-a").await?;
        rig.owner("account", json!({"op":"set_channel_overrides","channel_id":a,"target_type":"role","target_id":keep,"allow":["view_channels"],"deny":[]}))
            .await?;
        let owner_id = rig.owner("account", json!({"op":"whoami"})).await?["member_id"]
            .as_i64()
            .context("owner id")?;
        rig.assign(keep, owner_id).await?;
        let empty = rig.role("no-grants").await?;
        let revs = async || -> Result<[u64; 3]> {
            Ok([
                rev(&rig.presence(&owner, VOICE).await?),
                rev(&rig.presence(&owner, a).await?),
                rev(&rig.presence(&owner, b).await?),
            ])
        };
        let start = revs().await?;
        assert_eq!(revs().await?, start, "warm");
        rig.owner("account", json!({"op":"delete_role","role_id":empty})).await?;
        assert_eq!(revs().await?, start, "a role with no grants moves no room");
        rig.owner("account", json!({"op":"delete_role","role_id":crew_a})).await?;
        let deleted = revs().await?;
        assert!(deleted[1] > start[1], "its room moves: {deleted:?} after {start:?}");
        assert_eq!([deleted[0], deleted[2]], [start[0], start[2]], "unrelated rooms keep their revision");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP14 item 9. A clean stop brings the reserved allocator mark down to the
/// first value it never issued: idle restarts no longer use up a whole
/// block of the safe-integer range each, and values stay unique.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_restarts_do_not_use_up_a_block_each() -> Result<()> {
    bounded(async {
        let mut rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let before = rev(&rig.presence(&owner, VOICE).await?);
        rig.stop_host().await?;
        let first = reserved_mark(&rig)?;
        assert!(first > before, "{first} past the issued {before}");
        let mut last = before;
        for _ in 0..2 {
            rig.start_host(|hooks| hooks).await?;
            let issued = rev(&rig.presence(&owner, VOICE).await?);
            assert!(issued > last, "unique across restarts: {issued} after {last}");
            last = issued;
            rig.stop_host().await?;
        }
        let mark = reserved_mark(&rig)?;
        assert!(
            mark - first < 1 << 10,
            "two idle runs moved the mark by {} (a block is {})",
            mark - first,
            1u64 << 20
        );
        rig.start_host(|hooks| hooks).await?;
        assert!(rev(&rig.presence(&owner, VOICE).await?) > last);
        rig.owner.close();
        rig.host.take().unwrap().stop().await
    })
    .await
}

/// WP14 item 10. Between a publisher leaving the live peers and its end
/// reaching the previews, a stills or presence read no longer shows the
/// room without the still at the revision that had it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_publication_gone_from_live_reads_at_a_new_rev() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (viewer, _) = rig.member("Viewer").await?;
        rig.consent(&owner, VOICE, true).await?;
        let live = rig.media(&owner, VOICE, video(21)).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        ok(rig.put_still(&owner, VOICE, 21, generation, BASELINE).await?);
        let shown = rig.stills(&viewer, VOICE).await?;
        assert_eq!(shown["stills"].as_array().map(Vec::len), Some(1), "{shown}");
        let held = rig.holds.arm("publication_ending");
        live.close();
        ensure!(held.reached(WAIT).await, "the publication never left live");
        let during = rig.stills(&viewer, VOICE).await?;
        assert_eq!(during["stills"], json!([]), "{during}");
        assert!(rev(&during) > rev(&shown), "new content at {} after {}", rev(&during), rev(&shown));
        let presence = rig.presence(&viewer, VOICE).await?;
        assert!(still_refs(&presence).is_empty(), "{presence}");
        assert_eq!(rev(&presence), rev(&rig.stills(&viewer, VOICE).await?));
        held.release();
        // Its end row is written once, however the end was seen first.
        rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "stream_end"))
            .await?;
        sleep(Duration::from_millis(200)).await;
        let rows = rig.rows(&owner, VOICE).await?;
        assert_eq!(rows.iter().filter(|r| r["kind"] == "stream_end").count(), 1, "{rows:#?}");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP14 item 11. An upload whose session signs out after its first checks
/// stores nothing: the session and room access are checked again where the
/// frame is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_from_a_session_signed_out_meanwhile_stores_nothing() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        ok(rig
            .call(
                &owner,
                "account",
                json!({"op":"upgrade","username":"host","password":"correct horse battery"}),
            )
            .await?);
        let second = ok(rig
            .owner
            .call(
                None,
                "account",
                json!({"op":"sign_in","username":"host","password":"correct horse battery"}),
            )
            .await?)["token"]
            .as_str()
            .context("token")?
            .to_owned();
        rig.consent(&owner, VOICE, true).await?;
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        let held = rig.holds.arm("put_checked");
        let upload = {
            let client = Client::connect(rig.host()).await?;
            let command = json!({"op":"put_still","channel":VOICE,"track":21,"generation":generation,
                "jpeg":STANDARD.encode(BASELINE)});
            let second = second.clone();
            tokio::spawn(async move {
                let reply = client.call(Some(&second), "voice_preview", command).await;
                client.close();
                reply
            })
        };
        ensure!(held.reached(WAIT).await, "the upload never passed its checks");
        ok(rig.call(&second, "account", json!({"op":"sign_out"})).await?);
        held.release();
        let reply = timeout(WAIT, upload).await???;
        assert_ne!(reply["ok"], true, "a signed-out session stored a frame: {reply}");
        let stills = rig.stills(&owner, VOICE).await?;
        assert_eq!(stills["stills"], json!([]), "{stills}");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP14 round 2, blocker 14. The upload's final check and its store share
/// the revocation commit boundary. The frame belongs to a publication on the
/// owner's first session; the upload comes from a second session of the same
/// member, which signs out while the upload is held between its final check
/// and its store. Either the sign-out waits for the store (the frame was
/// stored while the session still had access), or, if it committed in
/// between, no frame survives: the cleanup closes only the signed-out
/// session's peers, so the publication on the first session stays open and
/// would keep the frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_cannot_commit_between_the_upload_check_and_its_store() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        ok(rig
            .call(
                &owner,
                "account",
                json!({"op":"upgrade","username":"host","password":"correct horse battery"}),
            )
            .await?);
        let second = ok(rig
            .owner
            .call(
                None,
                "account",
                json!({"op":"sign_in","username":"host","password":"correct horse battery"}),
            )
            .await?)["token"]
            .as_str()
            .context("token")?
            .to_owned();
        rig.consent(&owner, VOICE, true).await?;
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        let generation = generation_of(&rig.presence(&owner, VOICE).await?, 21);
        let held = rig.holds.arm("still_validated");
        let call = |client: Client, session: String, area: &'static str, command: Value| async move {
            let reply = client.call(Some(&session), area, command).await;
            client.close();
            reply
        };
        let upload = tokio::spawn(call(
            Client::connect(rig.host()).await?,
            second.clone(),
            "voice_preview",
            json!({"op":"put_still","channel":VOICE,"track":21,"generation":generation,
                "jpeg":STANDARD.encode(BASELINE)}),
        ));
        ensure!(held.reached(WAIT).await, "the upload never reached its store");
        let sign_out = tokio::spawn(call(
            Client::connect(rig.host()).await?,
            second.clone(),
            "account",
            json!({"op":"sign_out"}),
        ));
        sleep(Duration::from_millis(500)).await;
        // Committed or not: a read sees the sign-out once it commits.
        let whoami = rig.call(&second, "account", json!({"op":"whoami"})).await?;
        let committed_between = whoami["ok"] != true;
        held.release();
        let reply = timeout(WAIT, upload).await???;
        ok(timeout(WAIT, sign_out).await???);
        let stills = rig.stills(&owner, VOICE).await?;
        if committed_between {
            assert_eq!(
                stills["stills"].as_array().map(Vec::len),
                Some(0),
                "a frame stored after its session's sign-out committed survived: {reply}"
            );
        } else {
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(stills["stills"].as_array().map(Vec::len), Some(1), "{stills}");
        }
        // Either way the signed-out session uploads nothing more.
        let again = rig.put_still(&second, VOICE, 21, generation, BASELINE).await?;
        assert_ne!(again["ok"], true, "{again}");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP14 item 12. A row flush that commits a row and then fails still
/// announces that row's room (its chat event), not only the rows of a
/// flush that succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_committed_before_a_failure_are_announced() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let (seq, _) = rig.cursors(&owner).await?;
        rig.holds.fail("row_committed", true);
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        rig.rows_until(VOICE, |rows| rows.iter().any(|r| r["kind"] == "live"))
            .await?;
        let seqs = chat_seqs_until(&rig, seq, VOICE, |seqs| !seqs.is_empty()).await;
        rig.holds.fail("row_committed", false);
        let seqs = seqs.context("the committed row's chat event never went out")?;
        assert_eq!(seqs.len(), 1, "{seqs:?}");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}

/// WP14 item 14. The row writer publishes its rows' chat events before it
/// lets the writer go: a later commit in the same room's chat cannot be
/// announced first, so a room's chat events arrive in commit order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn row_chat_events_keep_commit_order() -> Result<()> {
    bounded(async {
        let rig = Rig::new().await?;
        let owner = rig.owner_session.clone();
        let sent = rig
            .owner(
                "history",
                json!({"op":"send_message","channel_id":VOICE,"client_message_id":"m","body":"before"}),
            )
            .await?;
        let message = sent["message"]["message_id"].as_i64().context("message id")?;
        let (seq, _) = rig.cursors(&owner).await?;
        let held = rig.holds.arm("rows_written");
        let _live = rig.media(&owner, VOICE, video(21)).await?;
        ensure!(held.reached(WAIT).await, "the row writer never wrote");
        // A later commit in the room's chat (an edit moves its change
        // cursor) while the row writer has let the writer go.
        rig.owner(
            "history",
            json!({"op":"edit_message","channel_id":VOICE,"message_id":message,"body":"edited"}),
        )
        .await?;
        held.release();
        let seqs = chat_seqs_until(&rig, seq, VOICE, |seqs| seqs.len() >= 2).await?;
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "out of commit order: {seqs:?}");
        rig.owner.close();
        rig.host.unwrap().stop().await
    })
    .await
}
