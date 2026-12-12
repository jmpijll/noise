//! rc.4 re-review (M1, M2): a channel leaving its section never gains members.
use noise_relay::accounts::permissions;
use rusqlite::Connection;
use serde_json::{Value, json};

#[path = "support/accounts_db.rs"]
mod accounts_db;
#[path = "support/owners.rs"]
mod owners;
use accounts_db::{open, run};
use owners::{add_member, bootstrap_owner};

fn role(db: &mut Connection, owner: &str, name: &str, perms: &[&str]) -> i64 {
    run(db, Some(owner), json!({"op":"create_role","name":name,"permissions":perms})).unwrap()["role_id"].as_i64().unwrap()
}
fn assign(db: &mut Connection, owner: &str, role_id: i64, member: i64) {
    run(db, Some(owner), json!({"op":"assign_role","role_id":role_id,"member_id":member})).unwrap();
}
fn sees(db: &Connection, m: i64, c: i64) -> bool {
    permissions::can_view_channel(db, m, c).unwrap()
}
fn section(db: &mut Connection, os: &str, name: &str) -> i64 {
    run(db, Some(os), json!({"op":"create_section","name":name})).unwrap()["section_id"].as_i64().unwrap()
}
fn chan(db: &mut Connection, os: &str, name: &str, sec: Option<i64>) -> i64 {
    run(db, Some(os), json!({"op":"create_channel","name":name,"kind":"text","private":false,"section_id":sec})).unwrap()["channel_id"].as_i64().unwrap()
}
fn sov(db: &mut Connection, s: &str, sec: i64, tt: &str, tid: i64, allow: &[&str], deny: &[&str]) -> anyhow::Result<Value> {
    run(db, Some(s), json!({"op":"set_section_overrides","section_id":sec,"target_type":tt,"target_id":tid,"allow":allow,"deny":deny}))
}
fn cov(db: &mut Connection, s: &str, ch: i64, tt: &str, tid: i64, allow: &[&str], deny: &[&str]) -> anyhow::Result<Value> {
    run(db, Some(s), json!({"op":"set_channel_overrides","channel_id":ch,"target_type":tt,"target_id":tid,"allow":allow,"deny":deny}))
}

/// Section private (everyone deny view, Staff allow view). Channel C in it has a
/// channel-level deny for role Juniors. X holds Staff + Juniors -> X cannot see C.
fn m1_setup() -> (Connection, String, i64, i64, i64, i64) {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let ev = permissions::everyone_role_id(&db).unwrap();
    let staff = role(&mut db, &os, "Staff", &[]);
    let jun = role(&mut db, &os, "Juniors", &[]);
    let (x, _) = add_member(&mut db, &os, "x");
    assign(&mut db, &os, staff, x);
    assign(&mut db, &os, jun, x);
    let sec = section(&mut db, &os, "Staff");
    let c = chan(&mut db, &os, "leads", Some(sec));
    let _c2 = chan(&mut db, &os, "staff-chat", Some(sec));
    sov(&mut db, &os, sec, "role", ev, &[], &["view_channels"]).unwrap();
    sov(&mut db, &os, sec, "role", staff, &["view_channels"], &[]).unwrap();
    cov(&mut db, &os, c, "role", jun, &[], &["view_channels"]).unwrap();
    (db, os, x, c, sec, staff)
}

#[test]
fn m1_materialize_role_tier_move() {
    let (mut db, os, x, c, _sec, _) = m1_setup();
    let before = sees(&db, x, c);
    run(&mut db, Some(&os), json!({"op":"move_channel","channel_id":c,"section_id":null,"position":0})).unwrap();
    assert!(!before, "X must not see the channel before");
    assert_eq!(sees(&db, x, c), before, "leaving the section must not widen access");
}
#[test]
fn m1_materialize_role_tier_delete_section() {
    let (mut db, os, x, c, sec, _) = m1_setup();
    let before = sees(&db, x, c);
    run(&mut db, Some(&os), json!({"op":"delete_section","section_id":sec})).unwrap();
    assert!(!before, "X must not see the channel before");
    assert_eq!(sees(&db, x, c), before, "leaving the section must not widen access");
}
#[test]
fn m1_materialize_role_tier_reorder() {
    let (mut db, os, x, c, _sec, _) = m1_setup();
    let before = sees(&db, x, c);
    let other = section(&mut db, &os, "Public");
    run(&mut db, Some(&os), json!({"op":"reorder_channels","section_id":other,"channel_ids":[c]})).unwrap();
    assert!(!before, "X must not see the channel before");
    assert_eq!(sees(&db, x, c), before, "leaving the section must not widen access");
}

/// Section: everyone deny view + member-allow X. Channel C: role R deny view (X holds R).
#[test]
fn m2_materialize_member_vs_channel_role() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let ev = permissions::everyone_role_id(&db).unwrap();
    let r = role(&mut db, &os, "Trial", &[]);
    let (x, _) = add_member(&mut db, &os, "x");
    assign(&mut db, &os, r, x);
    let sec = section(&mut db, &os, "Staff");
    let c = chan(&mut db, &os, "admins", Some(sec));
    sov(&mut db, &os, sec, "role", ev, &[], &["view_channels"]).unwrap();
    sov(&mut db, &os, sec, "member", x, &["view_channels"], &[]).unwrap();
    cov(&mut db, &os, c, "role", r, &[], &["view_channels"]).unwrap();
    let before = sees(&db, x, c);
    run(&mut db, Some(&os), json!({"op":"move_channel","channel_id":c,"section_id":null,"position":0})).unwrap();
    assert!(!before, "X must not see the channel before");
    assert_eq!(sees(&db, x, c), before, "leaving the section must not widen access");
}

#[test]
fn move_channel_without_position_goes_to_the_end() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let sec = section(&mut db, &os, "Stage");
    let a = chan(&mut db, &os, "a", Some(sec));
    let b = chan(&mut db, &os, "b", Some(sec));
    let c = chan(&mut db, &os, "c", None);
    let moved = run(&mut db, Some(&os), json!({"op":"move_channel","channel_id":c,"section_id":sec})).unwrap();
    assert_eq!(moved["section_id"], json!(sec));
    assert_eq!(moved["position"], json!(2), "{moved}");
    let first = run(&mut db, Some(&os), json!({"op":"move_channel","channel_id":b,"section_id":sec,"position":0})).unwrap();
    assert_eq!(first["position"], json!(0), "{first}");
    let _ = a;
}

/// rc.5 P1: an unsectioned channel entering a section never takes the
/// section's allows without a check. Section S allows role Staff
/// `view_channels` + `manage_messages` and member Y `manage_messages`. Two
/// unsectioned channels: P is private with a Staff view grant, Q is public.
/// After the move (by each of the three move RPCs) no member holds a channel
/// permission on P or Q they lacked, and P stays private.
#[test]
fn unsectioned_channel_moved_into_section_with_allows_grants_no_access() {
    for op in ["move_channel", "set_channel_section", "reorder_channels"] {
        let mut db = open();
        let (owner, os) = bootstrap_owner(&mut db);
        let staff = role(&mut db, &os, "Staff", &[]);
        let (x, _) = add_member(&mut db, &os, "x");
        let (y, _) = add_member(&mut db, &os, "y");
        let (z, _) = add_member(&mut db, &os, "z");
        assign(&mut db, &os, staff, x);
        let sec = section(&mut db, &os, "Staff");
        sov(&mut db, &os, sec, "role", staff, &["view_channels", "manage_messages"], &[]).unwrap();
        sov(&mut db, &os, sec, "member", y, &["manage_messages"], &[]).unwrap();
        let p = run(&mut db, Some(&os), json!({"op":"create_channel","name":"vault","kind":"text","private":true})).unwrap()["channel_id"].as_i64().unwrap();
        cov(&mut db, &os, p, "role", staff, &["view_channels"], &[]).unwrap();
        let q = chan(&mut db, &os, "lobby", None);
        let members = [owner, x, y, z];
        for c in [p, q] {
            let before: Vec<u64> = members.iter().map(|&m| permissions::resolve_channel_permissions(&db, m, c).unwrap()).collect();
            let body = match op {
                "move_channel" => json!({"op":"move_channel","channel_id":c,"section_id":sec}),
                "set_channel_section" => json!({"op":"set_channel_section","channel_id":c,"section_id":sec}),
                _ => json!({"op":"reorder_channels","section_id":sec,"channel_ids":[c]}),
            };
            let moved = run(&mut db, Some(&os), body).unwrap();
            assert_eq!(moved["section_id"], json!(sec), "{op}: {moved}");
            for (i, &m) in members.iter().enumerate() {
                let now = permissions::resolve_channel_permissions(&db, m, c).unwrap();
                assert_eq!(now & !before[i], 0, "{op}: member {m} gained {:?} on {c}", permissions::format_permissions(now & !before[i]));
            }
        }
        assert!(sees(&db, x, p) && !sees(&db, y, p) && !sees(&db, z, p), "{op}: P stays as private as it was");
        assert!(sees(&db, y, q) && sees(&db, z, q), "{op}: Q stays public");
        // Moved back out, they still gain nothing.
        for c in [p, q] {
            let before: Vec<u64> = members.iter().map(|&m| permissions::resolve_channel_permissions(&db, m, c).unwrap()).collect();
            run(&mut db, Some(&os), json!({"op":"move_channel","channel_id":c,"section_id":null})).unwrap();
            for (i, &m) in members.iter().enumerate() {
                let now = permissions::resolve_channel_permissions(&db, m, c).unwrap();
                assert_eq!(now & !before[i], 0, "{op}: member {m} gained on {c} leaving the section");
            }
        }
    }
}

/// A channel created in a section still takes that section's overrides: only
/// moves of existing channels are checked for gains.
#[test]
fn channel_created_in_section_inherits_its_allows() {
    let mut db = open();
    let (_o, os) = bootstrap_owner(&mut db);
    let ev = permissions::everyone_role_id(&db).unwrap();
    let staff = role(&mut db, &os, "Staff", &[]);
    let (x, _) = add_member(&mut db, &os, "x");
    let (z, _) = add_member(&mut db, &os, "z");
    assign(&mut db, &os, staff, x);
    let sec = section(&mut db, &os, "Staff");
    sov(&mut db, &os, sec, "role", ev, &[], &["view_channels"]).unwrap();
    sov(&mut db, &os, sec, "role", staff, &["view_channels", "manage_messages"], &[]).unwrap();
    let c = chan(&mut db, &os, "leads", Some(sec));
    assert!(sees(&db, x, c) && !sees(&db, z, c));
    let bits = permissions::resolve_channel_permissions(&db, x, c).unwrap();
    assert_ne!(bits & permissions::PERM_MANAGE_MESSAGES, 0, "{:?}", permissions::format_permissions(bits));
}
