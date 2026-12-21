use std::{net::SocketAddr, path::Path, time::Duration};

use anyhow::{Context, Result};
use noise_relay::{
    accounts,
    cross_dm::{self, Denied, RouteRole, SignedDmRoute},
    history,
    identity::{self, Fingerprint},
    invite, product,
    transport::NativeTransport,
    web::WebConfig,
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::time::timeout;

const NOW: i64 = 1_750_000_000;
const ORIGIN_A: &str = "https://alpha.example";
const ORIGIN_B: &str = "https://beta.example";
const WAIT: Duration = Duration::from_secs(10);

struct PersonKey {
    pair: Ed25519KeyPair,
    public_key: [u8; 32],
}

impl PersonKey {
    fn from_seed(byte: u8) -> Self {
        let seed = [byte; 32];
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).expect("32-byte Ed25519 seed");
        let public_key: [u8; 32] = pair
            .public_key()
            .as_ref()
            .try_into()
            .expect("32-byte Ed25519 public key");
        Self { pair, public_key }
    }

    fn public_key_b64(&self) -> String {
        cross_dm::encode_b64(&self.public_key)
    }

    fn sign_b64(&self, msg: &[u8]) -> String {
        cross_dm::encode_b64(self.pair.sign(msg).as_ref())
    }
}

struct TestHost {
    pin: Fingerprint,
    origin: String,
    db: Connection,
    owner_session: String,
}

impl TestHost {
    fn new(pin_byte: u8, origin: &str) -> Self {
        let pin = [pin_byte; 32];
        let mut db = Connection::open_in_memory().unwrap();
        accounts::schema(&db).unwrap();
        history::schema(&db).unwrap();
        cross_dm::schema(&db).unwrap();
        let boot = accounts::bootstrap(&mut db).unwrap();
        let owner_session = secret(&format!("owner-{pin_byte}"));
        let joined = run_account(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": owner_session,
                "display_name": "Host",
            }),
        )
        .unwrap();
        assert_eq!(joined["rank"], "owner");
        Self {
            pin,
            origin: origin.to_owned(),
            db,
            owner_session,
        }
    }

    fn add_member(&mut self, tag: &str, display_name: &str) -> (i64, String) {
        let inv = run_account(
            &mut self.db,
            Some(&self.owner_session),
            json!({
                "op": "create_invite",
                "expires_at": far_future(),
                "max_uses": 1,
            }),
        )
        .unwrap();
        let session = secret(tag);
        let joined = run_account(
            &mut self.db,
            None,
            json!({
                "op": "join",
                "invite": inv["invite"],
                "join_secret": session,
                "display_name": display_name,
            }),
        )
        .unwrap();
        (joined["member_id"].as_i64().unwrap(), session)
    }

    fn open_dm(&mut self, session: &str, peer_id: i64) -> i64 {
        let dm = run_account(
            &mut self.db,
            Some(session),
            json!({"op": "open_dm", "member_id": peer_id}),
        )
        .unwrap();
        dm["channel_id"].as_i64().unwrap()
    }

    fn send_dm(&mut self, session: &str, channel_id: i64, client_msg_id: &str, body: &str) -> Value {
        run_history(
            &mut self.db,
            Some(session),
            json!({
                "op": "send_message",
                "channel_id": channel_id,
                "client_message_id": client_msg_id,
                "body": body,
            }),
        )
        .unwrap()
    }

    fn bind_person(
        &mut self,
        member_id: i64,
        key: &PersonKey,
        replace: bool,
        now: i64,
    ) -> Result<cross_dm::IdentityProof> {
        let chal =
            cross_dm::issue_challenge_at(&mut self.db, member_id, &self.pin, &self.origin, now)?;
        let chal_bytes = cross_dm::decode_b64_32(&chal.challenge, "challenge")?;
        let msg = cross_dm::binding_signing_bytes(
            &self.pin,
            &self.origin,
            member_id,
            &key.public_key,
            &chal_bytes,
            now,
        );
        let sig = key.sign_b64(&msg);
        cross_dm::bind_identity_at(
            &mut self.db,
            member_id,
            &self.pin,
            &self.origin,
            &key.public_key_b64(),
            &chal.challenge,
            now,
            &sig,
            replace,
            now,
        )
    }
}

fn far_future() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3600
}

fn secret(tag: &str) -> String {
    format!("{tag:-<16}{}", "s".repeat(40))
}

fn run_account(db: &mut Connection, session: Option<&str>, cmd: Value) -> Result<Value> {
    let command: accounts::Command = serde_json::from_value(cmd)?;
    accounts::execute(db, session, command)
}

fn run_history(db: &mut Connection, session: Option<&str>, cmd: Value) -> Result<Value> {
    let command: history::Command = serde_json::from_value(cmd)?;
    history::execute(db, session, command)
}

fn run_cross_dm(
    db: &mut Connection,
    session: Option<&str>,
    pin: &Fingerprint,
    approved_origin: Option<&str>,
    cmd: Value,
    now: i64,
) -> Result<Value> {
    let command: cross_dm::Command = serde_json::from_value(cmd)?;
    cross_dm::execute_at(db, session, pin, approved_origin, command, now).map(|o| o.value)
}

fn denied<T: std::fmt::Debug>(res: Result<T>) -> Denied {
    res.expect_err("expected cross_dm::Denied")
        .downcast::<Denied>()
        .expect("error must be cross_dm::Denied")
}

#[test]
fn identity_binding_matches_same_person_across_hosts_ignoring_names_and_ids() {
    let mut host_a = TestHost::new(0xAA, ORIGIN_A);
    let mut host_b = TestHost::new(0xBB, ORIGIN_B);

    let (alice_a, _) = host_a.add_member("a-alice", "Alice");
    let (bob_a, _) = host_a.add_member("a-bob", "Bob");

    let (bob_b, _) = host_b.add_member("b-bob", "Robert");
    let (mallory_b, _) = host_b.add_member("b-mallory", "Alice");
    let (alice_b, _) = host_b.add_member("b-alice", "ally-alt");
    assert_ne!(alice_a, alice_b);
    assert_ne!(bob_a, bob_b);

    let alice_key = PersonKey::from_seed(1);
    let bob_key = PersonKey::from_seed(2);
    let mallory_key = PersonKey::from_seed(3);

    let proof_alice_a = host_a.bind_person(alice_a, &alice_key, false, NOW).unwrap();
    let proof_bob_a = host_a.bind_person(bob_a, &bob_key, false, NOW).unwrap();
    let proof_alice_b = host_b.bind_person(alice_b, &alice_key, false, NOW).unwrap();
    let proof_bob_b = host_b.bind_person(bob_b, &bob_key, false, NOW).unwrap();
    let proof_mallory_b = host_b
        .bind_person(mallory_b, &mallory_key, false, NOW)
        .unwrap();

    let alice_match = cross_dm::verify_cross_server_match(
        &proof_alice_a,
        &host_a.pin,
        Some(ORIGIN_A),
        &proof_alice_b,
        &host_b.pin,
        Some(ORIGIN_B),
    )
    .unwrap();
    assert_eq!(alice_match.member_a, alice_a);
    assert_eq!(alice_match.member_b, alice_b);
    assert_eq!(
        alice_match.fingerprint,
        cross_dm::identity_fingerprint_hex(&alice_key.public_key)
    );

    let bob_match = cross_dm::verify_cross_server_match(
        &proof_bob_a,
        &host_a.pin,
        Some(ORIGIN_A),
        &proof_bob_b,
        &host_b.pin,
        Some(ORIGIN_B),
    )
    .unwrap();
    assert_eq!(bob_match.member_a, bob_a);
    assert_eq!(bob_match.member_b, bob_b);

    // Lookalike display name "Alice" (Mallory) fails cryptographic match.
    assert_eq!(
        denied(cross_dm::verify_cross_server_match(
            &proof_alice_a,
            &host_a.pin,
            Some(ORIGIN_A),
            &proof_mallory_b,
            &host_b.pin,
            Some(ORIGIN_B),
        )),
        Denied::Conflict("identity_mismatch")
    );

    let (pair_ab, _, _) =
        cross_dm::derive_pair_id(&alice_key.public_key, &bob_key.public_key).unwrap();
    let (pair_ba, _, _) =
        cross_dm::derive_pair_id(&bob_key.public_key, &alice_key.public_key).unwrap();
    let (pair_mb, _, _) =
        cross_dm::derive_pair_id(&mallory_key.public_key, &bob_key.public_key).unwrap();
    assert_eq!(pair_ab, pair_ba);
    assert_ne!(pair_ab, pair_mb);
}

#[test]
fn identity_binding_rejects_origin_relay_native_bypass_replay_and_duplicate_holders() {
    let mut host_a = TestHost::new(0x11, ORIGIN_A);
    let mut host_b = TestHost::new(0x22, ORIGIN_B);

    let (alice_a, alice_sess_a) = host_a.add_member("a-alice", "Alice");
    let (bob_a, _) = host_a.add_member("a-bob", "Bob");
    let (mallory_b, _) = host_b.add_member("b-mallory", "Alice");

    let alice_key = PersonKey::from_seed(10);
    let alice_key_2 = PersonKey::from_seed(11);

    // Native / headerless requests (approved_origin == None) cannot issue or bind challenges.
    assert_eq!(
        denied(run_cross_dm(
            &mut host_a.db,
            Some(&alice_sess_a),
            &host_a.pin,
            None,
            json!({"op": "identity_challenge"}),
            NOW,
        )),
        Denied::Conflict("web_origin_required")
    );

    // Relayed challenge guard: challenge issued for ORIGIN_A cannot be bound with ORIGIN_B.
    let chal_a =
        cross_dm::issue_challenge_at(&mut host_a.db, alice_a, &host_a.pin, ORIGIN_A, NOW).unwrap();
    let chal_a_bytes = cross_dm::decode_b64_32(&chal_a.challenge, "challenge").unwrap();
    let sig_wrong_origin = alice_key.sign_b64(&cross_dm::binding_signing_bytes(
        &host_a.pin,
        ORIGIN_B,
        alice_a,
        &alice_key.public_key,
        &chal_a_bytes,
        NOW,
    ));
    assert_eq!(
        denied(run_cross_dm(
            &mut host_a.db,
            Some(&alice_sess_a),
            &host_a.pin,
            Some(ORIGIN_A),
            json!({
                "op": "bind_identity",
                "public_key": alice_key.public_key_b64(),
                "origin": ORIGIN_B,
                "challenge": chal_a.challenge,
                "issued_at": NOW,
                "signature": sig_wrong_origin,
            }),
            NOW,
        )),
        Denied::InvalidInput("origin")
    );
    // Even if claimed origin matches ORIGIN_A, a signature over ORIGIN_B fails signature check.
    assert_eq!(
        denied(run_cross_dm(
            &mut host_a.db,
            Some(&alice_sess_a),
            &host_a.pin,
            Some(ORIGIN_A),
            json!({
                "op": "bind_identity",
                "public_key": alice_key.public_key_b64(),
                "origin": ORIGIN_A,
                "challenge": chal_a.challenge,
                "issued_at": NOW,
                "signature": sig_wrong_origin,
            }),
            NOW,
        )),
        Denied::InvalidInput("signature")
    );

    // Non-normalized origin is rejected.
    assert_eq!(
        denied(cross_dm::issue_challenge_at(
            &mut host_a.db,
            alice_a,
            &host_a.pin,
            "https://ALPHA.example:443",
            NOW,
        )),
        Denied::InvalidInput("origin")
    );

    let proof_a = host_a.bind_person(alice_a, &alice_key, false, NOW).unwrap();

    // Proof bound to ORIGIN_A / pin_A fails verification for ORIGIN_B or pin_B or bob_a.
    assert_eq!(
        denied(cross_dm::verify_binding_proof(
            &proof_a,
            &host_a.pin,
            Some(ORIGIN_B),
            alice_a,
        )),
        Denied::InvalidInput("origin")
    );
    assert_eq!(
        denied(cross_dm::verify_binding_proof(
            &proof_a,
            &host_b.pin,
            Some(ORIGIN_A),
            alice_a,
        )),
        Denied::InvalidInput("server_pin")
    );
    assert_eq!(
        denied(cross_dm::verify_binding_proof(
            &proof_a,
            &host_a.pin,
            Some(ORIGIN_A),
            bob_a,
        )),
        Denied::InvalidInput("member_id")
    );

    // Reusing consumed challenge fails.
    assert_eq!(
        denied(cross_dm::bind_identity_at(
            &mut host_a.db,
            alice_a,
            &host_a.pin,
            ORIGIN_A,
            &proof_a.public_key,
            &proof_a.challenge,
            proof_a.issued_at,
            &proof_a.signature,
            false,
            NOW,
        )),
        Denied::InvalidInput("challenge")
    );

    // Expired challenge fails at exact cutoff.
    let exp_chal =
        cross_dm::issue_challenge_at(&mut host_b.db, mallory_b, &host_b.pin, ORIGIN_B, NOW)
            .unwrap();
    let exp_bytes = cross_dm::decode_b64_32(&exp_chal.challenge, "challenge").unwrap();
    let at_expiry = exp_chal.expires_at;
    let sig_exp = alice_key.sign_b64(&cross_dm::binding_signing_bytes(
        &host_b.pin,
        ORIGIN_B,
        mallory_b,
        &alice_key.public_key,
        &exp_bytes,
        at_expiry,
    ));
    assert_eq!(
        denied(cross_dm::bind_identity_at(
            &mut host_b.db,
            mallory_b,
            &host_b.pin,
            ORIGIN_B,
            &alice_key.public_key_b64(),
            &exp_chal.challenge,
            at_expiry,
            &sig_exp,
            false,
            at_expiry,
        )),
        Denied::InvalidInput("challenge")
    );

    // Second active member on same host cannot bind Alice's key.
    assert_eq!(
        denied(host_a.bind_person(bob_a, &alice_key, false, NOW + 1)),
        Denied::Conflict("identity_key_in_use")
    );

    // Same member re-binding same key succeeds; rotating requires replace=true.
    host_a.bind_person(alice_a, &alice_key, false, NOW + 2).unwrap();
    assert_eq!(
        denied(host_a.bind_person(alice_a, &alice_key_2, false, NOW + 3)),
        Denied::Conflict("identity_already_bound")
    );
    let rotated = host_a.bind_person(alice_a, &alice_key_2, true, NOW + 4).unwrap();
    assert_eq!(rotated.public_key, alice_key_2.public_key_b64());
}

#[test]
fn home_only_proposals_peer_proof_scoping_and_zero_history_leak() {
    let mut host_a = TestHost::new(0xA1, ORIGIN_A);
    let mut host_b = TestHost::new(0xB2, ORIGIN_B);

    let (alice_a, alice_sess_a) = host_a.add_member("a-alice", "Alice");
    let (bob_a, bob_sess_a) = host_a.add_member("a-bob", "Bob");
    let (_eve_a, eve_sess_a) = host_a.add_member("a-eve", "Eve");
    let (alice_b, alice_sess_b) = host_b.add_member("b-alice", "Ally");
    let (bob_b, bob_sess_b) = host_b.add_member("b-bob", "Robert");

    let dm_a = host_a.open_dm(&alice_sess_a, bob_a);
    let dm_b = host_b.open_dm(&alice_sess_b, bob_b);

    // Genuine reciprocal ordinary DM exchange on both servers before linking.
    host_a.send_dm(&alice_sess_a, dm_a, "msg-a-1", "Old message on A");
    host_a.send_dm(&bob_sess_a, dm_a, "msg-a-2", "Old reply on A");
    host_b.send_dm(&bob_sess_b, dm_b, "msg-b-1", "Old private message on B");
    host_b.send_dm(&alice_sess_b, dm_b, "msg-b-2", "Old private reply on B");

    let alice_key = PersonKey::from_seed(21);
    let bob_key = PersonKey::from_seed(22);
    host_a.bind_person(alice_a, &alice_key, false, NOW).unwrap();
    host_a.bind_person(bob_a, &bob_key, false, NOW).unwrap();
    host_b.bind_person(alice_b, &alice_key, false, NOW).unwrap();
    host_b.bind_person(bob_b, &bob_key, false, NOW).unwrap();

    // Peer proof is ONLY returned to authorized DM participants (never owner or Eve or #general).
    assert_eq!(
        denied(run_cross_dm(
            &mut host_a.db,
            Some(&eve_sess_a),
            &host_a.pin,
            None,
            json!({"op": "peer_identity", "channel_id": dm_a}),
            NOW,
        )),
        Denied::NotFound
    );
    assert_eq!(
        denied(run_cross_dm(
            &mut host_a.db,
            Some(&host_a.owner_session.clone()),
            &host_a.pin,
            None,
            json!({"op": "peer_identity", "channel_id": dm_a}),
            NOW,
        )),
        Denied::NotFound
    );
    assert_eq!(
        denied(run_cross_dm(
            &mut host_a.db,
            Some(&alice_sess_a),
            &host_a.pin,
            None,
            json!({"op": "peer_identity", "channel_id": accounts::GENERAL_TEXT}),
            NOW,
        )),
        Denied::NotFound
    );
    let peer_view = run_cross_dm(
        &mut host_a.db,
        Some(&alice_sess_a),
        &host_a.pin,
        None,
        json!({"op": "peer_identity", "channel_id": dm_a}),
        NOW,
    )
    .unwrap();
    assert_eq!(peer_view["peer_id"], bob_a);
    assert_eq!(peer_view["identity"]["public_key"], bob_key.public_key_b64());

    let (pair_id, _, _) =
        cross_dm::derive_pair_id(&alice_key.public_key, &bob_key.public_key).unwrap();
    let pin_a_hex = invite::format_pin(&host_a.pin);
    let route_bytes = cross_dm::route_signing_bytes(&pair_id, &host_a.pin, dm_a, 1);
    let alice_sig = alice_key.sign_b64(&route_bytes);
    let bob_sig = bob_key.sign_b64(&route_bytes);

    // Proposals are ONLY allowed on the chosen canonical home server.
    assert_eq!(
        denied(cross_dm::propose_route_at(
            &mut host_b.db,
            alice_b,
            dm_b,
            &host_b.pin,
            &pin_a_hex,
            dm_a,
            1,
            &alice_sig,
            NOW,
        )),
        Denied::Conflict("proposal_must_be_on_home")
    );
    // Proposal with mismatched canonical_channel_id on Home A is rejected.
    assert_eq!(
        denied(cross_dm::propose_route_at(
            &mut host_a.db,
            alice_a,
            dm_a,
            &host_a.pin,
            &pin_a_hex,
            dm_a + 99,
            1,
            &alice_sig,
            NOW,
        )),
        Denied::InvalidInput("canonical_channel_id")
    );

    // Home A proposal -> Bob counter-signs -> co-signed route applies to Secondary B.
    cross_dm::propose_route_at(
        &mut host_a.db,
        alice_a,
        dm_a,
        &host_a.pin,
        &pin_a_hex,
        dm_a,
        1,
        &alice_sig,
        NOW,
    )
    .unwrap();
    assert_eq!(
        denied(cross_dm::accept_route_at(
            &mut host_a.db,
            alice_a,
            dm_a,
            &host_a.pin,
            &alice_sig,
            NOW + 1,
        )),
        Denied::Conflict("cannot_self_accept")
    );
    let status_a = cross_dm::accept_route_at(
        &mut host_a.db,
        bob_a,
        dm_a,
        &host_a.pin,
        &bob_sig,
        NOW + 2,
    )
    .unwrap();
    assert_eq!(status_a.role, RouteRole::Canonical);
    let signed_route: SignedDmRoute = status_a.active_route.clone().unwrap();

    let status_b = cross_dm::apply_signed_route_at(
        &mut host_b.db,
        alice_b,
        dm_b,
        &host_b.pin,
        &signed_route,
        NOW + 3,
    )
    .unwrap();
    assert_eq!(status_b.role, RouteRole::Redirect);
    assert!(!status_b.deduplicated);

    // Exact retry on B is idempotent.
    let retry_b = cross_dm::apply_signed_route_at(
        &mut host_b.db,
        bob_b,
        dm_b,
        &host_b.pin,
        &signed_route,
        NOW + 4,
    )
    .unwrap();
    assert!(retry_b.deduplicated);

    // Send guard blocks B, allows A; pre-existing history stays isolated & readable.
    cross_dm::check_dm_send_allowed(&host_a.db, dm_a, &host_a.pin).unwrap();
    assert_eq!(
        denied(cross_dm::check_dm_send_allowed(&host_b.db, dm_b, &host_b.pin)),
        Denied::DmRedirected {
            canonical_server_pin: pin_a_hex,
            canonical_channel_id: dm_a,
            epoch: 1,
            pair_id: signed_route.pair_id.clone(),
        }
    );
    let sync_b = run_history(
        &mut host_b.db,
        Some(&alice_sess_b),
        json!({"op": "sync", "channel_id": dm_b}),
    )
    .unwrap();
    assert_eq!(sync_b["messages"].as_array().unwrap().len(), 2);
    assert_eq!(sync_b["messages"][0]["body"], "Old private message on B");
    let sync_a = run_history(
        &mut host_a.db,
        Some(&bob_sess_a),
        json!({"op": "sync", "channel_id": dm_a}),
    )
    .unwrap();
    assert_eq!(sync_a["messages"].as_array().unwrap().len(), 2);
    assert_eq!(sync_a["messages"][0]["body"], "Old message on A");
}

#[test]
fn reciprocal_contact_gate_blocks_empty_one_way_system_rows_prevents_side_channels_and_persists_expiry() {
    let mut host_a = TestHost::new(0xC1, ORIGIN_A);
    let mut host_b = TestHost::new(0xC2, ORIGIN_B);

    let (alice_a, alice_sess_a) = host_a.add_member("a-alice", "Alice");
    let (bound_peer_a, bound_sess_a) = host_a.add_member("a-bound", "BoundPeer");
    let (unbound_peer_a, _) = host_a.add_member("a-unbound", "UnboundPeer");

    let (alice_b, alice_sess_b) = host_b.add_member("b-alice", "Alice");
    let (bound_peer_b, bound_sess_b) = host_b.add_member("b-bound", "BoundPeer");

    let dm_bound_a = host_a.open_dm(&alice_sess_a, bound_peer_a);
    let dm_unbound_a = host_a.open_dm(&alice_sess_a, unbound_peer_a);
    let dm_bound_b = host_b.open_dm(&alice_sess_b, bound_peer_b);

    let alice_key = PersonKey::from_seed(61);
    let peer_key = PersonKey::from_seed(62);
    host_a.bind_person(alice_a, &alice_key, false, NOW).unwrap();
    host_a.bind_person(bound_peer_a, &peer_key, false, NOW).unwrap();
    host_b.bind_person(alice_b, &alice_key, false, NOW).unwrap();
    host_b.bind_person(bound_peer_b, &peer_key, false, NOW).unwrap();

    // 1. Empty DM: responses/errors MUST be identical whether peer bound an ID or NOT (no side channel).
    let pi_bound = run_cross_dm(
        &mut host_a.db,
        Some(&alice_sess_a),
        &host_a.pin,
        None,
        json!({"op": "peer_identity", "channel_id": dm_bound_a}),
        NOW,
    )
    .unwrap();
    let pi_unbound = run_cross_dm(
        &mut host_a.db,
        Some(&alice_sess_a),
        &host_a.pin,
        None,
        json!({"op": "peer_identity", "channel_id": dm_unbound_a}),
        NOW,
    )
    .unwrap();
    assert_eq!(pi_bound["reciprocal_contact"], false);
    assert_eq!(pi_unbound["reciprocal_contact"], false);
    assert_eq!(pi_bound["identity"], Value::Null);
    assert_eq!(pi_unbound["identity"], Value::Null);
    assert_eq!(pi_bound["pair_id"], Value::Null);
    assert_eq!(pi_unbound["pair_id"], Value::Null);

    let gr_bound = run_cross_dm(
        &mut host_a.db,
        Some(&alice_sess_a),
        &host_a.pin,
        None,
        json!({"op": "get_route", "channel_id": dm_bound_a}),
        NOW,
    )
    .unwrap();
    let gr_unbound = run_cross_dm(
        &mut host_a.db,
        Some(&alice_sess_a),
        &host_a.pin,
        None,
        json!({"op": "get_route", "channel_id": dm_unbound_a}),
        NOW,
    )
    .unwrap();
    assert_eq!(gr_bound["reciprocal_contact"], false);
    assert_eq!(gr_bound["role"], "local");
    assert_eq!(gr_bound["last_epoch"], 0);
    assert_eq!(gr_bound["active_route"], Value::Null);
    assert_eq!(gr_bound["pending_proposal"], Value::Null);
    assert_eq!(gr_unbound["reciprocal_contact"], false);
    assert_eq!(gr_unbound["last_epoch"], 0);

    let (pair_id, key_lo, key_hi) =
        cross_dm::derive_pair_id(&alice_key.public_key, &peer_key.public_key).unwrap();
    let (lo_k, hi_k) = if alice_key.public_key == key_lo {
        (&alice_key, &peer_key)
    } else {
        (&peer_key, &alice_key)
    };
    let pin_a_hex = invite::format_pin(&host_a.pin);
    let route_bytes = cross_dm::route_signing_bytes(&pair_id, &host_a.pin, dm_bound_a, 1);
    let signed_route = SignedDmRoute {
        pair_id: invite::format_pin(&pair_id),
        key_lo: cross_dm::encode_b64(&key_lo),
        key_hi: cross_dm::encode_b64(&key_hi),
        canonical_server_pin: pin_a_hex.clone(),
        canonical_channel_id: dm_bound_a,
        epoch: 1,
        sig_lo: lo_k.sign_b64(&route_bytes),
        sig_hi: hi_k.sign_b64(&route_bytes),
    };

    // Propose, accept, decline, apply ALL fail identically with conflict:reciprocal_contact_required
    // on both bound and unbound empty DMs.
    for dm_ch in [dm_bound_a, dm_unbound_a] {
        assert_eq!(
            denied(run_cross_dm(
                &mut host_a.db,
                Some(&alice_sess_a),
                &host_a.pin,
                None,
                json!({
                    "op": "propose_route",
                    "channel_id": dm_ch,
                    "canonical_server_pin": pin_a_hex,
                    "canonical_channel_id": dm_ch,
                    "epoch": 1,
                    "signature": alice_key.sign_b64(&route_bytes),
                }),
                NOW,
            )),
            Denied::Conflict("reciprocal_contact_required")
        );
        assert_eq!(
            denied(run_cross_dm(
                &mut host_a.db,
                Some(&alice_sess_a),
                &host_a.pin,
                None,
                json!({
                    "op": "accept_route",
                    "channel_id": dm_ch,
                    "signature": alice_key.sign_b64(&route_bytes),
                }),
                NOW,
            )),
            Denied::Conflict("reciprocal_contact_required")
        );
        assert_eq!(
            denied(run_cross_dm(
                &mut host_a.db,
                Some(&alice_sess_a),
                &host_a.pin,
                None,
                json!({"op": "decline_route", "channel_id": dm_ch}),
                NOW,
            )),
            Denied::Conflict("reciprocal_contact_required")
        );
        assert_eq!(
            denied(run_cross_dm(
                &mut host_a.db,
                Some(&alice_sess_a),
                &host_a.pin,
                None,
                json!({
                    "op": "apply_route",
                    "channel_id": dm_ch,
                    "route": signed_route,
                }),
                NOW,
            )),
            Denied::Conflict("reciprocal_contact_required")
        );
    }

    // 2. System rows / voice invites (kind IS NOT NULL) from BOTH sides do NOT qualify!
    host_a.db.execute(
        "INSERT INTO history_messages (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms, kind, meta)
         VALUES (?1, 1, ?2, 'vi-1', 'h1', 'invite', 6, ?4, 'voice_invite', '{}'),
                (?1, 2, ?3, 'vi-2', 'h2', 'invite', 6, ?4, 'voice_invite', '{}')",
        rusqlite::params![dm_bound_a, alice_a, bound_peer_a, NOW * 1000],
    ).unwrap();
    host_a.db.execute(
        "INSERT OR REPLACE INTO history_channel_state (channel_id, next_seq, next_change_seq, compacted_change_seq)
         VALUES (?1, 3, 1, 0)",
        [dm_bound_a],
    ).unwrap();
    // Re-running schema backfill must NOT qualify system rows either!
    cross_dm::schema(&host_a.db).unwrap();
    assert!(!cross_dm::is_reciprocal_dm_contact(&host_a.db, dm_bound_a).unwrap());

    // 3. One-way ordinary DM still does NOT qualify!
    host_a.send_dm(&alice_sess_a, dm_bound_a, "oneway-1", "Hi from Alice only");
    assert!(!cross_dm::is_reciprocal_dm_contact(&host_a.db, dm_bound_a).unwrap());
    let pi_oneway = run_cross_dm(
        &mut host_a.db,
        Some(&alice_sess_a),
        &host_a.pin,
        None,
        json!({"op": "peer_identity", "channel_id": dm_bound_a}),
        NOW,
    )
    .unwrap();
    assert_eq!(pi_oneway["reciprocal_contact"], false);
    assert_eq!(pi_oneway["identity"], Value::Null);

    // 4. Genuine reply from peer unlocks qualification on A; repeat on B.
    host_a.send_dm(&bound_sess_a, dm_bound_a, "reply-1", "Hi back from peer");
    assert!(cross_dm::is_reciprocal_dm_contact(&host_a.db, dm_bound_a).unwrap());
    let pi_ok = run_cross_dm(
        &mut host_a.db,
        Some(&alice_sess_a),
        &host_a.pin,
        None,
        json!({"op": "peer_identity", "channel_id": dm_bound_a}),
        NOW,
    )
    .unwrap();
    assert_eq!(pi_ok["reciprocal_contact"], true);
    assert_eq!(pi_ok["identity"]["public_key"], peer_key.public_key_b64());

    // Host B: cannot apply route until genuine two-way exchange on Host B too!
    assert_eq!(
        denied(cross_dm::apply_signed_route_at(
            &mut host_b.db,
            alice_b,
            dm_bound_b,
            &host_b.pin,
            &signed_route,
            NOW,
        )),
        Denied::Conflict("reciprocal_contact_required")
    );
    host_b.send_dm(&alice_sess_b, dm_bound_b, "b-1", "Hello on B");
    host_b.send_dm(&bound_sess_b, dm_bound_b, "b-2", "Reply on B");
    cross_dm::apply_signed_route_at(
        &mut host_b.db,
        alice_b,
        dm_bound_b,
        &host_b.pin,
        &signed_route,
        NOW + 1,
    )
    .unwrap();
    assert!(cross_dm::check_dm_send_allowed(&host_b.db, dm_bound_b, &host_b.pin).is_err());

    // 5. History expiry / deletion NEVER revokes reciprocal qualification or reopens secondary sends!
    host_b.db.execute(
        "UPDATE history_messages SET created_at_ms = 1000 WHERE channel_id = ?1",
        [dm_bound_b],
    ).unwrap();
    history::configure(
        &mut host_b.db,
        history::ConfigUpdate {
            retention_secs: Some(Some(60)),
            ..Default::default()
        },
    )
    .unwrap();
    let remaining: i64 = host_b
        .db
        .query_row(
            "SELECT COUNT(*) FROM history_messages WHERE channel_id = ?1",
            [dm_bound_b],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0, "all DM history should be expired");
    assert!(cross_dm::is_reciprocal_dm_contact(&host_b.db, dm_bound_b).unwrap());
    assert!(
        cross_dm::check_dm_send_allowed(&host_b.db, dm_bound_b, &host_b.pin).is_err(),
        "secondary redirect must stay active after history expires"
    );
}

#[test]
fn account_recreation_key_rotation_and_pair_mismatch_never_relink_or_replay() {
    let mut host_a = TestHost::new(0x31, ORIGIN_A);
    let mut host_b = TestHost::new(0x32, ORIGIN_B);

    let (alice_a, alice_sess_a) = host_a.add_member("a-alice", "Alice");
    let (bob_a, bob_sess_a) = host_a.add_member("a-bob", "Bob");
    let (carol_b, carol_sess_b) = host_b.add_member("b-carol", "Carol");
    let (alice_b, alice_sess_b) = host_b.add_member("b-alice", "Alice");
    let (bob_b, bob_sess_b) = host_b.add_member("b-bob", "Bob");

    let dm_a = host_a.open_dm(&alice_sess_a, bob_a);
    let dm_b = host_b.open_dm(&alice_sess_b, bob_b);
    let dm_carol_bob_b = host_b.open_dm(&carol_sess_b, bob_b);

    // Reciprocal ordinary DM messages so pairs qualify.
    host_a.send_dm(&alice_sess_a, dm_a, "ab-a-1", "hi");
    host_a.send_dm(&bob_sess_a, dm_a, "ab-a-2", "hey");
    host_b.send_dm(&alice_sess_b, dm_b, "ab-b-1", "hi");
    host_b.send_dm(&bob_sess_b, dm_b, "ab-b-2", "hey");
    host_b.send_dm(&carol_sess_b, dm_carol_bob_b, "cb-b-1", "hi");
    host_b.send_dm(&bob_sess_b, dm_carol_bob_b, "cb-b-2", "hey");

    let alice_key = PersonKey::from_seed(31);
    let bob_key = PersonKey::from_seed(32);
    let carol_key = PersonKey::from_seed(33);
    host_a.bind_person(alice_a, &alice_key, false, NOW).unwrap();
    host_a.bind_person(bob_a, &bob_key, false, NOW).unwrap();
    host_b.bind_person(alice_b, &alice_key, false, NOW).unwrap();
    host_b.bind_person(bob_b, &bob_key, false, NOW).unwrap();
    host_b.bind_person(carol_b, &carol_key, false, NOW).unwrap();

    let (pair_ab, _, _) =
        cross_dm::derive_pair_id(&alice_key.public_key, &bob_key.public_key).unwrap();
    let pin_a_hex = invite::format_pin(&host_a.pin);
    let msg1 = cross_dm::route_signing_bytes(&pair_ab, &host_a.pin, dm_a, 1);
    cross_dm::propose_route_at(
        &mut host_a.db,
        alice_a,
        dm_a,
        &host_a.pin,
        &pin_a_hex,
        dm_a,
        1,
        &alice_key.sign_b64(&msg1),
        NOW,
    )
    .unwrap();
    let route_v1 = cross_dm::accept_route_at(
        &mut host_a.db,
        bob_a,
        dm_a,
        &host_a.pin,
        &bob_key.sign_b64(&msg1),
        NOW + 1,
    )
    .unwrap()
    .active_route
    .unwrap();

    // Refuses applying (Alice, Bob)'s route onto (Carol, Bob)'s DM channel!
    assert_eq!(
        denied(cross_dm::apply_signed_route_at(
            &mut host_b.db,
            bob_b,
            dm_carol_bob_b,
            &host_b.pin,
            &route_v1,
            NOW + 2,
        )),
        Denied::Conflict("identity_mismatch")
    );

    // Apply on Secondary B, then kick Alice on Secondary B (moderation revokes identity & clears route).
    cross_dm::apply_signed_route_at(&mut host_b.db, alice_b, dm_b, &host_b.pin, &route_v1, NOW + 3)
        .unwrap();
    assert!(cross_dm::check_dm_send_allowed(&host_b.db, dm_b, &host_b.pin).is_err());

    let owner_b = host_b.owner_session.clone();
    run_account(
        &mut host_b.db,
        Some(&owner_b),
        json!({"op": "kick_member", "member_id": alice_b}),
    )
    .unwrap();
    assert!(cross_dm::get_member_identity(&host_b.db, alice_b).unwrap().is_none());
    cross_dm::check_dm_send_allowed(&host_b.db, dm_b, &host_b.pin).unwrap();

    // Alice recreates her account on Secondary B with a brand-new member_id & new DM channel,
    // and binds the exact same Ed25519 key.
    let (alice_b_new, alice_sess_b_new) = host_b.add_member("b-alice-recreated", "Alice");
    assert_ne!(alice_b_new, alice_b);
    host_b
        .bind_person(alice_b_new, &alice_key, false, NOW + 10)
        .unwrap();
    let dm_b_new = host_b.open_dm(&alice_sess_b_new, bob_b);
    assert_ne!(dm_b_new, dm_b);

    // Before reciprocal messages on recreated account's DM: unqualified, last_epoch hidden (0), no side channel!
    let status_unqual =
        cross_dm::get_dm_route_at(&host_b.db, alice_b_new, dm_b_new, &host_b.pin, NOW + 11)
            .unwrap();
    assert!(!status_unqual.reciprocal_contact);
    assert_eq!(status_unqual.role, RouteRole::Local);
    assert_eq!(status_unqual.last_epoch, 0);

    // After genuine two-way exchange on the recreated DM: starts Local (never silently relinked)
    // and rejects stale epoch=1 replay!
    host_b.send_dm(&alice_sess_b_new, dm_b_new, "re-b-1", "back");
    host_b.send_dm(&bob_sess_b, dm_b_new, "re-b-2", "welcome back");
    let status_new =
        cross_dm::get_dm_route_at(&host_b.db, alice_b_new, dm_b_new, &host_b.pin, NOW + 11)
            .unwrap();
    assert!(status_new.reciprocal_contact);
    assert_eq!(status_new.role, RouteRole::Local);
    assert_eq!(status_new.last_epoch, 1);
    assert_eq!(
        denied(cross_dm::apply_signed_route_at(
            &mut host_b.db,
            alice_b_new,
            dm_b_new,
            &host_b.pin,
            &route_v1,
            NOW + 12,
        )),
        Denied::Conflict("stale_route_epoch")
    );

    // Account recreation on Home A also rejects applying old route (both channel mismatch and stale epoch).
    let owner_a = host_a.owner_session.clone();
    run_account(
        &mut host_a.db,
        Some(&owner_a),
        json!({"op": "kick_member", "member_id": alice_a}),
    )
    .unwrap();
    let (alice_a_new, alice_sess_a_new) = host_a.add_member("a-alice-recreated", "Alice");
    host_a
        .bind_person(alice_a_new, &alice_key, false, NOW + 20)
        .unwrap();
    let dm_a_new = host_a.open_dm(&alice_sess_a_new, bob_a);
    assert_ne!(dm_a_new, dm_a);
    host_a.send_dm(&alice_sess_a_new, dm_a_new, "re-a-1", "back on A");
    host_a.send_dm(&bob_sess_a, dm_a_new, "re-a-2", "hey on A");
    assert_eq!(
        denied(cross_dm::apply_signed_route_at(
            &mut host_a.db,
            bob_a,
            dm_a_new,
            &host_a.pin,
            &route_v1,
            NOW + 21,
        )),
        Denied::Conflict("canonical_channel_mismatch")
    );

    // Fresh co-signed epoch=2 on Home A's new channel works cleanly across both hosts.
    let msg2 = cross_dm::route_signing_bytes(&pair_ab, &host_a.pin, dm_a_new, 2);
    cross_dm::propose_route_at(
        &mut host_a.db,
        alice_a_new,
        dm_a_new,
        &host_a.pin,
        &pin_a_hex,
        dm_a_new,
        2,
        &alice_key.sign_b64(&msg2),
        NOW + 22,
    )
    .unwrap();
    let route_v2 = cross_dm::accept_route_at(
        &mut host_a.db,
        bob_a,
        dm_a_new,
        &host_a.pin,
        &bob_key.sign_b64(&msg2),
        NOW + 23,
    )
    .unwrap()
    .active_route
    .unwrap();
    let b_v2 = cross_dm::apply_signed_route_at(
        &mut host_b.db,
        bob_b,
        dm_b_new,
        &host_b.pin,
        &route_v2,
        NOW + 24,
    )
    .unwrap();
    assert_eq!(b_v2.role, RouteRole::Redirect);
    assert_eq!(b_v2.last_epoch, 2);
    // Old Bob session on Host A still works on dm_a_new.
    let _ = (bob_sess_a, bob_sess_b);
}

#[test]
fn ipv6_origin_normalization_matches_rfc5952_and_proposal_retry_works_after_decline_or_expiry() {
    // Canonical RFC 5952 IPv6 normalization matching WHATWG Url::origin().ascii_serialization().
    assert_eq!(
        cross_dm::normalize_origin("https://[0:0:0:0:0:0:0:1]:443").as_deref(),
        Some("https://[::1]")
    );
    assert_eq!(
        cross_dm::normalize_origin("http://[0:0:0:0:0:0:0:1]:80").as_deref(),
        Some("http://[::1]")
    );
    assert_eq!(
        cross_dm::normalize_origin("https://[2001:0DB8:0000:0000::0001]:8443").as_deref(),
        Some("https://[2001:db8::1]:8443")
    );
    assert_eq!(
        cross_dm::normalize_origin("https://[::1]:8443/path"),
        None
    );

    // Identical proposal retry succeeds after decline AND after expiry,
    // while still failing with stale_route_epoch after commit + clear.
    let mut host = TestHost::new(0xE1, ORIGIN_A);
    let (alice, alice_sess) = host.add_member("p-alice", "Alice");
    let (bob, bob_sess) = host.add_member("p-bob", "Bob");
    let dm = host.open_dm(&alice_sess, bob);
    host.send_dm(&alice_sess, dm, "r-1", "hi");
    host.send_dm(&bob_sess, dm, "r-2", "hey");

    let alice_key = PersonKey::from_seed(81);
    let bob_key = PersonKey::from_seed(82);
    host.bind_person(alice, &alice_key, false, NOW).unwrap();
    host.bind_person(bob, &bob_key, false, NOW).unwrap();

    let (pair_id, _, _) =
        cross_dm::derive_pair_id(&alice_key.public_key, &bob_key.public_key).unwrap();
    let pin_hex = invite::format_pin(&host.pin);
    let route_bytes = cross_dm::route_signing_bytes(&pair_id, &host.pin, dm, 1);
    let alice_sig = alice_key.sign_b64(&route_bytes);
    let bob_sig = bob_key.sign_b64(&route_bytes);

    // Reject even a correctly signed jump without occupying the pending slot.
    let jump = cross_dm::MAX_SAFE_INTEGER;
    let signed = alice_key.sign_b64(&cross_dm::route_signing_bytes(&pair_id, &host.pin, dm, jump));
    assert_eq!(
        denied(cross_dm::propose_route_at(
            &mut host.db, alice, dm, &host.pin, &pin_hex, dm, jump, &signed, NOW,
        )),
        Denied::InvalidInput("epoch")
    );

    // Propose -> Decline -> Identical retry succeeds.
    let p1 = cross_dm::propose_route_at(
        &mut host.db,
        alice,
        dm,
        &host.pin,
        &pin_hex,
        dm,
        1,
        &alice_sig,
        NOW,
    )
    .unwrap();
    assert!(cross_dm::decline_route_proposal(&mut host.db, bob, dm).unwrap());
    let p2 = cross_dm::propose_route_at(
        &mut host.db,
        alice,
        dm,
        &host.pin,
        &pin_hex,
        dm,
        1,
        &alice_sig,
        NOW + 10,
    )
    .unwrap();
    assert_eq!(p2.epoch, 1);

    // Let proposal expire -> Identical retry succeeds.
    let after_expiry = p2.expires_at + 1;
    assert!(
        cross_dm::get_dm_route_at(&host.db, bob, dm, &host.pin, after_expiry)
            .unwrap()
            .pending_proposal
            .is_none()
    );
    let p3 = cross_dm::propose_route_at(
        &mut host.db,
        alice,
        dm,
        &host.pin,
        &pin_hex,
        dm,
        1,
        &alice_sig,
        after_expiry,
    )
    .unwrap();
    assert_eq!(p3.epoch, 1);
    assert!(p3.expires_at > p1.expires_at);

    // Accept (commits epoch 1) -> Clear -> Re-proposing epoch 1 MUST fail!
    cross_dm::accept_route_at(&mut host.db, bob, dm, &host.pin, &bob_sig, after_expiry + 1)
        .unwrap();
    cross_dm::clear_route_at(&mut host.db, alice, dm, after_expiry + 2).unwrap();
    assert_eq!(
        denied(cross_dm::propose_route_at(
            &mut host.db,
            alice,
            dm,
            &host.pin,
            &pin_hex,
            dm,
            1,
            &alice_sig,
            after_expiry + 3,
        )),
        Denied::Conflict("stale_route_epoch")
    );
}

#[test]
fn existing_rc17_store_upgrades_cleanly_to_cross_dm_schema() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    identity::initialize(&state)?;
    let db_path = state.join("noise.sqlite3");

    // Simulate a pre-cross_dm RC17 database with:
    // - one two-way ordinary DM (should backfill as qualified)
    // - one one-way ordinary DM (should NOT qualify)
    // - one empty DM (should NOT qualify)
    let (dm_two_way, dm_one_way, dm_empty): (i64, i64, i64);
    {
        let mut db = Connection::open(&db_path)?;
        accounts::schema(&db)?;
        history::schema(&db)?;
        noise_relay::health::schema(&db)?;
        db.pragma_update(None, "user_version", product::DATA_SCHEMA_VERSION)?;
        let boot = accounts::bootstrap(&mut db)?;
        let owner_sess = secret("rc17-owner");
        run_account(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": owner_sess,
                "display_name": "Host",
            }),
        )?;
        let inv = run_account(
            &mut db,
            Some(&owner_sess),
            json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 3}),
        )?;
        let mut join_guest = |tag: &str, name: &str| -> Result<(i64, String)> {
            let sess = secret(tag);
            let joined = run_account(
                &mut db,
                None,
                json!({
                    "op": "join",
                    "invite": inv["invite"],
                    "join_secret": sess,
                    "display_name": name,
                }),
            )?;
            Ok((joined["member_id"].as_i64().unwrap(), sess))
        };
        let (g1_id, g1_sess) = join_guest("rc17-g1", "Guest1")?;
        let (g2_id, _g2_sess) = join_guest("rc17-g2", "Guest2")?;
        let (g3_id, _g3_sess) = join_guest("rc17-g3", "Guest3")?;

        dm_two_way = run_account(&mut db, Some(&owner_sess), json!({"op": "open_dm", "member_id": g1_id}))?["channel_id"].as_i64().unwrap();
        dm_one_way = run_account(&mut db, Some(&owner_sess), json!({"op": "open_dm", "member_id": g2_id}))?["channel_id"].as_i64().unwrap();
        dm_empty = run_account(&mut db, Some(&owner_sess), json!({"op": "open_dm", "member_id": g3_id}))?["channel_id"].as_i64().unwrap();

        run_history(&mut db, Some(&owner_sess), json!({"op": "send_message", "channel_id": dm_two_way, "client_message_id": "pre-1", "body": "Hi G1"}))?;
        run_history(&mut db, Some(&g1_sess), json!({"op": "send_message", "channel_id": dm_two_way, "client_message_id": "pre-2", "body": "Hi Host"}))?;
        run_history(&mut db, Some(&owner_sess), json!({"op": "send_message", "channel_id": dm_one_way, "client_message_id": "pre-3", "body": "Hi G2 only"}))?;
    }

    // Preflight and open_store must migrate cleanly and backfill reciprocal contacts accurately.
    let scratch = dir.path().join("scratch");
    product::preflight(&state, &scratch)?;
    let mut db = product::open_store(&state, false)?;
    assert!(cross_dm::is_reciprocal_dm_contact(&db, dm_two_way)?);
    assert!(!cross_dm::is_reciprocal_dm_contact(&db, dm_one_way)?);
    assert!(!cross_dm::is_reciprocal_dm_contact(&db, dm_empty)?);
    let pin = identity::fingerprint(&state.join("client"))?;
    let chal = cross_dm::issue_challenge_at(&mut db, 1, &pin, ORIGIN_A, NOW)?;
    assert_eq!(chal.origin, ORIGIN_A);
    Ok(())
}

// ---------------------------------------------------------------- live hosts --

struct LiveHost {
    _dir: tempfile::TempDir,
    native_addr: SocketAddr,
    http_addr: SocketAddr,
    pin: Fingerprint,
    pin_hex: String,
    origin: String,
    client_dir: std::path::PathBuf,
    owner_session: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LiveHost {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_live_host(origin: &str) -> Result<LiveHost> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    identity::initialize(&state)?;
    let client_dir = state.join("client");
    let pin = identity::fingerprint(&client_dir)?;
    let pin_hex = invite::format_pin(&pin);

    let owner_session = secret("live-owner");
    {
        let mut db = product::open_store(&state, true)?;
        let boot = accounts::bootstrap(&mut db)?;
        run_account(
            &mut db,
            None,
            json!({
                "op": "join",
                "invite": boot["invite"],
                "join_secret": owner_session,
                "display_name": "Host",
            }),
        )?;
    }

    let endpoint = NativeTransport::Udp.server(
        "127.0.0.1:0".parse()?,
        identity::server_config_for(&state, NativeTransport::Udp)?,
    )?;
    let native_addr = endpoint.local_addr()?;

    // Bind ephemeral HTTP port first, then pass its exact address into WebConfig.
    let probe = std::net::TcpListener::bind("127.0.0.1:0")?;
    let http_addr = probe.local_addr()?;
    drop(probe);

    let mut web_cfg = WebConfig::new(Some(http_addr), None);
    web_cfg.allowed_origins = vec![origin.to_owned()];

    let hooks = product::PresenceHooks::default().with_web(web_cfg);
    let serve_dir = state.clone();
    let task = tokio::spawn(async move {
        let _ = product::serve_with_hooks(endpoint, &serve_dir, None, hooks).await;
    });

    // Wait for HTTP /health to come up.
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(http_addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    Ok(LiveHost {
        _dir: dir,
        native_addr,
        http_addr,
        pin,
        pin_hex,
        origin: origin.to_owned(),
        client_dir,
        owner_session,
        task,
    })
}

async fn http_api(
    addr: SocketAddr,
    origin_header: Option<&str>,
    session: Option<&str>,
    area: &str,
    command: Value,
) -> Result<(u16, Value)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = serde_json::to_string(&json!({
        "session": session,
        "request": { "area": area, "command": command }
    }))?;
    let origin_line = origin_header.map_or(String::new(), |o| format!("Origin: {o}\r\n"));
    let request = format!(
        "POST /api/v1/request HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\n{origin_line}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut conn = tokio::net::TcpStream::connect(addr).await?;
    conn.write_all(request.as_bytes()).await?;
    let mut reply = Vec::new();
    timeout(WAIT, conn.read_to_end(&mut reply)).await??;
    let text = String::from_utf8_lossy(&reply).into_owned();
    let (head, resp_body) = text.split_once("\r\n\r\n").context("http reply")?;
    let status: u16 = head.split_whitespace().nth(1).context("status")?.parse()?;
    Ok((status, serde_json::from_str(resp_body)?))
}

async fn native_api(
    client_dir: &Path,
    addr: SocketAddr,
    session: Option<&str>,
    area: &str,
    command: Value,
) -> Result<Value> {
    let mut ep = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
    ep.set_default_client_config(identity::client_config(client_dir)?);
    let conn = timeout(WAIT, ep.connect(addr, identity::SERVER_NAME)?).await??;
    let payload = serde_json::to_vec(&json!({
        "session": session,
        "request": { "area": area, "command": command }
    }))?;
    let resp = product::request(&conn, &payload).await?;
    conn.close(0u32.into(), b"done");
    Ok(serde_json::from_slice(&resp)?)
}

async fn add_live_member(host: &LiveHost, tag: &str, display_name: &str) -> Result<(i64, String)> {
    let (st, inv) = http_api(
        host.http_addr,
        Some(&host.origin),
        Some(&host.owner_session),
        "account",
        json!({"op": "create_invite", "expires_at": far_future(), "max_uses": 1}),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(inv["ok"], true, "create_invite failed: {inv}");
    let sess = secret(tag);
    let (st, joined) = http_api(
        host.http_addr,
        Some(&host.origin),
        None,
        "account",
        json!({
            "op": "join",
            "invite": inv["result"]["invite"],
            "join_secret": sess,
            "display_name": display_name,
        }),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(joined["ok"], true, "join failed: {joined}");
    Ok((joined["result"]["member_id"].as_i64().unwrap(), sess))
}

async fn bind_live_member(host: &LiveHost, session: &str, key: &PersonKey) -> Result<Value> {
    let (st, chal) = http_api(
        host.http_addr,
        Some(&host.origin),
        Some(session),
        "cross_dm",
        json!({"op": "identity_challenge"}),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(chal["ok"], true, "challenge failed: {chal}");
    let r = &chal["result"];
    let member_id = r["member_id"].as_i64().unwrap();
    let origin = r["origin"].as_str().unwrap();
    assert_eq!(origin, host.origin);
    let chal_b64 = r["challenge"].as_str().unwrap();
    let chal_bytes = cross_dm::decode_b64_32(chal_b64, "challenge")?;
    let issued_at = r["created_at"].as_i64().unwrap();
    let msg = cross_dm::binding_signing_bytes(
        &host.pin,
        origin,
        member_id,
        &key.public_key,
        &chal_bytes,
        issued_at,
    );
    let (st, bound) = http_api(
        host.http_addr,
        Some(&host.origin),
        Some(session),
        "cross_dm",
        json!({
            "op": "bind_identity",
            "public_key": key.public_key_b64(),
            "origin": origin,
            "challenge": chal_b64,
            "issued_at": issued_at,
            "signature": key.sign_b64(&msg),
        }),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(bound["ok"], true, "bind failed: {bound}");
    Ok(bound["result"].clone())
}

#[tokio::test]
async fn live_two_host_end_to_end_origin_binding_redirect_blocking_retries_invites_events_and_ratelimit()
-> Result<()> {
    let host_a = start_live_host(ORIGIN_A).await?;
    let host_b = start_live_host(ORIGIN_B).await?;

    let (alice_a, alice_sess_a) = add_live_member(&host_a, "live-a-alice", "Alice A").await?;
    let (bob_a, bob_sess_a) = add_live_member(&host_a, "live-a-bob", "Bob A").await?;
    let (_eve_a, eve_sess_a) = add_live_member(&host_a, "live-a-eve", "Eve A").await?;
    let (alice_b, alice_sess_b) = add_live_member(&host_b, "live-b-alice", "Ally B").await?;
    let (bob_b, bob_sess_b) = add_live_member(&host_b, "live-b-bob", "Rob B").await?;

    // Feature flag advertised in whoami.
    let (st, who) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "account",
        json!({"op": "whoami"}),
    )
    .await?;
    assert_eq!(st, 200);
    assert!(
        who["result"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "cross_server_dms"),
        "missing cross_server_dms feature: {who}"
    );

    // Native QUIC and headerless HTTP MUST NOT bypass web origin verification.
    let native_chal = native_api(
        &host_a.client_dir,
        host_a.native_addr,
        Some(&alice_sess_a),
        "cross_dm",
        json!({"op": "identity_challenge"}),
    )
    .await?;
    assert_eq!(native_chal["ok"], false);
    assert_eq!(native_chal["error"], "conflict:web_origin_required");

    let (st, no_origin_chal) = http_api(
        host_a.http_addr,
        None,
        Some(&alice_sess_a),
        "cross_dm",
        json!({"op": "identity_challenge"}),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(no_origin_chal["ok"], false);
    assert_eq!(no_origin_chal["error"], "conflict:web_origin_required");

    // Unapproved web Origin is rejected by web policy with HTTP 403.
    let (st, evil_resp) = http_api(
        host_a.http_addr,
        Some("https://evil.example"),
        Some(&alice_sess_a),
        "cross_dm",
        json!({"op": "identity_challenge"}),
    )
    .await?;
    assert_eq!(st, 403);
    assert_eq!(evil_resp["error"], "cross_origin_forbidden");

    // Open DMs on both hosts and exchange reciprocal ordinary pre-link messages on both hosts.
    let (_, dm_a_res) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "account",
        json!({"op": "open_dm", "member_id": bob_a}),
    )
    .await?;
    let dm_a = dm_a_res["result"]["channel_id"].as_i64().unwrap();

    let (_, dm_b_res) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&alice_sess_b),
        "account",
        json!({"op": "open_dm", "member_id": bob_b}),
    )
    .await?;
    let dm_b = dm_b_res["result"]["channel_id"].as_i64().unwrap();

    // Before reciprocal messages: peer_identity hides Bob's ID even after binding.
    let alice_key = PersonKey::from_seed(71);
    let bob_key = PersonKey::from_seed(72);
    let proof_a_alice = bind_live_member(&host_a, &alice_sess_a, &alice_key).await?;
    let _proof_a_bob = bind_live_member(&host_a, &bob_sess_a, &bob_key).await?;
    let proof_b_alice = bind_live_member(&host_b, &alice_sess_b, &alice_key).await?;
    let _proof_b_bob = bind_live_member(&host_b, &bob_sess_b, &bob_key).await?;
    assert_eq!(proof_a_alice["origin"], ORIGIN_A);
    assert_eq!(proof_b_alice["origin"], ORIGIN_B);

    let (_, pre_peer_a) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "cross_dm",
        json!({"op": "peer_identity", "channel_id": dm_a}),
    )
    .await?;
    assert_eq!(pre_peer_a["result"]["reciprocal_contact"], false);
    assert_eq!(pre_peer_a["result"]["identity"], Value::Null);

    // Verify live dm_route event on FIRST reciprocal DM qualification (and zero leak to Eve,
    // and no duplicate dm_route on one-way or subsequent messages!).
    let (_, alice_q0) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "events",
        json!({"op": "wait", "since": 0, "timeout_ms": 100}),
    )
    .await?;
    let alice_q_cur = alice_q0["result"]["seq"].as_u64().unwrap();
    let (_, bob_q0) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": 0, "timeout_ms": 100}),
    )
    .await?;
    let bob_q_cur = bob_q0["result"]["seq"].as_u64().unwrap();
    let (_, eve_q0) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&eve_sess_a),
        "events",
        json!({"op": "wait", "since": 0, "timeout_ms": 100}),
    )
    .await?;
    let eve_q_cur = eve_q0["result"]["seq"].as_u64().unwrap();

    // Message 1 (one-way Alice -> Bob): must NOT emit dm_route.
    let (_, sent_a1) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "history",
        json!({
            "op": "send_message",
            "channel_id": dm_a,
            "client_message_id": "qual-a-1",
            "body": "Hi Bob on A",
        }),
    )
    .await?;
    assert_eq!(sent_a1["ok"], true);
    let (_, bob_q1) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": bob_q_cur, "timeout_ms": 200}),
    )
    .await?;
    assert!(
        !bob_q1["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route"),
        "one-way DM must not emit dm_route: {bob_q1}"
    );
    let bob_q1_cur = bob_q1["result"]["seq"].as_u64().unwrap();

    // Message 2 (Bob replies -> first reciprocal qualification): MUST emit dm_route to Alice & Bob, NOT Eve!
    let (_, sent_a2) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "history",
        json!({
            "op": "send_message",
            "channel_id": dm_a,
            "client_message_id": "qual-a-2",
            "body": "Hi Alice on A",
        }),
    )
    .await?;
    assert_eq!(sent_a2["ok"], true);

    let (_, alice_q2) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "events",
        json!({"op": "wait", "since": alice_q_cur, "timeout_ms": 500}),
    )
    .await?;
    assert!(
        alice_q2["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route" && e["channel_id"] == dm_a),
        "Alice must receive dm_route on first reciprocal DM: {alice_q2}"
    );
    let (_, bob_q2) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": bob_q1_cur, "timeout_ms": 500}),
    )
    .await?;
    assert!(
        bob_q2["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route" && e["channel_id"] == dm_a),
        "Bob must receive dm_route on first reciprocal DM: {bob_q2}"
    );
    let (_, eve_q2) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&eve_sess_a),
        "events",
        json!({"op": "wait", "since": eve_q_cur, "timeout_ms": 150}),
    )
    .await?;
    assert!(
        !eve_q2["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route"),
        "Eve must NEVER receive dm_route on Alice/Bob qualification: {eve_q2}"
    );
    let bob_q2_cur = bob_q2["result"]["seq"].as_u64().unwrap();

    // Message 3 (subsequent ordinary DM after qualification): must NOT emit redundant dm_route!
    let (_, sent_a3) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "history",
        json!({
            "op": "send_message",
            "channel_id": dm_a,
            "client_message_id": "qual-a-3",
            "body": "Follow-up message",
        }),
    )
    .await?;
    assert_eq!(sent_a3["ok"], true);
    let (_, bob_q3) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": bob_q2_cur, "timeout_ms": 200}),
    )
    .await?;
    assert!(
        !bob_q3["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route"),
        "subsequent DM message must not re-emit dm_route: {bob_q3}"
    );

    // Qualify reciprocal contact on Host B as well.
    for (sess, cid, body) in [
        (&alice_sess_b, "legacy-b-1", "Pre-link message on B"),
        (&bob_sess_b, "legacy-b-2", "Pre-link reply on B"),
    ] {
        let (_, sent) = http_api(
            host_b.http_addr,
            Some(ORIGIN_B),
            Some(sess),
            "history",
            json!({
                "op": "send_message",
                "channel_id": dm_b,
                "client_message_id": cid,
                "body": body,
            }),
        )
        .await?;
        assert_eq!(sent["ok"], true, "send failed: {sent}");
    }

    // Capture current event cursors for Bob and Eve on Host A before proposing route.
    let (_, bob_ev0) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": 0, "timeout_ms": 100}),
    )
    .await?;
    let bob_cursor = bob_ev0["result"]["seq"].as_u64().unwrap();
    let (_, eve_ev0) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&eve_sess_a),
        "events",
        json!({"op": "wait", "since": 0, "timeout_ms": 100}),
    )
    .await?;
    let eve_cursor = eve_ev0["result"]["seq"].as_u64().unwrap();

    // Alice proposes Host A as canonical home; Bob accepts on Host A.
    let (pair_id, _, _) =
        cross_dm::derive_pair_id(&alice_key.public_key, &bob_key.public_key)?;
    let route_bytes = cross_dm::route_signing_bytes(&pair_id, &host_a.pin, dm_a, 1);
    let (_, prop) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "cross_dm",
        json!({
            "op": "propose_route",
            "channel_id": dm_a,
            "canonical_server_pin": host_a.pin_hex,
            "canonical_channel_id": dm_a,
            "epoch": 1,
            "signature": alice_key.sign_b64(&route_bytes),
        }),
    )
    .await?;
    assert_eq!(prop["ok"], true, "propose failed: {prop}");

    // Bob receives DM-scoped `dm_route` event; Eve does NOT!
    let (_, bob_ev1) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": bob_cursor, "timeout_ms": 500}),
    )
    .await?;
    assert!(
        bob_ev1["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route" && e["channel_id"] == dm_a),
        "Bob should receive dm_route event: {bob_ev1}"
    );
    let (_, eve_ev1) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&eve_sess_a),
        "events",
        json!({"op": "wait", "since": eve_cursor, "timeout_ms": 150}),
    )
    .await?;
    assert!(
        !eve_ev1["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route"),
        "Eve must NEVER receive dm_route event: {eve_ev1}"
    );

    let (_, accepted) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "cross_dm",
        json!({
            "op": "accept_route",
            "channel_id": dm_a,
            "signature": bob_key.sign_b64(&route_bytes),
        }),
    )
    .await?;
    assert_eq!(accepted["ok"], true, "accept failed: {accepted}");
    let signed_route = accepted["result"]["active_route"].clone();

    // Apply co-signed route to Secondary Host B.
    let (_, applied_b) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&alice_sess_b),
        "cross_dm",
        json!({
            "op": "apply_route",
            "channel_id": dm_b,
            "route": signed_route,
        }),
    )
    .await?;
    assert_eq!(applied_b["ok"], true, "apply on B failed: {applied_b}");
    assert_eq!(applied_b["result"]["role"], "redirect");

    // 1. NEW ordinary send on Secondary B is BLOCKED for both web and legacy native clients!
    let (_, blocked_web) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&bob_sess_b),
        "history",
        json!({
            "op": "send_message",
            "channel_id": dm_b,
            "client_message_id": "new-split-1",
            "body": "Should be blocked",
        }),
    )
    .await?;
    assert_eq!(blocked_web["ok"], false);
    assert_eq!(blocked_web["error"], "conflict:dm_redirected");
    assert_eq!(blocked_web["canonical_server_pin"], host_a.pin_hex);
    assert_eq!(blocked_web["canonical_channel_id"], dm_a);
    assert_eq!(blocked_web["epoch"], 1);

    let blocked_native = native_api(
        &host_b.client_dir,
        host_b.native_addr,
        Some(&alice_sess_b),
        "history",
        json!({
            "op": "send_message",
            "channel_id": dm_b,
            "client_message_id": "legacy-native-new-1",
            "body": "Legacy client split attempt",
        }),
    )
    .await?;
    assert_eq!(blocked_native["ok"], false);
    assert_eq!(blocked_native["error"], "conflict:dm_redirected");

    // 2. Idempotent retry of ALREADY-COMMITTED send on Secondary B STILL SUCCEEDS!
    let (_, retry_b) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&alice_sess_b),
        "history",
        json!({
            "op": "send_message",
            "channel_id": dm_b,
            "client_message_id": "legacy-b-1",
            "body": "Pre-link message on B",
        }),
    )
    .await?;
    assert_eq!(retry_b["ok"], true, "idempotent retry must succeed: {retry_b}");
    assert_eq!(retry_b["result"]["deduplicated"], true);

    // 3. Home A ordinary send SUCCEEDS cleanly!
    let (_, sent_a) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&alice_sess_a),
        "history",
        json!({
            "op": "send_message",
            "channel_id": dm_a,
            "client_message_id": "home-a-1",
            "body": "Canonical message on A",
        }),
    )
    .await?;
    assert_eq!(sent_a["ok"], true, "home send must succeed: {sent_a}");

    // 4. Voice invitations on Secondary B STILL WORK even while DM is redirected!
    let (_, hb) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&alice_sess_b),
        "account",
        json!({
            "op": "online_members",
            "client_id": "alice-b-client",
            "voice_channel": accounts::GENERAL_VOICE,
        }),
    )
    .await?;
    assert_eq!(hb["ok"], true);
    let (_, vinv) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&alice_sess_b),
        "account",
        json!({
            "op": "invite_to_voice",
            "channel_id": accounts::GENERAL_VOICE,
            "member_ids": [bob_b],
        }),
    )
    .await?;
    assert_eq!(vinv["ok"], true, "voice invite must still succeed: {vinv}");

    // 5. Existing history on B stays readable & local nicknames remain independent.
    let (_, sync_b) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&bob_sess_b),
        "history",
        json!({"op": "sync", "channel_id": dm_b}),
    )
    .await?;
    assert_eq!(sync_b["ok"], true);
    let bodies_b: Vec<&str> = sync_b["result"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["body"].as_str())
        .collect();
    assert!(bodies_b.contains(&"Pre-link message on B"));
    assert!(!bodies_b.contains(&"Canonical message on A"));

    let (_, list_b) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&alice_sess_b),
        "cross_dm",
        json!({"op": "list_routes"}),
    )
    .await?;
    assert_eq!(list_b["result"]["routes"].as_array().unwrap().len(), 1);
    assert_eq!(list_b["result"]["routes"][0]["role"], "redirect");

    // 6. Per-member rate limit triggers HTTP 429 for spamming member without blocking peer.
    let mut hit_429 = false;
    for _ in 0..(cross_dm::DEFAULT_RATE_LIMIT_MAX + 5) {
        let (st, resp) = http_api(
            host_b.http_addr,
            Some(ORIGIN_B),
            Some(&alice_sess_b),
            "cross_dm",
            json!({"op": "identity_challenge"}),
        )
        .await?;
        if st == 429 {
            assert_eq!(resp["error"], "rate_limited");
            assert!(resp["retry_after_ms"].as_u64().unwrap_or(0) >= 1);
            hit_429 = true;
            break;
        }
    }
    assert!(hit_429, "expected per-member cross_dm rate limit to trigger 429");

    // Peer Bob on Host B is NOT affected by Alice's rate limit.
    let (st, bob_chal) = http_api(
        host_b.http_addr,
        Some(ORIGIN_B),
        Some(&bob_sess_b),
        "cross_dm",
        json!({"op": "identity_challenge"}),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(bob_chal["ok"], true);

    // 7. Kicking a member with an active DM route MUST emit dm_route to the remaining
    //    active DM peer and MUST NOT leak dm_route to non-members (Eve)!
    let (_, bob_k0) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": 0, "timeout_ms": 100}),
    )
    .await?;
    let bob_k_cur = bob_k0["result"]["seq"].as_u64().unwrap();
    let (_, eve_k0) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&eve_sess_a),
        "events",
        json!({"op": "wait", "since": 0, "timeout_ms": 100}),
    )
    .await?;
    let eve_k_cur = eve_k0["result"]["seq"].as_u64().unwrap();

    let (st, kicked) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&host_a.owner_session),
        "account",
        json!({"op": "kick_member", "member_id": alice_a}),
    )
    .await?;
    assert_eq!(st, 200);
    assert_eq!(kicked["ok"], true, "kick failed: {kicked}");
    // Wire JSON of kick_member must remain unchanged (no internal fields leaked).
    assert!(kicked["result"].get("cleared_dm_routes").is_none());

    let (_, bob_k1) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&bob_sess_a),
        "events",
        json!({"op": "wait", "since": bob_k_cur, "timeout_ms": 500}),
    )
    .await?;
    assert!(
        bob_k1["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route" && e["channel_id"] == dm_a),
        "remaining DM peer Bob must receive dm_route after Alice is kicked: {bob_k1}"
    );
    let (_, eve_k1) = http_api(
        host_a.http_addr,
        Some(ORIGIN_A),
        Some(&eve_sess_a),
        "events",
        json!({"op": "wait", "since": eve_k_cur, "timeout_ms": 150}),
    )
    .await?;
    assert!(
        !eve_k1["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "dm_route"),
        "non-member Eve must NEVER receive dm_route after kick: {eve_k1}"
    );

    let _ = alice_b;
    Ok(())
}
