use anyhow::Result;
use noise_relay::accounts::{self, AdminCommand, Command, Denied, GENERAL_TEXT, GENERAL_VOICE};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::Cursor;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use image::{DynamicImage, ImageFormat, RgbaImage};

fn open() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    accounts::schema(&db).unwrap();
    db
}

fn run(db: &mut Connection, session: Option<&str>, command: Value) -> Result<Value> {
    let command: Command = serde_json::from_value(command).expect("valid command");
    accounts::execute(db, session, command)
}

fn admin(db: &mut Connection, command: Value) -> Result<Value> {
    let command: AdminCommand = serde_json::from_value(command).expect("valid admin command");
    accounts::admin(db, command)
}

fn denied(result: Result<Value>) -> Denied {
    *result
        .expect_err("expected denial")
        .downcast_ref::<Denied>()
        .expect("a Denied error")
}

/// A client-generated join secret (stands in for 32 random bytes, base64url).
fn secret(tag: &str) -> String {
    format!("{tag:-<12}{}", "k".repeat(40))
}

fn far_future() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3600
}

fn join(db: &mut Connection, invite: &str, join_secret: &str, name: &str) -> Result<Value> {
    run(
        db,
        None,
        json!({"op": "join", "invite": invite, "join_secret": join_secret, "display_name": name}),
    )
}

/// Bootstraps and returns the owner's session.
fn owner(db: &mut Connection) -> String {
    let boot = accounts::bootstrap(db).unwrap();
    let session = secret("owner");
    let joined = join(db, boot["invite"].as_str().unwrap(), &session, "Host").unwrap();
    assert_eq!(joined["rank"], "owner");
    session
}

fn set_moderator_role(db: &mut Connection, owner: &str, member_id: i64, on: bool) {
    let mod_role = accounts::permissions::moderator_role_id(db)
        .unwrap()
        .expect("built-in Moderator role");
    let op = if on { "assign_role" } else { "unassign_role" };
    run(
        db,
        Some(owner),
        json!({"op": op, "role_id": mod_role, "member_id": member_id}),
    )
    .unwrap();
}

fn invite(db: &mut Connection, session: &str, max_uses: Option<u32>) -> String {
    let created = run(
        db,
        Some(session),
        json!({"op": "create_invite", "expires_at": far_future(), "max_uses": max_uses}),
    )
    .unwrap();
    created["invite"].as_str().unwrap().to_owned()
}

fn guest(db: &mut Connection, owner: &str, tag: &str) -> (i64, String) {
    let link = invite(db, owner, None);
    let session = secret(tag);
    let joined = join(db, &link, &session, tag).unwrap();
    (joined["member_id"].as_i64().unwrap(), session)
}

#[test]
fn workspace_roster_tracks_live_clients_and_one_display_role_per_person() {
    let mut db = open();
    let host = owner(&mut db);
    let (ava_id, ava) = guest(&mut db, &host, "Ava");
    let (_, spectator) = guest(&mut db, &host, "Sam");
    let pulse = |client, channel: Option<i64>| json!({"op":"online_members","client_id":client,"voice_channel":channel});
    let list = pulse("host", None);
    assert_eq!(
        denied(run(&mut db, None, list.clone())),
        Denied::Unauthenticated
    );
    assert_eq!(
        run(&mut db, Some(&host), list.clone()).unwrap()["members"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for name in ["Raiders", "Social"] {
        let role = run(
            &mut db,
            Some(&host),
            json!({"op":"create_role","name":name}),
        )
        .unwrap()["role_id"]
            .clone();
        run(
            &mut db,
            Some(&host),
            json!({"op":"assign_role","role_id":role,"member_id":ava_id}),
        )
        .unwrap();
    }
    run(&mut db, Some(&ava), pulse("browser", Some(GENERAL_VOICE))).unwrap();
    run(&mut db, Some(&ava), pulse("desktop", None)).unwrap();
    let roster = run(&mut db, Some(&spectator), pulse("chat", None)).unwrap();
    let rows = roster["members"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["role_name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Owners", "Raiders", "Members"]
    );
    assert_eq!(rows[1]["display_name"], "Ava");
    assert!(rows.iter().all(|r| r.get("voice_channel").is_none()));
    set_moderator_role(&mut db, &host, ava_id, true);
    let promoted = run(&mut db, Some(&host), list.clone()).unwrap();
    assert_eq!(promoted["members"][1]["role_name"], "Moderators");
    // Closing one client leaves the same member's other session surface available.
    run(
        &mut db,
        Some(&ava),
        json!({"op":"leave_workspace","client_id":"browser"}),
    )
    .unwrap();
    assert_eq!(
        run(&mut db, Some(&host), list.clone()).unwrap()["members"][1]["member_id"],
        ava_id
    );
    db.execute(
        "UPDATE workspace_presence SET seen_at=0 WHERE client_id='desktop'",
        [],
    )
    .unwrap();
    run(&mut db, Some(&spectator), json!({"op":"sign_out"})).unwrap();
    assert_eq!(
        run(&mut db, Some(&host), list).unwrap()["members"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn schema_is_idempotent_with_default_channels() {
    let db = open();
    accounts::schema(&db).unwrap();
    let rows: Vec<(i64, String, bool)> = db
        .prepare("SELECT id, kind, private FROM channels ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (GENERAL_TEXT, "text".into(), false),
            (GENERAL_VOICE, "voice".into(), false)
        ]
    );
}

#[test]
fn bootstrap_only_on_empty_server_and_owner_invite_is_single_use() {
    let mut db = open();
    let first = accounts::bootstrap(&mut db).unwrap();
    let second = accounts::bootstrap(&mut db).unwrap();
    // Re-running before redemption replaces the earlier owner invite.
    assert_eq!(
        denied(join(
            &mut db,
            first["invite"].as_str().unwrap(),
            &secret("a"),
            "A"
        )),
        Denied::InviteUnavailable
    );
    let link = second["invite"].as_str().unwrap();
    join(&mut db, link, &secret("a"), "A").unwrap();
    assert_eq!(
        denied(join(&mut db, link, &secret("b"), "B")),
        Denied::InviteUnavailable
    );
    assert_eq!(
        denied(accounts::bootstrap(&mut db)),
        Denied::Conflict("already_bootstrapped")
    );
    // Secrets are stored hashed only.
    let stored: Vec<u8> = db
        .query_row("SELECT token_hash FROM invites WHERE id = 2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_ne!(stored, link.as_bytes());
}

#[test]
fn join_retry_is_idempotent_and_single_use_admits_once() {
    let mut db = open();
    let owner = owner(&mut db);
    let link = invite(&mut db, &owner, Some(1));
    let preview = run(
        &mut db,
        None,
        json!({"op": "preview_invite", "invite": link}),
    )
    .unwrap();
    assert_eq!(preview["status"], "valid");
    assert_eq!(preview["remaining_uses"], 1);

    let ava = secret("ava");
    let first = join(&mut db, &link, &ava, "Ava").unwrap();
    assert_eq!(first["retried"], false);
    let retry = join(&mut db, &link, &ava, "Ava").unwrap();
    assert_eq!(retry["retried"], true);
    assert_eq!(retry["member_id"], first["member_id"]);
    assert_eq!(
        denied(join(&mut db, &link, &secret("bo"), "Bo")),
        Denied::InviteUnavailable
    );
    let uses: i64 = db
        .query_row("SELECT uses FROM invites WHERE grants_owner = 0", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(uses, 1);
    // The join secret is Ava's guest session.
    assert_eq!(
        accounts::authenticate(&db, &ava).unwrap(),
        first["member_id"].as_i64().unwrap()
    );
    // Reusing a secret against another invite is not a replay path.
    let other = invite(&mut db, &owner, None);
    assert_eq!(
        denied(join(&mut db, &other, &ava, "Ava")),
        Denied::Conflict("join_secret_used")
    );
    // Short or malformed secrets are refused.
    assert_eq!(
        denied(join(&mut db, &other, "short", "X")),
        Denied::InvalidInput("join_secret")
    );
}

/// Account reads take no write lock: while another connection holds it,
/// they answer at once; a write still waits for it (and, past a short busy
/// timeout, is refused busy).
#[test]
fn account_reads_do_not_take_the_write_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("noise.db");
    let mut db = Connection::open(&path).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    accounts::schema(&db).unwrap();
    let owner = owner(&mut db);
    db.busy_timeout(std::time::Duration::from_millis(100)).unwrap();
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    for read in [
        json!({"op": "whoami"}),
        json!({"op": "list_channels"}),
        json!({"op": "list_members"}),
        json!({"op": "list_roles"}),
        json!({"op": "check_channel", "channel_id": GENERAL_TEXT, "kind": "text"}),
    ] {
        run(&mut db, Some(&owner), read.clone()).unwrap_or_else(|e| panic!("{read}: {e}"));
    }
    let write = run(&mut db, Some(&owner), json!({"op": "create_role", "name": "crew"}));
    assert!(write.is_err(), "a write waits for the lock");
    writer.execute_batch("ROLLBACK").unwrap();
    run(&mut db, Some(&owner), json!({"op": "create_role", "name": "crew"})).unwrap();
}

#[test]
fn concurrent_joins_cannot_overspend_across_connections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("noise.db");
    let mut db = Connection::open(&path).unwrap();
    accounts::schema(&db).unwrap();
    let owner = owner(&mut db);
    let link = invite(&mut db, &owner, Some(2));
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let (path, link) = (path.clone(), link.clone());
            std::thread::spawn(move || {
                let mut db = Connection::open(path).unwrap();
                accounts::schema(&db).unwrap();
                join(&mut db, &link, &secret(&format!("t{i}")), "racer")
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let admitted = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(admitted, 2);
    for r in results.into_iter().filter(Result::is_err) {
        assert_eq!(denied(r), Denied::InviteUnavailable);
    }
}

#[test]
fn expiry_and_revocation_block_new_joins_but_keep_members() {
    let mut db = open();
    let owner = owner(&mut db);
    let link = invite(&mut db, &owner, None);
    let ava = secret("ava");
    join(&mut db, &link, &ava, "Ava").unwrap();
    let id: i64 = db
        .query_row("SELECT max(id) FROM invites", [], |r| r.get(0))
        .unwrap();
    run(
        &mut db,
        Some(&owner),
        json!({"op": "revoke_invite", "invite_id": id}),
    )
    .unwrap();
    assert_eq!(
        denied(join(&mut db, &link, &secret("bo"), "Bo")),
        Denied::InviteUnavailable
    );
    assert!(accounts::authenticate(&db, &ava).is_ok());
    let preview = run(
        &mut db,
        None,
        json!({"op": "preview_invite", "invite": link}),
    )
    .unwrap();
    assert_eq!(preview["status"], "revoked");

    let link = invite(&mut db, &owner, None);
    db.execute(
        "UPDATE invites SET expires_at = 0 WHERE revoked_at IS NULL",
        [],
    )
    .unwrap();
    assert_eq!(
        denied(join(&mut db, &link, &secret("cy"), "Cy")),
        Denied::InviteUnavailable
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&owner),
            json!({"op": "create_invite", "expires_at": 1})
        )),
        Denied::InvalidInput("expires_at")
    );
}

#[test]
fn guests_upgrade_sign_in_and_recover() {
    let mut db = open();
    let owner = owner(&mut db);
    let (ava_id, ava) = guest(&mut db, &owner, "ava");
    assert_eq!(
        denied(run(
            &mut db,
            Some(&ava),
            json!({"op": "create_invite", "expires_at": far_future()})
        )),
        Denied::Forbidden
    );
    let up = run(
        &mut db,
        Some(&ava),
        json!({"op": "upgrade", "username": "ava", "password": "correct horse"}),
    )
    .unwrap();
    let code = up["recovery_code"].as_str().unwrap().to_owned();
    // Upgraded members can create invites by default (`create_invites` on `everyone`).
    invite(&mut db, &ava, Some(1));
    // Removing `create_invites` from `everyone` blocks creating invites until granted via a role.
    let everyone_id = accounts::permissions::everyone_role_id(&db).unwrap();
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_role_permissions",
            "role_id": everyone_id,
            "permissions": ["view_channels", "send_messages", "connect_voice", "speak", "stream", "create_expressions"]
        }),
    )
    .unwrap();
    assert_eq!(
        denied(run(
            &mut db,
            Some(&ava),
            json!({"op": "create_invite", "expires_at": far_future()})
        )),
        Denied::Forbidden
    );
    let inviter_role = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "Inviters", "permissions": ["create_invites"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&owner),
        json!({"op": "assign_role", "role_id": inviter_role, "member_id": ava_id}),
    )
    .unwrap();
    invite(&mut db, &ava, Some(1));

    let wrong = run(
        &mut db,
        None,
        json!({"op": "sign_in", "username": "AVA", "password": "hunter2-nope"}),
    );
    let message = format!("{:#}", wrong.as_ref().unwrap_err());
    assert!(!message.contains("hunter2"));
    assert_eq!(denied(wrong), Denied::InvalidCredentials);
    let laptop = run(
        &mut db,
        None,
        json!({"op": "sign_in", "username": "AVA", "password": "correct horse"}),
    )
    .unwrap();
    assert_eq!(laptop["member_id"], ava_id);
    let laptop = laptop["token"].as_str().unwrap().to_owned();

    let recovered = run(
        &mut db,
        None,
        json!({"op": "recover", "username": "ava", "recovery_code": code, "new_password": "new password"}),
    )
    .unwrap();
    assert_eq!(recovered["member_id"], ava_id);
    assert_eq!(recovered["sessions_revoked"], true);
    assert_ne!(recovered["recovery_code"], code.as_str());
    // Every earlier session, including the guest join secret, is revoked.
    for old in [&ava, &laptop] {
        assert_eq!(
            denied(accounts::authenticate(&db, old).map(Value::from)),
            Denied::Unauthenticated
        );
    }
    let link = invite(&mut db, &owner, None);
    assert_eq!(
        denied(join(&mut db, &link, &ava, "Ava")),
        Denied::Conflict("join_secret_used")
    );
    // The used recovery code is gone; the new one works.
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "recover", "username": "ava", "recovery_code": code, "new_password": "another one"}),
        )),
        Denied::InvalidCredentials
    );
    assert!(accounts::authenticate(&db, recovered["token"].as_str().unwrap()).is_ok());
}

#[test]
fn owner_reset_is_one_time_and_revokes_sessions() {
    let mut db = open();
    let owner = owner(&mut db);
    let (bo_id, bo) = guest(&mut db, &owner, "bo");
    run(
        &mut db,
        Some(&bo),
        json!({"op": "upgrade", "username": "bob", "password": "password1"}),
    )
    .unwrap();
    let reset = admin(&mut db, json!({"op": "issue_reset", "member_id": bo_id})).unwrap();
    let code = reset["reset_code"].as_str().unwrap().to_owned();
    let redeem = json!({"op": "redeem_reset", "reset_code": code, "new_password": "password2"});
    let out = run(&mut db, None, redeem.clone()).unwrap();
    assert_eq!(out["member_id"], bo_id);
    assert_eq!(out["username"], "bob");
    assert!(accounts::authenticate(&db, &bo).is_err());
    assert_eq!(
        denied(run(&mut db, None, redeem)),
        Denied::InvalidCredentials
    );

    // The owner can recover their own guest identity locally and gains an account.
    let owner_id = accounts::authenticate(&db, &owner).unwrap();
    let reset = admin(&mut db, json!({"op": "issue_reset", "member_id": owner_id})).unwrap();
    let out = run(
        &mut db,
        None,
        json!({"op": "redeem_reset", "reset_code": reset["reset_code"], "new_password": "ownerpass", "username": "host"}),
    )
    .unwrap();
    assert_eq!(out["rank"], "owner");
    assert_eq!(out["username"], "host");
    assert!(accounts::authenticate(&db, &owner).is_err());
}

#[test]
fn moderation_and_member_removal() {
    let mut db = open();
    let owner = owner(&mut db);
    let (mod_id, moderator) = guest(&mut db, &owner, "mod");
    let (ava_id, ava) = guest(&mut db, &owner, "ava");
    let (bo_id, bo) = guest(&mut db, &owner, "bo");
    let owner_id = accounts::authenticate(&db, &owner).unwrap();
    assert_eq!(
        denied(run(
            &mut db,
            Some(&ava),
            json!({"op": "kick_member", "member_id": bo_id})
        )),
        Denied::Forbidden
    );
    set_moderator_role(&mut db, &owner, mod_id, true);
    // Moderators revoke any invite, kick members, but not the owner.
    let owner_invites = run(&mut db, Some(&owner), json!({"op": "list_invites"})).unwrap();
    let any = owner_invites["invites"][0]["invite_id"].clone();
    run(
        &mut db,
        Some(&moderator),
        json!({"op": "revoke_invite", "invite_id": any}),
    )
    .unwrap();
    assert_eq!(
        denied(run(
            &mut db,
            Some(&moderator),
            json!({"op": "kick_member", "member_id": owner_id})
        )),
        Denied::Forbidden
    );
    let kicked = run(
        &mut db,
        Some(&moderator),
        json!({"op": "kick_member", "member_id": ava_id}),
    )
    .unwrap();
    assert_eq!(kicked["kicked"], true);
    assert_eq!(
        denied(accounts::authenticate(&db, &ava).map(Value::from)),
        Denied::Removed
    );
    assert_eq!(
        denied(accounts::require_channel(&db, ava_id, GENERAL_TEXT, "text").map(|_| Value::Null)),
        Denied::Unauthenticated
    );
    // Members cannot self-kick; owner can kick them.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&bo),
            json!({"op": "kick_member", "member_id": bo_id})
        )),
        Denied::Forbidden
    );
    run(
        &mut db,
        Some(&owner),
        json!({"op": "kick_member", "member_id": bo_id}),
    )
    .unwrap();
    let members = run(&mut db, Some(&owner), json!({"op": "list_members"})).unwrap();
    assert_eq!(members["members"].as_array().unwrap().len(), 2);
}

#[test]
fn server_settings_permissions_follow_the_current_rank() {
    let mut db = open();
    let owner = owner(&mut db);
    let (member_id, member) = guest(&mut db, &owner, "settings-member");
    let create_invite = json!({"op":"create_invite","max_uses":2,"expires_at":far_future()});
    let id = run(&mut db, Some(&owner), create_invite).unwrap()["invite_id"].clone();
    let revoke = json!({"op":"revoke_invite","invite_id":id});
    let manage_section = json!({"op":"create_section","name":"Server planning"});
    let role = run(
        &mut db,
        Some(&owner),
        json!({"op":"create_role","name":"Players"}),
    )
    .unwrap();
    run(
        &mut db,
        Some(&owner),
        json!({"op":"assign_role","role_id":role["role_id"],"member_id":member_id}),
    )
    .unwrap();
    for (promote, expected) in [(false, false), (true, true), (false, false)] {
        set_moderator_role(&mut db, &owner, member_id, promote);
        let listing = run(&mut db, Some(&member), json!({"op":"list_invites"})).unwrap();
        assert_eq!(
            listing["invites"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["invite_id"] == id),
            expected
        );
        assert_eq!(
            denied(run(&mut db, Some(&member), manage_section.clone())),
            Denied::Forbidden
        );
        if expected {
            run(&mut db, Some(&member), revoke.clone()).unwrap();
        } else {
            assert_eq!(
                denied(run(&mut db, Some(&member), revoke.clone())),
                Denied::Forbidden
            );
        }
    }
}

#[test]
fn private_channels_require_a_granted_role() {
    let mut db = open();
    let owner = owner(&mut db);
    let owner_id = accounts::authenticate(&db, &owner).unwrap();
    let (mod_id, moderator) = guest(&mut db, &owner, "mod");
    let (ava_id, ava) = guest(&mut db, &owner, "ava");
    set_moderator_role(&mut db, &owner, mod_id, true);
    let check = |db: &Connection, member, channel, kind| {
        accounts::require_channel(db, member, channel, kind).map(|_| Value::Null)
    };
    assert!(check(&db, ava_id, GENERAL_TEXT, "text").is_ok());
    assert!(check(&db, ava_id, GENERAL_VOICE, "voice").is_ok());
    assert_eq!(
        denied(check(&db, ava_id, GENERAL_VOICE, "text")),
        Denied::NotFound
    );

    let text = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_channel", "name": "squad", "kind": "text", "private": true}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let voice = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_channel", "name": "squad-vc", "kind": "voice", "private": true}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        denied(run(
            &mut db,
            Some(&moderator),
            json!({"op": "create_role", "name": "squad"})
        )),
        Denied::Forbidden
    );
    let role = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "squad"}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    for channel in [text, voice] {
        run(
            &mut db,
            Some(&owner),
            json!({"op": "set_channel_overrides", "channel_id": channel, "target_type": "role", "target_id": role, "allow": ["view_channels"], "deny": []}),
        )
        .unwrap();
    }
    // Owner always has full access to server channels; non-owners without the role are denied.
    assert!(check(&db, owner_id, text, "text").is_ok());
    for member in [mod_id, ava_id] {
        assert_eq!(denied(check(&db, member, text, "text")), Denied::Forbidden);
    }
    let visible = run(&mut db, Some(&ava), json!({"op": "list_channels"})).unwrap();
    assert_eq!(visible["channels"].as_array().unwrap().len(), 2);

    run(
        &mut db,
        Some(&owner),
        json!({"op": "assign_role", "role_id": role, "member_id": ava_id}),
    )
    .unwrap();
    assert!(check(&db, ava_id, text, "text").is_ok());
    assert!(check(&db, ava_id, voice, "voice").is_ok());
    assert_eq!(
        denied(check(&db, mod_id, voice, "voice")),
        Denied::Forbidden
    );

    let out = run(
        &mut db,
        Some(&owner),
        json!({"op": "unassign_role", "role_id": role, "member_id": ava_id}),
    )
    .unwrap();
    assert_eq!(
        out["access_lost"],
        json!([
            {"member_id": ava_id, "channel_id": text},
            {"member_id": ava_id, "channel_id": voice}
        ])
    );
    assert_eq!(
        denied(check(&db, ava_id, voice, "voice")),
        Denied::Forbidden
    );
}

#[test]
fn wire_format_is_strict_and_redacts_secrets() {
    let unknown = serde_json::from_value::<Command>(
        json!({"op": "sign_in", "username": "ava", "password": "pw-secret-value", "admin": true}),
    );
    assert!(unknown.is_err());
    assert!(
        serde_json::from_value::<Command>(json!({"op": "revoke_sessions", "member_id": 1})).is_err()
    );
    let parsed: Command = serde_json::from_value(
        json!({"op": "sign_in", "username": "ava", "password": "pw-secret-value"}),
    )
    .unwrap();
    assert!(!format!("{parsed:?}").contains("pw-secret-value"));
    let parsed_chg: Command = serde_json::from_value(json!({
        "op": "change_password",
        "current_password": "old-secret-value",
        "new_password": "new-secret-value"
    }))
    .unwrap();
    let dbg_chg = format!("{parsed_chg:?}");
    assert!(!dbg_chg.contains("old-secret-value") && !dbg_chg.contains("new-secret-value"));
    let mut db = open();
    assert_eq!(
        denied(run(&mut db, None, json!({"op": "whoami"}))),
        Denied::Unauthenticated
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&secret("nobody")),
            json!({"op": "whoami"})
        )),
        Denied::Unauthenticated
    );
}

#[test]
fn existing_members_and_channels_gain_optional_sections_without_changing_access() {
    // Simulate reopening a v1 host which already has members, sessions and channel history.
    let mut db = open();
    let owner = owner(&mut db);
    let (_, member) = guest(&mut db, &owner, "regular");
    db.execute_batch("DROP TABLE member_avatars; DROP TABLE channel_icons; DROP TABLE channel_sections; DROP TABLE sections;").unwrap();
    accounts::schema(&db).unwrap();
    accounts::schema(&db).unwrap();

    let list = |db: &mut Connection, session: &str| {
        run(db, Some(session), json!({"op":"list_channels"})).unwrap()
    };
    let existing = list(&mut db, &member);
    assert_eq!(existing["sections"], json!([]));
    assert_eq!(existing["channels"][0]["section_id"], Value::Null);
    assert_eq!(existing["channels"][0]["icon_hash"], Value::Null);

    let create = json!({"op":"create_section","name":" Games "});
    assert_eq!(
        denied(run(&mut db, Some(&member), create.clone())),
        Denied::Forbidden
    );
    let section = run(&mut db, Some(&owner), create).unwrap();
    assert_eq!(section["name"], "Games");
    assert_eq!(
        denied(run(
            &mut db,
            Some(&owner),
            json!({"op":"create_section","name":"games"})
        )),
        Denied::Conflict("section_exists")
    );
    let sid = &section["section_id"];
    let room = run(&mut db,Some(&owner),json!({"op":"create_channel","name":"Private game","kind":"voice","private":true,"section_id":sid})).unwrap();
    assert_eq!(room["section_id"], *sid);
    assert_eq!(list(&mut db, &owner)["sections"], json!([section]));
    assert_eq!(list(&mut db, &member), existing);
    assert_eq!(
        denied(run(
            &mut db,
            Some(&member),
            json!({"op":"get_channel_icon","channel_id":room["channel_id"]})
        )),
        Denied::NotFound
    );

    let assign = json!({"op":"set_channel_section","channel_id":GENERAL_TEXT,"section_id":sid});
    assert_eq!(
        denied(run(&mut db, Some(&member), assign.clone())),
        Denied::Forbidden
    );
    run(&mut db, Some(&owner), assign).unwrap();
    assert_eq!(list(&mut db, &member)["sections"], json!([section]));
    let general_in_section = list(&mut db, &member)["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["channel_id"] == GENERAL_TEXT)
        .unwrap()
        .clone();
    assert_eq!(general_in_section["section_id"], *sid);
    run(
        &mut db,
        Some(&owner),
        json!({"op":"set_channel_section","channel_id":GENERAL_TEXT,"section_id":null}),
    )
    .unwrap();
    let after = list(&mut db, &member);
    assert_eq!(after["sections"], json!([]));
    let general_after = after["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["channel_id"] == GENERAL_TEXT)
        .unwrap();
    assert_eq!(general_after["section_id"], Value::Null);

    let before = list(&mut db, &owner);
    for command in [
        json!({"op":"create_channel","name":"Bad section","kind":"text","private":false,"section_id":-1}),
        json!({"op":"create_channel","name":"Bad icon","kind":"text","private":false,"section_id":sid,"icon_rgba":"invalid"}),
    ] {
        assert!(run(&mut db, Some(&owner), command).is_err());
    }
    assert_eq!(list(&mut db, &owner), before);
}

#[test]
fn nicknames_avatars_and_channel_icons_are_bounded_and_authorized() {
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    let mut db = open();
    let owner = owner(&mut db);
    let (id, member) = guest(&mut db, &owner, "Guest");
    let rgba = BASE64.encode((0..4096).map(|i| (i % 251) as u8).collect::<Vec<_>>());

    let edit = json!({"op":"set_profile","display_name":" Riley ","avatar_rgba":rgba,"bio":"  Building Noise  "});
    assert_eq!(
        denied(run(&mut db, None, edit.clone())),
        Denied::Unauthenticated
    );
    assert!(
        serde_json::from_value::<Command>(
            json!({"op":"set_profile","display_name":"Other","member_id":1})
        )
        .is_err()
    );
    let me = run(&mut db, Some(&member), edit).unwrap();
    assert_eq!(me["display_name"], "Riley");
    assert_eq!(me["bio"], "Building Noise");
    assert!(me["avatar_hash"].as_str().unwrap().len() < 64);
    let directory = run(&mut db, Some(&owner), json!({"op":"list_members"})).unwrap();
    assert!(!directory.to_string().contains(&rgba));
    let entry = directory["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["member_id"] == id)
        .unwrap();
    assert_eq!(entry["avatar_hash"], me["avatar_hash"]);
    assert_eq!(entry["bio"], "Building Noise");
    assert_eq!(entry["roles"], json!([]));
    let get = json!({"op":"get_member_avatar","member_id":id});
    assert_eq!(
        run(&mut db, Some(&owner), get.clone()).unwrap(),
        json!({"hash":me["avatar_hash"],"rgba":rgba})
    );
    for invalid in [
        BASE64.encode([0; 4095]),
        BASE64.encode([0; 4097]),
        "!".repeat(rgba.len()),
    ] {
        assert_eq!(
            denied(run(
                &mut db,
                Some(&member),
                json!({"op":"set_profile","display_name":"Rollback","avatar_rgba":invalid})
            )),
            Denied::InvalidInput("rgba")
        );
    }
    assert_eq!(
        run(&mut db, Some(&member), json!({"op":"whoami"})).unwrap()["display_name"],
        "Riley"
    );
    run(
        &mut db,
        Some(&member),
        json!({"op":"set_profile","avatar_rgba":""}),
    )
    .unwrap();
    assert_eq!(
        run(&mut db, Some(&owner), get.clone()).unwrap(),
        json!({"hash":null,"rgba":null})
    );

    let channel = run(
        &mut db,
        Some(&owner),
        json!({"op":"create_channel","name":"Race","kind":"text","private":false,"icon_rgba":rgba}),
    )
    .unwrap();
    let cid = &channel["channel_id"];
    assert_eq!(channel["icon_hash"], me["avatar_hash"]);
    assert_eq!(
        run(
            &mut db,
            Some(&member),
            json!({"op":"get_channel_icon","channel_id":cid})
        )
        .unwrap()["rgba"],
        rgba
    );
    let clear = json!({"op":"set_channel_icon","channel_id":cid,"rgba":""});
    assert_eq!(
        denied(run(&mut db, Some(&member), clear.clone())),
        Denied::Forbidden
    );
    run(&mut db, Some(&owner), clear).unwrap();
    assert_eq!(
        run(
            &mut db,
            Some(&member),
            json!({"op":"get_channel_icon","channel_id":cid})
        )
        .unwrap()["hash"],
        Value::Null
    );
    run(
        &mut db,
        Some(&owner),
        json!({"op":"kick_member","member_id":id}),
    )
    .unwrap();
    assert_eq!(denied(run(&mut db, Some(&owner), get)), Denied::NotFound);
}

#[test]
fn server_name_and_icon_are_set_by_the_owner_and_shown_to_every_member() {
    let mut db = open();
    let host = owner(&mut db);
    let (member_id, member) = guest(&mut db, &host, "srv-member");

    // Unset: every member sees nulls and falls back to the host address.
    let who = run(&mut db, Some(&member), json!({"op":"whoami"})).unwrap();
    assert_eq!(who["server"], json!({"name": null, "icon_hash": null}));
    assert_eq!(
        denied(run(&mut db, Some(&member), json!({"op":"get_server_icon"}))),
        Denied::NotFound
    );

    // Only the owner may change it, also after a promotion to moderator.
    let rename = json!({"op":"set_server_profile","name":"  After Hours  "});
    assert_eq!(
        denied(run(&mut db, Some(&member), rename.clone())),
        Denied::Forbidden
    );
    set_moderator_role(&mut db, &host, member_id, true);
    assert_eq!(
        denied(run(&mut db, Some(&member), rename.clone())),
        Denied::Forbidden
    );
    let set = run(&mut db, Some(&host), rename).unwrap();
    assert_eq!(set["name"], "After Hours");
    for session in [&host, &member] {
        let listing = run(&mut db, Some(session), json!({"op":"list_channels"})).unwrap();
        assert_eq!(listing["server"]["name"], "After Hours");
        let who = run(&mut db, Some(session), json!({"op":"whoami"})).unwrap();
        assert_eq!(who["server"]["name"], "After Hours");
    }

    // Names are bounded and plain text; an empty name clears it.
    for bad in ["x".repeat(41), "tab\there".into()] {
        assert_eq!(
            denied(run(
                &mut db,
                Some(&host),
                json!({"op":"set_server_profile","name":bad})
            )),
            Denied::InvalidInput("name")
        );
    }
    let cleared = run(
        &mut db,
        Some(&host),
        json!({"op":"set_server_profile","name":"   "}),
    )
    .unwrap();
    assert_eq!(cleared["name"], Value::Null);
    run(
        &mut db,
        Some(&host),
        json!({"op":"set_server_profile","name":"After Hours"}),
    )
    .unwrap();

    // Icons: the file's own signature must match the declared type.
    let png = picture(ImageFormat::Png, 16, 16);
    let icon = |content_type: &str, bytes: &[u8]| icon_op(content_type, bytes);
    assert_eq!(
        denied(run(&mut db, Some(&member), icon("image/png", &png))),
        Denied::Forbidden
    );
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
    for (content_type, bytes) in [
        ("image/svg+xml", &svg[..]),
        ("image/png", &svg[..]),
        ("image/jpeg", &png[..]),
        ("text/html", &png[..]),
    ] {
        assert_eq!(
            denied(run(&mut db, Some(&host), icon(content_type, bytes))),
            Denied::InvalidInput("content_type")
        );
    }
    let mut huge = png.clone();
    huge.resize(accounts::SERVER_ICON_MAX_BYTES + 1, 0);
    assert_eq!(
        denied(run(&mut db, Some(&host), icon("image/png", &huge))),
        Denied::InvalidInput("data_b64")
    );
    assert!(
        serde_json::from_value::<Command>(json!({"op":"set_server_profile","icon":{"content_type":"image/png"}}))
            .is_err()
    );
    let webp = picture(ImageFormat::WebP, 16, 16);
    run(&mut db, Some(&host), icon("image/webp", &webp)).unwrap();
    let saved = run(&mut db, Some(&host), icon("image/png", &png)).unwrap();
    let hash = saved["icon_hash"].as_str().unwrap().to_owned();
    assert_eq!(saved["name"], "After Hours");
    let listing = run(&mut db, Some(&member), json!({"op":"list_channels"})).unwrap();
    assert_eq!(listing["server"]["icon_hash"], hash.as_str());
    let fetched = run(&mut db, Some(&member), json!({"op":"get_server_icon"})).unwrap();
    assert_eq!(fetched["content_type"], "image/png");
    assert_eq!(fetched["hash"], hash.as_str());
    assert_eq!(
        BASE64
            .decode(fetched["data_b64"].as_str().unwrap())
            .unwrap(),
        png
    );

    // Removing the icon keeps the name.
    let removed = run(&mut db, Some(&host), json!({"op":"set_server_profile","icon":null})).unwrap();
    assert_eq!(removed, json!({"name": "After Hours", "icon_hash": null}));
    assert_eq!(
        denied(run(&mut db, Some(&member), json!({"op":"get_server_icon"}))),
        Denied::NotFound
    );
    // Signed-out callers learn nothing.
    assert_eq!(
        denied(run(&mut db, None, json!({"op":"get_server_icon"}))),
        Denied::Unauthenticated
    );
}

/// A real, fully decodable still picture of `width` x `height`.
fn picture(format: ImageFormat, width: u32, height: u32) -> Vec<u8> {
    let rgba = RgbaImage::from_fn(width, height, |x, y| {
        // 32-pixel tiles keep even 512x512 well under the file-size cap.
        image::Rgba([(x / 32 * 16) as u8, (y / 32 * 16) as u8, 128, 255])
    });
    let image = match format {
        ImageFormat::Jpeg => DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(rgba).to_rgb8()),
        _ => DynamicImage::ImageRgba8(rgba),
    };
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn icon_op(content_type: &str, bytes: &[u8]) -> Value {
    json!({"op":"set_server_profile","icon":{"content_type":content_type,"data_b64":BASE64.encode(bytes)}})
}

/// Insert a PNG chunk (length, type, data, CRC-32) right after IHDR.
fn with_png_chunk_after_ihdr(png: &[u8], kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let ihdr_end = 8 + 4 + 4 + 13 + 4;
    let mut out = png[..ihdr_end].to_vec();
    out.extend((data.len() as u32).to_be_bytes());
    let mut typed = kind.to_vec();
    typed.extend(data);
    out.extend(&typed);
    out.extend(crc32(&typed).to_be_bytes());
    out.extend(&png[ihdr_end..]);
    out
}

#[test]
fn server_icon_must_decode_as_a_small_still_picture() {
    let mut db = open();
    let host = owner(&mut db);
    let bad = Denied::InvalidInput("content_type");

    // Real tiny pictures of each accepted type are stored as sent.
    for (content_type, format) in [
        ("image/png", ImageFormat::Png),
        ("image/jpeg", ImageFormat::Jpeg),
        ("image/webp", ImageFormat::WebP),
    ] {
        for (w, h) in [(1, 1), (24, 16), (512, 512)] {
            let bytes = picture(format, w, h);
            assert!(bytes.len() <= accounts::SERVER_ICON_MAX_BYTES);
            let saved = run(&mut db, Some(&host), icon_op(content_type, &bytes)).unwrap();
            assert!(saved["icon_hash"].is_string(), "{content_type} {w}x{h}");
            let fetched = run(&mut db, Some(&host), json!({"op":"get_server_icon"})).unwrap();
            assert_eq!(fetched["content_type"], content_type);
            assert_eq!(
                BASE64
                    .decode(fetched["data_b64"].as_str().unwrap())
                    .unwrap(),
                bytes
            );
        }
    }
    let mut kept =
        run(&mut db, Some(&host), json!({"op":"whoami"})).unwrap()["server"]["icon_hash"].clone();

    // Damaged pictures, each with a valid signature and a refused body.
    let png = picture(ImageFormat::Png, 64, 64);
    let jpeg = picture(ImageFormat::Jpeg, 64, 64);
    let webp = picture(ImageFormat::WebP, 64, 64);
    // The end-of-image marker is put back after the cut.
    let mut resealed_jpeg = jpeg[..jpeg.len() / 2].to_vec();
    resealed_jpeg.extend([0xFF, 0xD9]);
    // Headers that are garbage after the start-of-image marker.
    let mut corrupt_jpeg = jpeg[..4].to_vec();
    corrupt_jpeg.extend((0..400).map(|i| (i * 31) as u8));
    corrupt_jpeg.extend([0xFF, 0xD9]);
    // A damaged pixel stream (checksums no longer match).
    let mut corrupt_png = png.clone();
    let middle = corrupt_png.len() / 2;
    for b in &mut corrupt_png[middle..middle + 8] {
        *b ^= 0xA5;
    }
    for (label, content_type, bytes) in [
        ("truncated png", "image/png", &png[..png.len() / 2]),
        ("truncated jpeg", "image/jpeg", &jpeg[..jpeg.len() - 40]),
        ("resealed jpeg", "image/jpeg", &resealed_jpeg[..]),
        ("truncated webp", "image/webp", &webp[..webp.len() / 2]),
        ("corrupt jpeg", "image/jpeg", &corrupt_jpeg[..]),
        ("corrupt png", "image/png", &corrupt_png[..]),
    ] {
        assert_eq!(
            denied(run(&mut db, Some(&host), icon_op(content_type, bytes))),
            bad,
            "{label}"
        );
    }
    // A PNG whose pixels are whole but whose IEND chunk is cut short (CRC
    // partly or wholly gone, or IEND missing), damaged, or followed by more
    // bytes. The intact file itself is accepted.
    let small_png = picture(ImageFormat::Png, 16, 16);
    assert!(small_png.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]));
    let who = run(&mut db, Some(&host), json!({"op":"whoami"})).unwrap();
    assert_eq!(who["server"]["icon_hash"], kept);
    kept =
        run(&mut db, Some(&host), icon_op("image/png", &small_png)).unwrap()["icon_hash"].clone();
    let mut bad_iend_crc = small_png.clone();
    *bad_iend_crc.last_mut().unwrap() ^= 0x01;
    let mut appended = small_png.clone();
    appended.extend([0, 0, 0, 0]);
    for bytes in [
        &small_png[..small_png.len() - 1],
        &small_png[..small_png.len() - 4],
        &small_png[..small_png.len() - 8],
        &small_png[..small_png.len() - 12],
        &bad_iend_crc[..],
        &appended[..],
    ] {
        assert_eq!(
            denied(run(&mut db, Some(&host), icon_op("image/png", bytes))),
            bad,
            "{} bytes",
            bytes.len()
        );
    }

    // Too large on a side, though small as a file: refused from the header.
    for (w, h) in [(600, 600), (513, 1), (1, 513)] {
        let wide = picture(ImageFormat::Png, w, h);
        assert!(wide.len() <= accounts::SERVER_ICON_MAX_BYTES);
        assert_eq!(
            denied(run(&mut db, Some(&host), icon_op("image/png", &wide))),
            bad
        );
    }

    // The declared type must be the decoded one.
    for (content_type, bytes) in [
        ("image/jpeg", &png[..]),
        ("image/webp", &png[..]),
        ("image/png", &jpeg[..]),
        ("image/png", &webp[..]),
        ("image/gif", &png[..]),
    ] {
        assert_eq!(
            denied(run(&mut db, Some(&host), icon_op(content_type, bytes))),
            bad
        );
    }

    // An animated PNG (acTL before the image data) is not a still picture.
    let apng = with_png_chunk_after_ihdr(&png, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    assert_eq!(
        denied(run(&mut db, Some(&host), icon_op("image/png", &apng))),
        bad
    );

    // None of the refusals replaced the stored icon.
    let who = run(&mut db, Some(&host), json!({"op":"whoami"})).unwrap();
    assert_eq!(who["server"]["icon_hash"], kept);
}

/// A zlib stream that inflates to `1 + 258 * repeats` zero bytes: one
/// literal, then maximal back-references, in one fixed-Huffman deflate block.
fn zlib_zeros(repeats: usize) -> Vec<u8> {
    struct Bits {
        out: Vec<u8>,
        acc: u32,
        len: u32,
    }
    impl Bits {
        fn put(&mut self, value: u32, len: u32) {
            self.acc |= value << self.len;
            self.len += len;
            while self.len >= 8 {
                self.out.push(self.acc as u8);
                self.acc >>= 8;
                self.len -= 8;
            }
        }
        // Huffman codes are packed most significant bit first.
        fn code(&mut self, code: u32, len: u32) {
            self.put(code.reverse_bits() >> (32 - len), len);
        }
    }
    let mut bits = Bits {
        out: vec![0x78, 0x01],
        acc: 0,
        len: 0,
    };
    bits.put(1, 1); // final block
    bits.put(1, 2); // fixed Huffman codes
    bits.code(0x30, 8); // literal 0
    for _ in 0..repeats {
        bits.code(0xC5, 8); // length 258
        bits.code(0, 5); // distance 1
    }
    bits.code(0, 7); // end of block
    if bits.len > 0 {
        bits.put(0, 8 - bits.len);
    }
    // Adler-32 of all zeros: a stays 1, b counts the bytes.
    let size = 1 + 258 * repeats as u64;
    let adler = ((size % 65521) << 16 | 1) as u32;
    bits.out.extend(adler.to_be_bytes());
    bits.out
}

/// A RIFF WebP file from (fourcc, payload) chunks, padded as required.
fn webp_file(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (kind, data) in chunks {
        body.extend(*kind);
        body.extend((data.len() as u32).to_le_bytes());
        body.extend(*data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

/// An extended-format (VP8X) header for a `width` x `height` canvas.
fn vp8x(flags: u8, width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![flags, 0, 0, 0];
    data.extend(&(width - 1).to_le_bytes()[..3]);
    data.extend(&(height - 1).to_le_bytes()[..3]);
    data
}

/// The VP8L payload of a simple lossless WebP written by `image`.
fn vp8l_payload(width: u32, height: u32) -> Vec<u8> {
    let file = picture(ImageFormat::WebP, width, height);
    assert_eq!(&file[12..16], b"VP8L");
    let len = u32::from_le_bytes(file[16..20].try_into().unwrap()) as usize;
    file[20..20 + len].to_vec()
}

/// An 8x8 lossy keyframe (libwebp, quality 50).
const LOSSY_8X8: [u8; 42] = [
    0x90, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0x08, 0x00, 0x08, 0x00, 0x02, 0xc0, 0x4c, 0x25, 0xa0, 0x02,
    0x74, 0xba, 0x00, 0x03, 0x98, 0x00, 0xfe, 0xec, 0x26, 0x5f, 0x5f, 0x00, 0x53, 0xd5, 0x1f, 0xfc,
    0xe2, 0x5f, 0xc9, 0x1f, 0xa0, 0x5d, 0xa0, 0x00, 0x00, 0x00,
];
/// Its alpha plane (libwebp, lossless-compressed).
const ALPHA_8X8: [u8; 10] = [0x01, 0x07, 0x50, 0xc0, 0x88, 0x08, 0x44, 0x44, 0xff, 0x03];

#[test]
fn server_icon_limits_apply_before_metadata_or_frames_are_decoded() {
    let mut db = open();
    let host = owner(&mut db);
    let bad = Denied::InvalidInput("content_type");
    let mut check = |content_type: &str, bytes: &[u8]| {
        assert!(bytes.len() <= accounts::SERVER_ICON_MAX_BYTES);
        run(&mut db, Some(&host), icon_op(content_type, bytes))
    };

    // PNG colour profile: a small one is fine; one that inflates past the
    // decoder budget (~5 MiB from ~32 KiB) is refused, not silently dropped.
    let png = picture(ImageFormat::Png, 16, 16);
    let iccp = |zlib: Vec<u8>| {
        let mut data = b"icc\0\0".to_vec();
        data.extend(zlib);
        with_png_chunk_after_ihdr(&png, b"iCCP", &data)
    };
    check("image/png", &iccp(zlib_zeros(1))).unwrap();
    assert_eq!(denied(check("image/png", &iccp(zlib_zeros(20_000)))), bad);
    // A corrupt profile is refused too.
    assert_eq!(
        denied(check("image/png", &iccp(vec![0x78, 0x01, 0xFF, 0xFF]))),
        bad
    );

    // WebP: real lossy (simple and extended with alpha) and extended
    // lossless files pass.
    check("image/webp", &webp_file(&[(b"VP8 ", &LOSSY_8X8)])).unwrap();
    let canvas_8 = vp8x(0x10, 8, 8);
    check(
        "image/webp",
        &webp_file(&[
            (b"VP8X", &canvas_8),
            (b"ALPH", &ALPHA_8X8),
            (b"VP8 ", &LOSSY_8X8),
        ]),
    )
    .unwrap();
    let lossless_16 = vp8l_payload(16, 16);
    let canvas_16 = vp8x(0, 16, 16);
    check(
        "image/webp",
        &webp_file(&[(b"VP8X", &canvas_16), (b"VP8L", &lossless_16)]),
    )
    .unwrap();

    // A frame whose own header disagrees with (here: exceeds) the canvas.
    let lossless_64 = vp8l_payload(64, 64);
    let mut lossy_huge = LOSSY_8X8;
    lossy_huge[6..10].copy_from_slice(&[0x80, 0x3E, 0x80, 0x3E]); // 16000 x 16000
    let mut lossy_600 = LOSSY_8X8;
    lossy_600[6..10].copy_from_slice(&[0x58, 0x02, 0x58, 0x02]);
    let canvas_600 = vp8x(0, 600, 600);
    let anim = vp8x(0x02, 16, 16);
    let refused: Vec<Vec<u8>> = vec![
        webp_file(&[(b"VP8X", &canvas_16), (b"VP8L", &lossless_64)]),
        webp_file(&[(b"VP8X", &canvas_8), (b"VP8 ", &lossy_huge)]),
        webp_file(&[(b"VP8X", &canvas_16), (b"VP8 ", &LOSSY_8X8)]),
        // Too large however it is declared.
        webp_file(&[(b"VP8 ", &lossy_huge)]),
        webp_file(&[(b"VP8X", &canvas_600), (b"VP8 ", &lossy_600)]),
        // Animated, frameless, or with a second frame.
        webp_file(&[(b"VP8X", &anim), (b"ANIM", &[0; 6]), (b"ANMF", &[0; 24])]),
        webp_file(&[
            (b"VP8X", &canvas_16),
            (b"ANMF", &[0; 24]),
            (b"VP8L", &lossless_16),
        ]),
        webp_file(&[(b"VP8X", &canvas_16)]),
        webp_file(&[
            (b"VP8X", &canvas_16),
            (b"VP8L", &lossless_16),
            (b"VP8L", &lossless_16),
        ]),
        webp_file(&[(b"VP8 ", &LOSSY_8X8), (b"EXIF", b"meta")]),
        // Alpha without a lossy frame after it.
        webp_file(&[
            (b"VP8X", &canvas_16),
            (b"ALPH", &ALPHA_8X8),
            (b"VP8L", &lossless_16),
        ]),
    ];
    for bytes in &refused {
        assert_eq!(denied(check("image/webp", bytes)), bad);
    }
    // Chunk sizes that run past the file, or a RIFF size that disagrees.
    let mut overrun = webp_file(&[(b"VP8X", &canvas_16), (b"VP8L", &lossless_16)]);
    let last = 12 + 8 + 10 + 4;
    overrun[last..last + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(denied(check("image/webp", &overrun)), bad);
    let mut long_riff = webp_file(&[(b"VP8 ", &LOSSY_8X8)]);
    long_riff[4] += 2;
    assert_eq!(denied(check("image/webp", &long_riff)), bad);
}

#[test]
fn server_profile_sets_name_and_icon_together_or_not_at_all() {
    let mut db = open();
    let host = owner(&mut db);
    let (moderator_id, moderator) = guest(&mut db, &host, "prof-mod");
    set_moderator_role(&mut db, &host, moderator_id, true);
    let (_, member) = guest(&mut db, &host, "prof-member");
    run(
        &mut db,
        Some(&member),
        json!({"op":"upgrade","username":"profmember","password":"correct horse"}),
    )
    .unwrap();
    let (_, guest_session) = guest(&mut db, &host, "prof-guest");

    let png = picture(ImageFormat::Png, 16, 16);
    let both = json!({
        "op": "set_server_profile",
        "name": "  Night Shift ",
        "icon": {"content_type": "image/png", "data_b64": BASE64.encode(&png)},
    });
    for session in [&member, &guest_session, &moderator] {
        assert_eq!(
            denied(run(&mut db, Some(session), both.clone())),
            Denied::Forbidden
        );
    }
    assert_eq!(
        run(&mut db, Some(&host), json!({"op":"whoami"})).unwrap()["server"],
        json!({"name": null, "icon_hash": null})
    );

    // Owner: both at once.
    let set = run(&mut db, Some(&host), both).unwrap();
    assert_eq!(set["name"], "Night Shift");
    let hash = set["icon_hash"].as_str().unwrap().to_owned();
    for session in [&member, &guest_session] {
        let listing = run(&mut db, Some(session), json!({"op":"list_channels"})).unwrap();
        assert_eq!(listing["server"], set);
    }

    // A bad icon with a good name changes neither.
    let mut cut = png.clone();
    cut.truncate(png.len() / 2);
    for icon in [
        json!({"content_type": "image/png", "data_b64": BASE64.encode(&cut)}),
        json!({"content_type": "image/jpeg", "data_b64": BASE64.encode(&png)}),
        json!({"content_type": "image/png", "data_b64": "%%%"}),
    ] {
        let result = run(
            &mut db,
            Some(&host),
            json!({"op":"set_server_profile","name":"Renamed","icon":icon}),
        );
        assert!(matches!(denied(result), Denied::InvalidInput(_)));
    }
    // A bad name with a good icon changes neither, too.
    let other = picture(ImageFormat::WebP, 8, 8);
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op":"set_server_profile","name":"x".repeat(41),
                "icon":{"content_type":"image/webp","data_b64":BASE64.encode(&other)}})
        )),
        Denied::InvalidInput("name")
    );
    let who = run(&mut db, Some(&host), json!({"op":"whoami"})).unwrap();
    assert_eq!(
        who["server"],
        json!({"name": "Night Shift", "icon_hash": hash})
    );

    // Absent fields are left alone.
    let renamed = run(
        &mut db,
        Some(&host),
        json!({"op":"set_server_profile","name":"Day Shift"}),
    )
    .unwrap();
    assert_eq!(renamed, json!({"name": "Day Shift", "icon_hash": hash}));
    let unchanged = run(&mut db, Some(&host), json!({"op":"set_server_profile"})).unwrap();
    assert_eq!(unchanged, renamed);
    let reiconed = run(
        &mut db,
        Some(&host),
        json!({"op":"set_server_profile",
            "icon":{"content_type":"image/webp","data_b64":BASE64.encode(&other)}}),
    )
    .unwrap();
    assert_eq!(reiconed["name"], "Day Shift");
    assert_ne!(reiconed["icon_hash"], hash.as_str());

    // `icon: null` removes the icon; a blank name clears the name.
    let cleared = run(
        &mut db,
        Some(&host),
        json!({"op":"set_server_profile","name":"  ","icon":null}),
    )
    .unwrap();
    assert_eq!(cleared, json!({"name": null, "icon_hash": null}));
    assert_eq!(
        denied(run(&mut db, Some(&member), json!({"op":"get_server_icon"}))),
        Denied::NotFound
    );

    // Unknown fields inside the icon are refused at parse time.
    assert!(
        serde_json::from_value::<Command>(json!({"op":"set_server_profile",
            "icon":{"content_type":"image/png","data_b64":"","extra":1}}))
        .is_err()
    );
}

fn topic_of(db: &mut Connection, session: &str, channel_id: i64) -> Option<Value> {
    let listing = run(db, Some(session), json!({"op":"list_channels"})).unwrap();
    listing["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["channel_id"] == channel_id)
        .map(|c| c["topic"].clone())
}

#[test]
fn channel_topics_are_set_by_the_owner() {
    let mut db = open();
    let host = owner(&mut db);
    let (member_id, member) = guest(&mut db, &host, "topic-member");
    let (moderator_id, moderator) = guest(&mut db, &host, "topic-mod");
    set_moderator_role(&mut db, &host, moderator_id, true);
    let set = |channel_id: i64, topic: Value| json!({"op":"set_channel_topic","channel_id":channel_id,"topic":topic});

    // Unset topics are null for everyone.
    assert_eq!(topic_of(&mut db, &member, GENERAL_TEXT), Some(Value::Null));

    // Only the owner, like every other channel setting.
    for session in [&member, &moderator] {
        assert_eq!(
            denied(run(&mut db, Some(session), set(GENERAL_TEXT, json!("hi")))),
            Denied::Forbidden
        );
    }
    let saved = run(
        &mut db,
        Some(&host),
        set(
            GENERAL_TEXT,
            json!("  Game nights, builds and everything in between  "),
        ),
    )
    .unwrap();
    assert_eq!(
        saved,
        json!({"channel_id": GENERAL_TEXT, "topic": "Game nights, builds and everything in between"})
    );
    for session in [&host, &member] {
        assert_eq!(
            topic_of(&mut db, session, GENERAL_TEXT),
            Some(json!("Game nights, builds and everything in between"))
        );
    }
    run(&mut db, Some(&host), set(GENERAL_VOICE, json!("Drop in"))).unwrap();
    assert_eq!(
        topic_of(&mut db, &member, GENERAL_VOICE),
        Some(json!("Drop in"))
    );

    // Bounded single-line text, counted in characters.
    let longest = "é".repeat(accounts::CHANNEL_TOPIC_MAX_CHARS);
    run(&mut db, Some(&host), set(GENERAL_VOICE, json!(longest))).unwrap();
    for bad in [
        "x".repeat(accounts::CHANNEL_TOPIC_MAX_CHARS + 1),
        "two\nlines".into(),
        "tab\there".into(),
        "nul\0".into(),
    ] {
        assert_eq!(
            denied(run(&mut db, Some(&host), set(GENERAL_VOICE, json!(bad)))),
            Denied::InvalidInput("topic")
        );
    }
    assert_eq!(
        topic_of(&mut db, &member, GENERAL_VOICE),
        Some(json!(longest))
    );

    // Blank or null clears it.
    for clear in [json!("   "), Value::Null] {
        run(&mut db, Some(&host), set(GENERAL_TEXT, json!("again"))).unwrap();
        let cleared = run(&mut db, Some(&host), set(GENERAL_TEXT, clear)).unwrap();
        assert_eq!(cleared["topic"], Value::Null);
        assert_eq!(topic_of(&mut db, &member, GENERAL_TEXT), Some(Value::Null));
    }
    // The field itself is required.
    assert!(
        serde_json::from_value::<Command>(
            json!({"op":"set_channel_topic","channel_id":GENERAL_TEXT})
        )
        .is_err()
    );

    // Missing channels and DMs are not managed channels.
    assert_eq!(
        denied(run(&mut db, Some(&host), set(9_999, json!("x")))),
        Denied::NotFound
    );
    let dm = run(
        &mut db,
        Some(&host),
        json!({"op":"open_dm","member_id":member_id}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    for session in [&host, &member] {
        assert!(matches!(
            denied(run(&mut db, Some(session), set(dm, json!("x")))),
            Denied::NotFound | Denied::Forbidden
        ));
    }
    assert_eq!(
        denied(run(&mut db, Some(&host), set(dm, json!("x")))),
        Denied::NotFound
    );

    // A private channel's topic is shown only to those who can open it.
    let private = run(
        &mut db,
        Some(&host),
        json!({"op":"create_channel","name":"staff","kind":"text","private":true}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let role = run(
        &mut db,
        Some(&host),
        json!({"op":"create_role","name":"Staff"}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&host),
        json!({"op":"set_channel_overrides","channel_id":private,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
    )
    .unwrap();
    let host_id = run(&mut db, Some(&host), json!({"op":"whoami"})).unwrap()["member_id"]
        .as_i64()
        .unwrap();
    for id in [host_id, member_id] {
        run(
            &mut db,
            Some(&host),
            json!({"op":"assign_role","role_id":role,"member_id":id}),
        )
        .unwrap();
    }
    run(&mut db, Some(&host), set(private, json!("secret plans"))).unwrap();
    assert_eq!(
        topic_of(&mut db, &member, private),
        Some(json!("secret plans"))
    );
    assert_eq!(topic_of(&mut db, &moderator, private), None);
    run(
        &mut db,
        Some(&host),
        json!({"op":"unassign_role","role_id":role,"member_id":host_id}),
    )
    .unwrap();
    // The owner always has full access to server channels and still sees the topic.
    assert_eq!(topic_of(&mut db, &host, private), Some(json!("secret plans")));
    run(
        &mut db,
        Some(&host),
        json!({"op":"unassign_role","role_id":role,"member_id":member_id}),
    )
    .unwrap();
    assert_eq!(topic_of(&mut db, &member, private), None);
}

#[test]
fn owner_sets_a_private_channel_topic_without_a_granted_role() {
    let mut db = open();
    let host = owner(&mut db);
    let (member_id, member) = guest(&mut db, &host, "private-topic");
    let private = run(
        &mut db,
        Some(&host),
        json!({"op":"create_channel","name":"vault","kind":"voice","private":true}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let set = json!({"op":"set_channel_topic","channel_id":private,"topic":" Raid prep "});

    // Managed like its section and icon: no role needed for the owner.
    assert_eq!(
        run(&mut db, Some(&host), set.clone()).unwrap(),
        json!({"channel_id": private, "topic": "Raid prep"})
    );
    // Still only the owner.
    assert_eq!(denied(run(&mut db, Some(&member), set)), Denied::Forbidden);
    // Owner always sees server channels and their topic; a member without a role does not see the channel.
    assert_eq!(topic_of(&mut db, &host, private), Some(json!("Raid prep")));
    assert_eq!(topic_of(&mut db, &member, private), None);
    let role = run(
        &mut db,
        Some(&host),
        json!({"op":"create_role","name":"Raiders"}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    for op in [
        json!({"op":"set_channel_overrides","channel_id":private,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
        json!({"op":"assign_role","role_id":role,"member_id":member_id}),
    ] {
        run(&mut db, Some(&host), op).unwrap();
    }
    assert_eq!(
        topic_of(&mut db, &member, private),
        Some(json!("Raid prep"))
    );
}

#[test]
fn older_channels_table_without_topic_is_refused() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE channels(
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            kind TEXT NOT NULL CHECK(kind IN ('text','voice')),
            private INTEGER NOT NULL DEFAULT 0 CHECK(private IN (0,1))
        );
        INSERT INTO channels(id, name, kind, private) VALUES (1, 'general', 'text', 0), (7, 'old', 'text', 0);",
    )
    .unwrap();
    let err = accounts::schema(&db).expect_err("pre-rc.5 channels table must be refused");
    assert!(err.to_string().contains("pre-rc.5"), "{err:#}");
    // Refused cleanly without half-migrating: only `channels` exists, with its original 2 rows.
    let tables: i64 = db
        .query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tables, 1);
    let count: i64 = db
        .query_row("SELECT count(*) FROM channels", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn extended_preview_valid_and_bootstrap_fields_inviter_updates_and_read_only() {
    let mut db = open();
    // Bootstrap owner invite: valid, grants_owner true, inviter null, server.name null, members 0.
    let boot = accounts::bootstrap(&mut db).unwrap();
    let boot_token = boot["invite"].as_str().unwrap().to_owned();
    let boot_preview = run(
        &mut db,
        None,
        json!({"op": "preview_invite", "invite": boot_token}),
    )
    .unwrap();
    assert_eq!(boot_preview["status"], "valid");
    assert_eq!(boot_preview["max_uses"], 1);
    assert_eq!(boot_preview["remaining_uses"], 1);
    assert_eq!(boot_preview["grants_owner"], true);
    assert_eq!(boot_preview["server"], json!({"name": null}));
    assert_eq!(boot_preview["inviter"], Value::Null);
    assert_eq!(
        boot_preview["counts"],
        json!({"online": 0, "members": 0, "live_streams": 0})
    );
    assert_eq!(boot_preview["version"], env!("CARGO_PKG_VERSION"));
    // Previewing spends no use.
    let boot_uses: i64 = db
        .query_row("SELECT uses FROM invites WHERE grants_owner = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(boot_uses, 0);

    // Owner joins and sets server name; Mara joins and upgrades so she can mint invites.
    let host_sess = secret("owner");
    join(&mut db, &boot_token, &host_sess, "Jamie").unwrap();
    run(
        &mut db,
        Some(&host_sess),
        json!({"op": "set_server_profile", "name": "After Hours"}),
    )
    .unwrap();
    let (mara_id, mara_sess) = guest(&mut db, &host_sess, "Mara");
    run(
        &mut db,
        Some(&mara_sess),
        json!({"op": "upgrade", "username": "mara", "password": "correct horse"}),
    )
    .unwrap();
    let inviter_role = run(
        &mut db,
        Some(&host_sess),
        json!({"op": "create_role", "name": "Inviters", "permissions": ["manage_invites"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&host_sess),
        json!({"op": "assign_role", "role_id": inviter_role, "member_id": mara_id}),
    )
    .unwrap();
    let link = invite(&mut db, &mara_sess, Some(5));

    let preview = run(&mut db, None, json!({"op": "preview_invite", "invite": link})).unwrap();
    assert_eq!(preview["status"], "valid");
    assert_eq!(preview["max_uses"], 5);
    assert_eq!(preview["remaining_uses"], 5);
    assert_eq!(preview["grants_owner"], false);
    assert_eq!(preview["server"], json!({"name": "After Hours"}));
    assert_eq!(
        preview["inviter"],
        json!({
            "display_name": "Mara",
            "portrait": (mara_id - 1) % 4,
            "avatar_rgba": null,
        })
    );
    // Inviter object must never expose a member or creator id.
    let inviter_obj = preview["inviter"].as_object().unwrap();
    assert!(!inviter_obj.contains_key("member_id"));
    assert!(!inviter_obj.contains_key("id"));
    assert_eq!(
        preview["counts"],
        json!({"online": 0, "members": 2, "live_streams": 0})
    );
    assert_eq!(preview["version"], env!("CARGO_PKG_VERSION"));

    // Rename Mara and give her a 32x32 RGBA avatar: preview reflects both immediately.
    let avatar = BASE64.encode(vec![0x7fu8; 32 * 32 * 4]);
    run(
        &mut db,
        Some(&mara_sess),
        json!({"op": "set_profile", "display_name": "Mara V", "avatar_rgba": avatar}),
    )
    .unwrap();
    // Another member joins: counts.members grows.
    let (_, _) = guest(&mut db, &host_sess, "Jules");
    let after = run(&mut db, None, json!({"op": "preview_invite", "invite": link})).unwrap();
    assert_eq!(
        after["inviter"],
        json!({
            "display_name": "Mara V",
            "portrait": (mara_id - 1) % 4,
            "avatar_rgba": avatar,
        })
    );
    assert_eq!(after["counts"]["members"], 3);
    assert_eq!(after["remaining_uses"], 5, "previews spend no use");

    // Preview touches no presence rows.
    let presence_rows: i64 = db
        .query_row("SELECT COUNT(*) FROM workspace_presence", [], |r| r.get(0))
        .unwrap();
    assert_eq!(presence_rows, 0);

    // If the creator row is marked removed while the invite stays valid, inviter is null.
    db.execute("UPDATE members SET removed_at = 1 WHERE id = ?1", [mara_id])
        .unwrap();
    let removed_creator =
        run(&mut db, None, json!({"op": "preview_invite", "invite": link})).unwrap();
    assert_eq!(removed_creator["status"], "valid");
    assert_eq!(removed_creator["inviter"], Value::Null);
    assert_eq!(removed_creator["counts"]["members"], 2);
}

#[test]
fn extended_preview_privacy_dead_unknown_and_malformed_key_sets() {
    use std::collections::BTreeSet;
    let keys = |v: &Value| -> BTreeSet<String> {
        v.as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect()
    };
    let dead_keys: BTreeSet<String> = ["status", "expires_at", "remaining_uses", "max_uses"]
        .into_iter()
        .map(String::from)
        .collect();
    let unknown_keys: BTreeSet<String> = ["status"].into_iter().map(String::from).collect();

    let mut db = open();
    let host_sess = owner(&mut db);
    run(
        &mut db,
        Some(&host_sess),
        json!({"op": "set_server_profile", "name": "Secret Club"}),
    )
    .unwrap();

    // Exhausted invite (max_uses: 1, spent).
    let used_up = invite(&mut db, &host_sess, Some(1));
    join(&mut db, &used_up, &secret("filler"), "Filler").unwrap();
    let exhausted =
        run(&mut db, None, json!({"op": "preview_invite", "invite": used_up})).unwrap();
    assert_eq!(exhausted["status"], "exhausted");
    assert_eq!(exhausted["remaining_uses"], 0);
    assert_eq!(exhausted["max_uses"], 1);
    assert_eq!(keys(&exhausted), dead_keys, "exhausted leaks no extra keys: {exhausted}");

    // Expired invite (with max_uses: 5 and with max_uses: null).
    let exp_capped = invite(&mut db, &host_sess, Some(5));
    let exp_unlimited = invite(&mut db, &host_sess, None);
    db.execute(
        "UPDATE invites SET expires_at = 1 WHERE grants_owner = 0 AND uses = 0",
        [],
    )
    .unwrap();
    let expired =
        run(&mut db, None, json!({"op": "preview_invite", "invite": exp_capped})).unwrap();
    assert_eq!(expired["status"], "expired");
    assert_eq!(expired["max_uses"], 5);
    assert_eq!(expired["remaining_uses"], 5);
    assert_eq!(keys(&expired), dead_keys, "expired leaks no extra keys: {expired}");

    let expired_null = run(
        &mut db,
        None,
        json!({"op": "preview_invite", "invite": exp_unlimited}),
    )
    .unwrap();
    assert_eq!(expired_null["status"], "expired");
    assert_eq!(expired_null["max_uses"], Value::Null);
    assert_eq!(expired_null["remaining_uses"], Value::Null);
    assert_eq!(keys(&expired_null), dead_keys);

    // Revoked invite.
    let rev_made = run(
        &mut db,
        Some(&host_sess),
        json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 3}),
    )
    .unwrap();
    run(
        &mut db,
        Some(&host_sess),
        json!({"op": "revoke_invite", "invite_id": rev_made["invite_id"]}),
    )
    .unwrap();
    let revoked = run(
        &mut db,
        None,
        json!({"op": "preview_invite", "invite": rev_made["invite"]}),
    )
    .unwrap();
    assert_eq!(revoked["status"], "revoked");
    assert_eq!(revoked["max_uses"], 3);
    assert_eq!(revoked["remaining_uses"], 3);
    assert_eq!(keys(&revoked), dead_keys, "revoked leaks no extra keys: {revoked}");

    // Unknown well-formed token and malformed token.
    for token in [secret("unknown-tok"), "short".to_owned(), "bad!token".to_owned()] {
        let out = run(&mut db, None, json!({"op": "preview_invite", "invite": token})).unwrap();
        assert_eq!(out["status"], "unknown");
        assert_eq!(keys(&out), unknown_keys, "unknown/malformed must be bare status: {out}");
    }
}

#[test]
fn extended_preview_online_count_follows_presence_leases() {
    let mut db = open();
    let host_sess = owner(&mut db);
    let (_, ava_sess) = guest(&mut db, &host_sess, "Ava");
    let link = invite(&mut db, &host_sess, Some(5));
    let preview = |db: &mut Connection| {
        run(db, None, json!({"op": "preview_invite", "invite": link})).unwrap()
    };

    assert_eq!(preview(&mut db)["counts"]["online"], 0);
    // Two clients of the same member count as 1 online member.
    run(
        &mut db,
        Some(&host_sess),
        json!({"op": "online_members", "client_id": "web", "voice_channel": null}),
    )
    .unwrap();
    run(
        &mut db,
        Some(&host_sess),
        json!({"op": "online_members", "client_id": "desktop", "voice_channel": null}),
    )
    .unwrap();
    assert_eq!(preview(&mut db)["counts"]["online"], 1);

    run(
        &mut db,
        Some(&ava_sess),
        json!({"op": "online_members", "client_id": "ava-web", "voice_channel": GENERAL_VOICE}),
    )
    .unwrap();
    assert_eq!(preview(&mut db)["counts"]["online"], 2);

    // Expire Ava's lease without sweeping: preview reads only live leases.
    db.execute(
        "UPDATE workspace_presence SET seen_at = 0 WHERE client_id = 'ava-web'",
        [],
    )
    .unwrap();
    assert_eq!(preview(&mut db)["counts"]["online"], 1);
    // Preview must not have deleted the expired row (it is read-only).
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM workspace_presence WHERE client_id = 'ava-web'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);

    // Explicit leave reduces online count to 0.
    for client in ["web", "desktop"] {
        run(
            &mut db,
            Some(&host_sess),
            json!({"op": "leave_workspace", "client_id": client}),
        )
        .unwrap();
    }
    assert_eq!(preview(&mut db)["counts"]["online"], 0);
}

#[test]
fn animated_gif_avatars_retain_animation_and_validate_every_frame() {
    fn animation(side: u16, frames: usize) -> Vec<u8> {
        let mut bytes = vec![];
        let palette = [28, 63, 117, 244, 151, 34];
        {
            let mut writer = gif::Encoder::new(&mut bytes, side, side, &palette).unwrap();
            writer.set_repeat(gif::Repeat::Infinite).unwrap();
            for i in 0..frames {
                let size = if i == 0 { side } else { 1 };
                let pixels = vec![(i % 2) as u8; usize::from(size).pow(2)];
                let mut frame = gif::Frame::from_indexed_pixels(size, size, pixels, None);
                frame.delay = 10;
                writer.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    let mut db = open();
    let host = owner(&mut db);
    let (id, member) = guest(&mut db, &host, "Sora");
    let get = json!({"op":"get_member_avatar", "member_id":id});
    let upload = |raw: &[u8]| json!({
        "op":"set_profile",
        "avatar_image":{"content_type":"image/gif", "data_b64":BASE64.encode(raw)}
    });
    let raw = animation(64, 2);
    let saved = run(&mut db, Some(&member), upload(&raw)).unwrap();
    assert_eq!(saved["avatar_image"], true);
    let fetched = run(&mut db, Some(&host), get.clone()).unwrap();
    assert_eq!(fetched["image"], upload(&raw)["avatar_image"]);
    assert_eq!(fetched["rgba"], BASE64.encode([28, 63, 117, 255].repeat(32 * 32)));
    let mut truncated = raw.clone();
    truncated.truncate(raw.len() - 4);
    truncated.push(0x3b);
    let mut nonsquare = raw.clone();
    nonsquare[8] = 65;
    let mut bad_frame = raw.clone();
    // Locate the second descriptor following its graphic control extension.
    let header = raw.windows(3).rposition(|b| b == [0x21, 0xf9, 4]).unwrap() + 8;
    assert_eq!(bad_frame[header], 0x2c);
    bad_frame[header + 1] = 64; // outside the logical screen
    for bad in [
        truncated,
        [raw.as_slice(), &[0x3b]].concat(),
        nonsquare,
        bad_frame,
        animation(63, 2),
        animation(513, 2),
        animation(64, 101),
        animation(512, 17), // tiny delta frames still cost a whole canvas
    ] {
        let mut request = upload(&bad);
        request["avatar_rgba"] = fetched["rgba"].clone();
        assert_eq!(
            denied(run(&mut db, Some(&member), request)),
            Denied::InvalidInput("avatar_image")
        );
    }
    assert_eq!(run(&mut db, Some(&host), get).unwrap(), fetched);
    let changed = run(&mut db, Some(&member), upload(&animation(64, 100))).unwrap();
    assert_ne!(saved["avatar_hash"], changed["avatar_hash"]);
}

#[test]
fn full_size_member_avatar_images_are_validated_derived_and_authorized() {
    let mut db = open();
    let host_sess = owner(&mut db);
    let (member_id, member_sess) = guest(&mut db, &host_sess, "Sora");

    // Initially: no avatar at all.
    let who0 = run(&mut db, Some(&member_sess), json!({"op": "whoami"})).unwrap();
    assert_eq!(who0["avatar_hash"], Value::Null);
    assert_eq!(who0["avatar_image"], false);
    assert_eq!(
        run(&mut db, Some(&host_sess), json!({"op": "get_member_avatar", "member_id": member_id}))
            .unwrap(),
        json!({"hash": null, "rgba": null})
    );

    // 1. PNG, JPEG, and WebP across allowed square bounds (64, 128, 512):
    //    sending only `avatar_image` derives a 32x32 RGBA thumbnail on the host.
    let mut last_hash = String::new();
    for (ct, fmt, side) in [
        ("image/png", ImageFormat::Png, 64),
        ("image/jpeg", ImageFormat::Jpeg, 128),
        ("image/webp", ImageFormat::WebP, 512),
    ] {
        let raw = picture(fmt, side, side);
        assert!(raw.len() <= accounts::AVATAR_IMAGE_MAX_BYTES);
        let b64 = BASE64.encode(&raw);
        let me = run(
            &mut db,
            Some(&member_sess),
            json!({
                "op": "set_profile",
                "avatar_image": {"content_type": ct, "data_b64": b64},
            }),
        )
        .unwrap();
        let hash = me["avatar_hash"].as_str().unwrap().to_owned();
        assert_ne!(hash, last_hash, "{ct} {side}x{side} must update avatar_hash");
        last_hash = hash.clone();
        assert_eq!(me["avatar_image"], true);

        // Directory and online_members advertise `avatar_image: true` and never inline bytes.
        let dir = run(&mut db, Some(&host_sess), json!({"op": "list_members"})).unwrap();
        assert!(!dir.to_string().contains(&b64), "list_members must not inline avatar_image");
        let row = dir["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["member_id"] == member_id)
            .unwrap();
        assert_eq!(row["avatar_hash"], hash);
        assert_eq!(row["avatar_image"], true);

        let online = run(
            &mut db,
            Some(&member_sess),
            json!({"op": "online_members", "client_id": "tab-1", "voice_channel": null}),
        )
        .unwrap();
        assert!(!online.to_string().contains(&b64), "online_members must not inline avatar_image");
        let orow = online["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["member_id"] == member_id)
            .unwrap();
        assert_eq!(orow["avatar_hash"], hash);
        assert_eq!(orow["avatar_image"], true);

        // `get_member_avatar` returns hash, derived 32x32 RGBA, and exact image bytes.
        let fetched = run(
            &mut db,
            Some(&host_sess),
            json!({"op": "get_member_avatar", "member_id": member_id}),
        )
        .unwrap();
        assert_eq!(fetched["hash"], hash);
        let derived_rgba = BASE64.decode(fetched["rgba"].as_str().unwrap()).unwrap();
        assert_eq!(derived_rgba.len(), 32 * 32 * 4);
        assert_eq!(fetched["image"]["content_type"], ct);
        assert_eq!(
            BASE64
                .decode(fetched["image"]["data_b64"].as_str().unwrap())
                .unwrap(),
            raw
        );
    }

    // 2. Sending both `avatar_rgba` and `avatar_image` stores both, and changing either changes hash.
    let rgba_a = BASE64.encode(vec![0x11u8; 4096]);
    let rgba_b = BASE64.encode(vec![0x22u8; 4096]);
    let png128 = picture(ImageFormat::Png, 128, 128);
    let png128_b64 = BASE64.encode(&png128);
    let both_a = run(
        &mut db,
        Some(&member_sess),
        json!({
            "op": "set_profile",
            "avatar_rgba": rgba_a,
            "avatar_image": {"content_type": "image/png", "data_b64": png128_b64},
        }),
    )
    .unwrap();
    let both_b = run(
        &mut db,
        Some(&member_sess),
        json!({
            "op": "set_profile",
            "avatar_rgba": rgba_b,
            "avatar_image": {"content_type": "image/png", "data_b64": png128_b64},
        }),
    )
    .unwrap();
    assert_ne!(both_a["avatar_hash"], both_b["avatar_hash"]);
    let fetched_both = run(
        &mut db,
        Some(&host_sess),
        json!({"op": "get_member_avatar", "member_id": member_id}),
    )
    .unwrap();
    assert_eq!(fetched_both["rgba"], rgba_b);
    assert_eq!(fetched_both["image"]["data_b64"], png128_b64);

    // 3. Updating only `avatar_rgba` replaces the avatar and clears stale `avatar_image`.
    let rgba_only = run(
        &mut db,
        Some(&member_sess),
        json!({"op": "set_profile", "avatar_rgba": rgba_a}),
    )
    .unwrap();
    assert_eq!(rgba_only["avatar_image"], false);
    assert_ne!(rgba_only["avatar_hash"], both_a["avatar_hash"]);
    let fetched_rgba = run(
        &mut db,
        Some(&host_sess),
        json!({"op": "get_member_avatar", "member_id": member_id}),
    )
    .unwrap();
    assert_eq!(
        fetched_rgba,
        json!({"hash": rgba_only["avatar_hash"], "rgba": rgba_a})
    );

    // 4. Restore full image, then verify bounds & validation failures roll back display_name.
    let kept = run(
        &mut db,
        Some(&member_sess),
        json!({
            "op": "set_profile",
            "display_name": "Sora",
            "avatar_image": {"content_type": "image/png", "data_b64": png128_b64},
        }),
    )
    .unwrap();
    let kept_hash = kept["avatar_hash"].clone();

    // `avatar_rgba: ""` combined with `avatar_image` is refused.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&member_sess),
            json!({
                "op": "set_profile",
                "display_name": "Rollback",
                "avatar_rgba": "",
                "avatar_image": {"content_type": "image/png", "data_b64": png128_b64},
            }),
        )),
        Denied::InvalidInput("avatar_rgba")
    );

    // Too small (63x63), too large (513x513), non-square (128x64), APNG, mismatched MIME,
    // corrupt PNG CRC, truncated JPEG, animated WebP, SVG, oversized (>256 KiB), bad base64.
    let too_small = picture(ImageFormat::Png, 63, 63);
    let too_large = picture(ImageFormat::Png, 513, 513);
    let non_square = picture(ImageFormat::Png, 128, 64);
    let apng = with_png_chunk_after_ihdr(&png128, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    let mut bad_crc = png128.clone();
    *bad_crc.last_mut().unwrap() ^= 1;
    let jpeg128 = picture(ImageFormat::Jpeg, 128, 128);
    let trunc_jpeg = jpeg128[..jpeg128.len() / 2].to_vec();
    let mut anim_webp = Vec::new();
    // Minimal RIFF WEBP with VP8X animation flag (0x02) + ANIM chunk.
    let mut payload = Vec::new();
    payload.extend_from_slice(b"WEBP");
    payload.extend_from_slice(b"VP8X");
    payload.extend_from_slice(&10u32.to_le_bytes());
    payload.extend_from_slice(&[0x02, 0, 0, 0, 63, 0, 0, 63, 0, 0]);
    payload.extend_from_slice(b"ANIM");
    payload.extend_from_slice(&6u32.to_le_bytes());
    payload.extend_from_slice(&[0; 6]);
    anim_webp.extend_from_slice(b"RIFF");
    anim_webp.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    anim_webp.extend_from_slice(&payload);
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec();

    for (ct, raw) in [
        ("image/png", &too_small[..]),
        ("image/png", &too_large[..]),
        ("image/png", &non_square[..]),
        ("image/png", &apng[..]),
        ("image/png", &bad_crc[..]),
        ("image/jpeg", &trunc_jpeg[..]),
        ("image/jpeg", &png128[..]),
        ("image/webp", &anim_webp[..]),
        ("image/svg+xml", &svg[..]),
        ("image/gif", &png128[..]),
    ] {
        assert_eq!(
            denied(run(
                &mut db,
                Some(&member_sess),
                json!({
                    "op": "set_profile",
                    "display_name": "Rollback",
                    "avatar_image": {"content_type": ct, "data_b64": BASE64.encode(raw)},
                }),
            )),
            Denied::InvalidInput("avatar_image"),
            "expected refusal for {ct} ({} bytes)",
            raw.len()
        );
    }

    let mut over_cap = png128.clone();
    over_cap.resize(accounts::AVATAR_IMAGE_MAX_BYTES + 1, 0);
    for bad_b64 in [String::new(), "not valid base64!!!".to_owned(), BASE64.encode(&over_cap)] {
        assert_eq!(
            denied(run(
                &mut db,
                Some(&member_sess),
                json!({
                    "op": "set_profile",
                    "display_name": "Rollback",
                    "avatar_image": {"content_type": "image/png", "data_b64": bad_b64},
                }),
            )),
            Denied::InvalidInput("avatar_image")
        );
    }

    // Unknown fields inside `avatar_image` are rejected by serde.
    assert!(
        serde_json::from_value::<Command>(json!({
            "op": "set_profile",
            "avatar_image": {"content_type": "image/png", "data_b64": png128_b64, "extra": 1},
        }))
        .is_err()
    );

    // None of the refusals altered display_name or stored avatar.
    let still = run(&mut db, Some(&member_sess), json!({"op": "whoami"})).unwrap();
    assert_eq!(still["display_name"], "Sora");
    assert_eq!(still["avatar_hash"], kept_hash);
    assert_eq!(still["avatar_image"], true);

    // 5. `avatar_rgba: ""` clears BOTH rgba and full-size image.
    let cleared = run(
        &mut db,
        Some(&member_sess),
        json!({"op": "set_profile", "avatar_rgba": ""}),
    )
    .unwrap();
    assert_eq!(cleared["avatar_hash"], Value::Null);
    assert_eq!(cleared["avatar_image"], false);
    assert_eq!(
        run(&mut db, Some(&host_sess), json!({"op": "get_member_avatar", "member_id": member_id}))
            .unwrap(),
        json!({"hash": null, "rgba": null})
    );

    // 6. Authorization: unauthenticated callers are denied; unknown/removed members are not_found.
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "get_member_avatar", "member_id": member_id})
        )),
        Denied::Unauthenticated
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host_sess),
            json!({"op": "get_member_avatar", "member_id": 99999})
        )),
        Denied::NotFound
    );
}

/// rc.5 P6: every heartbeat expires stale rows of `workspace_presence` and
/// `active_member_clients`; both deletes seek an index instead of scanning
/// the table.
#[test]
fn heartbeat_expiry_deletes_seek_their_index() {
    let db = open();
    let plan = |sql: &str| -> String {
        db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([0_i64], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n")
    };
    let clients = plan("DELETE FROM active_member_clients WHERE updated_at <= ?1");
    assert!(clients.starts_with("SEARCH active_member_clients") && clients.contains("INDEX active_member_clients_updated"), "{clients}");
    let presence = plan("DELETE FROM workspace_presence WHERE seen_at <= ?1");
    assert!(presence.contains("USING") && presence.contains("workspace_presence_seen"), "{presence}");
}

#[test]
fn change_password_verifies_current_keeps_recovery_and_revokes_other_sessions() {
    let mut db = open();
    let host = owner(&mut db);
    let (_, guest_sess) = guest(&mut db, &host, "GuestUser");
    // Guests without an account cannot change password.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&guest_sess),
            json!({"op": "change_password", "current_password": "password1", "new_password": "password2"})
        )),
        Denied::Conflict("no_account")
    );
    // Upgrade to an account and open a second session.
    let upgraded = run(
        &mut db,
        Some(&guest_sess),
        json!({"op": "upgrade", "username": "alice_pw", "password": "oldpassword1"}),
    )
    .unwrap();
    let recovery = upgraded["recovery_code"].as_str().unwrap().to_owned();
    let other_sess = run(
        &mut db,
        None,
        json!({"op": "sign_in", "username": "alice_pw", "password": "oldpassword1"}),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    // Wrong current password and too-short new password fail.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&guest_sess),
            json!({"op": "change_password", "current_password": "wrongpassword", "new_password": "newpassword1"})
        )),
        Denied::InvalidCredentials
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&guest_sess),
            json!({"op": "change_password", "current_password": "oldpassword1", "new_password": "short"})
        )),
        Denied::InvalidInput("new_password")
    );
    // Valid change keeps current session, revokes other session, keeps recovery code.
    let changed = run(
        &mut db,
        Some(&guest_sess),
        json!({"op": "change_password", "current_password": "oldpassword1", "new_password": "newpassword1"}),
    )
    .unwrap();
    assert_eq!(changed["changed"], true);
    assert_eq!(changed["sessions_revoked"], 1);
    assert_eq!(changed["recovery_code_unchanged"], true);
    assert!(accounts::authenticate(&db, &guest_sess).is_ok());
    assert_eq!(
        denied(accounts::authenticate(&db, &other_sess).map(Value::from)),
        Denied::Unauthenticated
    );
    // Old password rejected; new password works.
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "sign_in", "username": "alice_pw", "password": "oldpassword1"})
        )),
        Denied::InvalidCredentials
    );
    run(
        &mut db,
        None,
        json!({"op": "sign_in", "username": "alice_pw", "password": "newpassword1"}),
    )
    .unwrap();
    // Original recovery code still works (was not rotated).
    let recovered = run(
        &mut db,
        None,
        json!({"op": "recover", "username": "alice_pw", "recovery_code": recovery, "new_password": "recoveredpass1"}),
    )
    .unwrap();
    assert!(recovered["recovery_code"].as_str().is_some());
}

#[test]
fn network_issue_reset_enforces_owner_only_and_hierarchy() {
    let mut db = open();
    let host = owner(&mut db);
    let host_id = accounts::authenticate(&db, &host).unwrap();
    let (mod_id, mod_sess) = guest(&mut db, &host, "ModUser");
    let (mem_id, mem_sess) = guest(&mut db, &host, "MemberUser");
    set_moderator_role(&mut db, &host, mod_id, true);
    run(
        &mut db,
        Some(&mem_sess),
        json!({"op": "upgrade", "username": "member_rst", "password": "initialpass1"}),
    )
    .unwrap();
    // Non-owners (including moderators) cannot issue resets.
    assert_eq!(
        denied(run(&mut db, Some(&mod_sess), json!({"op": "issue_reset", "member_id": mem_id}))),
        Denied::Forbidden
    );
    // Owner cannot issue reset for self; unknown member is not_found.
    assert_eq!(
        denied(run(&mut db, Some(&host), json!({"op": "issue_reset", "member_id": host_id}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&host), json!({"op": "issue_reset", "member_id": 99999}))),
        Denied::NotFound
    );
    // Owner issues reset for member and member redeems it.
    let issued = run(&mut db, Some(&host), json!({"op": "issue_reset", "member_id": mem_id})).unwrap();
    assert_eq!(issued["member_id"], mem_id);
    assert_eq!(issued["has_account"], true);
    let code = issued["reset_code"].as_str().unwrap();
    let redeemed = run(
        &mut db,
        None,
        json!({"op": "redeem_reset", "reset_code": code, "new_password": "resetpass123"}),
    )
    .unwrap();
    assert_eq!(redeemed["member_id"], mem_id);
    assert!(redeemed["token"].as_str().is_some());
    assert!(redeemed["recovery_code"].as_str().is_some());
}

#[test]
fn invite_caps_and_pagination_work() {
    let mut db = open();
    let host = owner(&mut db);
    let mut ids = Vec::new();
    for _ in 0..25 {
        let created = run(
            &mut db,
            Some(&host),
            json!({"op": "create_invite", "expires_at": far_future()}),
        )
        .unwrap();
        ids.push(created["invite_id"].as_i64().unwrap());
    }
    // 26th active invite hits the per-member active cap.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "create_invite", "expires_at": far_future()})
        )),
        Denied::Conflict("invite_limit")
    );
    // Pagination returns newest-first pages.
    let p1 = run(&mut db, Some(&host), json!({"op": "list_invites", "limit": 10})).unwrap();
    assert_eq!(p1["invites"].as_array().unwrap().len(), 10);
    assert_eq!(p1["has_more"], true);
    let cursor = p1["next_before_id"].as_i64().unwrap();
    let p2 = run(
        &mut db,
        Some(&host),
        json!({"op": "list_invites", "limit": 20, "before_id": cursor}),
    )
    .unwrap();
    assert_eq!(p2["invites"].as_array().unwrap().len(), 15);
    assert_eq!(p2["has_more"], false);
    // Revoking one frees a slot and hides it from default active-only listing.
    run(&mut db, Some(&host), json!({"op": "revoke_invite", "invite_id": ids[0]})).unwrap();
    let active = run(&mut db, Some(&host), json!({"op": "list_invites"})).unwrap();
    assert_eq!(active["invites"].as_array().unwrap().len(), 24);
    let all = run(
        &mut db,
        Some(&host),
        json!({"op": "list_invites", "include_inactive": true}),
    )
    .unwrap();
    assert_eq!(all["invites"].as_array().unwrap().len(), 25);
    run(
        &mut db,
        Some(&host),
        json!({"op": "create_invite", "expires_at": far_future()}),
    )
    .unwrap();
}

#[test]
fn soundboard_and_emoji_limits_and_validation() {
    use base64::Engine as _;
    let mut db = open();
    let host = owner(&mut db);
    // Emoji rejects mismatched magic bytes and >128 KiB payloads.
    let bad_b64 = base64::engine::general_purpose::STANDARD.encode(b"not a png file");
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "create_emoji", "name": "bad_png", "content_type": "image/png", "data_b64": bad_b64})
        )),
        Denied::InvalidInput("data_b64")
    );
    let mut big_png = b"\x89PNG\r\n\x1a\n".to_vec();
    big_png.resize(131_073, 0);
    let big_b64 = base64::engine::general_purpose::STANDARD.encode(&big_png);
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "create_emoji", "name": "big_png", "content_type": "image/png", "data_b64": big_b64})
        )),
        Denied::InvalidInput("data_b64")
    );
    // Soundboard rejects excessive duration, invalid chunk index, invalid Opus framing, and >4 pending uploads.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "begin_soundboard_upload", "name": "TooLong", "duration_ms": 600_000})
        )),
        Denied::InvalidInput("duration_ms")
    );
    let clip_id = run(
        &mut db,
        Some(&host),
        json!({"op": "begin_soundboard_upload", "name": "Clip0", "duration_ms": 1000}),
    )
    .unwrap()["clip_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "upload_soundboard_chunk", "clip_id": clip_id, "chunk_index": 999, "data_b64": "AwD4//4="})
        )),
        Denied::InvalidInput("chunk_index")
    );
    // Invalid Opus framing is rejected on commit.
    run(
        &mut db,
        Some(&host),
        json!({"op": "upload_soundboard_chunk", "clip_id": clip_id, "chunk_index": 0, "data_b64": "AAAA"}),
    )
    .unwrap();
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "commit_soundboard_upload", "clip_id": clip_id, "frame_count": 1, "duration_ms": 20})
        )),
        Denied::InvalidInput("clip_id")
    );
    // 3 more pending uploads succeed (total 4), 5th hits pending limit.
    for i in 1..4 {
        run(
            &mut db,
            Some(&host),
            json!({"op": "begin_soundboard_upload", "name": format!("Clip{i}")}),
        )
        .unwrap();
    }
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "begin_soundboard_upload", "name": "ClipOverflow"})
        )),
        Denied::Conflict("soundboard_limit")
    );
}

#[test]
fn soundboard_commit_computes_duration_server_side_and_enforces_five_minute_cap() {
    use base64::Engine as _;
    let mut db = open();
    let host = owner(&mut db);

    // 15_001 tiny 3-byte frames ([01 00][xx]) = 300_020 ms (> 5 min cap),
    // fitting inside one 64 KiB chunk. Even with spoofed small metadata,
    // commit must compute duration server-side and reject it.
    let too_long_clip = run(
        &mut db,
        Some(&host),
        json!({"op": "begin_soundboard_upload", "name": "SpoofedLong", "duration_ms": 1000}),
    )
    .unwrap()["clip_id"]
        .as_i64()
        .unwrap();
    let mut too_long_bytes = Vec::with_capacity(15_001 * 3);
    for _ in 0..15_001 {
        too_long_bytes.extend_from_slice(&[0x01, 0x00, 0xF8]);
    }
    run(
        &mut db,
        Some(&host),
        json!({
            "op": "upload_soundboard_chunk",
            "clip_id": too_long_clip,
            "chunk_index": 0,
            "data_b64": base64::engine::general_purpose::STANDARD.encode(&too_long_bytes),
        }),
    )
    .unwrap();
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "commit_soundboard_upload", "clip_id": too_long_clip, "frame_count": 1, "duration_ms": 1000})
        )),
        Denied::InvalidInput("duration_ms")
    );

    // Exactly 15_000 frames (= 300_000 ms = 5 min) succeeds, and server-side
    // frame_count / duration_ms override any spoofed client values.
    let exact_clip = run(
        &mut db,
        Some(&host),
        json!({"op": "begin_soundboard_upload", "name": "ExactMax", "duration_ms": 20}),
    )
    .unwrap()["clip_id"]
        .as_i64()
        .unwrap();
    let exact_bytes = &too_long_bytes[..15_000 * 3];
    run(
        &mut db,
        Some(&host),
        json!({
            "op": "upload_soundboard_chunk",
            "clip_id": exact_clip,
            "chunk_index": 0,
            "data_b64": base64::engine::general_purpose::STANDARD.encode(exact_bytes),
        }),
    )
    .unwrap();
    let committed = run(
        &mut db,
        Some(&host),
        json!({"op": "commit_soundboard_upload", "clip_id": exact_clip, "frame_count": 1, "duration_ms": 20}),
    )
    .unwrap();
    assert_eq!(committed["frame_count"], 15_000);
    assert_eq!(committed["duration_ms"], 300_000);

    let list = run(&mut db, Some(&host), json!({"op": "list_soundboard"})).unwrap();
    let clips = list["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0]["frame_count"], 15_000);
    assert_eq!(clips[0]["duration_ms"], 300_000);
}

#[test]
fn rc7_store_opens_unchanged_and_adds_voice_invites_table() {
    let mut db = open();
    let host = owner(&mut db);
    // Simulate an rc.7 database that predates the additive `voice_invites` table.
    db.execute_batch("DROP TABLE voice_invites;").unwrap();
    db.pragma_update(None, "user_version", 2u32).unwrap();
    // Re-running `accounts::schema` upgrades additively without bumping DATA_SCHEMA_VERSION.
    accounts::schema(&db).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let has_table: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='voice_invites')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(has_table);
    assert!(accounts::authenticate(&db, &host).is_ok());
}

fn session_hash_for_test(token: &str) -> Vec<u8> {
    let mut input = Vec::with_capacity(b"noise/session".len() + 1 + token.len());
    input.extend_from_slice(b"noise/session");
    input.push(0);
    input.extend_from_slice(token.as_bytes());
    ring::digest::digest(&ring::digest::SHA256, &input)
        .as_ref()
        .to_vec()
}

fn now_secs_for_test() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[test]
fn remembered_device_sign_in_enforces_fixed_server_expiry_and_preserves_other_sessions() {
    let mut db = open();
    let host = owner(&mut db);
    let (ava_id, ava_guest) = guest(&mut db, &host, "Ava");
    run(
        &mut db,
        Some(&ava_guest),
        json!({"op": "upgrade", "username": "ava", "password": "correct horse"}),
    )
    .unwrap();

    // Omitting `remember_device` or passing `false` keeps `expires_at` omitted from the
    // wire response (tab-only on browser clients) while enforcing the 7-day host bound.
    let default_signed = run(
        &mut db,
        None,
        json!({"op": "sign_in", "username": "ava", "password": "correct horse"}),
    )
    .unwrap();
    assert!(default_signed.get("expires_at").is_none());
    let default_tok = default_signed["token"].as_str().unwrap().to_owned();

    let false_signed = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "correct horse",
            "remember_device": false,
        }),
    )
    .unwrap();
    assert!(false_signed.get("expires_at").is_none());
    let false_tok = false_signed["token"].as_str().unwrap().to_owned();

    let before = now_secs_for_test();
    let remembered = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "correct horse",
            "remember_device": true,
        }),
    )
    .unwrap();
    let after = now_secs_for_test();
    let rem_tok = remembered["token"].as_str().unwrap().to_owned();
    let expires_at = remembered["expires_at"].as_i64().unwrap();
    assert!(
        (before + accounts::REMEMBERED_SESSION_TTL..=after + accounts::REMEMBERED_SESSION_TTL)
            .contains(&expires_at),
        "expires_at {expires_at} outside expected 7-day window [{}, {}]",
        before + accounts::REMEMBERED_SESSION_TTL,
        after + accounts::REMEMBERED_SESSION_TTL
    );

    let rem_hash = session_hash_for_test(&rem_tok);
    let expiry_count: i64 = db
        .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        expiry_count, 3,
        "all password sign-in sessions (ordinary and remembered) get a host expiry row while guest sessions do not"
    );
    let stored_exp: i64 = db
        .query_row(
            "SELECT expires_at FROM session_expiries WHERE token_hash = ?1",
            [&rem_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored_exp, expires_at);

    // Active remembered session authenticates and does NOT slide its expiry forward.
    assert_eq!(
        run(&mut db, Some(&rem_tok), json!({"op": "whoami"})).unwrap()["member_id"],
        ava_id
    );
    let soon = now_secs_for_test() + 60;
    db.execute(
        "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
        rusqlite::params![soon, &rem_hash],
    )
    .unwrap();
    assert_eq!(
        run(&mut db, Some(&rem_tok), json!({"op": "whoami"})).unwrap()["member_id"],
        ava_id
    );
    let unchanged_soon: i64 = db
        .query_row(
            "SELECT expires_at FROM session_expiries WHERE token_hash = ?1",
            [&rem_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unchanged_soon, soon, "use must not renew or slide expires_at");

    // Once past the cutoff, the remembered session is refused everywhere,
    // while guest and non-remembered sign-in sessions keep working.
    db.execute(
        "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
        rusqlite::params![now_secs_for_test() - 1, &rem_hash],
    )
    .unwrap();
    assert_eq!(
        denied(accounts::authenticate(&db, &rem_tok).map(Value::from)),
        Denied::Unauthenticated
    );
    assert_eq!(
        denied(run(&mut db, Some(&rem_tok), json!({"op": "whoami"}))),
        Denied::Unauthenticated
    );
    assert_eq!(
        denied(run(&mut db, Some(&rem_tok), json!({"op": "sign_out"}))),
        Denied::Unauthenticated
    );
    for still_valid in [&ava_guest, &default_tok, &false_tok] {
        assert_eq!(
            run(&mut db, Some(still_valid), json!({"op": "whoami"})).unwrap()["member_id"],
            ava_id
        );
    }

    // Re-signing in prunes the expired remembered row for that member; change_password
    // revokes other active sessions (cascading session_expiries) without sliding or overcounting.
    let rem2 = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "correct horse",
            "remember_device": true,
        }),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let old_rem_present: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE token_hash = ?1)",
            [&rem_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!old_rem_present, "expired session pruned on subsequent sign_in");

    let changed = run(
        &mut db,
        Some(&default_tok),
        json!({
            "op": "change_password",
            "current_password": "correct horse",
            "new_password": "new password 1",
        }),
    )
    .unwrap();
    assert_eq!(changed["sessions_revoked"], 3);
    assert_eq!(
        denied(accounts::authenticate(&db, &rem2).map(Value::from)),
        Denied::Unauthenticated
    );
    let exp_after_pw: i64 = db
        .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        exp_after_pw, 1,
        "caller default_tok expiry row remains while others cascade"
    );

    // Explicit sign_out deletes both sessions and session_expiries via FK cascade.
    let rem3 = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "new password 1",
            "remember_device": true,
        }),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    run(&mut db, Some(&rem3), json!({"op": "sign_out"})).unwrap();
    let exp_after_signout: i64 = db
        .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        exp_after_signout, 1,
        "only caller default_tok remains after rem3 signs out"
    );
    assert_eq!(
        denied(accounts::authenticate(&db, &rem3).map(Value::from)),
        Denied::Unauthenticated
    );

    // Admin revoke_sessions prunes expired rows first and cascades unexpired expiries.
    let rem4 = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "new password 1",
            "remember_device": true,
        }),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let rem_exp = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "new password 1",
            "remember_device": true,
        }),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    db.execute(
        "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
        rusqlite::params![now_secs_for_test() - 10, session_hash_for_test(&rem_exp)],
    )
    .unwrap();
    let revoked = admin(&mut db, json!({"op": "revoke_sessions", "member_id": ava_id})).unwrap();
    assert_eq!(revoked["sessions_revoked"], 2, "counts default_tok + active rem4 only");
    assert_eq!(
        denied(accounts::authenticate(&db, &rem4).map(Value::from)),
        Denied::Unauthenticated
    );
    let exp_after_admin: i64 = db
        .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(exp_after_admin, 0);

    // Kick/ban records active remembered sessions in removed_sessions (-> Denied::Removed),
    // while already-expired remembered sessions stay Denied::Unauthenticated.
    let rem_live_before_kick = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "new password 1",
            "remember_device": true,
        }),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let rem_expired_before_kick = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "ava",
            "password": "new password 1",
            "remember_device": true,
        }),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    db.execute(
        "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
        rusqlite::params![
            now_secs_for_test() - 10,
            session_hash_for_test(&rem_expired_before_kick),
        ],
    )
    .unwrap();
    run(
        &mut db,
        Some(&host),
        json!({"op": "kick_member", "member_id": ava_id, "reason": "bye"}),
    )
    .unwrap();
    assert_eq!(
        denied(accounts::authenticate(&db, &rem_live_before_kick).map(Value::from)),
        Denied::Removed
    );
    assert_eq!(
        denied(accounts::authenticate(&db, &rem_expired_before_kick).map(Value::from)),
        Denied::Unauthenticated
    );
    let exp_after_kick: i64 = db
        .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(exp_after_kick, 0);
}

#[test]
fn rc16_store_upgrade_and_rollback_compatibility_with_session_expiries() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("state");
    noise_relay::identity::initialize(&dir).unwrap();
    let mut db = noise_relay::product::open_store(&dir, true).unwrap();
    let old_owner_session = owner(&mut db);
    run(
        &mut db,
        Some(&old_owner_session),
        json!({"op": "upgrade", "username": "host", "password": "correct horse"}),
    )
    .unwrap();

    // Simulate an RC16 store (schema v2 without `session_expiries`).
    db.execute_batch("DROP TABLE session_expiries;").unwrap();
    db.pragma_update(None, "user_version", noise_relay::product::DATA_SCHEMA_VERSION)
        .unwrap();
    drop(db);

    // Preflight and store open upgrade additively from RC16 without bumping user_version.
    let scratch_rc16 = temp.path().join("scratch-rc16");
    noise_relay::product::preflight(&dir, &scratch_rc16).unwrap();

    let mut db = noise_relay::product::open_store(&dir, false).unwrap();
    assert_eq!(
        noise_relay::product::schema_version(&db).unwrap(),
        noise_relay::product::DATA_SCHEMA_VERSION
    );
    let has_table: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_expiries')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(has_table);
    // Pre-existing RC16 session remains valid with no expiry row.
    let owner_id = accounts::authenticate(&db, &old_owner_session).unwrap();
    let old_exp_rows: i64 = db
        .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(old_exp_rows, 0);

    // Issue a remembered session on the upgraded store.
    let remembered = run(
        &mut db,
        None,
        json!({
            "op": "sign_in",
            "username": "host",
            "password": "correct horse",
            "remember_device": true,
        }),
    )
    .unwrap();
    let rem_tok = remembered["token"].as_str().unwrap().to_owned();
    let rem_hash = session_hash_for_test(&rem_tok);

    // Verify RC16 rollback invariants: `sessions` columns are unchanged, positional inserts
    // work, and RC16-style deletes from `sessions` cascade cleanly into `session_expiries`.
    let session_cols: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('sessions') ORDER BY cid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(session_cols, vec!["token_hash", "member_id", "created_at"]);

    let legacy_tok = secret("rc16rollback");
    db.execute(
        "INSERT INTO sessions VALUES (?1, ?2, ?3)",
        rusqlite::params![session_hash_for_test(&legacy_tok), owner_id, now_secs_for_test()],
    )
    .unwrap();
    assert_eq!(accounts::authenticate(&db, &legacy_tok).unwrap(), owner_id);

    db.execute("DELETE FROM sessions WHERE token_hash = ?1", [&rem_hash])
        .unwrap();
    let cascaded_rows: i64 = db
        .query_row("SELECT COUNT(*) FROM session_expiries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cascaded_rows, 0, "RC16 delete from sessions must cascade to session_expiries");

    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let fk_violations = db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query_map([], |_| Ok(()))
        .unwrap()
        .count();
    assert_eq!(fk_violations, 0);
    drop(db);

    let scratch_rc17 = temp.path().join("scratch-rc17");
    noise_relay::product::preflight(&dir, &scratch_rc17).unwrap();
}

#[test]
fn ordinary_non_remembered_sign_in_is_host_bounded_and_cannot_authorize_after_expiry() {
    let mut db = open();
    let host = owner(&mut db);
    let (ava_id, ava_guest) = guest(&mut db, &host, "Ava");
    run(
        &mut db,
        Some(&ava_guest),
        json!({"op": "upgrade", "username": "ava", "password": "correct horse"}),
    )
    .unwrap();

    let before = now_secs_for_test();
    let signed = run(
        &mut db,
        None,
        json!({"op": "sign_in", "username": "ava", "password": "correct horse"}),
    )
    .unwrap();
    let after = now_secs_for_test();
    assert!(
        signed.get("expires_at").is_none(),
        "ordinary non-remembered sign-in omits expires_at to keep clients tab-only"
    );
    let token = signed["token"].as_str().unwrap().to_owned();
    let token_hash = session_hash_for_test(&token);
    let stored_exp: i64 = db
        .query_row(
            "SELECT expires_at FROM session_expiries WHERE token_hash = ?1",
            [&token_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        (before + accounts::ACCOUNT_SESSION_TTL..=after + accounts::ACCOUNT_SESSION_TTL)
            .contains(&stored_exp),
        "ordinary session expiry {stored_exp} outside expected 7-day window"
    );

    // Authenticates while unexpired; guest session has no expiry row.
    assert_eq!(
        run(&mut db, Some(&token), json!({"op": "whoami"})).unwrap()["member_id"],
        ava_id
    );
    let guest_has_exp: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM session_expiries WHERE token_hash = ?1)",
            [session_hash_for_test(&ava_guest)],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!guest_has_exp, "guest/initial session stays unbounded");

    // Once expired, ordinary session cannot authorize any command and is pruned cleanly.
    db.execute(
        "UPDATE session_expiries SET expires_at = ?1 WHERE token_hash = ?2",
        rusqlite::params![now_secs_for_test() - 1, &token_hash],
    )
    .unwrap();
    assert_eq!(
        denied(accounts::authenticate(&db, &token).map(Value::from)),
        Denied::Unauthenticated
    );
    assert_eq!(
        denied(run(&mut db, Some(&token), json!({"op": "whoami"}))),
        Denied::Unauthenticated
    );
    assert_eq!(accounts::prune_expired_sessions(&mut db).unwrap(), 1);
    assert_eq!(
        run(&mut db, Some(&ava_guest), json!({"op": "whoami"})).unwrap()["member_id"],
        ava_id
    );
}

#[test]
fn sign_in_caps_sessions_per_account_gracefully_preserving_active_sessions() {
    let mut db = open();
    let host = owner(&mut db);
    let (ava_id, ava_active_voice) = guest(&mut db, &host, "Ava");
    run(
        &mut db,
        Some(&ava_active_voice),
        json!({"op": "upgrade", "username": "ava", "password": "correct horse"}),
    )
    .unwrap();

    // Put the oldest session into an active voice room so it must be preserved.
    run(
        &mut db,
        Some(&ava_active_voice),
        json!({
            "op": "online_members",
            "client_id": "voice-client",
            "voice_channel": GENERAL_VOICE,
            "voice": {"mode": "mic"},
        }),
    )
    .unwrap();

    // Seed an active non-voice workspace session and idle sessions up to MAX_SESSIONS_PER_ACCOUNT.
    let active_tab = secret("active-tab");
    let now_ts = now_secs_for_test();
    db.execute(
        "INSERT INTO sessions(token_hash, member_id, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![session_hash_for_test(&active_tab), ava_id, now_ts - 500],
    )
    .unwrap();
    run(
        &mut db,
        Some(&active_tab),
        json!({
            "op": "online_members",
            "client_id": "tab-client",
            "voice_channel": null,
        }),
    )
    .unwrap();

    let idle_count = accounts::MAX_SESSIONS_PER_ACCOUNT - 2;
    let mut idle_tokens = Vec::with_capacity(idle_count);
    for i in 0..idle_count {
        let tok = secret(&format!("idle{i:02}"));
        let h = session_hash_for_test(&tok);
        let created = now_ts - 400 + i as i64;
        db.execute(
            "INSERT INTO sessions(token_hash, member_id, created_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![&h, ava_id, created],
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_expiries(token_hash, expires_at) VALUES (?1, ?2)",
            rusqlite::params![&h, created + accounts::ACCOUNT_SESSION_TTL],
        )
        .unwrap();
        idle_tokens.push(tok);
    }

    // One more sign-in must enforce the cap by evicting the oldest idle session (`idle_tokens[0]`),
    // preserving active voice, active tab, newer idle sessions, and the new session.
    let fresh = run(
        &mut db,
        None,
        json!({"op": "sign_in", "username": "ava", "password": "correct horse"}),
    )
    .unwrap();
    let fresh_tok = fresh["token"].as_str().unwrap();

    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE member_id = ?1",
            [ava_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count as usize, accounts::MAX_SESSIONS_PER_ACCOUNT);
    assert_eq!(
        denied(accounts::authenticate(&db, &idle_tokens[0]).map(Value::from)),
        Denied::Unauthenticated
    );
    for kept in [
        ava_active_voice.as_str(),
        active_tab.as_str(),
        idle_tokens[1].as_str(),
        fresh_tok,
    ] {
        assert_eq!(accounts::authenticate(&db, kept).unwrap(), ava_id);
    }
}

#[test]
fn create_invite_defensively_bounds_expiry_and_max_uses_while_preserving_unlimited() {
    let mut db = open();
    let host = owner(&mut db);
    let now_ts = now_secs_for_test();

    // Past or excessively distant expiry is rejected.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "create_invite", "expires_at": now_ts - 1}),
        )),
        Denied::InvalidInput("expires_at")
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "create_invite", "expires_at": now_ts + accounts::MAX_INVITE_TTL + 60}),
        )),
        Denied::InvalidInput("expires_at")
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "create_invite", "expires_at": i64::MAX}),
        )),
        Denied::InvalidInput("expires_at")
    );

    // Zero or excessive bounded max_uses is rejected.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({"op": "create_invite", "expires_at": now_ts + 3600, "max_uses": 0}),
        )),
        Denied::InvalidInput("max_uses")
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&host),
            json!({
                "op": "create_invite",
                "expires_at": now_ts + 3600,
                "max_uses": accounts::MAX_INVITE_USES + 1,
            }),
        )),
        Denied::InvalidInput("max_uses")
    );

    // Intentional unlimited uses (`max_uses: null` / omitted) and upper-bound valid values succeed.
    let unlimited = run(
        &mut db,
        Some(&host),
        json!({"op": "create_invite", "expires_at": now_ts + accounts::MAX_INVITE_TTL, "max_uses": null}),
    )
    .unwrap();
    assert!(unlimited["max_uses"].is_null());

    let max_bounded = run(
        &mut db,
        Some(&host),
        json!({
            "op": "create_invite",
            "expires_at": now_ts + 3600,
            "max_uses": accounts::MAX_INVITE_USES,
        }),
    )
    .unwrap();
    assert_eq!(max_bounded["max_uses"], accounts::MAX_INVITE_USES);
}

#[test]
fn sign_in_throttle_public_api_matches_non_enumerating_bounded_contract() {
    let throttle = accounts::SignInThrottle::new();
    let t0 = std::time::Instant::now();
    let attacker: std::net::IpAddr = "198.51.100.10".parse().unwrap();
    let other_ip: std::net::IpAddr = "203.0.113.20".parse().unwrap();
    for _ in 0..accounts::SIGN_IN_THROTTLE_GRACE_FAILURES {
        throttle.check("RealUser", attacker, t0).unwrap();
        throttle.record_failure("realuser", attacker, t0);
        throttle.check("NoSuchUser", attacker, t0).unwrap();
        throttle.record_failure("nosuchuser", attacker, t0);
    }
    let real_err = throttle.check("REALUSER", attacker, t0).unwrap_err();
    let ghost_err = throttle.check("NOSUCHUSER", attacker, t0).unwrap_err();
    assert_eq!(
        real_err.downcast_ref::<accounts::RateLimited>(),
        ghost_err.downcast_ref::<accounts::RateLimited>()
    );
    // Scoped cooldown isolates another IP from the attacker's failures.
    throttle.check("REALUSER", other_ip, t0).unwrap();
    let wait = std::time::Duration::from_millis(
        real_err
            .downcast_ref::<accounts::RateLimited>()
            .unwrap()
            .retry_after_ms,
    );
    assert!(wait <= accounts::SIGN_IN_THROTTLE_MAX_BACKOFF);
    throttle.check("realuser", attacker, t0 + wait).unwrap();
    throttle.record_success("realuser", attacker);
    throttle.record_failure("realuser", attacker, t0 + wait);
    throttle.check("realuser", attacker, t0 + wait).unwrap();

    // Distributed retries across distinct origins arm the shorter username-wide bound.
    for i in 0..accounts::SIGN_IN_THROTTLE_DISTRIBUTED_GRACE_FAILURES {
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 50 + i as u8));
        throttle.check("DistributedUser", ip, t0).unwrap();
        throttle.record_failure("distributeduser", ip, t0);
    }
    let dist_err = throttle
        .check("DISTRIBUTEDUSER", other_ip, t0)
        .expect_err("distributed threshold should arm username-wide cooldown");
    let dist_wait = std::time::Duration::from_millis(
        dist_err
            .downcast_ref::<accounts::RateLimited>()
            .unwrap()
            .retry_after_ms,
    );
    assert!(dist_wait <= accounts::SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF);
    throttle
        .check("distributeduser", other_ip, t0 + dist_wait)
        .unwrap();
}
