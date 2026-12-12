//! Unit tests for rc.4 work package B1:
//! - 5-step scoped permission resolution, overrides, dependencies, DM privacy
//! - Role hierarchy, anti-escalation, and built-in role invariants
//! - Migration from an rc.3-shaped SQLite database (and idempotency)
//! - Channel and section CRUD, explicit positions, reordering, and 2-step delete

use noise_relay::accounts::{
    self, Denied, GENERAL_TEXT, GENERAL_VOICE, permissions,
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

#[path = "support/accounts_db.rs"]
mod accounts_db;
#[path = "support/owners.rs"]
mod owners;
use accounts_db::{denied, far_future, open, run};
use owners::{add_member, bootstrap_owner, secret};

fn role_id_by_name(db: &mut Connection, session: &str, name: &str) -> i64 {
    let roles = run(db, Some(session), json!({"op": "list_roles"})).unwrap();
    roles["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("role {name} not found in {roles}"))["role_id"]
        .as_i64()
        .unwrap()
}

fn my_channel_perms(db: &mut Connection, session: &str, channel_id: i64) -> Option<Vec<String>> {
    let mp = run(db, Some(session), json!({"op": "my_permissions"})).unwrap();
    mp["channels"]
        .get(channel_id.to_string())
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|x| x.as_str().unwrap().to_owned())
                .collect()
        })
}

#[test]
fn permission_resolution_five_steps_overrides_and_dependencies() {
    let mut db = open();
    let (owner_id, owner) = bootstrap_owner(&mut db);
    let (alice_id, alice) = add_member(&mut db, &owner, "Alice");
    let (bob_id, bob) = add_member(&mut db, &owner, "Bob");
    let (admin_id, admin) = add_member(&mut db, &owner, "Admin");

    let everyone_id = role_id_by_name(&mut db, &owner, "everyone");

    // Create a section with a voice channel and a text channel.
    let sec_id = run(&mut db, Some(&owner), json!({"op": "create_section", "name": "Ops"}))
        .unwrap()["section_id"]
        .as_i64()
        .unwrap();
    let txt_id = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_channel", "name": "ops-chat", "kind": "text", "private": false, "section_id": sec_id}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let vc_id = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_channel", "name": "ops-vc", "kind": "voice", "private": false, "section_id": sec_id}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();

    // Roles: DenyRole, AllowRole, AdminRole.
    let deny_role = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "Restricted", "permissions": []}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let allow_role = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "Speaker", "permissions": ["manage_messages"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let admin_role = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "SuperAdmin", "permissions": ["administrator"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();

    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": deny_role, "member_id": alice_id})).unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": allow_role, "member_id": alice_id})).unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": deny_role, "member_id": bob_id})).unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": admin_role, "member_id": admin_id})).unwrap();

    // Step 1 + 2: everyone defaults + union of roles.
    let alice_txt = my_channel_perms(&mut db, &alice, txt_id).unwrap();
    assert!(alice_txt.contains(&"view_channels".to_owned()));
    assert!(alice_txt.contains(&"send_messages".to_owned()));
    assert!(alice_txt.contains(&"manage_messages".to_owned()));
    let bob_txt = my_channel_perms(&mut db, &bob, txt_id).unwrap();
    assert!(!bob_txt.contains(&"manage_messages".to_owned()));

    // Step 3: section override denies `send_messages` for everyone, denies `speak` for Restricted,
    // and allows `speak` for Speaker (allow beats deny at the role tier!).
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_section_overrides",
            "section_id": sec_id,
            "target_type": "role",
            "target_id": everyone_id,
            "allow": [],
            "deny": ["send_messages"]
        }),
    )
    .unwrap();
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_section_overrides",
            "section_id": sec_id,
            "target_type": "role",
            "target_id": deny_role,
            "allow": [],
            "deny": ["speak"]
        }),
    )
    .unwrap();
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_section_overrides",
            "section_id": sec_id,
            "target_type": "role",
            "target_id": allow_role,
            "allow": ["speak"],
            "deny": []
        }),
    )
    .unwrap();

    // Section override inherited by both channels:
    assert!(!my_channel_perms(&mut db, &bob, txt_id).unwrap().contains(&"send_messages".to_owned()));
    assert!(!my_channel_perms(&mut db, &bob, vc_id).unwrap().contains(&"speak".to_owned()));
    // Alice has BOTH Restricted (deny speak) and Speaker (allow speak) -> allow wins at role tier!
    assert!(my_channel_perms(&mut db, &alice, vc_id).unwrap().contains(&"speak".to_owned()));

    // Section member override beats section role overrides: deny Alice `speak` at section member tier.
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_section_overrides",
            "section_id": sec_id,
            "target_type": "member",
            "target_id": alice_id,
            "allow": [],
            "deny": ["speak"]
        }),
    )
    .unwrap();
    assert!(!my_channel_perms(&mut db, &alice, vc_id).unwrap().contains(&"speak".to_owned()));

    // Step 4: channel override beats section override (allow Alice `speak` and `send_messages` on vc_id).
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_channel_overrides",
            "channel_id": vc_id,
            "target_type": "member",
            "target_id": alice_id,
            "allow": ["speak", "send_messages"],
            "deny": []
        }),
    )
    .unwrap();
    let alice_vc = my_channel_perms(&mut db, &alice, vc_id).unwrap();
    assert!(alice_vc.contains(&"speak".to_owned()));
    assert!(alice_vc.contains(&"send_messages".to_owned()));
    // txt_id still inherits section deny for send_messages.
    assert!(!my_channel_perms(&mut db, &alice, txt_id).unwrap().contains(&"send_messages".to_owned()));

    // Dependency: denying `connect_voice` clears `speak` and `stream` even if otherwise allowed.
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_channel_overrides",
            "channel_id": vc_id,
            "target_type": "member",
            "target_id": bob_id,
            "allow": ["speak", "stream"],
            "deny": ["connect_voice"]
        }),
    )
    .unwrap();
    let bob_vc = my_channel_perms(&mut db, &bob, vc_id).unwrap();
    assert!(bob_vc.contains(&"view_channels".to_owned()));
    assert!(!bob_vc.contains(&"connect_voice".to_owned()));
    assert!(!bob_vc.contains(&"speak".to_owned()));
    assert!(!bob_vc.contains(&"stream".to_owned()));

    // Dependency: denying `view_channels` clears ALL channel perms and omits channel from my_permissions.
    run(
        &mut db,
        Some(&owner),
        json!({
            "op": "set_channel_overrides",
            "channel_id": txt_id,
            "target_type": "member",
            "target_id": bob_id,
            "allow": ["send_messages", "manage_messages"],
            "deny": ["view_channels"]
        }),
    )
    .unwrap();
    assert_eq!(my_channel_perms(&mut db, &bob, txt_id), None);
    assert_eq!(
        denied(accounts::require_channel(&db, bob_id, txt_id, "text").map(|_| Value::Null)),
        Denied::Forbidden
    );

    // Step 5: `administrator` and owner win over explicit member denies on server channels!
    for target_id in [owner_id, admin_id] {
        run(
            &mut db,
            Some(&owner),
            json!({
                "op": "set_channel_overrides",
                "channel_id": txt_id,
                "target_type": "member",
                "target_id": target_id,
                "allow": [],
                "deny": ["view_channels", "send_messages", "manage_messages"]
            }),
        )
        .unwrap();
    }
    for sess in [&owner, &admin] {
        let p = my_channel_perms(&mut db, sess, txt_id).unwrap();
        assert!(p.contains(&"view_channels".to_owned()));
        assert!(p.contains(&"send_messages".to_owned()));
        assert!(p.contains(&"manage_messages".to_owned()));
    }

    // DM privacy: neither owner nor administrator can view or read Alice <-> Bob DM!
    let dm_id = run(&mut db, Some(&alice), json!({"op": "open_dm", "member_id": bob_id}))
        .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    assert!(accounts::require_chat_channel(&db, alice_id, dm_id).is_ok());
    assert!(accounts::require_chat_channel(&db, bob_id, dm_id).is_ok());
    assert_eq!(
        denied(accounts::require_chat_channel(&db, owner_id, dm_id).map(|_| Value::Null)),
        Denied::Forbidden
    );
    assert_eq!(
        denied(accounts::require_chat_channel(&db, admin_id, dm_id).map(|_| Value::Null)),
        Denied::Forbidden
    );
    assert_eq!(my_channel_perms(&mut db, &owner, dm_id), None);
    assert_eq!(my_channel_perms(&mut db, &admin, dm_id), None);

    // Channel/section overrides reject non-channel-scoped permissions like `kick_members` or `administrator`.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&owner),
            json!({
                "op": "set_channel_overrides",
                "channel_id": txt_id,
                "target_type": "role",
                "target_id": everyone_id,
                "allow": ["kick_members"],
                "deny": []
            })
        )),
        Denied::InvalidInput("allow")
    );
    // Reject overlapping allow and deny bits.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&owner),
            json!({
                "op": "set_channel_overrides",
                "channel_id": txt_id,
                "target_type": "role",
                "target_id": everyone_id,
                "allow": ["send_messages"],
                "deny": ["send_messages"]
            })
        )),
        Denied::InvalidInput("overrides")
    );
}

#[test]
fn hierarchy_anti_escalation_and_builtin_role_guards() {
    let mut db = open();
    let (owner_id, owner) = bootstrap_owner(&mut db);
    let (high_id, high) = add_member(&mut db, &owner, "HighMod");
    let (peer_id, peer) = add_member(&mut db, &owner, "PeerMod");
    let (low_id, low) = add_member(&mut db, &owner, "LowMember");
    let (admin_id, admin) = add_member(&mut db, &owner, "AdminUser");

    let everyone_id = role_id_by_name(&mut db, &owner, "everyone");

    // Create roles with explicit colors and positions.
    let low_role = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "Helper", "color": "#33aaff", "permissions": ["manage_messages"]}),
    )
    .unwrap();
    assert_eq!(low_role["color"], "#33aaff");
    let low_role_id = low_role["role_id"].as_i64().unwrap();

    // Invalid color rejected.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&owner),
            json!({"op": "create_role", "name": "BadColor", "color": "blue"})
        )),
        Denied::InvalidInput("color")
    );

    let mid_role_id = run(
        &mut db,
        Some(&owner),
        json!({
            "op": "create_role",
            "name": "Captain",
            "permissions": ["manage_roles", "kick_members", "ban_members", "mute_members", "move_members", "manage_messages"]
        }),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();

    let admin_role_id = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "Admin", "permissions": ["administrator"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();

    // Reorder roles: Admin (top) > Captain > Moderator > Helper > everyone (0).
    let mod_role_id = role_id_by_name(&mut db, &owner, "Moderator");
    run(
        &mut db,
        Some(&owner),
        json!({"op": "reorder_roles", "role_ids": [admin_role_id, mid_role_id, mod_role_id, low_role_id]}),
    )
    .unwrap();

    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": mid_role_id, "member_id": high_id})).unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": mid_role_id, "member_id": peer_id})).unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": low_role_id, "member_id": low_id})).unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": admin_role_id, "member_id": admin_id})).unwrap();

    // Nobody (not even an `administrator`!) can act on the owner.
    for cmd in [
        json!({"op": "kick_member", "member_id": owner_id, "reason": "nope"}),
        json!({"op": "ban_member", "member_id": owner_id, "reason": "nope"}),
        json!({"op": "set_server_mute", "member_id": owner_id, "muted": true}),
        json!({"op": "disconnect_voice", "member_id": owner_id}),
        json!({"op": "move_voice_member", "member_id": owner_id, "channel_id": GENERAL_VOICE}),
        json!({"op": "assign_role", "role_id": low_role_id, "member_id": owner_id}),
    ] {
        assert_eq!(denied(run(&mut db, Some(&admin), cmd)), Denied::Forbidden);
    }

    // Captain (`high`) CANNOT act on equal-ranked `peer` or higher-ranked `admin`.
    for target in [peer_id, admin_id] {
        assert_eq!(
            denied(run(&mut db, Some(&high), json!({"op": "kick_member", "member_id": target}))),
            Denied::Forbidden
        );
        assert_eq!(
            denied(run(&mut db, Some(&high), json!({"op": "ban_member", "member_id": target}))),
            Denied::Forbidden
        );
        assert_eq!(
            denied(run(&mut db, Some(&high), json!({"op": "set_server_mute", "member_id": target, "muted": true}))),
            Denied::Forbidden
        );
    }

    // Captain CANNOT edit, delete, or assign roles at or above Captain's own position.
    assert_eq!(
        denied(run(&mut db, Some(&high), json!({"op": "update_role", "role_id": mid_role_id, "name": "Renamed"}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&high), json!({"op": "delete_role", "role_id": admin_role_id}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&high), json!({"op": "assign_role", "role_id": mid_role_id, "member_id": low_id}))),
        Denied::Forbidden
    );

    // Anti-escalation: Captain (lacks `manage_server` and `administrator`) CANNOT grant them!
    assert_eq!(
        denied(run(
            &mut db,
            Some(&high),
            json!({"op": "create_role", "name": "Escalate", "permissions": ["manage_server"]})
        )),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&high),
            json!({"op": "set_role_permissions", "role_id": low_role_id, "permissions": ["manage_channels"]})
        )),
        Denied::Forbidden
    );

    // Captain CAN create & edit a lower role with permissions Captain DOES have, and assign it to `low`!
    let sub_role = run(
        &mut db,
        Some(&high),
        json!({"op": "create_role", "name": "SubHelper", "permissions": ["manage_messages", "mute_members"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(&mut db, Some(&high), json!({"op": "assign_role", "role_id": sub_role, "member_id": low_id})).unwrap();
    run(
        &mut db,
        Some(&high),
        json!({"op": "update_role", "role_id": sub_role, "name": "JuniorHelper", "color": "#112233"}),
    )
    .unwrap();
    run(&mut db, Some(&high), json!({"op": "delete_role", "role_id": sub_role})).unwrap();

    // Captain CAN server-mute `low` (strictly below Captain).
    let muted = run(&mut db, Some(&high), json!({"op": "set_server_mute", "member_id": low_id, "muted": true})).unwrap();
    assert_eq!(muted["server_muted"], true);
    run(&mut db, Some(&high), json!({"op": "set_server_mute", "member_id": low_id, "muted": false})).unwrap();

    // Built-in `everyone` invariants: cannot delete, rename, assign, unassign, reorder, or grant administrator.
    assert_eq!(
        denied(run(&mut db, Some(&owner), json!({"op": "delete_role", "role_id": everyone_id}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&owner), json!({"op": "update_role", "role_id": everyone_id, "name": "all"}))),
        Denied::InvalidInput("name")
    );
    assert_eq!(
        denied(run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": everyone_id, "member_id": low_id}))),
        Denied::InvalidInput("role_id")
    );
    assert_eq!(
        denied(run(&mut db, Some(&owner), json!({"op": "unassign_role", "role_id": everyone_id, "member_id": low_id}))),
        Denied::InvalidInput("role_id")
    );
    assert_eq!(
        denied(run(&mut db, Some(&owner), json!({"op": "reorder_roles", "role_ids": [everyone_id, low_role_id]}))),
        Denied::InvalidInput("role_ids")
    );
    assert_eq!(
        denied(run(&mut db, Some(&owner), json!({"op": "set_role_permissions", "role_id": everyone_id, "permissions": ["administrator"]}))),
        Denied::InvalidInput("permissions")
    );
    // Built-in `everyone` permissions ARE editable for normal permissions.
    let edited_everyone = run(
        &mut db,
        Some(&owner),
        json!({"op": "set_role_permissions", "role_id": everyone_id, "permissions": ["view_channels", "connect_voice"]}),
    )
    .unwrap();
    assert_eq!(
        edited_everyone["permissions"],
        json!(["view_channels", "connect_voice"])
    );
    // `low` immediately reflects the updated `everyone` permissions (`send_messages` gone).
    assert!(!my_channel_perms(&mut db, &low, GENERAL_TEXT).unwrap().contains(&"send_messages".to_owned()));

    // Assigning/unassigning the built-in `Moderator` role syncs `rank` and permissions.
    let mod_role = permissions::moderator_role_id(&db).unwrap().unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": mod_role, "member_id": low_id})).unwrap();
    assert_eq!(run(&mut db, Some(&low), json!({"op": "whoami"})).unwrap()["rank"], "moderator");
    let mp = run(&mut db, Some(&low), json!({"op": "my_permissions"})).unwrap();
    assert!(mp["server"].as_array().unwrap().iter().any(|p| p == "kick_members"));
    run(&mut db, Some(&owner), json!({"op": "unassign_role", "role_id": mod_role, "member_id": low_id})).unwrap();
    assert_eq!(run(&mut db, Some(&low), json!({"op": "whoami"})).unwrap()["rank"], "member");
    let mp2 = run(&mut db, Some(&low), json!({"op": "my_permissions"})).unwrap();
    assert!(!mp2["server"].as_array().unwrap().iter().any(|p| p == "kick_members"));

    // Silence unused variable warning on `peer`.
    assert!(run(&mut db, Some(&peer), json!({"op": "whoami"})).is_ok());
}

#[test]
fn rc3_database_is_refused_without_half_migration() {
    let db = Connection::open_in_memory().unwrap();
    // Exact rc.3 schema: no server_muted, no channels.position, no sections.position,
    // no roles.{color,position,permissions,is_everyone,builtin}, no channel_overrides,
    // no section_overrides, no bans, no schema_migrations.
    db.execute_batch(
        "
        PRAGMA foreign_keys = ON;
        CREATE TABLE members(
            id INTEGER PRIMARY KEY,
            display_name TEXT NOT NULL,
            rank TEXT NOT NULL CHECK(rank IN ('owner','moderator','member')),
            joined_at INTEGER NOT NULL,
            removed_at INTEGER
        );
        CREATE TABLE sessions(
            token_hash BLOB PRIMARY KEY,
            member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
            created_at INTEGER NOT NULL
        ) WITHOUT ROWID;
        CREATE TABLE removed_sessions(
            token_hash BLOB PRIMARY KEY
        ) WITHOUT ROWID;
        CREATE TABLE channels(
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            kind TEXT NOT NULL CHECK(kind IN ('text','voice')),
            private INTEGER NOT NULL DEFAULT 0 CHECK(private IN (0,1)),
            topic TEXT
        );
        CREATE TABLE roles(
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE COLLATE NOCASE
        );
        CREATE TABLE member_roles(
            role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
            member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
            PRIMARY KEY(role_id, member_id)
        ) WITHOUT ROWID;
        CREATE TABLE channel_grants(
            role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
            channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            PRIMARY KEY(role_id, channel_id)
        ) WITHOUT ROWID;
        CREATE TABLE sections(
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE COLLATE NOCASE
        );
        CREATE TABLE channel_sections(
            channel_id INTEGER PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
            section_id INTEGER NOT NULL REFERENCES sections(id) ON DELETE CASCADE
        ) WITHOUT ROWID;

        INSERT INTO members(id, display_name, rank, joined_at) VALUES
            (1, 'Owner', 'owner', 100),
            (2, 'OldMod', 'moderator', 101),
            (3, 'Raider', 'member', 102),
            (4, 'Outsider', 'member', 103);

        INSERT INTO channels(id, name, kind, private) VALUES
            (1, 'general', 'text', 0),
            (2, 'voice', 'voice', 0),
            (3, 'raid-room', 'text', 1),
            (4, 'raid-vc', 'voice', 1);

        INSERT INTO sections(id, name) VALUES (1, 'Raids');
        INSERT INTO channel_sections(channel_id, section_id) VALUES (3, 1), (4, 1);

        INSERT INTO roles(id, name) VALUES (1, 'Raiders'), (2, 'everyone');
        INSERT INTO member_roles(role_id, member_id) VALUES (1, 3);
        INSERT INTO channel_grants(role_id, channel_id) VALUES (1, 3), (1, 4);
        ",
    )
    .unwrap();

    let before_master: Vec<(String, String, Option<String>)> = db
        .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();

    let err = accounts::schema(&db).expect_err("rc.3 database must be refused by rc.7");
    assert!(err.to_string().contains("pre-rc.5"), "{err:#}");

    let after_master: Vec<(String, String, Option<String>)> = db
        .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(after_master, before_master, "rc.3 schema must not be half-migrated");
    let role_names: Vec<String> = db
        .prepare("SELECT name FROM roles ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(role_names, vec!["Raiders", "everyone"]);
}

#[test]
fn channel_and_section_crud_reorder_and_delete_unit() {
    let mut db = open();
    let (_, owner) = bootstrap_owner(&mut db);
    let (mod_id, manager) = add_member(&mut db, &owner, "Manager");
    let (_, plain) = add_member(&mut db, &owner, "Plain");

    // Grant Manager `manage_channels` via a custom role.
    let ch_mgr_role = run(
        &mut db,
        Some(&owner),
        json!({"op": "create_role", "name": "ChannelMgr", "permissions": ["manage_channels"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(&mut db, Some(&owner), json!({"op": "assign_role", "role_id": ch_mgr_role, "member_id": mod_id})).unwrap();

    // Plain member cannot create sections or channels.
    assert_eq!(
        denied(run(&mut db, Some(&plain), json!({"op": "create_section", "name": "Nope"}))),
        Denied::Forbidden
    );

    // Create two sections and rename one.
    let s1 = run(&mut db, Some(&manager), json!({"op": "create_section", "name": "Alpha"})).unwrap()["section_id"]
        .as_i64()
        .unwrap();
    let s2 = run(&mut db, Some(&manager), json!({"op": "create_section", "name": "Beta"})).unwrap()["section_id"]
        .as_i64()
        .unwrap();
    run(&mut db, Some(&manager), json!({"op": "rename_section", "section_id": s2, "name": "Gamma"})).unwrap();

    // Reorder sections: Gamma (pos 0), Alpha (pos 1).
    let reordered_secs = run(&mut db, Some(&manager), json!({"op": "reorder_sections", "section_ids": [s2, s1]})).unwrap();
    assert_eq!(reordered_secs["section_ids"], json!([s2, s1]));

    // Create channels inside s1 with topic.
    let c1 = run(
        &mut db,
        Some(&manager),
        json!({"op": "create_channel", "name": "one", "kind": "text", "private": false, "section_id": s1, "topic": "First"}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let c2 = run(
        &mut db,
        Some(&manager),
        json!({"op": "create_channel", "name": "two", "kind": "text", "private": false, "section_id": s1}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let c3 = run(
        &mut db,
        Some(&manager),
        json!({"op": "create_channel", "name": "three", "kind": "voice", "private": false, "section_id": s1}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();

    // Rename channel & update topic.
    run(&mut db, Some(&manager), json!({"op": "rename_channel", "channel_id": c1, "name": "one-renamed"})).unwrap();
    run(&mut db, Some(&manager), json!({"op": "set_channel_topic", "channel_id": c2, "topic": "Second"})).unwrap();

    // Reorder channels inside s1: [c3, c1, c2].
    run(
        &mut db,
        Some(&manager),
        json!({"op": "reorder_channels", "section_id": s1, "channel_ids": [c3, c1, c2]}),
    )
    .unwrap();
    let list = run(&mut db, Some(&manager), json!({"op": "list_channels"})).unwrap();
    let s1_ch: Vec<(i64, i64)> = list["channels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["section_id"] == s1)
        .map(|c| (c["channel_id"].as_i64().unwrap(), c["position"].as_i64().unwrap()))
        .collect();
    assert_eq!(s1_ch, vec![(c3, 0), (c1, 1), (c2, 2)]);

    // Move c2 into s2 at explicit position 0.
    let moved = run(
        &mut db,
        Some(&manager),
        json!({"op": "move_channel", "channel_id": c2, "section_id": s2, "position": 0}),
    )
    .unwrap();
    assert_eq!(moved["section_id"], s2);
    assert_eq!(moved["position"], 0);

    // Delete section s1: moves c3 & c1 to unsectioned (`section_id: null`), does NOT delete them!
    let del_sec = run(&mut db, Some(&manager), json!({"op": "delete_section", "section_id": s1})).unwrap();
    assert_eq!(del_sec["deleted"], true);
    assert_eq!(del_sec["moved_channel_ids"], json!([c3, c1]));
    let after_sec = run(&mut db, Some(&manager), json!({"op": "list_channels"})).unwrap();
    assert_eq!(after_sec["sections"].as_array().unwrap().len(), 1);
    assert_eq!(after_sec["sections"][0]["section_id"], s2);
    for cid in [c3, c1] {
        let ch = after_sec["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["channel_id"] == cid)
            .expect("channel survived section delete");
        assert_eq!(ch["section_id"], Value::Null);
    }

    // 2-step delete_channel with actor-scoped confirmation token.
    let step1 = run(&mut db, Some(&manager), json!({"op": "delete_channel", "channel_id": c1})).unwrap();
    assert_eq!(step1["deleted"], false);
    let token = step1["confirm_token"].as_str().unwrap().to_owned();
    assert!(!token.is_empty());

    // Wrong token rejected; another actor's attempt with Manager's token rejected!
    assert_eq!(
        denied(run(&mut db, Some(&manager), json!({"op": "delete_channel", "channel_id": c1, "confirm_token": "wrong"}))),
        Denied::InvalidInput("confirm_token")
    );
    assert_eq!(
        denied(run(&mut db, Some(&owner), json!({"op": "delete_channel", "channel_id": c1, "confirm_token": token}))),
        Denied::InvalidInput("confirm_token")
    );

    // Valid token by same actor hard-deletes the channel.
    let step2 = run(
        &mut db,
        Some(&manager),
        json!({"op": "delete_channel", "channel_id": c1, "confirm_token": token}),
    )
    .unwrap();
    assert_eq!(step2["deleted"], true);
    let after_del = run(&mut db, Some(&manager), json!({"op": "list_channels"})).unwrap();
    assert!(after_del["channels"].as_array().unwrap().iter().all(|c| c["channel_id"] != c1));
}

// ---- Review regression tests (findings 1-11 / probes P1-P11) ----

fn setup_channel_manager() -> (Connection, i64, String, i64, String, i64, i64, i64) {
    let mut db = open();
    let (owner_id, os) = bootstrap_owner(&mut db);
    let cm_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Channel manager", "permissions": ["manage_channels"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let staff = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Staff", "permissions": []}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let (cm, cms) = add_member(&mut db, &os, "cm");
    run(
        &mut db,
        Some(&os),
        json!({"op": "assign_role", "role_id": cm_role, "member_id": cm}),
    )
    .unwrap();
    let ch = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "staff-only", "kind": "text", "private": true}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_channel_overrides",
            "channel_id": ch,
            "target_type": "role",
            "target_id": staff,
            "allow": ["view_channels"],
            "deny": []
        }),
    )
    .unwrap();
    (db, owner_id, os, cm, cms, cm_role, staff, ch)
}

#[test]
fn review_p2_and_p3_overrides_enforce_view_undeny_and_scope_permissions() {
    let (mut db, _owner_id, os, cm, cms, cm_role, staff, ch) = setup_channel_manager();
    let ev = permissions::everyone_role_id(&db).unwrap();
    let (plain, _) = add_member(&mut db, &os, "plain");

    // P2: clearing everyone override on unseen private channel must fail.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&cms),
            json!({
                "op": "set_channel_overrides",
                "channel_id": ch,
                "target_type": "role",
                "target_id": ev,
                "allow": [],
                "deny": []
            })
        )),
        Denied::Forbidden
    );
    assert!(!permissions::can_view_channel(&db, cm, ch).unwrap());
    assert!(!permissions::can_view_channel(&db, plain, ch).unwrap());

    // P2b: get_channel_overrides and other channel management ops fail on unseen channel.
    assert_eq!(
        denied(run(&mut db, Some(&cms), json!({"op": "get_channel_overrides", "channel_id": ch}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&cms), json!({"op": "rename_channel", "channel_id": ch, "name": "pwn"}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&cms), json!({"op": "delete_channel", "channel_id": ch}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&cms), json!({"op": "set_channel_topic", "channel_id": ch, "topic": "x"}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&cms), json!({"op": "move_channel", "channel_id": ch, "section_id": null, "position": 0}))),
        Denied::Forbidden
    );
    // list_roles must not leak unseen private channel IDs to non-admin manage_channels.
    let roles_seen = run(&mut db, Some(&cms), json!({"op": "list_roles"})).unwrap();
    let staff_chans = roles_seen["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role_id"] == staff)
        .unwrap()["channel_ids"]
        .as_array()
        .unwrap();
    assert!(!staff_chans.contains(&json!(ch)));

    // P2c: un-denying a permission the actor does NOT hold on this channel is refused even
    // when the actor CAN view the channel and holds the permission server-wide.
    let low_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Low", "permissions": []}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({"op": "reorder_roles", "role_ids": [cm_role, staff, low_role]}),
    )
    .unwrap();
    let ro_ch = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "read-only", "kind": "text", "private": false}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_channel_overrides",
            "channel_id": ro_ch,
            "target_type": "role",
            "target_id": ev,
            "allow": [],
            "deny": ["send_messages"]
        }),
    )
    .unwrap();
    // cm sees ro_ch, holds send_messages server-wide, but NOT on ro_ch!
    assert!(permissions::can_view_channel(&db, cm, ro_ch).unwrap());
    assert!(!permissions::has_channel_permission(&db, cm, ro_ch, permissions::PERM_SEND_MESSAGES).unwrap());
    // Removing the send_messages deny on everyone must be forbidden.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&cms),
            json!({
                "op": "set_channel_overrides",
                "channel_id": ro_ch,
                "target_type": "role",
                "target_id": ev,
                "allow": [],
                "deny": []
            })
        )),
        Denied::Forbidden
    );
    // Allowing send_messages to a lower role on ro_ch must also be forbidden.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&cms),
            json!({
                "op": "set_channel_overrides",
                "channel_id": ro_ch,
                "target_type": "role",
                "target_id": low_role,
                "allow": ["send_messages"],
                "deny": []
            })
        )),
        Denied::Forbidden
    );

    // P3: section overrides use resolved section/channel permissions, not server-wide perms.
    let sec = run(&mut db, Some(&os), json!({"op": "create_section", "name": "StaffSec"})).unwrap()["section_id"]
        .as_i64()
        .unwrap();
    let c2 = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "secret", "kind": "text", "private": false, "section_id": sec}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_section_overrides",
            "section_id": sec,
            "target_type": "role",
            "target_id": ev,
            "allow": [],
            "deny": ["view_channels"]
        }),
    )
    .unwrap();
    assert!(!permissions::can_view_channel(&db, cm, c2).unwrap());
    assert_eq!(
        denied(run(&mut db, Some(&cms), json!({"op": "get_section_overrides", "section_id": sec}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&cms),
            json!({
                "op": "set_section_overrides",
                "section_id": sec,
                "target_type": "member",
                "target_id": cm,
                "allow": ["view_channels"],
                "deny": []
            })
        )),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(
            &mut db,
            Some(&cms),
            json!({
                "op": "set_section_overrides",
                "section_id": sec,
                "target_type": "role",
                "target_id": ev,
                "allow": [],
                "deny": []
            })
        )),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&cms), json!({"op": "delete_section", "section_id": sec}))),
        Denied::Forbidden
    );
    assert!(!permissions::can_view_channel(&db, cm, c2).unwrap());
}

#[test]
fn review_p4_leaving_or_deleting_section_keeps_section_private_channels_private() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let (plain, _) = add_member(&mut db, &os, "plain");
    let (staff_m, _) = add_member(&mut db, &os, "staff");
    let ev = permissions::everyone_role_id(&db).unwrap();
    let staff_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Staff", "permissions": []}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({"op": "assign_role", "role_id": staff_role, "member_id": staff_m}),
    )
    .unwrap();

    let sec = run(&mut db, Some(&os), json!({"op": "create_section", "name": "Staff"})).unwrap()["section_id"]
        .as_i64()
        .unwrap();
    let pub_sec = run(&mut db, Some(&os), json!({"op": "create_section", "name": "Public"})).unwrap()["section_id"]
        .as_i64()
        .unwrap();
    let mut chans = Vec::new();
    for n in ["a", "b", "c", "d"] {
        chans.push(
            run(
                &mut db,
                Some(&os),
                json!({"op": "create_channel", "name": n, "kind": "text", "private": false, "section_id": sec}),
            )
            .unwrap()["channel_id"]
                .as_i64()
                .unwrap(),
        );
    }
    // Add a partial everyone channel override on `a` (deny send_messages) to verify merging.
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_channel_overrides",
            "channel_id": chans[0],
            "target_type": "role",
            "target_id": ev,
            "allow": [],
            "deny": ["send_messages"]
        }),
    )
    .unwrap();
    // Section denies everyone view_channels, allows Staff view_channels.
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_section_overrides",
            "section_id": sec,
            "target_type": "role",
            "target_id": ev,
            "allow": [],
            "deny": ["view_channels"]
        }),
    )
    .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_section_overrides",
            "section_id": sec,
            "target_type": "role",
            "target_id": staff_role,
            "allow": ["view_channels"],
            "deny": []
        }),
    )
    .unwrap();
    for &c in &chans {
        assert!(!permissions::can_view_channel(&db, plain, c).unwrap());
        assert!(permissions::can_view_channel(&db, staff_m, c).unwrap());
    }

    // 1. move_channel out to unsectioned keeps privacy AND prior channel override.
    run(
        &mut db,
        Some(&os),
        json!({"op": "move_channel", "channel_id": chans[0], "section_id": null, "position": 0}),
    )
    .unwrap();
    assert!(!permissions::can_view_channel(&db, plain, chans[0]).unwrap());
    assert!(permissions::can_view_channel(&db, staff_m, chans[0]).unwrap());
    assert!(!permissions::has_channel_permission(&db, staff_m, chans[0], permissions::PERM_SEND_MESSAGES).unwrap());

    // 2. set_channel_section into another (public) section keeps privacy.
    run(
        &mut db,
        Some(&os),
        json!({"op": "set_channel_section", "channel_id": chans[1], "section_id": pub_sec}),
    )
    .unwrap();
    assert!(!permissions::can_view_channel(&db, plain, chans[1]).unwrap());
    assert!(permissions::can_view_channel(&db, staff_m, chans[1]).unwrap());

    // 3. reorder_channels moving `c` to unsectioned keeps privacy.
    run(
        &mut db,
        Some(&os),
        json!({"op": "reorder_channels", "section_id": null, "channel_ids": [chans[2]]}),
    )
    .unwrap();
    assert!(!permissions::can_view_channel(&db, plain, chans[2]).unwrap());
    assert!(permissions::can_view_channel(&db, staff_m, chans[2]).unwrap());

    // 4. delete_section keeps `d` private.
    let del = run(&mut db, Some(&os), json!({"op": "delete_section", "section_id": sec})).unwrap();
    assert_eq!(del["moved_channel_ids"], json!([chans[3]]));
    assert!(!permissions::can_view_channel(&db, plain, chans[3]).unwrap());
    assert!(permissions::can_view_channel(&db, staff_m, chans[3]).unwrap());
}

#[test]
fn review_p5_channel_and_section_overrides_respect_role_hierarchy() {
    let (mut db, owner_id, os, cm, cms, cm_role, _staff, _ch) = setup_channel_manager();
    let ev = permissions::everyone_role_id(&db).unwrap();
    let mod_role = permissions::moderator_role_id(&db).unwrap().unwrap();
    let low_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Newbies", "permissions": []}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let (m, _) = add_member(&mut db, &os, "mod");
    let (plain, _) = add_member(&mut db, &os, "plain");
    run(
        &mut db,
        Some(&os),
        json!({"op": "assign_role", "role_id": mod_role, "member_id": m}),
    )
    .unwrap();
    // Hierarchy: Moderator > Channel manager > Newbies > everyone.
    run(
        &mut db,
        Some(&os),
        json!({"op": "reorder_roles", "role_ids": [mod_role, cm_role, low_role]}),
    )
    .unwrap();
    let sec = run(&mut db, Some(&os), json!({"op": "create_section", "name": "Lobby"})).unwrap()["section_id"]
        .as_i64()
        .unwrap();

    // P5: cm cannot override higher-ranked member `mod`, owner, self, higher role `Moderator`, or own role.
    for (tt, tid) in [
        ("member", m),
        ("member", owner_id),
        ("member", cm),
        ("role", mod_role),
        ("role", cm_role),
    ] {
        assert_eq!(
            denied(run(
                &mut db,
                Some(&cms),
                json!({
                    "op": "set_channel_overrides",
                    "channel_id": GENERAL_TEXT,
                    "target_type": tt,
                    "target_id": tid,
                    "allow": [],
                    "deny": ["view_channels"]
                })
            )),
            Denied::Forbidden
        );
        assert_eq!(
            denied(run(
                &mut db,
                Some(&cms),
                json!({
                    "op": "set_section_overrides",
                    "section_id": sec,
                    "target_type": tt,
                    "target_id": tid,
                    "allow": [],
                    "deny": ["connect_voice"]
                })
            )),
            Denied::Forbidden
        );
    }
    assert!(permissions::can_view_channel(&db, m, GENERAL_TEXT).unwrap());

    // cm CAN set overrides for strictly lower roles, strictly lower members, and everyone.
    for (tt, tid) in [("role", low_role), ("role", ev), ("member", plain)] {
        run(
            &mut db,
            Some(&cms),
            json!({
                "op": "set_channel_overrides",
                "channel_id": GENERAL_TEXT,
                "target_type": tt,
                "target_id": tid,
                "allow": [],
                "deny": ["send_messages"]
            }),
        )
        .unwrap();
    }
}

#[test]
fn review_p6_members_keep_rc3_invite_and_expression_abilities() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let (_m1, m1s) = add_member(&mut db, &os, "member1");
    let (_m2, m2s) = add_member(&mut db, &os, "member2");
    let (mod_id, mods) = add_member(&mut db, &os, "mod");
    let mod_role = permissions::moderator_role_id(&db).unwrap().unwrap();
    run(
        &mut db,
        Some(&os),
        json!({"op": "assign_role", "role_id": mod_role, "member_id": mod_id}),
    )
    .unwrap();

    // Guest (no account) still cannot create invites.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&m1s),
            json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 1})
        )),
        Denied::Forbidden
    );
    // Upgraded member CAN create and revoke own invites, CANNOT revoke another's invite.
    run(
        &mut db,
        Some(&m1s),
        json!({"op": "upgrade", "username": "member1", "password": "correct horse battery"}),
    )
    .unwrap();
    let inv1 = run(
        &mut db,
        Some(&m1s),
        json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 1}),
    )
    .unwrap()["invite_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        denied(run(&mut db, Some(&m2s), json!({"op": "revoke_invite", "invite_id": inv1}))),
        Denied::Forbidden
    );
    // Moderator (manage_invites) CAN revoke member1's invite.
    run(&mut db, Some(&mods), json!({"op": "revoke_invite", "invite_id": inv1})).unwrap();

    // Ordinary member CAN upload & delete own soundboard clips and emojis, CANNOT delete others'.
    let clip1 = run(
        &mut db,
        Some(&m1s),
        json!({"op": "begin_soundboard_upload", "name": "honk"}),
    )
    .unwrap()["clip_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&m1s),
        json!({"op": "upload_soundboard_chunk", "clip_id": clip1, "chunk_index": 0, "data_b64": "AwD4//4="}),
    )
    .unwrap();
    run(
        &mut db,
        Some(&m1s),
        json!({"op": "commit_soundboard_upload", "clip_id": clip1, "frame_count": 1, "duration_ms": 50}),
    )
    .unwrap();
    assert_eq!(
        denied(run(&mut db, Some(&m2s), json!({"op": "delete_soundboard_clip", "clip_id": clip1}))),
        Denied::Forbidden
    );
    run(&mut db, Some(&m1s), json!({"op": "delete_soundboard_clip", "clip_id": clip1})).unwrap();

    let clip2 = run(
        &mut db,
        Some(&m1s),
        json!({"op": "begin_soundboard_upload", "name": "bonk"}),
    )
    .unwrap()["clip_id"]
        .as_i64()
        .unwrap();
    // Moderator (manage_expressions) CAN delete member1's clip.
    run(&mut db, Some(&mods), json!({"op": "delete_soundboard_clip", "clip_id": clip2})).unwrap();

    // Emoji: member1 creates, member2 cannot delete, member1 can delete own.
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let e1 = run(
        &mut db,
        Some(&m1s),
        json!({"op": "create_emoji", "name": "honk_e", "content_type": "image/png", "data_b64": png_b64}),
    )
    .unwrap()["emoji_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        denied(run(&mut db, Some(&m2s), json!({"op": "delete_emoji", "emoji_id": e1}))),
        Denied::Forbidden
    );
    run(&mut db, Some(&m1s), json!({"op": "delete_emoji", "emoji_id": e1})).unwrap();
}

#[test]
fn review_p8_bans_block_credentials_secrets_and_device_id() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let inv = run(
        &mut db,
        Some(&os),
        json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 10}),
    )
    .unwrap()["invite"]
        .as_str()
        .unwrap()
        .to_owned();
    let dev_id = "device-stable-identity-1234567890";
    let joined = run(
        &mut db,
        None,
        json!({
            "op": "join",
            "invite": inv,
            "join_secret": secret("troll-1"),
            "display_name": "troll",
            "device_id": dev_id
        }),
    )
    .unwrap();
    let m = joined["member_id"].as_i64().unwrap();
    let ms = secret("troll-1");
    let rec = run(
        &mut db,
        Some(&ms),
        json!({"op": "upgrade", "username": "troll_acct", "password": "correct horse"}),
    )
    .unwrap()["recovery_code"]
        .as_str()
        .unwrap()
        .to_owned();

    run(
        &mut db,
        Some(&os),
        json!({"op": "ban_member", "member_id": m, "reason": "spam"}),
    )
    .unwrap();

    // Blocked: same device_id with fresh join_secret and different display_name.
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": inv,
                "join_secret": secret("troll-2"),
                "display_name": "alt",
                "device_id": dev_id
            })
        )),
        Denied::Banned
    );
    // Blocked: same join_secret.
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "join", "invite": inv, "join_secret": secret("troll-1"), "display_name": "alt"})
        )),
        Denied::Banned
    );
    // Blocked: banned username on join, sign_in, and recover.
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "join", "invite": inv, "join_secret": secret("troll-3"), "display_name": "alt", "username": "TROLL_ACCT"})
        )),
        Denied::Banned
    );
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "sign_in", "username": "troll_acct", "password": "correct horse"})
        )),
        Denied::Banned
    );
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "recover", "username": "troll_acct", "recovery_code": rec, "new_password": "new horse battery"})
        )),
        Denied::Banned
    );

    // After unban, the same device_id and username can rejoin.
    run(&mut db, Some(&os), json!({"op": "unban_member", "member_id": m})).unwrap();
    run(
        &mut db,
        None,
        json!({
            "op": "join",
            "invite": inv,
            "join_secret": secret("troll-reborn"),
            "display_name": "reformed",
            "username": "troll_acct",
            "device_id": dev_id
        }),
    )
    .unwrap();
}

#[test]
fn review_p9_unban_requires_hierarchy_and_owner_only_for_owner_bans() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let (v1, _) = add_member(&mut db, &os, "victim1");
    let (v2, _) = add_member(&mut db, &os, "victim2");
    let (v3, _) = add_member(&mut db, &os, "victim3");
    let (admin_id, admin_s) = add_member(&mut db, &os, "admin");
    let (hi_id, hi_s) = add_member(&mut db, &os, "highmod");
    let (peer_id, peer_s) = add_member(&mut db, &os, "peermod");
    let (lo_id, lo_s) = add_member(&mut db, &os, "lowmod");

    let admin_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Admin", "permissions": ["administrator"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let hi_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "HighMod", "permissions": ["ban_members"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let lo_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "LowMod", "permissions": ["ban_members"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({"op": "reorder_roles", "role_ids": [admin_role, hi_role, lo_role]}),
    )
    .unwrap();
    run(&mut db, Some(&os), json!({"op": "assign_role", "role_id": admin_role, "member_id": admin_id})).unwrap();
    run(&mut db, Some(&os), json!({"op": "assign_role", "role_id": hi_role, "member_id": hi_id})).unwrap();
    run(&mut db, Some(&os), json!({"op": "assign_role", "role_id": hi_role, "member_id": peer_id})).unwrap();
    run(&mut db, Some(&os), json!({"op": "assign_role", "role_id": lo_role, "member_id": lo_id})).unwrap();

    // Owner bans v1: neither Admin nor HighMod can lift it; only Owner can.
    run(&mut db, Some(&os), json!({"op": "ban_member", "member_id": v1, "reason": "owner"})).unwrap();
    assert_eq!(
        denied(run(&mut db, Some(&admin_s), json!({"op": "unban_member", "member_id": v1}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&hi_s), json!({"op": "unban_member", "member_id": v1}))),
        Denied::Forbidden
    );
    run(&mut db, Some(&os), json!({"op": "unban_member", "member_id": v1})).unwrap();

    // HighMod bans v2: LowMod and equal PeerMod cannot lift it; HighMod (own ban) or Admin (higher) can.
    run(&mut db, Some(&hi_s), json!({"op": "ban_member", "member_id": v2})).unwrap();
    assert_eq!(
        denied(run(&mut db, Some(&lo_s), json!({"op": "unban_member", "member_id": v2}))),
        Denied::Forbidden
    );
    assert_eq!(
        denied(run(&mut db, Some(&peer_s), json!({"op": "unban_member", "member_id": v2}))),
        Denied::Forbidden
    );
    run(&mut db, Some(&hi_s), json!({"op": "unban_member", "member_id": v2})).unwrap();

    // LowMod bans v3: HighMod outranks LowMod and CAN lift it.
    run(&mut db, Some(&lo_s), json!({"op": "ban_member", "member_id": v3})).unwrap();
    run(&mut db, Some(&hi_s), json!({"op": "unban_member", "member_id": v3})).unwrap();
}

#[test]
fn review_p10_new_roles_rank_below_moderator_unless_position_given() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let (md, mds) = add_member(&mut db, &os, "mod");
    let mod_role = permissions::moderator_role_id(&db).unwrap().unwrap();
    run(
        &mut db,
        Some(&os),
        json!({"op": "assign_role", "role_id": mod_role, "member_id": md}),
    )
    .unwrap();
    let (gamer, _) = add_member(&mut db, &os, "gamer");
    let gamers = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Gamers", "permissions": []}),
    )
    .unwrap();
    assert_eq!(gamers["position"], 1);
    let gamers_id = gamers["role_id"].as_i64().unwrap();
    let mod_pos = permissions::highest_assigned_role_position(&db, md).unwrap();
    assert!(mod_pos > 1, "Moderator should outrank newly created role");
    run(
        &mut db,
        Some(&os),
        json!({"op": "assign_role", "role_id": gamers_id, "member_id": gamer}),
    )
    .unwrap();
    // Moderator CAN kick a member holding the new cosmetic role.
    run(&mut db, Some(&mds), json!({"op": "kick_member", "member_id": gamer})).unwrap();

    // Explicit position places a role above Moderator when requested by owner.
    let senior = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Senior", "position": mod_pos + 1}),
    )
    .unwrap();
    assert_eq!(senior["position"], mod_pos + 1);
    assert_eq!(
        denied(run(&mut db, Some(&os), json!({"op": "create_role", "name": "Zero", "position": 0}))),
        Denied::InvalidInput("position")
    );
}

#[test]
fn review_p11_go_live_announcements_respect_resolved_permissions() {
    let mut db = open();
    noise_relay::history::schema(&db).unwrap();
    let (_o, os) = bootstrap_owner(&mut db);
    let (staff_id, _) = add_member(&mut db, &os, "staff");
    let (bob_id, _) = add_member(&mut db, &os, "bob");
    let ev = permissions::everyone_role_id(&db).unwrap();
    let staff_role = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Staff", "permissions": []}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({"op": "assign_role", "role_id": staff_role, "member_id": staff_id}),
    )
    .unwrap();

    // 1. Voice room private ONLY through its section (`channels.private == 0`).
    let sec = run(&mut db, Some(&os), json!({"op": "create_section", "name": "Staff"})).unwrap()["section_id"]
        .as_i64()
        .unwrap();
    let staff_vc = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "staff-vc", "kind": "voice", "private": false, "section_id": sec}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_section_overrides",
            "section_id": sec,
            "target_type": "role",
            "target_id": ev,
            "allow": [],
            "deny": ["view_channels"]
        }),
    )
    .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_section_overrides",
            "section_id": sec,
            "target_type": "role",
            "target_id": staff_role,
            "allow": ["view_channels"],
            "deny": []
        }),
    )
    .unwrap();

    let start = noise_relay::history::LiveStart {
        track: Some(1),
        generation: Some(1),
        codec: Some("vp8".into()),
        width: Some(1280),
        height: Some(720),
        fps: Some(30),
    };
    // Must land in `staff_vc` itself (not #general), and with room_has_own_row=true post nowhere.
    let target = noise_relay::history::announce_live_outside(&mut db, staff_id, staff_vc, &start, 10_000, true).unwrap();
    assert_eq!(target, None);
    let target_legacy = noise_relay::history::announce_live(&mut db, staff_id, staff_vc, &start, 10_000).unwrap();
    assert_eq!(target_legacy, Some(staff_vc));
    let general_live_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM history_messages WHERE channel_id = ?1 AND kind = 'live'",
            [GENERAL_TEXT],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(general_live_count, 0, "section-private room must not leak into #general");

    // 2. Public room with a per-member deny on Bob (who CAN view #general): must not leak to #general.
    let semi_vc = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "semi-vc", "kind": "voice", "private": false}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    run(
        &mut db,
        Some(&os),
        json!({
            "op": "set_channel_overrides",
            "channel_id": semi_vc,
            "target_type": "member",
            "target_id": bob_id,
            "allow": [],
            "deny": ["view_channels"]
        }),
    )
    .unwrap();
    let semi_target = noise_relay::history::announce_live(&mut db, staff_id, semi_vc, &start, 20_000).unwrap();
    assert_eq!(semi_target, Some(semi_vc));

    // 3. Truly public room announces in #general.
    let pub_target = noise_relay::history::announce_live(&mut db, staff_id, GENERAL_VOICE, &start, 30_000).unwrap();
    assert_eq!(pub_target, Some(GENERAL_TEXT));
}

#[test]
fn review_p12_private_channel_creator_keeps_view_and_can_share_it() {
    let (mut db, _owner_id, os, cm, cms, _cm_role, staff, _ch) = setup_channel_manager();
    let (plain, _) = add_member(&mut db, &os, "plain");
    let made = run(
        &mut db,
        Some(&cms),
        json!({"op": "create_channel", "name": "secret-room", "kind": "text", "private": true}),
    )
    .unwrap();
    let ch = made["channel_id"].as_i64().unwrap();
    // The creator (manage_channels, no administrator) still sees it; others don't.
    assert!(permissions::can_view_channel(&db, cm, ch).unwrap());
    assert!(!permissions::can_view_channel(&db, plain, ch).unwrap());
    let ov = run(&mut db, Some(&cms), json!({"op": "get_channel_overrides", "channel_id": ch})).unwrap();
    let rows = ov["overrides"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["target_type"] == "member" && r["target_id"] == cm && r["allow"] == json!(["view_channels"])), "{ov}");
    // It can be given to a role below the creator.
    run(
        &mut db,
        Some(&cms),
        json!({"op": "set_channel_overrides", "channel_id": ch, "target_type": "role", "target_id": staff, "allow": ["view_channels"], "deny": []}),
    )
    .unwrap();
    // Nothing more than view: the creator can't escalate the member override.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&cms),
            json!({"op": "set_channel_overrides", "channel_id": ch, "target_type": "member", "target_id": cm, "allow": ["view_channels", "manage_messages"], "deny": []})
        )),
        Denied::Forbidden
    );
    // The owner's private channel gets no member override.
    let own = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "owner-room", "kind": "text", "private": true}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let ov = run(&mut db, Some(&os), json!({"op": "get_channel_overrides", "channel_id": own})).unwrap();
    assert!(ov["overrides"].as_array().unwrap().iter().all(|r| r["target_type"] == "role"), "{ov}");
    assert!(!permissions::can_view_channel(&db, cm, own).unwrap());
}

/// `set_channel_overrides` on `everyone` keeps `channels.private` synchronized
/// and reports `access_lost` when denying `view_channels`.
#[test]
fn set_channel_overrides_on_everyone_toggles_channel_private() {
    let (mut db, _owner_id, os, cm, _cms, _cm_role, staff, ch) = setup_channel_manager();
    let everyone = permissions::everyone_role_id(&db).unwrap();
    let (plain, _) = add_member(&mut db, &os, "plain");
    let (reader, _) = add_member(&mut db, &os, "reader");
    run(&mut db, Some(&os), json!({"op": "assign_role", "role_id": staff, "member_id": reader})).unwrap();
    let private_flag = |db: &Connection, c: i64| -> bool {
        db.query_row("SELECT private FROM channels WHERE id = ?1", [c], |r| r.get(0)).unwrap()
    };
    let public = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "lobby", "kind": "text", "private": false}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    for (c, opened_first) in [(ch, true), (public, false)] {
        if opened_first {
            run(&mut db, Some(&os), json!({"op": "set_channel_overrides", "channel_id": c, "target_type": "role", "target_id": everyone, "allow": [], "deny": []})).unwrap();
        }
        assert!(!private_flag(&db, c));
        assert!(permissions::can_view_channel(&db, plain, c).unwrap());
        let out = run(&mut db, Some(&os), json!({"op": "set_channel_overrides", "channel_id": c, "target_type": "role", "target_id": everyone, "allow": [], "deny": ["view_channels"]})).unwrap();
        let lost = out["access_lost"].as_array().unwrap();
        for m in [plain, cm] {
            assert!(lost.contains(&json!({"member_id": m, "channel_id": c})), "{out}");
        }
        assert!(private_flag(&db, c), "channel {c} is private again");
        assert!(!permissions::everyone_can_view_channel(&db, c).unwrap());
        assert!(!permissions::can_view_channel(&db, plain, c).unwrap());
        assert!(!permissions::can_view_channel(&db, cm, c).unwrap());
        let ov = run(&mut db, Some(&os), json!({"op": "get_channel_overrides", "channel_id": c})).unwrap();
        let ev_row = ov["overrides"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["target_type"] == "role" && r["target_id"] == everyone)
            .cloned()
            .unwrap_or_else(|| panic!("no everyone override: {ov}"));
        assert_eq!(ev_row["deny"], json!(["view_channels"]), "{ov}");
        assert_eq!(ev_row["allow"], json!([]), "{ov}");
        // Denying again changes nothing and loses no one.
        let again = run(&mut db, Some(&os), json!({"op": "set_channel_overrides", "channel_id": c, "target_type": "role", "target_id": everyone, "allow": [], "deny": ["view_channels"]})).unwrap();
        assert_eq!(again["access_lost"], json!([]), "{again}");
    }
    // The role grant on the original channel still holds.
    assert!(permissions::can_view_channel(&db, reader, ch).unwrap());
    // Clearing the everyone deny opens it again.
    run(&mut db, Some(&os), json!({"op": "set_channel_overrides", "channel_id": public, "target_type": "role", "target_id": everyone, "allow": [], "deny": []})).unwrap();
    assert!(!private_flag(&db, public));
    assert!(permissions::can_view_channel(&db, plain, public).unwrap());
}

/// rc.5 P1: `set_role_permissions` with the permissions a role already has
/// writes nothing and reports no access loss, but still validates its input.
#[test]
fn set_role_permissions_noop_skips_access_loss() {
    let mut db = open();
    let (_owner_id, os) = bootstrap_owner(&mut db);
    let everyone = permissions::everyone_role_id(&db).unwrap();
    let staff = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Staff", "permissions": ["manage_messages", "kick_members"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    let (m, _) = add_member(&mut db, &os, "m");
    run(&mut db, Some(&os), json!({"op": "assign_role", "role_id": staff, "member_id": m})).unwrap();
    // Baseline: the writes any command makes (a read-only command).
    let base = db.total_changes();
    run(&mut db, Some(&os), json!({"op": "list_roles"})).unwrap();
    let read_only = db.total_changes() - base;
    // Same set, different order.
    let base = db.total_changes();
    let out = run(
        &mut db,
        Some(&os),
        json!({"op": "set_role_permissions", "role_id": staff, "permissions": ["kick_members", "manage_messages"]}),
    )
    .unwrap();
    assert_eq!(db.total_changes() - base, read_only, "a no-op must write nothing");
    assert_eq!(out["role_id"], json!(staff));
    assert_eq!(out["access_lost"], json!([]));
    assert_eq!(out["permissions"], json!(["manage_messages", "kick_members"]));
    // Unchanged `everyone` too.
    let ev_perms: Vec<&str> = permissions::format_permissions(permissions::DEFAULT_EVERYONE_PERMISSIONS);
    let out = run(
        &mut db,
        Some(&os),
        json!({"op": "set_role_permissions", "role_id": everyone, "permissions": ev_perms}),
    )
    .unwrap();
    assert_eq!(out["access_lost"], json!([]));
    // Validation still runs before the no-op check.
    assert_eq!(
        denied(run(
            &mut db,
            Some(&os),
            json!({"op": "set_role_permissions", "role_id": staff, "permissions": ["no_such_permission"]})
        )),
        Denied::InvalidInput("permissions")
    );
    // A real change still applies and reports losses.
    let out = run(
        &mut db,
        Some(&os),
        json!({"op": "set_role_permissions", "role_id": everyone, "permissions": ["send_messages"]}),
    )
    .unwrap();
    assert!(
        out["access_lost"].as_array().unwrap().contains(&json!({"member_id": m, "channel_id": GENERAL_TEXT})),
        "{out}"
    );
}

/// rc.5 P1: reordering channels inside their own section diffs no access;
/// a reorder that moves a channel across sections still reports losses.
#[test]
fn same_section_reorder_produces_no_access_diff() {
    let mut db = open();
    let (_owner_id, os) = bootstrap_owner(&mut db);
    let everyone = permissions::everyone_role_id(&db).unwrap();
    let (m, ms) = add_member(&mut db, &os, "m");
    let mk_section = |db: &mut Connection, name: &str| -> i64 {
        run(db, Some(&os), json!({"op": "create_section", "name": name})).unwrap()["section_id"]
            .as_i64()
            .unwrap()
    };
    let open_sec = mk_section(&mut db, "Open");
    let closed_sec = mk_section(&mut db, "Closed");
    run(
        &mut db,
        Some(&os),
        json!({"op": "set_section_overrides", "section_id": closed_sec, "target_type": "role", "target_id": everyone, "allow": [], "deny": ["view_channels"]}),
    )
    .unwrap();
    let mut chans = Vec::new();
    for name in ["a", "b", "c"] {
        chans.push(
            run(
                &mut db,
                Some(&os),
                json!({"op": "create_channel", "name": name, "kind": "text", "private": false, "section_id": open_sec}),
            )
            .unwrap()["channel_id"]
                .as_i64()
                .unwrap(),
        );
    }
    let before = my_channel_perms(&mut db, &ms, chans[0]);
    let out = run(
        &mut db,
        Some(&os),
        json!({"op": "reorder_channels", "section_id": open_sec, "channel_ids": [chans[2], chans[0], chans[1]]}),
    )
    .unwrap();
    assert_eq!(out["channel_ids"], json!([chans[2], chans[0], chans[1]]));
    assert_eq!(out["access_lost"], json!([]));
    assert_eq!(my_channel_perms(&mut db, &ms, chans[0]), before);
    let order: Vec<i64> = {
        let mut stmt = db
            .prepare("SELECT c.id FROM channels c JOIN channel_sections s ON s.channel_id = c.id WHERE s.section_id = ?1 ORDER BY c.position")
            .unwrap();
        stmt.query_map(params![open_sec], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert_eq!(order, vec![chans[2], chans[0], chans[1]]);
    // Across sections the diff still runs: m loses channel b.
    let out = run(
        &mut db,
        Some(&os),
        json!({"op": "reorder_channels", "section_id": closed_sec, "channel_ids": [chans[1]]}),
    )
    .unwrap();
    assert!(
        out["access_lost"].as_array().unwrap().contains(&json!({"member_id": m, "channel_id": chans[1]})),
        "{out}"
    );
    assert!(!permissions::can_view_channel(&db, m, chans[1]).unwrap());
}

// ---------------------------------------------------------------------------
// rc.5 P4: the permission fast path, `can_announce_room_in` and the
// `PermissionCache` resolve exactly like rc.4.
// ---------------------------------------------------------------------------

/// rc.4's resolver, verbatim in behaviour (one query per step), as the
/// reference the rc.5 fast path, snapshot and cache must match.
mod rc4 {
    use super::permissions::*;
    use rusqlite::{Connection, OptionalExtension};
    use std::collections::BTreeSet;

    pub struct Base {
        pub active: bool,
        pub owner: bool,
        pub everyone_id: i64,
        pub role_ids: BTreeSet<i64>,
        pub base_perms: u64,
    }

    pub fn base(db: &Connection, member: i64) -> Base {
        let rank: Option<String> = db
            .query_row(
                "SELECT rank FROM members WHERE id = ?1 AND removed_at IS NULL",
                [member],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        let Some(rank) = rank else {
            return Base {
                active: false,
                owner: false,
                everyone_id: 0,
                role_ids: BTreeSet::new(),
                base_perms: 0,
            };
        };
        let owner = rank == "owner";
        let (everyone_id, everyone_perms): (i64, i64) = db
            .query_row("SELECT id, permissions FROM roles WHERE is_everyone = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let mut base_perms = (everyone_perms as u64) & ALL_PERMISSIONS;
        let mut role_ids = BTreeSet::new();
        let mut stmt = db
            .prepare(
                "SELECT r.id, r.permissions FROM member_roles mr JOIN roles r ON r.id = mr.role_id
                 WHERE mr.member_id = ?1",
            )
            .unwrap();
        let mut rows = stmt.query([member]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            role_ids.insert(row.get::<_, i64>(0).unwrap());
            base_perms |= (row.get::<_, i64>(1).unwrap() as u64) & ALL_PERMISSIONS;
        }
        if owner || (base_perms & PERM_ADMINISTRATOR) != 0 {
            base_perms = ALL_PERMISSIONS;
        }
        Base {
            active: true,
            owner,
            everyone_id,
            role_ids,
            base_perms,
        }
    }

    type Rows = Vec<(String, i64, u64, u64)>;

    fn overrides(db: &Connection, table: &str, key: &str, id: i64) -> Rows {
        let mut stmt = db
            .prepare(&format!(
                "SELECT target_type, target_id, allow_bits, deny_bits FROM {table} WHERE {key} = ?1"
            ))
            .unwrap();
        stmt.query_map([id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, i64>(3)? as u64,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    fn layer(perms: &mut u64, everyone_id: i64, role_ids: &BTreeSet<i64>, member: i64, ov: &Rows) {
        for (t, id, allow, deny) in ov {
            if t == "role" && *id == everyone_id {
                *perms = (*perms & !(deny & CHANNEL_SCOPED_MASK)) | (allow & CHANNEL_SCOPED_MASK);
            }
        }
        let (mut ra, mut rd) = (0u64, 0u64);
        for (t, id, allow, deny) in ov {
            if t == "role" && *id != everyone_id && role_ids.contains(id) {
                ra |= allow & CHANNEL_SCOPED_MASK;
                rd |= deny & CHANNEL_SCOPED_MASK;
            }
        }
        if ra != 0 || rd != 0 {
            *perms = (*perms & !rd) | ra;
        }
        for (t, id, allow, deny) in ov {
            if t == "member" && *id == member {
                *perms = (*perms & !(deny & CHANNEL_SCOPED_MASK)) | (allow & CHANNEL_SCOPED_MASK);
            }
        }
    }

    fn finalize(mut perms: u64) -> u64 {
        if (perms & PERM_VIEW_CHANNELS) == 0 {
            return 0;
        }
        if (perms & PERM_CONNECT_VOICE) == 0 {
            perms &= !(PERM_SPEAK | PERM_STREAM);
        }
        perms & CHANNEL_SCOPED_MASK
    }

    fn section_of(db: &Connection, channel: i64) -> Option<i64> {
        db.query_row(
            "SELECT section_id FROM channel_sections WHERE channel_id = ?1",
            [channel],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
    }

    pub fn resolve_with(db: &Connection, member: i64, b: &Base, channel: i64) -> u64 {
        if let Some((a, c)) = db
            .query_row(
                "SELECT member_a, member_b FROM dm_channels WHERE channel_id = ?1",
                [channel],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()
            .unwrap()
        {
            return if member == a || member == c {
                PERM_VIEW_CHANNELS | PERM_SEND_MESSAGES
            } else {
                0
            };
        }
        let exists: bool = db
            .query_row("SELECT EXISTS(SELECT 1 FROM channels WHERE id = ?1)", [channel], |r| {
                r.get(0)
            })
            .unwrap();
        if !exists {
            return 0;
        }
        if b.owner || (b.base_perms & PERM_ADMINISTRATOR) != 0 {
            return CHANNEL_SCOPED_MASK;
        }
        let mut perms = b.base_perms & CHANNEL_SCOPED_MASK;
        if let Some(sec) = section_of(db, channel) {
            let ov = overrides(db, "section_overrides", "section_id", sec);
            layer(&mut perms, b.everyone_id, &b.role_ids, member, &ov);
        }
        let ov = overrides(db, "channel_overrides", "channel_id", channel);
        layer(&mut perms, b.everyone_id, &b.role_ids, member, &ov);
        finalize(perms)
    }

    pub fn resolve(db: &Connection, member: i64, channel: i64) -> u64 {
        let b = base(db, member);
        if !b.active {
            return 0;
        }
        resolve_with(db, member, &b, channel)
    }

    pub fn everyone_can_view(db: &Connection, channel: i64) -> bool {
        let is_dm: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM dm_channels WHERE channel_id = ?1)",
                [channel],
                |r| r.get(0),
            )
            .unwrap();
        if is_dm {
            return false;
        }
        let (everyone_id, everyone_perms): (i64, i64) = db
            .query_row("SELECT id, permissions FROM roles WHERE is_everyone = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let mut perms = (everyone_perms as u64) & ALL_PERMISSIONS;
        if (perms & PERM_ADMINISTRATOR) != 0 {
            return true;
        }
        perms &= CHANNEL_SCOPED_MASK;
        let empty = BTreeSet::new();
        if let Some(sec) = section_of(db, channel) {
            let ov = overrides(db, "section_overrides", "section_id", sec);
            layer(&mut perms, everyone_id, &empty, -1, &ov);
        }
        let ov = overrides(db, "channel_overrides", "channel_id", channel);
        layer(&mut perms, everyone_id, &empty, -1, &ov);
        (perms & PERM_VIEW_CHANNELS) != 0
    }

    /// rc.4's `can_announce_room_in`: every active member, both channels.
    pub fn can_announce(db: &Connection, room: i64, target: i64) -> bool {
        if !everyone_can_view(db, room) {
            return false;
        }
        let any_deny = |sql: &str, id: Option<i64>| -> bool {
            id.is_some_and(|id| db.query_row(sql, [id], |r| r.get(0)).unwrap())
        };
        let has_ch_deny = any_deny(
            "SELECT EXISTS(SELECT 1 FROM channel_overrides WHERE channel_id = ?1 AND (deny_bits & 1) != 0)",
            Some(room),
        );
        let has_sec_deny = any_deny(
            "SELECT EXISTS(SELECT 1 FROM section_overrides WHERE section_id = ?1 AND (deny_bits & 1) != 0)",
            section_of(db, room),
        );
        if !has_ch_deny && !has_sec_deny {
            return true;
        }
        let members: Vec<i64> = super::ids(db, "SELECT id FROM members WHERE removed_at IS NULL");
        members.into_iter().all(|m| {
            let b = base(db, m);
            !b.active
                || (resolve_with(db, m, &b, target) & PERM_VIEW_CHANNELS) == 0
                || (resolve_with(db, m, &b, room) & PERM_VIEW_CHANNELS) != 0
        })
    }
}

/// Deterministic xorshift64* (no extra test dependency).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn pick(&mut self, items: &[i64]) -> Option<i64> {
        (!items.is_empty()).then(|| items[self.below(items.len() as u64) as usize])
    }
    /// Mostly channel-scoped bits, sometimes administrator.
    fn perms(&mut self) -> u64 {
        let mut bits = self.next() & permissions::CHANNEL_SCOPED_MASK;
        if self.chance(25) {
            bits |= permissions::PERM_VIEW_CHANNELS;
        }
        if self.chance(4) {
            bits |= permissions::PERM_ADMINISTRATOR;
        }
        bits
    }
    /// Allow and deny bits, often only on `view_channels`/`connect_voice`.
    fn override_bits(&mut self) -> (u64, u64) {
        let focus = permissions::PERM_VIEW_CHANNELS | permissions::PERM_CONNECT_VOICE;
        let mask = |rng: &mut Rng| if rng.chance(50) { focus } else { !0 };
        let allow = self.next() & permissions::CHANNEL_SCOPED_MASK & mask(self);
        let deny = self.next() & permissions::CHANNEL_SCOPED_MASK & !allow & mask(self);
        (allow, deny)
    }
}

fn ids(db: &Connection, sql: &str) -> Vec<i64> {
    db.prepare(sql)
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// One random raw-SQL edit of the permission state (any table resolution
/// reads), as another process or an operator's SQL shell would make it.
fn random_edit(db: &Connection, rng: &mut Rng, step: usize) {
    let members = ids(db, "SELECT id FROM members");
    let roles = ids(db, "SELECT id FROM roles WHERE is_everyone = 0");
    let channels = ids(
        db,
        "SELECT id FROM channels WHERE id NOT IN (SELECT channel_id FROM dm_channels)",
    );
    let sections = ids(db, "SELECT id FROM sections");
    let everyone: i64 = db
        .query_row("SELECT id FROM roles WHERE is_everyone = 1", [], |r| r.get(0))
        .unwrap();
    let target = |rng: &mut Rng| -> (&'static str, i64) {
        if rng.chance(45) {
            ("member", rng.pick(&members).unwrap_or(1))
        } else if rng.chance(30) {
            ("role", everyone)
        } else {
            ("role", rng.pick(&roles).unwrap_or(everyone))
        }
    };
    match rng.below(16) {
        0 => {
            db.execute(
                "INSERT INTO members(display_name, rank, joined_at) VALUES (?1, 'member', 0)",
                [format!("m{step}")],
            )
            .unwrap();
        }
        1 => {
            // Remove (kick/ban) or restore a member.
            if let Some(m) = rng.pick(&members) {
                db.execute(
                    "UPDATE members SET removed_at = CASE WHEN removed_at IS NULL THEN 1 ELSE NULL END
                     WHERE id = ?1 AND rank != 'owner'",
                    [m],
                )
                .unwrap();
            }
        }
        2 => {
            // Hand the server to someone else.
            if let Some(m) = rng.pick(&members) {
                db.execute_batch("UPDATE members SET rank = 'member' WHERE rank = 'owner'")
                    .unwrap();
                db.execute("UPDATE members SET rank = 'owner' WHERE id = ?1", [m])
                    .unwrap();
            }
        }
        3 => {
            db.execute(
                "INSERT INTO roles(name, position, permissions) VALUES (?1, ?2, ?3)",
                params![format!("r{step}"), 1 + rng.below(9) as i64, rng.perms() as i64],
            )
            .unwrap();
        }
        4 => {
            let role = if rng.chance(30) {
                Some(everyone)
            } else {
                rng.pick(&roles)
            };
            if let Some(role) = role {
                db.execute(
                    "UPDATE roles SET permissions = ?1 WHERE id = ?2",
                    params![rng.perms() as i64, role],
                )
                .unwrap();
            }
        }
        5 => {
            if let Some(role) = rng.pick(&roles) {
                db.execute(
                    "DELETE FROM channel_overrides WHERE target_type = 'role' AND target_id = ?1",
                    [role],
                )
                .unwrap();
                db.execute(
                    "DELETE FROM section_overrides WHERE target_type = 'role' AND target_id = ?1",
                    [role],
                )
                .unwrap();
                db.execute("DELETE FROM roles WHERE id = ?1", [role]).unwrap();
            }
        }
        6 | 7 => {
            if let (Some(m), Some(r)) = (rng.pick(&members), rng.pick(&roles)) {
                if rng.chance(65) {
                    db.execute(
                        "INSERT OR IGNORE INTO member_roles(role_id, member_id) VALUES (?1, ?2)",
                        [r, m],
                    )
                    .unwrap();
                } else {
                    db.execute("DELETE FROM member_roles WHERE member_id = ?1", [m])
                        .unwrap();
                }
            }
        }
        8 | 9 => {
            if let Some(c) = rng.pick(&channels) {
                let (t, id) = target(rng);
                let (allow, deny) = rng.override_bits();
                db.execute(
                    "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(channel_id, target_type, target_id)
                     DO UPDATE SET allow_bits = excluded.allow_bits, deny_bits = excluded.deny_bits",
                    params![c, t, id, allow as i64, deny as i64],
                )
                .unwrap();
            }
        }
        10 => {
            if let Some(s) = rng.pick(&sections) {
                let (t, id) = target(rng);
                let (allow, deny) = rng.override_bits();
                db.execute(
                    "INSERT INTO section_overrides(section_id, target_type, target_id, allow_bits, deny_bits)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(section_id, target_type, target_id)
                     DO UPDATE SET allow_bits = excluded.allow_bits, deny_bits = excluded.deny_bits",
                    params![s, t, id, allow as i64, deny as i64],
                )
                .unwrap();
            }
        }
        11 => {
            if rng.chance(50) {
                if let Some(c) = rng.pick(&channels) {
                    db.execute("DELETE FROM channel_overrides WHERE channel_id = ?1", [c])
                        .unwrap();
                }
            } else if let Some(s) = rng.pick(&sections) {
                db.execute("DELETE FROM section_overrides WHERE section_id = ?1", [s])
                    .unwrap();
            }
        }
        12 => {
            // Move a channel into, between or out of sections.
            if let Some(c) = rng.pick(&channels) {
                let dest = if rng.chance(75) { rng.pick(&sections) } else { None };
                match dest {
                    Some(s) => db
                        .execute(
                            "INSERT INTO channel_sections(channel_id, section_id) VALUES (?1, ?2)
                             ON CONFLICT(channel_id) DO UPDATE SET section_id = excluded.section_id",
                            [c, s],
                        )
                        .unwrap(),
                    None => db
                        .execute("DELETE FROM channel_sections WHERE channel_id = ?1", [c])
                        .unwrap(),
                };
            }
        }
        13 => {
            if rng.chance(60) {
                let kind = if rng.chance(50) { "text" } else { "voice" };
                db.execute(
                    "INSERT INTO channels(name, kind, position) VALUES (?1, ?2, ?3)",
                    params![format!("c{step}"), kind, rng.below(5) as i64],
                )
                .unwrap();
            } else if let Some(c) = rng.pick(&channels).filter(|&c| c > 2) {
                db.execute("DELETE FROM channels WHERE id = ?1", [c]).unwrap();
            }
        }
        14 => {
            if rng.chance(60) {
                db.execute(
                    "INSERT INTO sections(name, position) VALUES (?1, 0)",
                    [format!("s{step}")],
                )
                .unwrap();
            } else if let Some(s) = rng.pick(&sections) {
                db.execute("DELETE FROM sections WHERE id = ?1", [s]).unwrap();
            }
        }
        _ => {
            // A DM between two members (or one going away with its channel).
            let dms = ids(db, "SELECT channel_id FROM dm_channels");
            if rng.chance(30) && !dms.is_empty() {
                let dm = rng.pick(&dms).unwrap();
                db.execute("DELETE FROM channels WHERE id = ?1", [dm]).unwrap();
            } else if let (Some(a), Some(b)) = (rng.pick(&members), rng.pick(&members))
                && a < b
            {
                let exists: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM dm_channels WHERE member_a = ?1 AND member_b = ?2)",
                        [a, b],
                        |r| r.get(0),
                    )
                    .unwrap();
                if !exists {
                    db.execute(
                        "INSERT INTO channels(name, kind, private) VALUES (?1, 'text', 1)",
                        [format!("dm{step}")],
                    )
                    .unwrap();
                    let channel = db.last_insert_rowid();
                    db.execute(
                        "INSERT INTO dm_channels(channel_id, member_a, member_b) VALUES (?1, ?2, ?3)",
                        [channel, a, b],
                    )
                    .unwrap();
                }
            }
        }
    }
}

/// A file store with a random starting state, opened on two connections:
/// `editor` makes raw-SQL edits, `reader` resolves (and caches).
fn random_store(rng: &mut Rng) -> (tempfile::TempDir, Connection, Connection) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("perms.sqlite3");
    let editor = Connection::open(&path).unwrap();
    accounts::schema(&editor).unwrap();
    editor
        .execute(
            "INSERT INTO members(display_name, rank, joined_at) VALUES ('owner', 'owner', 0)",
            [],
        )
        .unwrap();
    for i in 0..10 {
        editor
            .execute(
                "INSERT INTO members(display_name, rank, joined_at) VALUES (?1, 'member', 0)",
                [format!("seed{i}")],
            )
            .unwrap();
    }
    for i in 0..4 {
        editor
            .execute(
                "INSERT INTO sections(name, position) VALUES (?1, ?2)",
                params![format!("seed-s{i}"), i],
            )
            .unwrap();
    }
    for i in 0..6 {
        editor
            .execute(
                "INSERT INTO channels(name, kind, position) VALUES (?1, ?2, ?3)",
                params![format!("seed-c{i}"), if i % 2 == 0 { "text" } else { "voice" }, i],
            )
            .unwrap();
    }
    for step in 0..60 {
        random_edit(&editor, rng, 10_000 + step);
    }
    let reader = Connection::open(&path).unwrap();
    reader.pragma_update(None, "foreign_keys", true).unwrap();
    (temp, editor, reader)
}

fn is_dm(db: &Connection, channel: i64) -> bool {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dm_channels WHERE channel_id = ?1)",
        [channel],
        |r| r.get(0),
    )
    .unwrap()
}

/// Every resolver agrees with rc.4's for every member (active, removed,
/// unknown) on every channel (server, DM, deleted, unknown).
fn assert_equivalent(reader: &Connection, cache: &permissions::PermissionCache, context: &str) {
    let mut members = ids(reader, "SELECT id FROM members");
    members.extend([0, 9_999]);
    let mut channels = ids(reader, "SELECT id FROM channels");
    channels.extend([0, 9_999]);
    let snapshot = cache.snapshot(reader).unwrap();
    let some_members: Vec<i64> = members.iter().copied().step_by(2).collect();
    let some_channels: Vec<i64> = channels.iter().copied().step_by(2).collect();
    let partial =
        permissions::PermissionSnapshot::load(reader, &some_members, Some(&some_channels)).unwrap();
    let bulk = permissions::PermissionSnapshot::load(reader, &members, None).unwrap();
    let connect = permissions::PERM_VIEW_CHANNELS | permissions::PERM_CONNECT_VOICE;
    for &m in &members {
        let viewable = permissions::filter_viewable_channels(reader, m, &channels).unwrap();
        for &c in &channels {
            let expected = rc4::resolve(reader, m, c);
            let at = format!("{context}: member {m} channel {c}");
            assert_eq!(permissions::resolve_channel_permissions(reader, m, c).unwrap(), expected, "{at} fast");
            assert_eq!(snapshot.resolve_channel(m, c), expected, "{at} cache");
            assert_eq!(bulk.channel_permissions(m, c), expected, "{at} bulk");
            if some_members.contains(&m) && some_channels.contains(&c) {
                assert_eq!(partial.channel_permissions(m, c), expected, "{at} partial");
            }
            let view = (expected & permissions::PERM_VIEW_CHANNELS) != 0;
            assert_eq!(viewable.contains(&c), view, "{at} filter");
            assert_eq!(snapshot.can_view(m, c), view, "{at} can_view");
            assert_eq!(snapshot.can_connect_voice(m, c), (expected & connect) == connect, "{at} connect");
        }
        assert_eq!(snapshot.filter_viewable(m, &channels), viewable, "{context}: member {m} filter_viewable");
        // `resolve_all_for_member` / `viewable_channels`: every viewable server channel.
        let expected_all: std::collections::BTreeMap<i64, u64> = channels
            .iter()
            .filter(|&&c| !is_dm(reader, c))
            .map(|&c| (c, rc4::resolve(reader, m, c)))
            .filter(|&(_, p)| (p & permissions::PERM_VIEW_CHANNELS) != 0)
            .collect();
        let all = permissions::resolve_all_for_member(reader, m).unwrap().channels;
        assert_eq!(all, expected_all, "{context}: member {m} resolve_all_for_member");
        assert_eq!(bulk.viewable_channels(m), expected_all, "{context}: member {m} viewable_channels");
    }
    for &room in &channels {
        assert_eq!(
            permissions::everyone_can_view_channel(reader, room).unwrap(),
            rc4::everyone_can_view(reader, room),
            "{context}: everyone_can_view_channel {room}"
        );
        for &target in channels.iter().take(6) {
            assert_eq!(
                permissions::can_announce_room_in(reader, room, target).unwrap(),
                rc4::can_announce(reader, room, target),
                "{context}: can_announce_room_in room {room} target {target}"
            );
        }
    }
}

#[test]
fn rc5_resolvers_match_rc4_over_random_edits_from_another_connection() {
    for seed in [0x9E37_79B9_7F4A_7C15u64, 0xD1B5_4A32_D192_ED03, 0x2545_F491_4F6C_DD1D] {
        let mut rng = Rng(seed);
        let (_temp, editor, reader) = random_store(&mut rng);
        let cache = permissions::PermissionCache::new();
        assert_equivalent(&reader, &cache, &format!("seed {seed:#x} start"));
        for step in 0..120 {
            random_edit(&editor, &mut rng, step);
            assert_equivalent(&reader, &cache, &format!("seed {seed:#x} step {step}"));
        }
    }
}

#[test]
fn permission_cache_never_answers_from_a_superseded_state() {
    let mut rng = Rng(7);
    let (_temp, editor, reader) = random_store(&mut rng);
    let cache = permissions::PermissionCache::new();
    let member: i64 = editor
        .query_row(
            "SELECT id FROM members WHERE removed_at IS NULL AND rank = 'member' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let channel: i64 = editor
        .query_row(
            "INSERT INTO channels(name, kind) VALUES ('probe', 'text') RETURNING id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    editor
        .execute_batch(
            "UPDATE roles SET permissions = permissions | 1 WHERE is_everyone = 1;
             DELETE FROM member_roles;",
        )
        .unwrap();
    let everyone: i64 = editor
        .query_row("SELECT id FROM roles WHERE is_everyone = 1", [], |r| r.get(0))
        .unwrap();
    let view = |cache: &permissions::PermissionCache| {
        cache.snapshot(&reader).unwrap().can_view(member, channel)
    };
    assert!(view(&cache), "starts visible");
    let loads = cache.loads();
    assert!(view(&cache));
    assert_eq!(cache.loads(), loads, "an unchanged state is served from the cache");

    // Writes resolution never reads (profiles, names, topics) keep the snapshot.
    editor
        .execute("UPDATE members SET display_name = 'renamed' WHERE id = ?1", [member])
        .unwrap();
    editor
        .execute("UPDATE channels SET name = 'renamed', topic = 'x' WHERE id = ?1", [channel])
        .unwrap();
    assert!(view(&cache));
    assert_eq!(cache.loads(), loads, "unrelated writes keep the cached snapshot");

    // Each change below, made on another connection, is seen at once.
    let deny = |target_type: &str, target: i64| {
        editor
            .execute(
                "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
                 VALUES (?1, ?2, ?3, 0, 1)",
                params![channel, target_type, target],
            )
            .unwrap();
    };
    deny("member", member);
    assert!(!view(&cache), "member deny");
    editor
        .execute("DELETE FROM channel_overrides WHERE channel_id = ?1", [channel])
        .unwrap();
    assert!(view(&cache), "deny removed");

    let role: i64 = editor
        .query_row(
            "INSERT INTO roles(name, permissions) VALUES ('probe-role', 0) RETURNING id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    deny("role", role);
    assert!(view(&cache), "role deny without holders");
    editor
        .execute("INSERT INTO member_roles(role_id, member_id) VALUES (?1, ?2)", [role, member])
        .unwrap();
    assert!(!view(&cache), "role assigned");
    editor
        .execute("UPDATE channel_overrides SET deny_bits = 0 WHERE channel_id = ?1", [channel])
        .unwrap();
    assert!(view(&cache), "override edited");

    let section: i64 = editor
        .query_row("INSERT INTO sections(name) VALUES ('probe-sec') RETURNING id", [], |r| r.get(0))
        .unwrap();
    editor
        .execute(
            "INSERT INTO section_overrides(section_id, target_type, target_id, allow_bits, deny_bits)
             VALUES (?1, 'role', ?2, 0, 1)",
            [section, everyone],
        )
        .unwrap();
    assert!(view(&cache), "a deny on a section the channel is not in");
    editor
        .execute(
            "INSERT INTO channel_sections(channel_id, section_id) VALUES (?1, ?2)",
            [channel, section],
        )
        .unwrap();
    assert!(!view(&cache), "channel moved into the denying section");
    editor.execute("DELETE FROM sections WHERE id = ?1", [section]).unwrap();
    assert!(view(&cache), "section deleted (cascade)");

    editor
        .execute("UPDATE roles SET permissions = permissions & ~1 WHERE is_everyone = 1", [])
        .unwrap();
    assert!(!view(&cache), "everyone lost view_channels");
    editor
        .execute(
            "UPDATE roles SET permissions = ?1 WHERE id = ?2",
            params![permissions::PERM_ADMINISTRATOR as i64, role],
        )
        .unwrap();
    assert!(view(&cache), "role became administrator");
    editor.execute("DELETE FROM roles WHERE id = ?1", [role]).unwrap();
    assert!(!view(&cache), "role deleted (cascade)");
    editor
        .execute_batch("UPDATE members SET rank = 'member' WHERE rank = 'owner'")
        .unwrap();
    editor
        .execute("UPDATE members SET rank = 'owner' WHERE id = ?1", [member])
        .unwrap();
    assert!(view(&cache), "member became owner");
    editor
        .execute("UPDATE members SET removed_at = 1 WHERE id = ?1", [member])
        .unwrap();
    assert!(!view(&cache), "owner removed");
    editor
        .execute("UPDATE members SET removed_at = NULL WHERE id = ?1", [member])
        .unwrap();
    assert!(view(&cache), "owner restored");
    editor
        .execute("UPDATE members SET rank = 'member' WHERE id = ?1", [member])
        .unwrap();
    assert!(!view(&cache), "owner demoted");

    // A DM: only its two members, whoever else could see the channel.
    let others = ids(
        &editor,
        &format!("SELECT id FROM members WHERE removed_at IS NULL AND id != {member} LIMIT 2"),
    );
    editor
        .execute("UPDATE roles SET permissions = permissions | 1 WHERE is_everyone = 1", [])
        .unwrap();
    assert!(view(&cache));
    editor
        .execute(
            "INSERT INTO dm_channels(channel_id, member_a, member_b) VALUES (?1, ?2, ?3)",
            [channel, others[0], others[1]],
        )
        .unwrap();
    assert!(!view(&cache), "channel became someone else's DM");
    assert!(cache.snapshot(&reader).unwrap().can_view(others[0], channel), "a DM member sees it");
    editor
        .execute("DELETE FROM dm_channels WHERE channel_id = ?1", [channel])
        .unwrap();
    assert!(view(&cache), "DM row gone");
    editor.execute("DELETE FROM channels WHERE id = ?1", [channel]).unwrap();
    assert!(!view(&cache), "channel deleted");

    // A rolled-back change never leaves its state behind, even when the
    // writer resolved through the cache inside its own transaction.
    let staged_channel: i64 = editor
        .query_row(
            "INSERT INTO channels(name, kind) VALUES ('staged', 'text') RETURNING id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    editor
        .execute(
            "INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
             VALUES (?1, 'role', ?2, 0, 1)",
            [staged_channel, everyone],
        )
        .unwrap();
    assert!(!cache.snapshot(&reader).unwrap().can_view(member, staged_channel));
    editor.execute_batch("BEGIN").unwrap();
    editor
        .execute("DELETE FROM channel_overrides WHERE channel_id = ?1", [staged_channel])
        .unwrap();
    assert!(
        cache.snapshot(&editor).unwrap().can_view(member, staged_channel),
        "the writer's own transaction sees its change"
    );
    assert!(
        !cache.snapshot(&reader).unwrap().can_view(member, staged_channel),
        "other connections do not see an uncommitted change"
    );
    editor.execute_batch("ROLLBACK").unwrap();
    assert!(!cache.snapshot(&reader).unwrap().can_view(member, staged_channel), "rolled back");
    assert!(
        !cache.snapshot(&editor).unwrap().can_view(member, staged_channel),
        "rolled back (writer)"
    );
}

#[test]
fn can_announce_room_in_matches_rc4_for_each_deny_shape() {
    let mut db = open();
    let (owner_id, os) = bootstrap_owner(&mut db);
    let (alice, _) = add_member(&mut db, &os, "Alice");
    let (bob, _) = add_member(&mut db, &os, "Bob");
    let (carol, _) = add_member(&mut db, &os, "Carol");
    let everyone = permissions::everyone_role_id(&db).unwrap();
    let sec = run(&mut db, Some(&os), json!({"op": "create_section", "name": "Rooms"})).unwrap()
        ["section_id"]
        .as_i64()
        .unwrap();
    let room = run(
        &mut db,
        Some(&os),
        json!({"op": "create_channel", "name": "lounge", "kind": "voice", "private": false, "section_id": sec}),
    )
    .unwrap()["channel_id"]
        .as_i64()
        .unwrap();
    let target = GENERAL_TEXT;
    let check = |db: &Connection, label: &str, expected: bool| {
        assert_eq!(rc4::can_announce(db, room, target), expected, "{label}: rc.4 reference");
        assert_eq!(
            permissions::can_announce_room_in(db, room, target).unwrap(),
            expected,
            "{label}: rc.5"
        );
    };
    let raw_override = |db: &Connection, table: &str, key: &str, id: i64, t: &str, tid: i64, allow: u64, deny: u64| {
        db.execute(
            &format!(
                "INSERT INTO {table}({key}, target_type, target_id, allow_bits, deny_bits)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET allow_bits = excluded.allow_bits, deny_bits = excluded.deny_bits"
            ),
            params![id, t, tid, allow as i64, deny as i64],
        )
        .unwrap();
    };
    let ch = |db: &Connection, id: i64, t: &str, tid: i64, allow: u64, deny: u64| {
        raw_override(db, "channel_overrides", "channel_id", id, t, tid, allow, deny)
    };
    let se = |db: &Connection, id: i64, t: &str, tid: i64, allow: u64, deny: u64| {
        raw_override(db, "section_overrides", "section_id", id, t, tid, allow, deny)
    };
    const VIEW: u64 = permissions::PERM_VIEW_CHANNELS;
    check(&db, "open room", true);

    // Member deny on the room.
    ch(&db, room, "member", alice, 0, VIEW);
    check(&db, "member deny", false);
    // Denied the target too: nobody who sees the target is hidden.
    ch(&db, target, "member", alice, 0, VIEW);
    check(&db, "member denied both", true);
    ch(&db, target, "member", alice, 0, 0);
    ch(&db, room, "member", alice, 0, 0);
    check(&db, "member deny cleared", true);

    // Role deny on the room's section.
    let role = run(&mut db, Some(&os), json!({"op": "create_role", "name": "Muted", "permissions": []}))
        .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    se(&db, sec, "role", role, 0, VIEW);
    check(&db, "role deny without holders", true);
    run(&mut db, Some(&os), json!({"op": "assign_role", "member_id": bob, "role_id": role})).unwrap();
    check(&db, "role deny with a holder", false);
    // Another of Bob's roles allows: allow beats deny within the roles tier.
    let helper = run(&mut db, Some(&os), json!({"op": "create_role", "name": "Helper", "permissions": []}))
        .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(&mut db, Some(&os), json!({"op": "assign_role", "member_id": bob, "role_id": helper})).unwrap();
    se(&db, sec, "role", helper, VIEW, 0);
    check(&db, "role allow beats role deny", true);
    run(&mut db, Some(&os), json!({"op": "unassign_role", "member_id": bob, "role_id": helper})).unwrap();
    check(&db, "role allow gone", false);
    // A member allow on the channel wins over the section's role deny.
    ch(&db, room, "member", bob, VIEW, 0);
    check(&db, "channel member allow over section role deny", true);
    ch(&db, room, "member", bob, 0, 0);
    se(&db, sec, "role", role, 0, 0);
    check(&db, "role deny cleared", true);

    // Section deny for everyone, channel allow for everyone: the room stays public.
    se(&db, sec, "role", everyone, 0, VIEW);
    check(&db, "section everyone deny", false);
    ch(&db, room, "role", everyone, VIEW, 0);
    check(&db, "section deny + channel allow", true);
    // ...but a member deny on the section is undone by the channel's everyone allow.
    se(&db, sec, "member", carol, 0, VIEW);
    check(&db, "section member deny under channel everyone allow", true);
    // A member deny on the channel itself is not.
    ch(&db, room, "member", carol, 0, VIEW);
    check(&db, "channel member deny", false);

    // Administrator and owner bypass every deny.
    let admin = run(
        &mut db,
        Some(&os),
        json!({"op": "create_role", "name": "Admin", "permissions": ["administrator"]}),
    )
    .unwrap()["role_id"]
        .as_i64()
        .unwrap();
    run(&mut db, Some(&os), json!({"op": "assign_role", "member_id": carol, "role_id": admin})).unwrap();
    check(&db, "administrator bypasses the deny", true);
    ch(&db, room, "member", owner_id, 0, VIEW);
    check(&db, "owner bypasses a deny", true);
    // A removed member's deny no longer matters.
    ch(&db, room, "member", alice, 0, VIEW);
    check(&db, "active member denied", false);
    db.execute("UPDATE members SET removed_at = 1 WHERE id = ?1", [alice]).unwrap();
    check(&db, "removed member's deny ignored", true);
    // A room `everyone` cannot see never announces.
    ch(&db, room, "role", everyone, 0, VIEW);
    check(&db, "everyone denied", false);
}
