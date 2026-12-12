//! Owner and member bootstrap for the permissions targets. Needs `accounts_db`.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use noise_relay::accounts;
use ring::digest::{SHA256, digest};
use rusqlite::Connection;
use serde_json::json;

use super::accounts_db::{far_future, run};

pub fn secret(label: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, label.as_bytes()).as_ref())
}

pub fn bootstrap_owner(db: &mut Connection) -> (i64, String) {
    let boot = accounts::bootstrap(db).unwrap();
    let invite = boot["invite"].as_str().unwrap().to_owned();
    let sess = secret("owner");
    let joined = run(
        db,
        None,
        json!({"op": "join", "invite": invite, "join_secret": sess, "display_name": "Owner"}),
    )
    .unwrap();
    (joined["member_id"].as_i64().unwrap(), sess)
}

pub fn add_member(db: &mut Connection, owner_sess: &str, name: &str) -> (i64, String) {
    let inv = run(
        db,
        Some(owner_sess),
        json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 1}),
    )
    .unwrap()["invite"]
        .as_str()
        .unwrap()
        .to_owned();
    let sess = secret(name);
    let joined = run(
        db,
        None,
        json!({"op": "join", "invite": inv, "join_secret": sess, "display_name": name}),
    )
    .unwrap();
    (joined["member_id"].as_i64().unwrap(), sess)
}
