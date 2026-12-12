//! rc.5 P2: the `device_id` the web client now sends on every join, as the host
//! sees it. The client's id is 32 random bytes in unpadded base64url (43
//! characters, `src/browser/invites.mjs`); a ban must remember it and refuse the
//! same device with a fresh invite and a fresh join secret, and nobody else.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use noise_relay::accounts::{self, Denied};
use rusqlite::Connection;
use serde_json::json;

#[path = "support/accounts_db.rs"]
mod accounts_db;
use accounts_db::{denied, far_future, open, run};

/// A 43-character token shaped like the client's (`deviceId()`), distinct per label.
fn token(label: &str) -> String {
    let mut bytes = [0u8; 32];
    for (i, b) in label.bytes().cycle().take(32).enumerate() {
        bytes[i] = b.wrapping_add(i as u8).wrapping_mul(31);
    }
    URL_SAFE_NO_PAD.encode(bytes)
}

fn invite(db: &mut Connection, owner: &str) -> String {
    run(
        db,
        Some(owner),
        json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 10}),
    )
    .unwrap()["invite"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn web_client_device_id_ban_refuses_the_same_device_and_no_other() {
    let mut db = open();
    let boot = accounts::bootstrap(&mut db).unwrap()["invite"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner = token("owner-session");
    run(
        &mut db,
        None,
        json!({"op": "join", "invite": boot, "join_secret": owner, "display_name": "Owner"}),
    )
    .unwrap();

    let device = token("device-one");
    let other_device = token("device-two");
    assert_eq!(device.len(), 43);
    assert_ne!(device, other_device);

    let first = invite(&mut db, &owner);
    let joined = run(
        &mut db,
        None,
        json!({"op": "join", "invite": first, "join_secret": token("guest-secret-1"),
               "display_name": "Guest", "device_id": device}),
    )
    .unwrap();
    let member = joined["member_id"].as_i64().unwrap();

    run(
        &mut db,
        Some(&owner),
        json!({"op": "ban_member", "member_id": member, "reason": "device ban check"}),
    )
    .unwrap();

    // The same device with a fresh invite, a fresh secret and another name.
    let fresh = invite(&mut db, &owner);
    assert_eq!(
        denied(run(
            &mut db,
            None,
            json!({"op": "join", "invite": fresh, "join_secret": token("guest-secret-2"),
                   "display_name": "Someone else", "device_id": device}),
        )),
        Denied::Banned
    );
    // Another device with that same invite is let in.
    run(
        &mut db,
        None,
        json!({"op": "join", "invite": fresh, "join_secret": token("guest-secret-3"),
               "display_name": "Bystander", "device_id": other_device}),
    )
    .unwrap();
    // An older client that sends no device id is not matched by the ban.
    run(
        &mut db,
        None,
        json!({"op": "join", "invite": fresh, "join_secret": token("guest-secret-4"),
               "display_name": "Old client"}),
    )
    .unwrap();

    // The ban stays matched until it is lifted.
    run(&mut db, Some(&owner), json!({"op": "unban_member", "member_id": member})).unwrap();
    run(
        &mut db,
        None,
        json!({"op": "join", "invite": fresh, "join_secret": token("guest-secret-5"),
               "display_name": "Guest again", "device_id": device}),
    )
    .unwrap();
}

#[test]
fn device_id_must_be_a_base64url_token() {
    let mut db = open();
    let boot = accounts::bootstrap(&mut db).unwrap()["invite"]
        .as_str()
        .unwrap()
        .to_owned();
    // Standard base64 with padding is not what the client sends and is refused,
    // as is a token shorter than 16 characters.
    for bad in ["abc+def/ghi=jklmnopqrstuvwxyz0123456789", "short"] {
        assert_eq!(
            denied(run(
                &mut db,
                None,
                json!({"op": "join", "invite": boot, "join_secret": token("secret"),
                       "display_name": "Guest", "device_id": bad}),
            )),
            Denied::InvalidInput("device_id")
        );
    }
}
