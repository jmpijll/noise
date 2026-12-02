use anyhow::Result;
use noise_relay::accounts::{self, AdminCommand, Command, Denied, GENERAL_TEXT, GENERAL_VOICE};
use rusqlite::Connection;
use serde_json::{Value, json};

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
    run(
        &mut db,
        Some(&host),
        json!({"op":"set_moderator","member_id":ava_id,"moderator":true}),
    )
    .unwrap();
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
            json!({"op": "remove_member", "member_id": bo_id})
        )),
        Denied::Forbidden
    );
    run(
        &mut db,
        Some(&owner),
        json!({"op": "set_moderator", "member_id": mod_id, "moderator": true}),
    )
    .unwrap();
    // Moderators revoke any invite, remove members, but not the owner.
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
            json!({"op": "remove_member", "member_id": owner_id})
        )),
        Denied::Forbidden
    );
    let removed = run(
        &mut db,
        Some(&moderator),
        json!({"op": "remove_member", "member_id": ava_id}),
    )
    .unwrap();
    assert_eq!(removed["removed"], true);
    assert_eq!(
        denied(accounts::authenticate(&db, &ava).map(Value::from)),
        Denied::Removed
    );
    assert_eq!(
        denied(accounts::require_channel(&db, ava_id, GENERAL_TEXT, "text").map(|_| Value::Null)),
        Denied::Unauthenticated
    );
    // Members can leave on their own.
    run(
        &mut db,
        Some(&bo),
        json!({"op": "remove_member", "member_id": bo_id}),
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
        run(
            &mut db,
            Some(&owner),
            json!({"op":"set_moderator","member_id":member_id,"moderator":promote}),
        )
        .unwrap();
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
    run(
        &mut db,
        Some(&owner),
        json!({"op": "set_moderator", "member_id": mod_id, "moderator": true}),
    )
    .unwrap();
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
            json!({"op": "grant_channel", "role_id": role, "channel_id": channel}),
        )
        .unwrap();
    }
    for member in [owner_id, mod_id, ava_id] {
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
        serde_json::from_value::<Command>(json!({"op": "issue_reset", "member_id": 1})).is_err()
    );
    let parsed: Command = serde_json::from_value(
        json!({"op": "sign_in", "username": "ava", "password": "pw-secret-value"}),
    )
    .unwrap();
    assert!(!format!("{parsed:?}").contains("pw-secret-value"));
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
    assert_eq!(list(&mut db, &member)["channels"][0]["section_id"], *sid);
    run(
        &mut db,
        Some(&owner),
        json!({"op":"set_channel_section","channel_id":GENERAL_TEXT,"section_id":null}),
    )
    .unwrap();
    assert_eq!(list(&mut db, &member), existing);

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
        json!({"op":"remove_member","member_id":id}),
    )
    .unwrap();
    assert_eq!(denied(run(&mut db, Some(&owner), get)), Denied::NotFound);
}
