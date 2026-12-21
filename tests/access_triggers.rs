//! rc.5 P3: the scoped read-state / staged-upload access triggers.
//!
//! - Randomized permission edits give the same rows and read clocks as the
//!   rc.4 triggers followed by an rc.4 start-up reconciliation, and match the
//!   Rust permission resolver: a member's rows go exactly when they lose
//!   view access to the channel and stay otherwise.
//! - The same through the account commands: role, section and channel edits
//!   and channel moves.
//! - Start-up installs the triggers and reconciles once, and again only after
//!   another version's triggers replaced them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use noise_relay::accounts::{self, Command, permissions};
use noise_relay::{identity, product};
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const RC4_SQL: &str = include_str!("fixtures/rc4_access_triggers.sql");
const TAG: &str = "rc5_access_triggers_v3";

/// The rc.4 start-up reconciliation statements, as rc.4 ran them.
fn rc4_reconcile_sql() -> String {
    let uploads = &RC4_SQL[RC4_SQL.find("-- Reconcile reservations").unwrap()..];
    let uploads = &uploads[..uploads.find("DROP VIEW IF EXISTS inaccessible_read_state").unwrap()];
    let reads = &RC4_SQL[RC4_SQL.find("-- Reconcile what earlier hosts left").unwrap()..];
    format!("{uploads}\n{reads}")
}

const ACCESS_OBJECTS: &str = "SELECT type, name FROM sqlite_master
     WHERE type IN ('view', 'trigger')
       AND (name LIKE 'inaccessible\\_%' ESCAPE '\\'
            OR name LIKE 'drop\\_read\\_state\\_%' ESCAPE '\\'
            OR name LIKE 'release\\_uploads\\_%' ESCAPE '\\'
            OR name LIKE 'defer\\_access\\_%' ESCAPE '\\'
            OR name IN ('access_override_targets', 'access_override_scope'))
     ORDER BY type = 'view'";

/// Replaces the store's access views and triggers with rc.4's (and runs the
/// rc.4 start-up reconciliation that comes with them).
fn install_rc4(db: &Connection) -> Result<()> {
    let objects: Vec<(String, String)> = db
        .prepare(ACCESS_OBJECTS)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (kind, name) in objects {
        db.execute_batch(&format!("DROP {kind} IF EXISTS \"{name}\";"))?;
    }
    // rc.4 stores carried the legacy channel_grants table that rc.4's triggers
    // attach to; ensure it exists so the verbatim rc.4 fixture loads on a fresh
    // rc.7 store.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_grants(
             role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
             channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
             PRIMARY KEY(role_id, channel_id)
         ) WITHOUT ROWID;",
    )?;
    db.execute_batch(RC4_SQL)?;
    Ok(())
}

fn store_dir(root: &Path, name: &str) -> Result<PathBuf> {
    let dir = root.join(name);
    identity::initialize(&dir)?;
    Ok(dir)
}

/// Small deterministic PRNG (xorshift64*), so failures replay by seed. With
/// `closed`, the everyone role mostly lacks view_channels and roles and
/// allows carry access; otherwise everyone mostly sees every channel.
struct Rng(u64, bool);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const MEMBERS: [i64; 10] = [10, 11, 12, 13, 14, 15, 16, 17, 18, 19];
const ROLES: [i64; 4] = [101, 102, 103, 104];
const SECTIONS: [i64; 3] = [1, 2, 3];
/// Server channels (1 and 2 exist in every store) and one DM.
const CHANNELS: [i64; 7] = [1, 2, 3, 4, 5, 6, 7];
const DM: i64 = 20;
/// Bits the edits play with: view_channels, connect_voice, administrator.
const ROLE_BITS: [i64; 3] = [1, 4, 32768];
const OVERRIDE_BITS: [i64; 2] = [1, 4];

fn random_bits(rng: &mut Rng, bits: &[i64]) -> i64 {
    bits.iter().filter(|_| rng.chance(50)).fold(0, |acc, b| acc | b)
}

/// A store with members, roles, sections, channels, a DM, overrides and a
/// message per channel; access rows are added by `populate`.
fn seed(db: &Connection, rng: &mut Rng) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    for &m in &MEMBERS {
        let rank = if m == 10 { "owner" } else { "member" };
        tx.execute(
            "INSERT INTO members(id, display_name, rank, joined_at) VALUES (?1, ?2, ?3, 0)",
            params![m, format!("m{m}"), rank],
        )?;
        tx.execute(
            "INSERT INTO history_read_clock(member_id, clock, reset) VALUES (?1, 0, 0)",
            [m],
        )?;
    }
    for &r in &ROLES {
        let view = if rng.1 && rng.chance(75) { 1 } else { 0 };
        tx.execute(
            "INSERT INTO roles(id, name, position, permissions) VALUES (?1, ?2, ?1, ?3)",
            params![r, format!("r{r}"), random_bits(rng, &ROLE_BITS[..2]) | view],
        )?;
    }
    if rng.1 {
        tx.execute("UPDATE roles SET permissions = 6 WHERE is_everyone = 1", [])?;
    }
    for &s in &SECTIONS {
        tx.execute(
            "INSERT INTO sections(id, name, position) VALUES (?1, ?2, ?1)",
            params![s, format!("s{s}")],
        )?;
    }
    for &c in &CHANNELS[2..] {
        tx.execute(
            "INSERT INTO channels(id, name, kind) VALUES (?1, ?2, 'text')",
            params![c, format!("c{c}")],
        )?;
    }
    tx.execute("INSERT INTO channels(id, name, kind, private) VALUES (?1, 'dm', 'text', 1)", [DM])?;
    tx.execute(
        "INSERT INTO dm_channels(channel_id, member_a, member_b) VALUES (?1, 11, 12)",
        [DM],
    )?;
    for c in CHANNELS.iter().copied().chain([DM]) {
        tx.execute(
            "INSERT INTO history_messages(id, channel_id, seq, author_id, client_message_id,
                 payload_hash, body, body_bytes, created_at_ms)
             VALUES (?1, ?1, 1, 10, ?2, 'h', 'body', 4, 0)",
            params![c, format!("seed-{c}")],
        )?;
    }
    // Private sections: everyone denied, one role allowed, so section and
    // role allows carry access that edits and moves can take.
    for &s in &SECTIONS[..2] {
        tx.execute(
            "INSERT INTO section_overrides(section_id, target_type, target_id, allow_bits, deny_bits)
             VALUES (?1, 'role', (SELECT id FROM roles WHERE is_everyone = 1), 0, 1),
                    (?1, 'role', ?2, 1, 0)",
            params![s, rng.pick(&ROLES)],
        )?;
    }
    for (i, &m) in MEMBERS[1..].iter().enumerate() {
        tx.execute(
            "INSERT INTO member_roles(role_id, member_id) VALUES (?1, ?2)",
            params![ROLES[i % ROLES.len()], m],
        )?;
    }
    for (i, &c) in CHANNELS.iter().enumerate() {
        if i % 3 != 2 {
            tx.execute(
                "INSERT INTO channel_sections(channel_id, section_id) VALUES (?1, ?2)",
                params![c, SECTIONS[i % SECTIONS.len()]],
            )?;
        }
    }
    tx.commit()?;
    for _ in 0..8 {
        apply(db, &edit_sql(rng, false))?;
    }
    Ok(())
}

/// One permission edit as raw SQL, and whether rc.4's triggers cover it
/// (rc.4 left owner changes and re-keyed rows to its next start). Row
/// triggers see every row change of a statement in turn, so a statement
/// changes several rows only where each row's step is its own final state.
struct Edit {
    sql: String,
    rc4_covers: bool,
}

fn edit_sql(rng: &mut Rng, structural: bool) -> Edit {
    let role = |rng: &mut Rng| {
        if rng.chance(25) {
            "(SELECT id FROM roles WHERE is_everyone = 1)".to_owned()
        } else {
            rng.pick(&ROLES).to_string()
        }
    };
    let target = |rng: &mut Rng| {
        if rng.chance(35) {
            ("member", rng.pick(&MEMBERS).to_string())
        } else {
            ("role", role(rng))
        }
    };
    let covered = |sql: String| Edit { sql, rc4_covers: true };
    // Weights per edit kind below; the seed uses only the first eight kinds.
    const WEIGHTS: [usize; 15] = [3, 5, 2, 2, 2, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1];
    let kinds = if structural { WEIGHTS.len() } else { 8 };
    let mut ticket = rng.below(WEIGHTS[..kinds].iter().sum());
    let mut kind = 0;
    while ticket >= WEIGHTS[kind] {
        ticket -= WEIGHTS[kind];
        kind += 1;
    }
    match kind {
        0 => {
            let everyone = rng.chance(30);
            let mut bits = random_bits(rng, &ROLE_BITS[..2]) | 2;
            if everyone {
                // Mostly one way, so members keep rows to lose.
                bits &= !1;
                if rng.chance(75) != rng.1 {
                    bits |= 1;
                }
            } else if rng.chance(15) {
                bits |= 32768;
            }
            let role = if everyone {
                "(SELECT id FROM roles WHERE is_everyone = 1)".to_owned()
            } else {
                rng.pick(&ROLES).to_string()
            };
            covered(format!("UPDATE roles SET permissions = {bits} WHERE id = {role}"))
        }
        1 => {
            let (kind, table, key) = if rng.chance(50) {
                ("channel", "channel_overrides", rng.pick(&CHANNELS))
            } else {
                ("section", "section_overrides", rng.pick(&SECTIONS))
            };
            let (tt, tid) = target(rng);
            let allow = random_bits(rng, &OVERRIDE_BITS);
            let deny = random_bits(rng, &OVERRIDE_BITS) & if rng.chance(80) { !allow } else { -1 };
            covered(format!(
                "INSERT INTO {table}({kind}_id, target_type, target_id, allow_bits, deny_bits)
                 VALUES ({key}, '{tt}', {tid}, {allow}, {deny})
                 ON CONFLICT({kind}_id, target_type, target_id) DO UPDATE SET
                   allow_bits = excluded.allow_bits, deny_bits = excluded.deny_bits"
            ))
        }
        2 => {
            let (table, key) = if rng.chance(50) {
                ("channel_overrides", "channel_id")
            } else {
                ("section_overrides", "section_id")
            };
            covered(format!(
                "DELETE FROM {table} WHERE ({key}, target_type, target_id) IN (
                     SELECT {key}, target_type, target_id FROM {table}
                     ORDER BY {key}, target_type, target_id LIMIT 1 OFFSET {})",
                rng.below(6)
            ))
        }
        3 => covered(format!(
            "INSERT OR IGNORE INTO member_roles(role_id, member_id) VALUES ({}, {})",
            rng.pick(&ROLES),
            rng.pick(&MEMBERS)
        )),
        4 => covered(format!(
            "DELETE FROM member_roles WHERE role_id = {} AND member_id = {}",
            rng.pick(&ROLES),
            rng.pick(&MEMBERS)
        )),
        5 => {
            let channel = rng.pick(&CHANNELS);
            if rng.chance(25) {
                covered(format!("DELETE FROM channel_sections WHERE channel_id = {channel}"))
            } else {
                covered(format!(
                    "INSERT INTO channel_sections(channel_id, section_id) VALUES ({channel}, {})
                     ON CONFLICT(channel_id) DO UPDATE SET section_id = excluded.section_id",
                    rng.pick(&SECTIONS)
                ))
            }
        }
        // A removed member comes back (rejoins with the same row).
        6 => covered(format!(
            "UPDATE members SET removed_at = NULL
             WHERE id = (SELECT id FROM members WHERE removed_at IS NOT NULL ORDER BY id LIMIT 1 OFFSET {})",
            rng.below(3)
        )),
        // Several rows in one statement.
        7 => covered(format!(
            "UPDATE channel_overrides SET deny_bits = deny_bits | 1, allow_bits = allow_bits & ~1
             WHERE target_type = 'role' AND target_id = {}",
            rng.pick(&ROLES)
        )),
        8 => covered(format!(
            "UPDATE section_overrides SET allow_bits = allow_bits & ~1 WHERE target_id = {}",
            rng.pick(&ROLES)
        )),
        // A role deleted (its holders lose it) and made again.
        9 => {
            let r = rng.pick(&ROLES);
            covered(format!(
                "DELETE FROM roles WHERE id = {r};
                 INSERT INTO roles(id, name, position, permissions) VALUES ({r}, 'r{r}', {r}, 2);"
            ))
        }
        // A section deleted (its channels leave it, then its overrides go)
        // and made again.
        10 => {
            let s = rng.pick(&SECTIONS);
            covered(format!(
                "DELETE FROM channel_sections WHERE section_id = {s};
                 DELETE FROM sections WHERE id = {s};
                 INSERT INTO sections(id, name, position) VALUES ({s}, 's{s}', {s});"
            ))
        }
        11 => {
            let m = rng.pick(&MEMBERS[1..]);
            covered(format!(
                "UPDATE members SET removed_at = 1, rank = 'member' WHERE id = {m} AND removed_at IS NULL"
            ))
        }
        // Ownership changes hands (no rc.4 trigger: its start-up caught it).
        12 => Edit {
            sql: if rng.chance(50) {
                "UPDATE members SET rank = 'member' WHERE rank = 'owner'".to_owned()
            } else {
                format!(
                    "UPDATE members SET rank = 'owner'
                     WHERE id = {} AND removed_at IS NULL
                       AND NOT EXISTS (SELECT 1 FROM members WHERE rank = 'owner')",
                    rng.pick(&MEMBERS)
                )
            },
            rc4_covers: false,
        },
        // Rows re-keyed in place (no host does it; rc.4 checked only the
        // new channel until its next start).
        13 => Edit {
            sql: format!(
                "UPDATE OR IGNORE channel_overrides SET channel_id = {}
                 WHERE (channel_id, target_type, target_id) IN (
                     SELECT channel_id, target_type, target_id FROM channel_overrides
                     WHERE channel_id = {} LIMIT 1)",
                rng.pick(&CHANNELS),
                rng.pick(&CHANNELS)
            ),
            rc4_covers: false,
        },
        _ => Edit {
            sql: format!(
                "UPDATE OR IGNORE channel_sections SET channel_id = {} WHERE channel_id = {}",
                rng.pick(&CHANNELS),
                rng.pick(&CHANNELS)
            ),
            rc4_covers: false,
        },
    }
}

fn apply(db: &Connection, edit: &Edit) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(&edit.sql)?;
    tx.commit()?;
    Ok(())
}

/// The member/channel pairs the Rust resolver lets view the channel.
fn viewable(db: &Connection) -> Result<BTreeSet<(i64, i64)>> {
    let mut out = BTreeSet::new();
    for &m in &MEMBERS {
        for c in CHANNELS.iter().copied().chain([DM]) {
            if permissions::can_view_channel(db, m, c)? {
                out.insert((m, c));
            }
        }
    }
    Ok(out)
}

/// Gives every viewable pair its read marker, thread marker, scan floor,
/// mention and staged upload, as a member using the channel would.
fn populate(db: &Connection, pairs: &BTreeSet<(i64, i64)>) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    for &(m, c) in pairs {
        tx.execute(
            "INSERT OR IGNORE INTO history_read_state(member_id, channel_id, last_read_seq, updated_at_ms, version)
             VALUES (?1, ?2, 1, 0, 0)",
            params![m, c],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO history_thread_read(member_id, channel_id, root_seq, last_read_seq)
             VALUES (?1, ?2, 1, 1)",
            params![m, c],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO history_thread_scan(member_id, channel_id, through_seq) VALUES (?1, ?2, 1)",
            params![m, c],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO history_mentions(member_id, channel_id, seq, message_id) VALUES (?1, ?2, 1, ?2)",
            params![m, c],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO history_uploads(id, channel_id, member_id, filename, content_type,
                 size_bytes, state, created_at_ms, updated_at_ms, expires_at_ms)
             VALUES (?1, ?2, ?3, 'f', 'text/plain', 1, 'staging', 0, 0, 9999999999999)",
            params![format!("u{m}-{c}"), c, m],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Everything the access triggers write, as comparable text.
fn dump(db: &Connection) -> Result<String> {
    let mut out = String::new();
    for (label, sql) in [
        ("read", "SELECT member_id || ':' || channel_id FROM history_read_state ORDER BY 1"),
        ("thread", "SELECT member_id || ':' || channel_id FROM history_thread_read ORDER BY 1"),
        ("scan", "SELECT member_id || ':' || channel_id FROM history_thread_scan ORDER BY 1"),
        ("mention", "SELECT member_id || ':' || channel_id FROM history_mentions ORDER BY 1"),
        ("upload", "SELECT id FROM history_uploads WHERE state = 'staging' ORDER BY 1"),
        ("clock", "SELECT member_id || ':' || clock || '/' || reset FROM history_read_clock ORDER BY 1"),
        ("reserved", "SELECT reserved FROM history_usage"),
    ] {
        let rows: Vec<String> = db
            .prepare(sql)?
            .query_map([], |r| r.get::<_, rusqlite::types::Value>(0))?
            .map(|v| v.map(|v| format!("{v:?}")))
            .collect::<rusqlite::Result<_>>()?;
        out.push_str(&format!("{label}: {}\n", rows.join(" ")));
    }
    Ok(out)
}

fn read_pairs(db: &Connection) -> Result<BTreeSet<(i64, i64)>> {
    Ok(db
        .prepare("SELECT member_id, channel_id FROM history_read_state")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn equivalence_run(seed_value: u64, closed: bool, steps: usize) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut rng = Rng(seed_value, closed);
    // One seeded store, copied for the rc.5 triggers (a) and rc.4's (b).
    let base_dir = store_dir(temp.path(), "base")?;
    {
        let db = product::open_store(&base_dir, true)?;
        seed(&db, &mut rng)?;
        let pairs = viewable(&db)?;
        populate(&db, &pairs)?;
        for path in ["a.sqlite3", "b.sqlite3"] {
            db.execute("VACUUM INTO ?1", [temp.path().join(path).to_str().unwrap()])?;
        }
    }
    let a = Connection::open(temp.path().join("a.sqlite3"))?;
    let b = Connection::open(temp.path().join("b.sqlite3"))?;
    for db in [&a, &b] {
        db.pragma_update(None, "foreign_keys", true)?;
    }
    install_rc4(&b)?;
    let reconcile = rc4_reconcile_sql();
    assert_eq!(dump(&a)?, dump(&b)?, "seed {seed_value}: initial state");

    let mut losing_steps = 0;
    for step in 0..steps {
        let edit = edit_sql(&mut rng, true);
        let rows_before = read_pairs(&a)?;
        apply(&a, &edit)?;
        apply(&b, &edit)?;
        let b_triggers_only = dump(&b)?;
        b.execute_batch(&reconcile)?;
        let b_reconciled = dump(&b)?;
        if edit.rc4_covers {
            assert_eq!(
                b_triggers_only, b_reconciled,
                "seed {seed_value} step {step}: rc.4 left rows for its start-up: {}",
                edit.sql
            );
        }
        let a_state = dump(&a)?;
        assert_eq!(
            a_state, b_reconciled,
            "seed {seed_value} step {step}: rc.5 and rc.4 differ after\n{}",
            edit.sql
        );
        // Against the resolver: rows go exactly with view access.
        let now_viewable = viewable(&a)?;
        let rows_after = read_pairs(&a)?;
        if rows_before.difference(&rows_after).next().is_some() {
            losing_steps += 1;
        }
        for pair in &rows_before {
            assert_eq!(
                rows_after.contains(pair),
                now_viewable.contains(pair),
                "seed {seed_value} step {step}: {pair:?} after\n{}",
                edit.sql
            );
        }
        populate(&a, &now_viewable)?;
        populate(&b, &now_viewable)?;
    }
    // The edits must actually take access often enough to test anything.
    assert!(
        losing_steps * 10 >= steps,
        "seed {seed_value}: only {losing_steps} of {steps} edits took access"
    );
    eprintln!("seed {seed_value:#x}: {losing_steps} of {steps} edits took access");
    Ok(())
}

// Each seed owns its temporary stores. Let the test runner schedule them
// independently while preserving the ordered edit history within each one.
mod randomized_edits_match_rc4_triggers_and_the_resolver {
    use super::{Result, equivalence_run};

    #[test]
    fn open_9e37() -> Result<()> {
        equivalence_run(0x9E37_79B9_7F4A_7C15, false, 300)
    }

    #[test]
    fn open_5851() -> Result<()> {
        equivalence_run(0x5851_F42D_4C95_7F2D, false, 300)
    }

    #[test]
    fn closed_d1b5() -> Result<()> {
        equivalence_run(0xD1B5_4A32_D192_ED03, true, 300)
    }

    #[test]
    fn closed_2545() -> Result<()> {
        equivalence_run(0x2545_F491_4F6C_DD1D, true, 300)
    }

    #[test]
    fn closed_42() -> Result<()> {
        equivalence_run(42, true, 300)
    }
}

fn secret(label: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, label.as_bytes()).as_ref())
}

fn run(db: &mut Connection, session: &str, body: Value) -> Result<Value> {
    let cmd: Command = serde_json::from_value(body)?;
    accounts::execute(db, Some(session), cmd)
}

fn join(db: &mut Connection, invite: &str, name: &str) -> Result<(i64, String)> {
    let sess = secret(name);
    let cmd: Command = serde_json::from_value(
        json!({"op":"join","invite":invite,"join_secret":sess,"display_name":name}),
    )?;
    let joined = accounts::execute(db, None, cmd)?;
    Ok((joined["member_id"].as_i64().unwrap(), sess))
}

/// Rows `member` holds in `channel`: read marker, thread marker, scan floor,
/// mention, staged upload.
fn held(db: &Connection, member: i64, channel: i64) -> Result<[bool; 5]> {
    let mut out = [false; 5];
    for (i, table) in [
        "history_read_state",
        "history_thread_read",
        "history_thread_scan",
        "history_mentions",
        "history_uploads",
    ]
    .iter()
    .enumerate()
    {
        out[i] = db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE member_id = ?1 AND channel_id = ?2)"),
            params![member, channel],
            |r| r.get(0),
        )?;
    }
    Ok(out)
}

const ALL: [bool; 5] = [true; 5];
const NONE: [bool; 5] = [false; 5];

#[test]
fn account_edits_drop_rows_exactly_when_view_access_goes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = store_dir(temp.path(), "host")?;
    let mut db = product::open_store(&dir, true)?;
    let boot = accounts::bootstrap(&mut db)?;
    let (owner_id, owner) = join(&mut db, boot["invite"].as_str().unwrap(), "Owner")?;
    let mut members = Vec::new();
    let invite_expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3600;
    for name in ["Ada", "Bo", "Cy"] {
        let invite = run(
            &mut db,
            &owner,
            json!({"op":"create_invite","expires_at": invite_expiry,"max_uses":1}),
        )?["invite"]
            .as_str()
            .unwrap()
            .to_owned();
        members.push(join(&mut db, &invite, name)?.0);
    }
    let (ada, bo, cy) = (members[0], members[1], members[2]);
    let section = run(&mut db, &owner, json!({"op":"create_section","name":"Team"}))?["section_id"]
        .as_i64()
        .unwrap();
    let mut channels = Vec::new();
    for name in ["plans", "notes", "loose"] {
        let sec = if name == "loose" { Value::Null } else { json!(section) };
        channels.push(
            run(
                &mut db,
                &owner,
                json!({"op":"create_channel","name":name,"kind":"text","private":false,"section_id":sec}),
            )?["channel_id"]
                .as_i64()
                .unwrap(),
        );
    }
    let (plans, notes, loose) = (channels[0], channels[1], channels[2]);
    let role = run(&mut db, &owner, json!({"op":"create_role","name":"Crew"}))?["role_id"]
        .as_i64()
        .unwrap();
    run(&mut db, &owner, json!({"op":"assign_role","role_id":role,"member_id":ada}))?;
    let everyone = permissions::everyone_role_id(&db)?;
    let all_channels = [accounts::GENERAL_TEXT, plans, notes, loose];
    let fill = |db: &Connection| -> Result<()> {
        let mut pairs = BTreeSet::new();
        for m in [owner_id, ada, bo, cy] {
            for c in all_channels {
                if permissions::can_view_channel(db, m, c)? {
                    pairs.insert((m, c));
                }
            }
        }
        for &(_, c) in &pairs {
            db.execute(
                "INSERT OR IGNORE INTO history_messages(id, channel_id, seq, author_id, client_message_id,
                     payload_hash, body, body_bytes, created_at_ms)
                 VALUES (1000 + ?1, ?1, 1000, NULL, 'seed', 'h', 'b', 1, 0)",
                [c],
            )?;
        }
        let tx = db.unchecked_transaction()?;
        for &(m, c) in &pairs {
            tx.execute(
                "INSERT OR IGNORE INTO history_read_state(member_id, channel_id, last_read_seq, updated_at_ms)
                 VALUES (?1, ?2, 0, 0)",
                params![m, c],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO history_thread_read(member_id, channel_id, root_seq, last_read_seq)
                 VALUES (?1, ?2, 1, 0)",
                params![m, c],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO history_thread_scan(member_id, channel_id, through_seq) VALUES (?1, ?2, 0)",
                params![m, c],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO history_mentions(member_id, channel_id, seq, message_id)
                 VALUES (?1, ?2, 1000, 1000 + ?2)",
                params![m, c],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO history_uploads(id, channel_id, member_id, filename, content_type,
                     size_bytes, state, created_at_ms, updated_at_ms, expires_at_ms)
                 VALUES (?1, ?2, ?3, 'f', 'text/plain', 1, 'staging', 0, 0, 9999999999999)",
                params![format!("u{m}-{c}"), c, m],
            )?;
        }
        tx.commit()?;
        Ok(())
    };

    // (a) The section is Crew-only: everyone denied view, Crew allowed.
    run(
        &mut db,
        &owner,
        json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":everyone,"allow":[],"deny":["view_channels"]}),
    )?;
    run(
        &mut db,
        &owner,
        json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
    )?;
    fill(&db)?;
    assert_eq!(held(&db, ada, plans)?, ALL);
    assert_eq!(held(&db, bo, plans)?, NONE);
    // A non-view edit keeps everything.
    run(&mut db, &owner, json!({"op":"update_role","role_id":role,"permissions":["send_messages","speak"]}))?;
    assert_eq!(held(&db, ada, plans)?, ALL);
    // (c) Removing the Crew view allow on the section: Ada loses both
    // section channels, the loose and general channels stay.
    run(
        &mut db,
        &owner,
        json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":role,"allow":[],"deny":[]}),
    )?;
    assert_eq!(held(&db, ada, plans)?, NONE);
    assert_eq!(held(&db, ada, notes)?, NONE);
    assert_eq!(held(&db, ada, loose)?, ALL);
    assert_eq!(held(&db, owner_id, plans)?, ALL, "the owner sees everything");

    // (b) A view deny on a channel, for one member.
    run(
        &mut db,
        &owner,
        json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":everyone,"allow":[],"deny":[]}),
    )?;
    fill(&db)?;
    assert_eq!(held(&db, bo, plans)?, ALL);
    run(
        &mut db,
        &owner,
        json!({"op":"set_channel_overrides","channel_id":loose,"target_type":"member","target_id":bo,"allow":[],"deny":["view_channels"]}),
    )?;
    assert_eq!(held(&db, bo, loose)?, NONE);
    assert_eq!(held(&db, cy, loose)?, ALL);
    // (b) A view deny on a section, for a role.
    run(
        &mut db,
        &owner,
        json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":role,"allow":[],"deny":["view_channels"]}),
    )?;
    assert_eq!(held(&db, ada, plans)?, NONE);
    assert_eq!(held(&db, bo, plans)?, ALL);

    // (a) Removing view_channels from a role whose holder relies on it.
    run(
        &mut db,
        &owner,
        json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":role,"allow":[],"deny":[]}),
    )?;
    run(&mut db, &owner, json!({"op":"update_role","role_id":everyone,"permissions":["send_messages","connect_voice","speak"]}))?;
    run(&mut db, &owner, json!({"op":"update_role","role_id":role,"permissions":["view_channels","send_messages"]}))?;
    fill(&db)?;
    assert_eq!(held(&db, ada, notes)?, ALL);
    assert_eq!(held(&db, bo, notes)?, NONE);
    run(&mut db, &owner, json!({"op":"update_role","role_id":role,"permissions":["send_messages"]}))?;
    assert_eq!(held(&db, ada, notes)?, NONE);
    assert_eq!(held(&db, owner_id, notes)?, ALL);
    // (a) Removing administrator from a role.
    run(&mut db, &owner, json!({"op":"update_role","role_id":role,"permissions":["administrator"]}))?;
    fill(&db)?;
    assert_eq!(held(&db, ada, notes)?, ALL);
    run(&mut db, &owner, json!({"op":"update_role","role_id":role,"permissions":["view_channels"]}))?;
    assert_eq!(held(&db, ada, notes)?, ALL, "view_channels alone still shows the channel");
    run(&mut db, &owner, json!({"op":"update_role","role_id":role,"permissions":["administrator"]}))?;
    run(&mut db, &owner, json!({"op":"update_role","role_id":role,"permissions":[]}))?;
    assert_eq!(held(&db, ada, notes)?, NONE);

    // (d) Moving a channel out of a section that allowed view: the move keeps
    // what the channel showed (materialized overrides), so nothing goes;
    // a move into a section that denies view takes it.
    run(&mut db, &owner, json!({"op":"update_role","role_id":everyone,"permissions":["view_channels","send_messages","connect_voice","speak"]}))?;
    run(
        &mut db,
        &owner,
        json!({"op":"set_section_overrides","section_id":section,"target_type":"member","target_id":cy,"allow":[],"deny":["view_channels"]}),
    )?;
    fill(&db)?;
    assert_eq!(held(&db, cy, plans)?, NONE);
    assert_eq!(held(&db, cy, loose)?, ALL);
    let moved = run(
        &mut db,
        &owner,
        json!({"op":"move_channel","channel_id":plans,"section_id":Value::Null,"position":0}),
    )?;
    assert_eq!(moved["access_lost"], json!([]));
    assert_eq!(held(&db, ada, plans)?, ALL);
    let moved = run(
        &mut db,
        &owner,
        json!({"op":"move_channel","channel_id":loose,"section_id":section,"position":0}),
    )?;
    assert_eq!(moved["access_lost"], json!([{"member_id": cy, "channel_id": loose}]));
    assert_eq!(held(&db, cy, loose)?, NONE);
    assert_eq!(held(&db, ada, loose)?, ALL);
    assert_eq!(held(&db, bo, loose)?, NONE, "Bo's own deny on the channel stays");
    Ok(())
}

fn tagged_objects(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type IN ('view', 'trigger') AND instr(sql, ?1) > 0",
        [TAG],
        |r| r.get(0),
    )?)
}

#[test]
fn start_up_reconciles_once_and_again_after_an_older_host() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = store_dir(temp.path(), "host")?;
    let expected = {
        let db = product::open_store(&dir, true)?;
        let n = tagged_objects(&db)?;
        assert!(n >= 30, "views and triggers carry the tag: {n}");
        db.execute_batch(
            "INSERT INTO members(id, display_name, rank, joined_at) VALUES (10, 'A', 'member', 0);
             INSERT INTO channels(id, name, kind) VALUES (3, 'c', 'text');
             INSERT INTO channel_overrides(channel_id, target_type, target_id, allow_bits, deny_bits)
                 VALUES (3, 'member', 10, 0, 1);",
        )?;
        n
    };
    // A row the triggers never saw (written behind their back) stays on a
    // normal start: start-up no longer scans every row.
    let plant = |db: &Connection| -> Result<()> {
        db.execute(
            "INSERT OR IGNORE INTO history_read_state(member_id, channel_id, last_read_seq, updated_at_ms)
             VALUES (10, 3, 0, 0)",
            [],
        )?;
        Ok(())
    };
    let stale = |db: &Connection| -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM history_read_state WHERE member_id = 10 AND channel_id = 3)",
            [],
            |r| r.get(0),
        )?)
    };
    {
        let db = product::open_store(&dir, false)?;
        plant(&db)?;
    }
    {
        let db = product::open_store(&dir, false)?;
        assert!(stale(&db)?, "a current store is not reconciled again");
        assert_eq!(tagged_objects(&db)?, expected);
        // An rc.4 host runs on the store: its start recreates its triggers
        // (and reconciles). Plant a row again for rc.5's start to find.
        install_rc4(&db)?;
        assert!(!stale(&db)?);
        assert_eq!(tagged_objects(&db)?, 0);
        plant(&db)?;
    }
    {
        let db = product::open_store(&dir, false)?;
        assert!(!stale(&db)?, "rc.5 reinstalls and reconciles after an rc.4 start");
        assert_eq!(tagged_objects(&db)?, expected);
        let legacy: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN
                ('drop_read_state_on_grant_loss', 'release_uploads_on_grant_loss')",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(legacy, 0, "the channel_grants triggers are gone");
        // A trigger altered in place with its tag kept (a later edit without
        // a version bump, or a hand edit).
        db.execute_batch(&format!(
            "DROP TRIGGER drop_read_state_on_channel_override_ins;
             CREATE TRIGGER drop_read_state_on_channel_override_ins AFTER INSERT ON channel_overrides
             WHEN 0 BEGIN /* {TAG} */ SELECT 1; END;"
        ))?;
        assert_eq!(tagged_objects(&db)?, expected);
        plant(&db)?;
    }
    let trigger_sql = |db: &Connection| -> Result<String> {
        Ok(db.query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'drop_read_state_on_channel_override_ins'",
            [],
            |r| r.get(0),
        )?)
    };
    {
        let db = product::open_store(&dir, false)?;
        assert!(!stale(&db)?, "an altered trigger is noticed and the rows reconciled");
        assert!(trigger_sql(&db)?.contains("deny_bits"), "the trigger is this version's again");
        // A command's hold left behind (it never commits; a store edited by
        // hand could have one): start-up clears it so the triggers act.
        db.execute("INSERT INTO access_hold(held) VALUES (1)", [])?;
        plant(&db)?;
    }
    {
        let db = product::open_store(&dir, false)?;
        assert!(!stale(&db)?);
        let held: i64 = db.query_row("SELECT count(*) FROM access_hold", [], |r| r.get(0))?;
        assert_eq!(held, 0);
        assert_eq!(tagged_objects(&db)?, expected);
    }
    Ok(())
}

/// An owner and members joined through invites, on a fresh product store.
struct Host {
    _temp: tempfile::TempDir,
    db: Connection,
    owner: String,
    owner_id: i64,
    members: Vec<i64>,
}

impl Host {
    fn new(names: &[&str]) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let dir = store_dir(temp.path(), "host")?;
        let mut db = product::open_store(&dir, true)?;
        let boot = accounts::bootstrap(&mut db)?;
        let (owner_id, owner) = join(&mut db, boot["invite"].as_str().unwrap(), "Owner")?;
        let mut members = Vec::new();
        let invite_expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 3600;
        for name in names {
            let invite = run(
                &mut db,
                &owner,
                json!({"op":"create_invite","expires_at": invite_expiry,"max_uses":1}),
            )?["invite"]
                .as_str()
                .unwrap()
                .to_owned();
            members.push(join(&mut db, &invite, name)?.0);
        }
        Ok(Self { _temp: temp, db, owner, owner_id, members })
    }

    fn run(&mut self, body: Value) -> Result<Value> {
        run(&mut self.db, &self.owner, body)
    }

    fn id(&mut self, body: Value, field: &str) -> Result<i64> {
        Ok(self.run(body)?[field].as_i64().unwrap())
    }

    /// Gives `member` every row kind in `channel` (a message to point at
    /// included), as `populate` does.
    fn give_rows(&self, member: i64, channel: i64) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO history_messages(id, channel_id, seq, author_id, client_message_id,
                 payload_hash, body, body_bytes, created_at_ms)
             VALUES (1000 + ?1, ?1, 1000, NULL, 'seed-' || ?1, 'h', 'b', 1, 0)",
            [channel],
        )?;
        self.db.execute_batch(&format!(
            "INSERT OR IGNORE INTO history_read_state(member_id, channel_id, last_read_seq, updated_at_ms)
                 VALUES ({member}, {channel}, 0, 0);
             INSERT OR IGNORE INTO history_thread_read(member_id, channel_id, root_seq, last_read_seq)
                 VALUES ({member}, {channel}, 1, 0);
             INSERT OR IGNORE INTO history_thread_scan(member_id, channel_id, through_seq)
                 VALUES ({member}, {channel}, 0);
             INSERT OR IGNORE INTO history_mentions(member_id, channel_id, seq, message_id)
                 VALUES ({member}, {channel}, 1000, 1000 + {channel});
             INSERT OR IGNORE INTO history_uploads(id, channel_id, member_id, filename, content_type,
                 size_bytes, state, created_at_ms, updated_at_ms, expires_at_ms)
                 VALUES ('u{member}-{channel}', {channel}, {member}, 'f', 'text/plain', 1, 'staging', 0, 0, 9999999999999);"
        ))?;
        Ok(())
    }

    fn clock(&self, member: i64) -> Result<(i64, i64)> {
        Ok(self
            .db
            .query_row(
                "SELECT clock, reset FROM history_read_clock WHERE member_id = ?1",
                [member],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0)))
    }
}

use rusqlite::OptionalExtension as _;

/// Review finding 1: a channel leaving a section whose `everyone` role is
/// denied view and a custom role allowed it. Copying the section overrides
/// onto the channel must never pass through a state where the deny is there
/// and the allow is not yet.
#[test]
fn leaving_a_private_section_keeps_rows_of_members_who_still_view() -> Result<()> {
    for op in ["move_unsectioned", "move_other_section", "set_channel_section", "reorder_channels", "delete_section"] {
        let mut host = Host::new(&["Ada", "Bo"])?;
        let (ada, bo) = (host.members[0], host.members[1]);
        let everyone = permissions::everyone_role_id(&host.db)?;
        // A role id above the everyone role's, so its override sorts after.
        let crew = host.id(json!({"op":"create_role","name":"Crew"}), "role_id")?;
        assert!(crew > everyone);
        host.run(json!({"op":"assign_role","role_id":crew,"member_id":ada}))?;
        let private = host.id(json!({"op":"create_section","name":"Private"}), "section_id")?;
        let other = host.id(json!({"op":"create_section","name":"Other"}), "section_id")?;
        host.run(json!({"op":"set_section_overrides","section_id":private,"target_type":"role","target_id":everyone,"allow":[],"deny":["view_channels"]}))?;
        host.run(json!({"op":"set_section_overrides","section_id":private,"target_type":"role","target_id":crew,"allow":["view_channels"],"deny":[]}))?;
        let secret = host.id(
            json!({"op":"create_channel","name":"secret","kind":"text","private":false,"section_id":private}),
            "channel_id",
        )?;
        assert!(permissions::can_view_channel(&host.db, ada, secret)?);
        assert!(!permissions::can_view_channel(&host.db, bo, secret)?);
        host.give_rows(ada, secret)?;
        host.give_rows(host.owner_id, secret)?;
        let clock_before = host.clock(ada)?;
        let reply = match op {
            "move_unsectioned" => host.run(json!({"op":"move_channel","channel_id":secret,"section_id":Value::Null,"position":0}))?,
            "move_other_section" => host.run(json!({"op":"move_channel","channel_id":secret,"section_id":other,"position":0}))?,
            "set_channel_section" => host.run(json!({"op":"set_channel_section","channel_id":secret,"section_id":other}))?,
            "reorder_channels" => host.run(json!({"op":"reorder_channels","section_id":other,"channel_ids":[secret]}))?,
            _ => host.run(json!({"op":"delete_section","section_id":private}))?,
        };
        assert!(permissions::can_view_channel(&host.db, ada, secret)?, "{op}");
        assert!(!permissions::can_view_channel(&host.db, bo, secret)?, "{op}");
        if let Some(lost) = reply.get("access_lost") {
            assert_eq!(lost, &json!([]), "{op}");
        }
        assert_eq!(held(&host.db, ada, secret)?, ALL, "{op}: Ada still views the channel");
        assert_eq!(held(&host.db, host.owner_id, secret)?, ALL, "{op}");
        assert_eq!(host.clock(ada)?, clock_before, "{op}: nothing dropped, the read clock stays");
    }
    Ok(())
}

/// Review finding 2: deleting a role whose section deny is outweighed by its
/// own channel allow. Its holders keep view through `everyone`; at no point
/// may the channel allow be gone while the section deny and the role still
/// apply.
#[test]
fn deleting_a_role_keeps_rows_of_holders_who_still_view() -> Result<()> {
    let mut host = Host::new(&["Ada"])?;
    let ada = host.members[0];
    let restricted = host.id(json!({"op":"create_role","name":"Restricted"}), "role_id")?;
    host.run(json!({"op":"assign_role","role_id":restricted,"member_id":ada}))?;
    let sec = host.id(json!({"op":"create_section","name":"Sec"}), "section_id")?;
    let chan = host.id(
        json!({"op":"create_channel","name":"chan","kind":"text","private":false,"section_id":sec}),
        "channel_id",
    )?;
    host.run(json!({"op":"set_section_overrides","section_id":sec,"target_type":"role","target_id":restricted,"allow":[],"deny":["view_channels"]}))?;
    host.run(json!({"op":"set_channel_overrides","channel_id":chan,"target_type":"role","target_id":restricted,"allow":["view_channels"],"deny":[]}))?;
    assert!(permissions::can_view_channel(&host.db, ada, chan)?);
    host.give_rows(ada, chan)?;
    let clock_before = host.clock(ada)?;
    let reply = host.run(json!({"op":"delete_role","role_id":restricted}))?;
    assert_eq!(reply["access_lost"], json!([]));
    assert!(permissions::can_view_channel(&host.db, ada, chan)?);
    assert_eq!(held(&host.db, ada, chan)?, ALL, "Ada still views the channel");
    assert_eq!(host.clock(ada)?, clock_before);
    Ok(())
}

const TABLES: [&str; 5] = [
    "history_read_state",
    "history_thread_read",
    "history_thread_scan",
    "history_mentions",
    "history_uploads",
];

/// Every (member, channel, table) row the access triggers look after.
fn held_rows(db: &Connection) -> Result<BTreeSet<(i64, i64, usize)>> {
    let mut out = BTreeSet::new();
    for (i, table) in TABLES.iter().enumerate() {
        let rows: Vec<(i64, i64)> = db
            .prepare(&format!("SELECT member_id, channel_id FROM {table}"))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        out.extend(rows.into_iter().map(|(m, c)| (m, c, i)));
    }
    Ok(out)
}

fn clocks(db: &Connection) -> Result<std::collections::BTreeMap<i64, (i64, i64)>> {
    Ok(db
        .prepare("SELECT member_id, clock, reset FROM history_read_clock")?
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Account commands, single edits and the multi-statement ones (moves,
/// reorders, section and role deletes), on a host whose sections are private
/// to roles: after every command a member keeps exactly the rows of the
/// channels they still view, and the read clock moves only for members who
/// lost rows.
fn command_run(seed_value: u64, steps: usize) -> Result<()> {
    let mut rng = Rng(seed_value, true);
    let mut host = Host::new(&["Ada", "Bo", "Cy", "Di", "Ed", "Fy"])?;
    let mut members = host.members.clone();
    members.push(host.owner_id);
    let everyone = permissions::everyone_role_id(&host.db)?;
    const PERMS: [&str; 4] = ["view_channels", "send_messages", "connect_voice", "administrator"];
    const OVERRIDE_PERMS: [&str; 2] = ["view_channels", "send_messages"];
    let pick_perms = |rng: &mut Rng, perms: &[&'static str], admin_percent: u64| -> Vec<&'static str> {
        perms
            .iter()
            .copied()
            .filter(|p| if *p == "administrator" { rng.chance(admin_percent) } else { rng.chance(50) })
            .collect()
    };
    let mut roles = Vec::new();
    for name in ["Crew", "Ops", "Guests"] {
        let role = host.id(json!({"op":"create_role","name":name}), "role_id")?;
        roles.push(role);
    }
    let new_section = |host: &mut Host, rng: &mut Rng, roles: &[i64], name: &str| -> Result<i64> {
        let section = host.id(json!({"op":"create_section","name":name}), "section_id")?;
        // Private to a role: everyone denied view, the role allowed.
        host.run(json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":everyone,"allow":[],"deny":["view_channels"]}))?;
        host.run(json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":rng.pick(roles),"allow":["view_channels"],"deny":[]}))?;
        if rng.chance(50) {
            // A role denied the section and allowed on one of its channels
            // comes in later through channel overrides.
            host.run(json!({"op":"set_section_overrides","section_id":section,"target_type":"role","target_id":rng.pick(roles),"allow":[],"deny":["view_channels"]}))?;
        }
        Ok(section)
    };
    let mut sections = Vec::new();
    for i in 0..3 {
        sections.push(new_section(&mut host, &mut rng, &roles, &format!("s{i}"))?);
    }
    let mut channels = vec![accounts::GENERAL_TEXT];
    for i in 0..6 {
        let sec = if i % 3 == 2 { Value::Null } else { json!(sections[i % 2]) };
        channels.push(host.id(
            json!({"op":"create_channel","name":format!("c{i}"),"kind":"text","private":false,"section_id":sec}),
            "channel_id",
        )?);
    }
    for &m in &host.members.clone() {
        for &r in &roles {
            if rng.chance(45) {
                host.run(json!({"op":"assign_role","role_id":r,"member_id":m}))?;
            }
        }
    }
    let mut losing_steps = 0;
    let mut kept_through_multi = 0;
    for step in 0..steps {
        let viewable: BTreeSet<(i64, i64)> = {
            let mut out = BTreeSet::new();
            for &m in &members {
                for &c in &channels {
                    if permissions::can_view_channel(&host.db, m, c)? {
                        out.insert((m, c));
                    }
                }
            }
            out
        };
        for &(m, c) in &viewable {
            host.give_rows(m, c)?;
        }
        let rows_before = held_rows(&host.db)?;
        let clocks_before = clocks(&host.db)?;
        let channel = rng.pick(&channels[1..]);
        let section = rng.pick(&sections);
        let maybe_section = if rng.chance(30) { Value::Null } else { json!(section) };
        let role = rng.pick(&roles);
        let any_role = if rng.chance(25) { everyone } else { role };
        let (multi, body) = match rng.below(12) {
            0 => (false, json!({"op":"update_role","role_id":any_role,"permissions":pick_perms(&mut rng, &PERMS, if any_role == everyone { 0 } else { 10 })})),
            1 => {
                let (tt, tid) = if rng.chance(30) { ("member", rng.pick(&members)) } else { ("role", any_role) };
                (false, json!({"op":"set_channel_overrides","channel_id":channel,"target_type":tt,"target_id":tid,
                    "allow":pick_perms(&mut rng, &OVERRIDE_PERMS, 0),"deny":pick_perms(&mut rng, &OVERRIDE_PERMS, 0)}))
            }
            2 => {
                let (tt, tid) = if rng.chance(30) { ("member", rng.pick(&members)) } else { ("role", any_role) };
                (false, json!({"op":"set_section_overrides","section_id":section,"target_type":tt,"target_id":tid,
                    "allow":pick_perms(&mut rng, &OVERRIDE_PERMS, 0),"deny":pick_perms(&mut rng, &OVERRIDE_PERMS, 0)}))
            }
            3 => (false, json!({"op":"assign_role","role_id":role,"member_id":rng.pick(&host.members)})),
            4 => (false, json!({"op":"unassign_role","role_id":role,"member_id":rng.pick(&host.members)})),
            5 | 6 => (true, json!({"op":"move_channel","channel_id":channel,"section_id":maybe_section,"position":rng.below(3)})),
            7 => (true, json!({"op":"set_channel_section","channel_id":channel,"section_id":maybe_section})),
            8 => {
                let mut ids: Vec<i64> = channels[1..].iter().copied().filter(|_| rng.chance(40)).collect();
                if ids.is_empty() {
                    ids.push(channel);
                }
                (true, json!({"op":"reorder_channels","section_id":maybe_section,"channel_ids":ids}))
            }
            9 => (true, json!({"op":"delete_section","section_id":section})),
            _ => (true, json!({"op":"delete_role","role_id":role})),
        };
        let reply = host.run(body.clone());
        let now_viewable: BTreeSet<(i64, i64)> = {
            let mut out = BTreeSet::new();
            for &m in &members {
                for &c in &channels {
                    if permissions::can_view_channel(&host.db, m, c)? {
                        out.insert((m, c));
                    }
                }
            }
            out
        };
        let rows_after = held_rows(&host.db)?;
        let clocks_after = clocks(&host.db)?;
        let mut lost_members = BTreeSet::new();
        for &(m, c, table) in &rows_before {
            let kept = rows_after.contains(&(m, c, table));
            assert_eq!(
                kept,
                now_viewable.contains(&(m, c)),
                "seed {seed_value} step {step}: member {m} channel {c} {} after {body}",
                TABLES[table]
            );
            if !kept {
                lost_members.insert(m);
            }
        }
        for (m, before) in &clocks_before {
            if !lost_members.contains(m) {
                assert_eq!(
                    clocks_after.get(m),
                    Some(before),
                    "seed {seed_value} step {step}: member {m} lost no rows, yet the read clock moved after {body}"
                );
            }
        }
        if let Some(lost) = reply.as_ref().ok().and_then(|r| r.get("access_lost")).and_then(Value::as_array) {
            for pair in lost {
                let pair = (pair["member_id"].as_i64().unwrap(), pair["channel_id"].as_i64().unwrap());
                assert!(!now_viewable.contains(&pair), "seed {seed_value} step {step}: {pair:?} after {body}");
            }
        }
        if !lost_members.is_empty() {
            losing_steps += 1;
        }
        if multi && reply.is_ok() {
            kept_through_multi += viewable.intersection(&now_viewable).count();
        }
        // Keep the cast: a deleted section or role is made again (only
        // adding access; the next step checks from there).
        match body["op"].as_str().unwrap() {
            "delete_section" if reply.is_ok() => {
                let fresh = new_section(&mut host, &mut rng, &roles, &format!("n{step}"))?;
                sections.retain(|&s| s != section);
                sections.push(fresh);
            }
            "delete_role" if reply.is_ok() => {
                let fresh = host.id(json!({"op":"create_role","name":format!("r{step}")}), "role_id")?;
                roles.retain(|&r| r != role);
                roles.push(fresh);
                for &m in &host.members.clone() {
                    if rng.chance(45) {
                        host.run(json!({"op":"assign_role","role_id":fresh,"member_id":m}))?;
                    }
                }
                for &s in &sections {
                    if rng.chance(30) {
                        host.run(json!({"op":"set_section_overrides","section_id":s,"target_type":"role","target_id":fresh,"allow":["view_channels"],"deny":[]}))?;
                    }
                }
            }
            _ => {}
        }
    }
    assert!(
        losing_steps * 20 >= steps,
        "seed {seed_value}: only {losing_steps} of {steps} commands took access"
    );
    eprintln!(
        "seed {seed_value:#x}: {losing_steps} of {steps} commands took access; {kept_through_multi} pairs kept view through multi-statement commands"
    );
    Ok(())
}

#[test]
fn randomized_commands_drop_rows_exactly_when_view_access_goes() -> Result<()> {
    for seed_value in [0x9E37_79B9_7F4A_7C15, 0xD1B5_4A32_D192_ED03, 0x5851_F42D_4C95_7F2D, 7] {
        command_run(seed_value, 150)?;
    }
    Ok(())
}
