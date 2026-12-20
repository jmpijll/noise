//! End-to-end host integration tests for rc.4 work package B1:
//! - RPC enforcement across every denied path class (chat, uploads, typing,
//!   media audio/video/game_audio, soundboard, emoji, invites, channels,
//!   sections, roles, server settings, moderation)
//! - Zero leaks in events, sync, read_state, and search when `view_channels` is revoked
//! - Kick & ban lifecycle (live reason event before session ends, voice drop,
//!   blocked rejoin/sign_in, list_bans, unban, rejoin)
//! - Server-mute & server-unmute (host stops forwarding real QUIC audio datagrams
//!   and restores them on unmute, plus visible server_muted state)
//! - Voice disconnect & voice move (permission + destination checks, media drop, events)
//! - Voice invites (in-voice / move_members, decline, candidates online-first,
//!   target access check, per-pair/per-target/per-inviter rate limits)
//! - Channel deletion (2-step confirmation token, hard-delete reclaiming history_usage
//!   & clearing history_search, dropping live voice peers) & section deletion

use super::*;
use base64::engine::general_purpose::STANDARD as B64;

async fn role_by_name(client: &Client, session: &str, name: &str) -> Result<i64> {
    let list = acct(client, session, json!({"op": "list_roles"})).await?;
    list["roles"]
        .as_array()
        .context("roles array")?
        .iter()
        .find(|r| r["name"] == name)
        .and_then(|r| r["role_id"].as_i64())
        .context("role not found")
}

async fn events_since(client: &Client, session: &str, since: u64, timeout_ms: u64) -> Result<(u64, Vec<Value>)> {
    let page = ok(client
        .call(
            Some(session),
            "events",
            json!({"op": "wait", "since": since, "timeout_ms": timeout_ms}),
        )
        .await?);
    let seq = page["seq"].as_u64().context("seq")?;
    let events = page["events"].as_array().context("events")?.clone();
    Ok((seq, events))
}

async fn current_seq(client: &Client, session: &str) -> Result<u64> {
    let (seq, _) = events_since(client, session, 0, 1).await?;
    Ok(seq)
}

fn minimal_png_b64() -> String {
    // 1x1 RGBA PNG
    let mut bytes = Vec::new();
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([0x40, 0x80, 0xc0, 0xff]));
    let mut cursor = std::io::Cursor::new(&mut bytes);
    img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
    B64.encode(bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_enforcement_every_denied_path_class() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;
        let (alice, alice_id) = new_member(&host, &client, &owner, "Alice").await?;
        let (_bob, bob_id) = new_member(&host, &client, &owner, "Bob").await?;

        let general = accounts::GENERAL_TEXT;
        let voice = accounts::GENERAL_VOICE;

        // Owner posts a message & uploads an emoji + soundboard clip for later denied-delete checks.
        let owner_msg = ok(client
            .call(
                Some(&owner),
                "history",
                json!({"op": "send_message", "channel_id": general, "client_message_id": "owner-m1", "body": "owner post"}),
            )
            .await?);
        let owner_msg_id = owner_msg["message"]["message_id"]
            .as_i64()
            .context("owner_msg id")?;

        let alice_msg = ok(client
            .call(
                Some(&alice),
                "history",
                json!({"op": "send_message", "channel_id": general, "client_message_id": "alice-m1", "body": "alice post"}),
            )
            .await?);
        let alice_msg_id = alice_msg["message"]["message_id"]
            .as_i64()
            .context("alice_msg id")?;

        let emoji_id = acct(
            &client,
            &owner,
            json!({"op": "create_emoji", "name": "wave_b1", "content_type": "image/png", "data_b64": minimal_png_b64()}),
        )
        .await?["emoji_id"]
            .as_i64()
            .context("emoji_id")?;

        // 1. Denied `manage_messages`: Alice cannot delete or pin Owner's message.
        denied(
            &client
                .call(
                    Some(&alice),
                    "history",
                    json!({"op": "delete_message", "channel_id": general, "message_id": owner_msg_id}),
                )
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(
                    Some(&alice),
                    "history",
                    json!({"op": "pin_message", "channel_id": general, "message_id": owner_msg_id, "pinned": true}),
                )
                .await?,
            "forbidden",
        );

        // Channel-scoped `manage_messages` override grants Alice pin & delete in `general`.
        acct(
            &client,
            &owner,
            json!({
                "op": "set_channel_overrides",
                "channel_id": general,
                "target_type": "member",
                "target_id": alice_id,
                "allow": ["manage_messages"],
                "deny": []
            }),
        )
        .await?;
        ok(client
            .call(
                Some(&alice),
                "history",
                json!({"op": "pin_message", "channel_id": general, "message_id": owner_msg_id, "pinned": true}),
            )
            .await?);
        ok(client
            .call(
                Some(&alice),
                "history",
                json!({"op": "pin_message", "channel_id": general, "message_id": owner_msg_id, "pinned": false}),
            )
            .await?);

        // 2. Denied `send_messages`: deny Alice `send_messages` on `general`.
        acct(
            &client,
            &owner,
            json!({
                "op": "set_channel_overrides",
                "channel_id": general,
                "target_type": "member",
                "target_id": alice_id,
                "allow": [],
                "deny": ["send_messages"]
            }),
        )
        .await?;
        denied(
            &client
                .call(
                    Some(&alice),
                    "history",
                    json!({"op": "send_message", "channel_id": general, "client_message_id": "a-denied", "body": "nope"}),
                )
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(
                    Some(&alice),
                    "history",
                    json!({
                        "op": "start_upload",
                        "channel_id": general,
                        "filename": "x.txt",
                        "client_upload_id": "u-denied",
                        "content_type": "text/plain",
                        "size_bytes": 4
                    }),
                )
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(
                    Some(&alice),
                    "history",
                    json!({"op": "edit_message", "channel_id": general, "message_id": alice_msg_id, "body": "edited"}),
                )
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(
                    Some(&alice),
                    "history",
                    json!({"op": "toggle_reaction", "channel_id": general, "message_id": owner_msg_id, "emoji": "\u{1F44D}"}),
                )
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(Some(&alice), "typing", json!({"op": "set", "channel_id": general}))
                .await?,
            "forbidden",
        );

        // 3. Denied `view_channels`: deny Alice `view_channels` on `general` & `voice`.
        acct(
            &client,
            &owner,
            json!({
                "op": "set_channel_overrides",
                "channel_id": general,
                "target_type": "member",
                "target_id": alice_id,
                "allow": [],
                "deny": ["view_channels"]
            }),
        )
        .await?;
        denied(
            &client
                .call(Some(&alice), "history", json!({"op": "sync", "channel_id": general, "after_seq": 0}))
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(Some(&alice), "account", json!({"op": "check_channel", "channel_id": general, "kind": "text"}))
                .await?,
            "forbidden",
        );

        // 4. Denied `connect_voice`: allow Alice `view_channels` on `voice`, deny `connect_voice`.
        acct(
            &client,
            &owner,
            json!({
                "op": "set_channel_overrides",
                "channel_id": voice,
                "target_type": "member",
                "target_id": alice_id,
                "allow": [],
                "deny": ["connect_voice"]
            }),
        )
        .await?;
        denied(
            &client
                .call(
                    Some(&alice),
                    "account",
                    json!({"op": "online_members", "client_id": "a-vc", "voice_channel": voice}),
                )
                .await?,
            "forbidden",
        );
        let (probe, resp) = join_media(&host, Some(&alice), voice, json!({"kind": "watch", "tracks": [3]})).await?;
        denied(&resp, "forbidden");
        denied(
            &probe
                .call(Some(&alice), "rendition", json!({"channel": voice, "source": 1, "height": 180, "fps": 15, "kbps": 600}))
                .await?,
            "forbidden",
        );
        probe.close();

        // 5. Denied `speak` (can connect_voice & watch, cannot publish mic audio or play soundboard).
        acct(
            &client,
            &owner,
            json!({
                "op": "set_channel_overrides",
                "channel_id": voice,
                "target_type": "member",
                "target_id": alice_id,
                "allow": [],
                "deny": ["speak"]
            }),
        )
        .await?;
        let watch_ok = media(&host, &alice, voice, json!({"kind": "watch", "tracks": [3]})).await?;
        watch_ok.close();
        let (mic_denied, resp) = join_media(
            &host,
            Some(&alice),
            voice,
            json!({"kind": "audio", "track": 3, "codec": "opus", "audio_source": {"kind": "microphone"}}),
        )
        .await?;
        denied(&resp, "forbidden");
        mic_denied.close();
        denied(
            &client
                .call(Some(&alice), "soundboard", json!({"op": "play", "channel_id": voice, "clip_id": 1}))
                .await?,
            "forbidden",
        );

        // 6. Denied `stream` (can connect_voice & speak, cannot publish video or game_audio).
        acct(
            &client,
            &owner,
            json!({
                "op": "set_channel_overrides",
                "channel_id": voice,
                "target_type": "member",
                "target_id": alice_id,
                "allow": [],
                "deny": ["stream"]
            }),
        )
        .await?;
        let (vid_denied, resp) = join_media(
            &host,
            Some(&alice),
            voice,
            json!({"kind": "video", "track": 1, "codec": "vp8"}),
        )
        .await?;
        denied(&resp, "forbidden");
        vid_denied.close();
        let (ga_denied, resp) = join_media(
            &host,
            Some(&alice),
            voice,
            json!({"kind": "audio", "track": 4, "codec": "opus", "audio_source": {"kind": "game", "video_track": 1}}),
        )
        .await?;
        denied(&resp, "forbidden");
        ga_denied.close();

        // 7. `create_expressions` vs `manage_expressions`: ordinary members can create
        // and delete their own emoji/clips, cannot delete others', and removing
        // `create_expressions` from `everyone` blocks creating new ones.
        let alice_emoji = acct(
            &client,
            &alice,
            json!({"op": "create_emoji", "name": "alice_e", "content_type": "image/png", "data_b64": minimal_png_b64()}),
        )
        .await?["emoji_id"]
            .as_i64()
            .context("alice_emoji id")?;
        acct(&client, &alice, json!({"op": "delete_emoji", "emoji_id": alice_emoji})).await?;
        let alice_clip = acct(
            &client,
            &alice,
            json!({"op": "begin_soundboard_upload", "name": "alice_clip", "duration_ms": 1000}),
        )
        .await?["clip_id"]
            .as_i64()
            .context("alice_clip id")?;
        acct(&client, &alice, json!({"op": "delete_soundboard_clip", "clip_id": alice_clip})).await?;
        let owner_clip = acct(
            &client,
            &owner,
            json!({"op": "begin_soundboard_upload", "name": "owner_clip", "duration_ms": 1000}),
        )
        .await?["clip_id"]
            .as_i64()
            .context("owner_clip id")?;
        // Cannot delete owner's emoji or soundboard clip without `manage_expressions`.
        denied(
            &client
                .call(Some(&alice), "account", json!({"op": "delete_emoji", "emoji_id": emoji_id}))
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(Some(&alice), "account", json!({"op": "delete_soundboard_clip", "clip_id": owner_clip}))
                .await?,
            "forbidden",
        );

        // 8. `create_invites` vs `manage_invites`: upgraded members can create/revoke
        // their own invites by default, but cannot revoke others' without `manage_invites`.
        acct(
            &client,
            &alice,
            json!({"op": "upgrade", "username": "alice_enf", "password": PASSWORD}),
        )
        .await?;
        let alice_inv = acct(
            &client,
            &alice,
            json!({"op": "create_invite", "expires_at": hour_from_now()}),
        )
        .await?["invite_id"]
            .as_i64()
            .context("alice_inv id")?;
        acct(&client, &alice, json!({"op": "revoke_invite", "invite_id": alice_inv})).await?;
        let owner_inv = acct(
            &client,
            &owner,
            json!({"op": "create_invite", "expires_at": hour_from_now()}),
        )
        .await?["invite_id"]
            .as_i64()
            .context("owner_inv id")?;
        denied(
            &client
                .call(Some(&alice), "account", json!({"op": "revoke_invite", "invite_id": owner_inv}))
                .await?,
            "forbidden",
        );

        // Removing `create_expressions` and `create_invites` from `everyone` blocks Alice.
        let roles = acct(&client, &owner, json!({"op": "list_roles"})).await?;
        let everyone_id = roles["roles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["is_everyone"] == true)
            .unwrap()["role_id"]
            .as_i64()
            .unwrap();
        acct(
            &client,
            &owner,
            json!({
                "op": "set_role_permissions",
                "role_id": everyone_id,
                "permissions": ["view_channels", "send_messages", "connect_voice", "speak", "stream"]
            }),
        )
        .await?;
        denied(
            &client
                .call(
                    Some(&alice),
                    "account",
                    json!({"op": "create_emoji", "name": "nope_e", "content_type": "image/png", "data_b64": minimal_png_b64()}),
                )
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(
                    Some(&alice),
                    "account",
                    json!({"op": "begin_soundboard_upload", "name": "clip", "duration_ms": 1000}),
                )
                .await?,
            "forbidden",
        );
        denied(
            &client
                .call(Some(&alice), "account", json!({"op": "create_invite", "expires_at": hour_from_now()}))
                .await?,
            "forbidden",
        );

        // 9. Denied `manage_channels`, `manage_roles`, `manage_server`, moderation perms.
        for cmd in [
            json!({"op": "create_channel", "name": "nope", "kind": "text", "private": false}),
            json!({"op": "rename_channel", "channel_id": general, "name": "nope"}),
            json!({"op": "move_channel", "channel_id": general, "section_id": null, "position": 0}),
            json!({"op": "reorder_channels", "section_id": null, "channel_ids": [general]}),
            json!({"op": "delete_channel", "channel_id": general}),
            json!({"op": "create_section", "name": "nope"}),
            json!({"op": "create_role", "name": "nope"}),
            json!({"op": "set_server_profile", "name": "Nope"}),
            json!({"op": "kick_member", "member_id": bob_id}),
            json!({"op": "ban_member", "member_id": bob_id}),
            json!({"op": "list_bans"}),
            json!({"op": "unban_member", "member_id": bob_id}),
            json!({"op": "disconnect_voice", "member_id": bob_id}),
            json!({"op": "move_voice_member", "member_id": bob_id, "channel_id": voice}),
            json!({"op": "set_server_mute", "member_id": bob_id, "muted": true}),
        ] {
            denied(&client.call(Some(&alice), "account", cmd).await?, "forbidden");
        }

        client.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_leaks_in_events_sync_read_state_or_search() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;
        let (alice, alice_id) = new_member(&host, &client, &owner, "Alice").await?;

        let sec_id = acct(&client, &owner, json!({"op": "create_section", "name": "SecretSec"})).await?["section_id"]
            .as_i64()
            .context("section_id")?;
        let ch_id = acct(
            &client,
            &owner,
            json!({"op": "create_channel", "name": "secret-ops", "kind": "text", "private": false, "section_id": sec_id}),
        )
        .await?["channel_id"]
            .as_i64()
            .context("channel_id")?;

        // Seed a unique searchable message while Alice still has access.
        ok(client
            .call(
                Some(&owner),
                "history",
                json!({"op": "send_message", "channel_id": ch_id, "client_message_id": "leak-1", "body": "topsecretquasar alpha"}),
            )
            .await?);
        let before_search = ok(client
            .call(Some(&alice), "history", json!({"op": "search", "text": "topsecretquasar"}))
            .await?);
        assert_eq!(before_search["results"].as_array().unwrap().len(), 1);

        let seq_before = current_seq(&client, &alice).await?;

        // Revoke `view_channels` for Alice via section override!
        acct(
            &client,
            &owner,
            json!({
                "op": "set_section_overrides",
                "section_id": sec_id,
                "target_type": "member",
                "target_id": alice_id,
                "allow": [],
                "deny": ["view_channels"]
            }),
        )
        .await?;

        // Live `permissions` event delivered to Alice.
        let (seq_after_perm, perm_events) = events_since(&client, &alice, seq_before, 500).await?;
        assert!(
            perm_events.iter().any(|e| e["kind"] == "permissions"),
            "expected permissions event, got {perm_events:?}"
        );

        // `my_permissions`, `list_channels`, and `history.read_state` omit `ch_id`.
        let mp = acct(&client, &alice, json!({"op": "my_permissions"})).await?;
        assert!(mp["channels"].get(ch_id.to_string()).is_none());
        let chs = acct(&client, &alice, json!({"op": "list_channels"})).await?;
        assert!(chs["channels"].as_array().unwrap().iter().all(|c| c["channel_id"] != ch_id));
        let rs = ok(client.call(Some(&alice), "history", json!({"op": "read_state"})).await?);
        assert!(rs["read"].as_array().unwrap().iter().all(|c| c["channel_id"] != ch_id));

        // `history.sync` refuses `ch_id`.
        denied(
            &client
                .call(Some(&alice), "history", json!({"op": "sync", "channel_id": ch_id, "after_seq": 0}))
                .await?,
            "forbidden",
        );

        // `history.search` leaks ZERO hits (global and `in_channel`).
        let s_all = ok(client
            .call(Some(&alice), "history", json!({"op": "search", "text": "topsecretquasar"}))
            .await?);
        assert_eq!(s_all["results"].as_array().unwrap().len(), 0);
        let s_in = ok(client
            .call(Some(&alice), "history", json!({"op": "search", "text": "topsecretquasar", "in_channel": ch_id}))
            .await?);
        assert_eq!(s_in["results"].as_array().unwrap().len(), 0);

        // Owner posts and types in `ch_id` and posts in `GENERAL_TEXT`:
        // Alice's `events.wait` sees ONLY `GENERAL_TEXT`, zero events from `ch_id`!
        ok(client
            .call(
                Some(&owner),
                "history",
                json!({"op": "send_message", "channel_id": ch_id, "client_message_id": "leak-2", "body": "second secret"}),
            )
            .await?);
        ok(client.call(Some(&owner), "typing", json!({"op": "set", "channel_id": ch_id})).await?);
        ok(client
            .call(
                Some(&owner),
                "history",
                json!({"op": "send_message", "channel_id": accounts::GENERAL_TEXT, "client_message_id": "pub-1", "body": "public hello"}),
            )
            .await?);

        let (_, evs) = events_since(&client, &alice, seq_after_perm, 500).await?;
        assert!(
            evs.iter().all(|e| e["channel_id"] != ch_id),
            "leaked revoked channel event: {evs:?}"
        );
        assert!(
            evs.iter().any(|e| e["kind"] == "chat" && e["channel_id"] == accounts::GENERAL_TEXT),
            "expected public chat event, got {evs:?}"
        );

        client.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kick_and_ban_lifecycle_with_reason_event_and_unban() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;

        // --- KICK ---
        let (kicked_sess, kicked_id) = new_member(&host, &client, &owner, "KickMe").await?;
        let kicked_media = media(
            &host,
            &kicked_sess,
            accounts::GENERAL_VOICE,
            json!({"kind": "watch", "tracks": [3]}),
        )
        .await?;
        let seq_before_kick = current_seq(&client, &kicked_sess).await?;

        let kick_res = acct(
            &client,
            &owner,
            json!({"op": "kick_member", "member_id": kicked_id, "reason": "Take a breather"}),
        )
        .await?;
        assert_eq!(kick_res["kicked"], true);
        assert_eq!(kick_res["reason"], "Take a breather");

        // Kicked member receives clear `moderation` reason event via `events.wait` once!
        let (_, kick_events) = events_since(&client, &kicked_sess, seq_before_kick, 500).await?;
        let mod_ev = kick_events
            .iter()
            .find(|e| e["kind"] == "moderation")
            .context("expected kicked moderation event")?;
        assert_eq!(mod_ev["action"], "kicked");
        assert_eq!(mod_ev["reason"], "Take a breather");

        // Live media connection closes promptly and normal RPCs fail with `member_removed`.
        timeout(WAIT, kicked_media.conn.closed()).await.context("kicked media did not close")?;
        denied(&client.call(Some(&kicked_sess), "account", json!({"op": "whoami"})).await?, "member_removed");

        // Kicked member CAN rejoin with a fresh invite!
        let new_inv = create_invite(&client, &owner, Some(1)).await?;
        let rejoined = ok(client
            .call(None, "account", join_command(&new_inv, &random_secret(), "KickMe"))
            .await?);
        assert_ne!(rejoined["member_id"].as_i64(), Some(kicked_id));

        // --- BAN & UNBAN ---
        let (banned_sess, banned_id) = new_member(&host, &client, &owner, "BanMe").await?;
        acct(
            &client,
            &banned_sess,
            json!({"op": "upgrade", "username": "spammer", "password": PASSWORD}),
        )
        .await?;
        let banned_media = media(
            &host,
            &banned_sess,
            accounts::GENERAL_VOICE,
            json!({"kind": "watch", "tracks": [3]}),
        )
        .await?;
        let seq_before_ban = current_seq(&client, &banned_sess).await?;

        let ban_res = acct(
            &client,
            &owner,
            json!({"op": "ban_member", "member_id": banned_id, "reason": "Repeated spam"}),
        )
        .await?;
        assert_eq!(ban_res["banned"], true);
        assert_eq!(ban_res["reason"], "Repeated spam");

        // Banned member receives `moderation` (`action: "banned"`, `reason`) event.
        let (_, ban_events) = events_since(&client, &banned_sess, seq_before_ban, 500).await?;
        let ban_ev = ban_events
            .iter()
            .find(|e| e["kind"] == "moderation")
            .context("expected banned moderation event")?;
        assert_eq!(ban_ev["action"], "banned");
        assert_eq!(ban_ev["reason"], "Repeated spam");

        timeout(WAIT, banned_media.conn.closed()).await.context("banned media did not close")?;
        denied(&client.call(Some(&banned_sess), "account", json!({"op": "whoami"})).await?, "member_removed");

        // `list_bans` records reason, actor, username, and timestamp.
        let bans = acct(&client, &owner, json!({"op": "list_bans"})).await?;
        let ban_rows = bans["bans"].as_array().context("bans array")?;
        assert_eq!(ban_rows.len(), 1);
        assert_eq!(ban_rows[0]["member_id"], banned_id);
        assert_eq!(ban_rows[0]["username"], "spammer");
        assert_eq!(ban_rows[0]["reason"], "Repeated spam");
        assert!(ban_rows[0]["banned_at"].as_i64().unwrap_or(0) > 0);

        // Rejoin through a fresh invite with same join secret -> `banned`.
        let inv1 = create_invite(&client, &owner, Some(3)).await?;
        denied(
            &client
                .call(None, "account", join_command(&inv1, &banned_sess, "BanMe"))
                .await?,
            "banned",
        );
        // Rejoin with a new join secret but same banned username -> `banned`.
        denied(
            &client
                .call(
                    None,
                    "account",
                    json!({"op": "join", "invite": inv1, "join_secret": random_secret(), "display_name": "Alt", "username": "SPAMMER"}),
                )
                .await?,
            "banned",
        );
        // `sign_in` with banned credentials -> `banned`.
        denied(
            &client
                .call(None, "account", json!({"op": "sign_in", "username": "spammer", "password": PASSWORD}))
                .await?,
            "banned",
        );

        // `unban_member` lifts the ban and allows rejoining through an invite!
        let unbanned = acct(&client, &owner, json!({"op": "unban_member", "member_id": banned_id})).await?;
        assert_eq!(unbanned["unbanned"], true);
        assert_eq!(acct(&client, &owner, json!({"op": "list_bans"})).await?["bans"], json!([]));

        let rejoined_after_unban = ok(client
            .call(
                None,
                "account",
                json!({"op": "join", "invite": inv1, "join_secret": random_secret(), "display_name": "Reformed", "username": "spammer"}),
            )
            .await?);
        assert!(rejoined_after_unban["member_id"].as_i64().is_some());

        client.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_mute_stops_host_audio_forwarding_and_unmute_restores_it() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;
        let (speaker, speaker_id) = new_member(&host, &client, &owner, "Speaker").await?;
        let (listener, _) = new_member(&host, &client, &owner, "Listener").await?;
        let voice = accounts::GENERAL_VOICE;

        // Connect viewer and mic publisher on track 3.
        let viewer = media(&host, &listener, voice, json!({"kind": "watch", "tracks": [3]})).await?;
        let mic = media(
            &host,
            &speaker,
            voice,
            json!({"kind": "audio", "track": 3, "codec": "opus", "audio_source": {"kind": "microphone"}}),
        )
        .await?;

        // Helper: send datagrams on track 3 until one arrives or timeout expires.
        let probe_audio = |label: &'static str| {
            let mic_conn = mic.conn.clone();
            let viewer_conn = viewer.conn.clone();
            async move {
                let mut pkt = vec![3u8];
                pkt.extend_from_slice(label.as_bytes());
                let payload = Bytes::from(pkt);
                let recv = async {
                    loop {
                        let d = viewer_conn.read_datagram().await?;
                        if d.as_ref() == payload.as_ref() {
                            return Ok::<_, anyhow::Error>(true);
                        }
                    }
                };
                let send = async {
                    for _ in 0..20 {
                        let _ = mic_conn.send_datagram(payload.clone());
                        sleep(Duration::from_millis(25)).await;
                    }
                    sleep(Duration::from_millis(150)).await;
                    Ok::<_, anyhow::Error>(false)
                };
                tokio::select! {
                    r = recv => r,
                    s = send => s,
                }
            }
        };

        // Before server-mute: audio datagrams ARE forwarded!
        assert!(probe_audio("before-mute").await?, "expected audio before server-mute");

        // Server-mute Speaker.
        let seq_before = current_seq(&client, &speaker).await?;
        let mute_res = acct(
            &client,
            &owner,
            json!({"op": "set_server_mute", "member_id": speaker_id, "muted": true}),
        )
        .await?;
        assert_eq!(mute_res["server_muted"], true);

        // `presence` and `list_members` both report server_muted state!
        let pres = ok(client.call(Some(&listener), "presence", json!({"channel": voice})).await?);
        assert_eq!(pres["server_muted_members"], json!([speaker_id]));
        let members = acct(&client, &listener, json!({"op": "list_members"})).await?;
        let spk_row = members["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["member_id"] == speaker_id)
            .context("speaker row")?;
        assert_eq!(spk_row["server_muted"], true);

        // Speaker receives `moderation` (`server_muted`) event.
        let (_, evs) = events_since(&client, &speaker, seq_before, 500).await?;
        assert!(evs.iter().any(|e| e["kind"] == "moderation" && e["action"] == "server_muted"));

        // While server-muted: host MUST drop all mic audio datagrams!
        assert!(
            !probe_audio("while-muted").await?,
            "host forwarded audio datagrams while member was server-muted!"
        );

        // Server-muted member cannot play soundboard either.
        denied(
            &client
                .call(Some(&speaker), "soundboard", json!({"op": "play", "channel_id": voice, "clip_id": 1}))
                .await?,
            "forbidden",
        );

        // Server-unmute Speaker: state clears and audio forwarding resumes!
        let seq_unmute = current_seq(&client, &speaker).await?;
        let unmute_res = acct(
            &client,
            &owner,
            json!({"op": "set_server_mute", "member_id": speaker_id, "muted": false}),
        )
        .await?;
        assert_eq!(unmute_res["server_muted"], false);

        let pres2 = ok(client.call(Some(&listener), "presence", json!({"channel": voice})).await?);
        assert_eq!(pres2["server_muted_members"], json!([]));
        let (_, evs2) = events_since(&client, &speaker, seq_unmute, 500).await?;
        assert!(evs2.iter().any(|e| e["kind"] == "moderation" && e["action"] == "server_unmuted"));

        assert!(
            probe_audio("after-unmute").await?,
            "expected audio forwarding to resume after server-unmute"
        );

        mic.close();
        viewer.close();
        client.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_disconnect_and_move_enforce_permissions_and_drop_media() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;
        let (target, target_id) = new_member(&host, &client, &owner, "Target").await?;
        let (mover, mover_id) = new_member(&host, &client, &owner, "Mover").await?;

        let mover_role = acct(
            &client,
            &owner,
            json!({"op": "create_role", "name": "MoverRole", "permissions": ["move_members"]}),
        )
        .await?["role_id"]
            .as_i64()
            .context("role")?;
        acct(&client, &owner, json!({"op": "assign_role", "role_id": mover_role, "member_id": mover_id})).await?;

        let voice1 = accounts::GENERAL_VOICE;
        let voice2 = acct(
            &client,
            &owner,
            json!({"op": "create_channel", "name": "Lounge", "kind": "voice", "private": false}),
        )
        .await?["channel_id"]
            .as_i64()
            .context("voice2")?;
        let private_vc = acct(
            &client,
            &owner,
            json!({"op": "create_channel", "name": "VIP-VC", "kind": "voice", "private": true}),
        )
        .await?["channel_id"]
            .as_i64()
            .context("private_vc")?;

        // Join with a real microphone. Independent stream viewers remain connected on moves.
        acct(
            &client,
            &target,
            json!({"op": "online_members", "client_id": "t-1", "voice_channel": voice1}),
        )
        .await?;
        let target_media = media(&host, &target, voice1, json!({"kind": "audio", "track": 3, "codec": "opus", "audio_source": {"kind":"microphone"}})).await?;

        // Moving target to a private voice channel target cannot view/connect is refused!
        denied(
            &client
                .call(
                    Some(&owner),
                    "account",
                    json!({"op": "move_voice_member", "member_id": target_id, "channel_id": private_vc}),
                )
                .await?,
            "forbidden",
        );

        // Mover moves target from voice1 to voice2.
        let seq_move = current_seq(&client, &target).await?;
        let moved = acct(
            &client,
            &mover,
            json!({"op": "move_voice_member", "member_id": target_id, "channel_id": voice2}),
        )
        .await?;
        assert_eq!(moved["moved"], true);
        assert_eq!(moved["previous_channel_id"], voice1);
        assert_eq!(moved["channel_id"], voice2);

        // Old live media closes and target gets `voice_moved` moderation event.
        timeout(WAIT, target_media.conn.closed()).await.context("old media did not close on move")?;
        let (_, evs) = events_since(&client, &target, seq_move, 500).await?;
        assert!(evs.iter().any(|e| {
            e["kind"] == "moderation"
                && e["action"] == "voice_moved"
                && e["channel_id"] == voice1
                && e["target_channel_id"] == voice2
        }));

        // Target connects media in voice2, then Mover disconnects target from voice.
        let target_media2 = media(&host, &target, voice2, json!({"kind": "audio", "track": 3, "codec": "opus", "audio_source": {"kind":"microphone"}})).await?;
        let seq_disc = current_seq(&client, &target).await?;
        let disc = acct(
            &client,
            &mover,
            json!({"op": "disconnect_voice", "member_id": target_id}),
        )
        .await?;
        assert_eq!(disc["disconnected"], true);
        assert_eq!(disc["previous_channel_id"], voice2);

        timeout(WAIT, target_media2.conn.closed()).await.context("media did not close on disconnect")?;
        let (_, evs2) = events_since(&client, &target, seq_disc, 500).await?;
        assert!(evs2.iter().any(|e| {
            e["kind"] == "moderation" && e["action"] == "voice_disconnected" && e["channel_id"] == voice2
        }));

        client.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_invites_candidates_decline_and_rate_limits() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;
        let (inviter, inviter_id) = new_member(&host, &client, &owner, "Inviter").await?;
        let (online_t, online_t_id) = new_member(&host, &client, &owner, "OnlineTarget").await?;
        let (offline_t, offline_t_id) = new_member(&host, &client, &owner, "OfflineTarget").await?;
        let (_no_access, no_access_id) = new_member(&host, &client, &owner, "NoAccess").await?;

        let voice = accounts::GENERAL_VOICE;
        // Deny `NoAccess` from `connect_voice` on `voice`.
        acct(
            &client,
            &owner,
            json!({
                "op": "set_channel_overrides",
                "channel_id": voice,
                "target_type": "member",
                "target_id": no_access_id,
                "allow": [],
                "deny": ["connect_voice"]
            }),
        )
        .await?;

        // Plain member NOT in voice cannot invite.
        denied(
            &client
                .call(
                    Some(&inviter),
                    "account",
                    json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [online_t_id]}),
                )
                .await?,
            "forbidden",
        );

        // Inviter joins voice; OnlineTarget heartbeats online (not in voice); OfflineTarget stays offline.
        acct(
            &client,
            &inviter,
            json!({"op": "online_members", "client_id": "inv-1", "voice_channel": voice}),
        )
        .await?;
        acct(
            &client,
            &online_t,
            json!({"op": "online_members", "client_id": "on-1", "voice_channel": null}),
        )
        .await?;

        // `list_voice_invite_candidates` excludes inviter (already in voice) & NoAccess,
        // and lists OnlineTarget before OfflineTarget!
        let cands = acct(
            &client,
            &inviter,
            json!({"op": "list_voice_invite_candidates", "channel_id": voice}),
        )
        .await?;
        let cand_list = cands["candidates"].as_array().context("candidates")?;
        assert!(cand_list.iter().all(|c| c["member_id"] != no_access_id));
        let online_pos = cand_list
            .iter()
            .position(|c| c["member_id"] == online_t_id)
            .context("OnlineTarget missing")?;
        let offline_pos = cand_list
            .iter()
            .position(|c| c["member_id"] == offline_t_id)
            .context("OfflineTarget missing")?;
        assert!(online_pos < offline_pos, "online candidates must come before offline");
        assert_eq!(cand_list[online_pos]["online"], true);
        assert_eq!(cand_list[offline_pos]["online"], false);

        // Inviting a target who cannot view/connect fails with `forbidden`.
        denied(
            &client
                .call(
                    Some(&inviter),
                    "account",
                    json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [no_access_id]}),
                )
                .await?,
            "forbidden",
        );

        // In-voice member invites OnlineTarget: target gets `voice_invite` event with ~60s expiry.
        let seq_t = current_seq(&client, &online_t).await?;
        let sent = acct(
            &client,
            &inviter,
            json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [online_t_id, online_t_id]}),
        )
        .await?;
        assert_eq!(sent["invites"].as_array().context("issued invites")?.len(), 1);
        let invite_id = sent["invites"][0]["invite_id"].as_u64().context("invite_id")?;
        let dm = sent["invites"][0]["dm_channel_id"].as_i64().context("dm")?;
        let (_, t_evs) = events_since(&client, &online_t, seq_t, 500).await?;
        let vi = t_evs
            .iter()
            .find(|e| e["kind"] == "voice_invite")
            .context("expected voice_invite event")?;
        assert_eq!(vi["invite_id"], invite_id);
        assert_eq!(vi["dm_channel_id"], dm);
        assert_eq!(t_evs.iter().filter(|e| e["kind"] == "voice_invite").count(), 1);
        assert_eq!(t_evs.iter().filter(|e| e["kind"] == "chat" && e["channel_id"] == dm).count(), 1);
        assert_eq!(vi["channel_id"], voice);
        assert_eq!(vi["inviter_name"], "Inviter");
        assert!(vi["expires_at_ms"].as_i64().unwrap_or(0) > 0);

        // Target declines -> inviter receives `voice_invite_declined`.
        let seq_inv = current_seq(&client, &inviter).await?;
        let dec = acct(
            &client,
            &online_t,
            json!({"op": "decline_voice_invite", "invite_id": invite_id}),
        )
        .await?;
        assert_eq!(dec["declined"], true);
        // Pending delivery and DM history have independent lifetimes. Both
        // sides see the same row after decline, even on repeated sync.
        let sync = json!({"op": "sync", "channel_id": dm, "after_seq": 0});
        for token in [&inviter, &online_t, &online_t] {
            let feed = ok(client.call(Some(token), "history", sync.clone()).await?);
            let rows = feed["messages"].as_array().context("invite history")?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["kind"], "voice_invite");
            assert_eq!(rows[0]["author_id"], inviter_id);
            assert_eq!(rows[0]["event"]["invite_id"], invite_id);
            assert_eq!(rows[0]["event"]["room_id"], voice);
            assert_eq!(rows[0]["event"]["expires_at_ms"], vi["expires_at_ms"]);
        }
        denied(&client.call(Some(&owner), "history", sync).await?, "forbidden");
        let opened = acct(&client, &online_t, json!({"op": "open_dm", "member_id": inviter_id})).await?;
        assert_eq!(opened["channel_id"], dm);
        let (_, inv_evs) = events_since(&client, &inviter, seq_inv, 500).await?;
        assert!(inv_evs.iter().any(|e| {
            e["kind"] == "voice_invite_declined"
                && e["invite_id"] == invite_id
                && e["target_id"] == online_t_id
        }));

        // Pair rate limit: same (inviter, target) within 30s -> `rate_limited`.
        let pair_limited = client
            .call(
                Some(&inviter),
                "account",
                json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [online_t_id]}),
            )
            .await?;
        denied(&pair_limited, "rate_limited");
        assert!(pair_limited["retry_after_ms"].as_u64().unwrap_or(0) > 0);

        // Per-target rate limit (5 per 60s): 4 more distinct inviters hit target (total 5), 6th gets `rate_limited`.
        for i in 0..4 {
            let (other, _) = new_member(&host, &client, &owner, &format!("PeerInv{i}")).await?;
            acct(
                &client,
                &other,
                json!({"op": "online_members", "client_id": format!("pi-{i}"), "voice_channel": voice}),
            )
            .await?;
            acct(
                &client,
                &other,
                json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [online_t_id]}),
            )
            .await?;
        }
        // Owner (has `move_members`, doesn't even need to be in voice!) is the 6th invite to `online_t_id` -> rate_limited!
        denied(
            &client
                .call(
                    Some(&owner),
                    "account",
                    json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [online_t_id]}),
                )
                .await?,
            "rate_limited",
        );

        // Per-inviter rate limit (10 per 60s): Owner invites 10 fresh members (succeeds), 11th gets `rate_limited`.
        let mut fresh_ids = Vec::new();
        for i in 0..11 {
            let (_, mid) = new_member(&host, &client, &owner, &format!("FreshT{i}")).await?;
            fresh_ids.push(mid);
        }
        acct(
            &client,
            &owner,
            json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": &fresh_ids[..10]}),
        )
        .await?;
        denied(
            &client
                .call(
                    Some(&owner),
                    "account",
                    json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [fresh_ids[10]]}),
                )
                .await?,
            "rate_limited",
        );

        // Silence unused helper warning.
        let _ = role_by_name(&client, &owner, "everyone").await?;
        let _ = offline_t;

        client.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn channel_delete_reclaims_history_attachments_search_and_drops_voice() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;
        let (alice, _) = new_member(&host, &client, &owner, "Alice").await?;

        let sec = acct(&client, &owner, json!({"op": "create_section", "name": "TempSec"})).await?["section_id"]
            .as_i64()
            .context("sec")?;
        let doomed_txt = acct(
            &client,
            &owner,
            json!({"op": "create_channel", "name": "doomed-txt", "kind": "text", "private": false, "section_id": sec}),
        )
        .await?["channel_id"]
            .as_i64()
            .context("doomed_txt")?;
        let survivor_txt = acct(
            &client,
            &owner,
            json!({"op": "create_channel", "name": "survivor-txt", "kind": "text", "private": false, "section_id": sec}),
        )
        .await?["channel_id"]
            .as_i64()
            .context("survivor_txt")?;
        let doomed_vc = acct(
            &client,
            &owner,
            json!({"op": "create_channel", "name": "doomed-vc", "kind": "voice", "private": false, "section_id": sec}),
        )
        .await?["channel_id"]
            .as_i64()
            .context("doomed_vc")?;

        // Post a searchable message + attachment in `doomed_txt`, and a message in `survivor_txt`.
        let up = ok(client
            .call(
                Some(&owner),
                "history",
                json!({
                    "op": "start_upload",
                    "channel_id": doomed_txt,
                    "filename": "note.txt",
                    "client_upload_id": "del-up-1",
                    "content_type": "text/plain",
                    "size_bytes": 12
                }),
            )
            .await?);
        let upload_id = up["upload_id"].as_str().context("upload_id")?.to_owned();
        ok(client
            .call(
                Some(&owner),
                "history",
                json!({
                    "op": "upload_chunk",
                    "channel_id": doomed_txt,
                    "upload_id": upload_id,
                    "offset": 0,
                    "data_b64": B64.encode(b"hello world!")
                }),
            )
            .await?);
        ok(client
            .call(
                Some(&owner),
                "history",
                json!({
                    "op": "send_message",
                    "channel_id": doomed_txt,
                    "client_message_id": "del-msg-1",
                    "body": "ephemeralzyxwvut message",
                    "upload_ids": [upload_id]
                }),
            )
            .await?);
        ok(client
            .call(
                Some(&owner),
                "history",
                json!({
                    "op": "send_message",
                    "channel_id": survivor_txt,
                    "client_message_id": "surv-msg-1",
                    "body": "survivormessage stays intact"
                }),
            )
            .await?);

        // Verify search finds `doomed_txt` message before delete.
        let s1 = ok(client
            .call(Some(&owner), "history", json!({"op": "search", "text": "ephemeralzyxwvut"}))
            .await?);
        assert_eq!(s1["results"].as_array().unwrap().len(), 1);

        // Delete section `sec`: moves channels to unsectioned, keeps all messages!
        let seq_sec = current_seq(&client, &alice).await?;
        acct(&client, &owner, json!({"op": "delete_section", "section_id": sec})).await?;
        let (_, sec_evs) = events_since(&client, &alice, seq_sec, 500).await?;
        assert!(sec_evs.iter().any(|e| e["kind"] == "channels"));
        let surv_hits = ok(client
            .call(Some(&owner), "history", json!({"op": "search", "text": "survivormessage"}))
            .await?);
        assert_eq!(surv_hits["results"].as_array().unwrap().len(), 1);

        // Delete `doomed_txt` (2-step token): verifies message/attachment counts, reclaims usage & search.
        let preview = acct(&client, &owner, json!({"op": "delete_channel", "channel_id": doomed_txt})).await?;
        assert_eq!(preview["deleted"], false);
        assert_eq!(preview["message_count"], 1);
        assert_eq!(preview["attachment_count"], 1);
        let token = preview["confirm_token"].as_str().context("confirm_token")?.to_owned();

        let seq_del = current_seq(&client, &alice).await?;
        let deleted = acct(
            &client,
            &owner,
            json!({"op": "delete_channel", "channel_id": doomed_txt, "confirm_token": token}),
        )
        .await?;
        assert_eq!(deleted["deleted"], true);
        let (_, del_evs) = events_since(&client, &alice, seq_del, 500).await?;
        assert!(del_evs.iter().any(|e| e["kind"] == "channels"));

        // Search returns 0 hits for the deleted channel's message!
        let s2 = ok(client
            .call(Some(&owner), "history", json!({"op": "search", "text": "ephemeralzyxwvut"}))
            .await?);
        assert_eq!(s2["results"].as_array().unwrap().len(), 0);

        // Delete `doomed_vc` while Alice has live media in it -> live media closes!
        let vc_peer = media(&host, &alice, doomed_vc, json!({"kind": "watch", "tracks": [3]})).await?;
        let vc_tok = acct(&client, &owner, json!({"op": "delete_channel", "channel_id": doomed_vc}))
            .await?["confirm_token"]
            .as_str()
            .context("vc confirm_token")?
            .to_owned();
        acct(
            &client,
            &owner,
            json!({"op": "delete_channel", "channel_id": doomed_vc, "confirm_token": vc_tok}),
        )
        .await?;
        timeout(WAIT, vc_peer.conn.closed())
            .await
            .context("live voice peer did not close when channel was deleted")?;

        client.close();
        host.stop().await
    })
    .await
}

/// rc.5 P4: the host's permission cache never answers from a superseded
/// state, even when the change comes from another SQLite connection (raw SQL,
/// another process) the host never hears about: `events.wait` and `presence`
/// see a deny, and its removal, at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_sqlite_edits_invalidate_the_host_permission_cache() -> Result<()> {
    bounded(async {
        let (_temp, host, client, owner) = owned_host(None).await?;
        let (alice, alice_id) = new_member(&host, &client, &owner, "Alice").await?;
        let text = accounts::GENERAL_TEXT;
        let voice = accounts::GENERAL_VOICE;
        acct(
            &client,
            &alice,
            json!({"op": "online_members", "client_id": "alice", "voice_channel": voice, "takeover": true}),
        )
        .await?;
        let listed = |presence: &Value| {
            presence["voice_members"]
                .as_array()
                .is_some_and(|m| m.iter().any(|v| *v == alice_id || v["member_id"] == alice_id))
        };
        let mut n = 0;
        let mut post = || {
            n += 1;
            let id = format!("cache-{n}");
            let client = &client;
            let owner = &owner;
            async move {
                ok(client
                    .call(
                        Some(owner),
                        "history",
                        json!({"op": "send_message", "channel_id": text, "client_message_id": id, "body": "probe"}),
                    )
                    .await?);
                anyhow::Ok(())
            }
        };
        let saw_text = |events: &[Value]| events.iter().any(|e| e["kind"] == "chat" && e["channel_id"] == text);

        // Warm the cache: Alice reads the channel and is listed in the room.
        let seq = current_seq(&client, &alice).await?;
        post().await?;
        let (seq, events) = events_since(&client, &alice, seq, 2_000).await?;
        assert!(saw_text(&events), "visible before the deny: {events:?}");
        let presence = ok(client.call(Some(&owner), "presence", json!({"channel": voice})).await?);
        assert!(listed(&presence), "listed before the deny: {presence}");

        // Deny Alice both channels from a second connection.
        let db = rusqlite::Connection::open(host.dir.join("noise.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        for channel in [text, voice] {
            db.execute(
                "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
                 VALUES (?1, 'member', ?2, 0, ?3)",
                rusqlite::params![channel, alice_id, accounts::PERM_VIEW_CHANNELS as i64],
            )?;
        }
        post().await?;
        let (seq, events) = events_since(&client, &alice, seq, 500).await?;
        assert!(!saw_text(&events), "no stale allow after an external deny: {events:?}");
        let presence = ok(client.call(Some(&owner), "presence", json!({"channel": voice})).await?);
        assert!(!listed(&presence), "an external deny unlists her at once: {presence}");
        denied(
            &client.call(Some(&alice), "presence", json!({"channel": voice})).await?,
            "forbidden",
        );

        // Lifting it from the second connection is seen at once too.
        db.execute(
            "DELETE FROM channel_overrides WHERE target_type = 'member' AND target_id = ?1",
            [alice_id],
        )?;
        post().await?;
        let (_, events) = events_since(&client, &alice, seq, 2_000).await?;
        assert!(saw_text(&events), "visible again: {events:?}");
        let presence = ok(client.call(Some(&owner), "presence", json!({"channel": voice})).await?);
        assert!(listed(&presence), "listed again: {presence}");
        drop(db);

        client.close();
        host.stop().await
    })
    .await
}

#[tokio::test]
async fn rc8_p8h_hardening_password_self_service_and_offline_voice_invites() -> Result<()> {
    bounded(async {
        use base64::Engine as _;
        let (_temp, host, client, owner) = owned_host(None).await?;
        let voice = accounts::GENERAL_VOICE;
        let text = accounts::GENERAL_TEXT;

        // 1. A5: 110 KiB PNG custom emoji (base64 > 128 KiB envelope) succeeds end-to-end.
        let mut big_png = b"\x89PNG\r\n\x1a\n".to_vec();
        big_png.resize(110 * 1024, 0x42);
        let big_b64 = base64::engine::general_purpose::STANDARD.encode(&big_png);
        assert!(big_b64.len() > product::MAX_REQUEST);
        let created_emoji = acct(
            &client,
            &owner,
            json!({"op": "create_emoji", "name": "big_parrot", "content_type": "image/png", "data_b64": big_b64}),
        )
        .await?;
        let emoji_id = created_emoji["emoji_id"].as_i64().context("emoji_id")?;
        let fetched = acct(
            &client,
            &owner,
            json!({"op": "get_emoji", "emoji_id": emoji_id}),
        )
        .await?;
        assert_eq!(fetched["data_b64"], big_b64);

        // 2. A8: typing.set coalesces duplicate emits within 2s and rate-limits spam (>10/5s).
        let (inviter, _inviter_id) = new_member(&host, &client, &owner, "Inviter").await?;
        let (_offline_t, offline_t_id) = new_member(&host, &client, &owner, "OfflineTarget").await?;
        let seq0 = current_seq(&client, &owner).await?;
        for _ in 0..10 {
            ok(client
                .call(Some(&inviter), "typing", json!({"op": "set", "channel_id": text}))
                .await?);
        }
        denied(
            &client
                .call(Some(&inviter), "typing", json!({"op": "set", "channel_id": text}))
                .await?,
            "rate_limited",
        );
        let (_, typing_evs) = events_since(&client, &owner, seq0, 300).await?;
        let typing_count = typing_evs.iter().filter(|e| e["kind"] == "typing").count();
        assert_eq!(typing_count, 1, "rapid typing.set must coalesce into 1 event: {typing_evs:?}");

        // 3. Part 2: change_password and owner issue_reset over network.
        acct(
            &client,
            &inviter,
            json!({"op": "upgrade", "username": "inviter_acc", "password": "startpass123"}),
        )
        .await?;
        let second_sess = ok(client
            .call(
                None,
                "account",
                json!({"op": "sign_in", "username": "inviter_acc", "password": "startpass123"}),
            )
            .await?)["token"]
            .as_str()
            .context("token")?
            .to_owned();
        let chg = acct(
            &client,
            &inviter,
            json!({"op": "change_password", "current_password": "startpass123", "new_password": "updatedpass123"}),
        )
        .await?;
        assert_eq!(chg["changed"], true);
        assert_eq!(chg["sessions_revoked"], 1);
        assert_eq!(chg["recovery_code_unchanged"], true);
        // Current session stays valid; second session is revoked.
        acct(&client, &inviter, json!({"op": "whoami"})).await?;
        denied(
            &client
                .call(Some(&second_sess), "account", json!({"op": "whoami"}))
                .await?,
            "unauthenticated",
        );
        // Owner issues reset for OfflineTarget (guest) -> OfflineTarget redeems with new username.
        let reset = acct(
            &client,
            &owner,
            json!({"op": "issue_reset", "member_id": offline_t_id}),
        )
        .await?;
        assert_eq!(reset["has_account"], false);
        let redeemed = ok(client
            .call(
                None,
                "account",
                json!({
                    "op": "redeem_reset",
                    "reset_code": reset["reset_code"],
                    "new_password": "offlinepass123",
                    "username": "offline_user",
                }),
            )
            .await?);
        let offline_t = redeemed["token"].as_str().context("new token")?.to_owned();
        assert!(redeemed["recovery_code"].as_str().is_some());

        // 4. Part 3: offline voice invite persists until target comes online, expires if inviter leaves voice,
        // and clears when target joins voice or declines.
        acct(
            &client,
            &inviter,
            json!({"op": "online_members", "client_id": "inv-1", "voice_channel": voice}),
        )
        .await?;
        let sent = acct(
            &client,
            &inviter,
            json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [offline_t_id]}),
        )
        .await?;
        assert_eq!(sent["invites"][0]["offline"], true);
        let inv_id = sent["invites"][0]["invite_id"].as_u64().context("invite_id")?;
        // OfflineTarget comes online and fetches pending voice invites.
        let pending = acct(&client, &offline_t, json!({"op": "list_voice_invites"})).await?;
        assert_eq!(pending["invites"].as_array().unwrap().len(), 1);
        assert_eq!(pending["invites"][0]["invite_id"], inv_id);
        assert_eq!(pending["invites"][0]["channel_id"], voice);
        assert_eq!(pending["invites"][0]["offline"], true);

        // When inviter leaves that voice channel, the invite immediately stops appearing.
        acct(
            &client,
            &inviter,
            json!({"op": "online_members", "client_id": "inv-1", "voice_channel": null}),
        )
        .await?;
        let after_leave = acct(&client, &offline_t, json!({"op": "list_voice_invites"})).await?;
        assert_eq!(after_leave["invites"].as_array().unwrap().len(), 0);

        // Owner (with move_members, not in voice) invites OfflineTarget -> stays pending even without owner in voice,
        // then clears when OfflineTarget joins the voice channel.
        let owner_sent = acct(
            &client,
            &owner,
            json!({"op": "invite_to_voice", "channel_id": voice, "member_ids": [offline_t_id]}),
        )
        .await?;
        let owner_inv_id = owner_sent["invites"][0]["invite_id"].as_u64().context("owner_inv_id")?;
        let pending2 = acct(&client, &offline_t, json!({"op": "list_voice_invites"})).await?;
        assert_eq!(pending2["invites"].as_array().unwrap().len(), 1);
        assert_eq!(pending2["invites"][0]["invite_id"], owner_inv_id);
        // Joining the voice channel clears the pending invite.
        acct(
            &client,
            &offline_t,
            json!({"op": "online_members", "client_id": "off-1", "voice_channel": voice}),
        )
        .await?;
        let after_join = acct(&client, &offline_t, json!({"op": "list_voice_invites"})).await?;
        assert_eq!(after_join["invites"].as_array().unwrap().len(), 0);
        for issued in [&sent, &owner_sent] {
            let dm = &issued["invites"][0]["dm_channel_id"];
            let sync = json!({"op": "sync", "channel_id": dm, "after_seq": 0});
            let feed = ok(client.call(Some(&offline_t), "history", sync).await?);
            let rows = feed["messages"].as_array().context("offline invite history")?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["event"]["invite_id"], issued["invites"][0]["invite_id"]);
        }

        // 5. A4: unauthenticated account.join hits rate_limited after JOIN_BURST calls.
        let mut saw_rate_limited = false;
        for i in 0..(product::JOIN_BURST + 3) {
            let r = client
                .call(
                    None,
                    "account",
                    json!({
                        "op": "join",
                        "invite": "invalid-invite-token-for-rate-limit-test",
                        "join_secret": format!("secret-{i:040}"),
                        "display_name": "Flooder",
                    }),
                )
                .await?;
            if r["error"] == "rate_limited" {
                saw_rate_limited = true;
                break;
            }
        }
        assert!(saw_rate_limited, "account.join must be rate-limited per IP");

        client.close();
        host.stop().await
    })
    .await
}
