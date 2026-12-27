//! Recovery from the owner health page (UX work package 12).
//!
//! `noise-server restore` is the only mutating recovery command (no `--undo` or
//! `--discard`). It keeps six invariants (see `health::restore`), each enforced
//! by dedicated tests here:
//!
//! 1. **One lock (`.restore-lock`) covers every restore-tool operation**
//!    (including `--check`; mutating `restore` also holds `host.lock`
//!    fail-closed, and host startup checks `.restore-journal` before reading
//!    state):
//!    `the_lock_is_held_throughout`,
//!    `concurrent_ops_cannot_race_a_running_check`,
//!    `host_startup_checks_pending_journal_before_reading_certificates`.
//! 2. **Every non-bookkeeping live entry moves aside (never deleted):**
//!    `.pre-restore-<UTC>-<hash12>[-n]` keeps the replaced live state,
//!    including any non-allowlisted stray files or directories such as
//!    `admin.port/`, so the restored state holds only the archive's allowlisted
//!    content and the host starts cleanly:
//!    `a_good_backup_replaces_the_state_and_the_live_one_is_set_aside`,
//!    `swap_moves_all_non_allowlisted_live_entries_aside_and_host_starts`.
//! 3. **Idempotent per archive (`.restore-applied`):**
//!    retrying a restore of the same archive (e.g. after lost stdout) exits 0
//!    as a no-op without creating a second set-aside; a different archive sets
//!    aside normally:
//!    `idempotent_retry_and_different_archive_restore`.
//! 4. **One journal kind (`restore`), finish-and-stop recovery, clear errors on
//!    removed/unknown/non-UTF-8 journals:**
//!    `every_step_resumes_after_a_crash_also_during_its_recovery`,
//!    `retrying_an_interrupted_restore_finishes_it_and_stops`,
//!    `old_removed_kind_unknown_and_non_utf8_journals_give_actionable_errors`,
//!    `the_compose_steps_finish_an_interrupted_swap`.
//! 5. **Preflight equals "the host will start"** (allowlist + real host loaders
//!    in `.restore-work/`):
//!    `an_unusable_backup_changes_nothing`,
//!    `allowlist_and_host_startup_paths`.
//! 6. **Strict tar/gzip archive endings and extended headers:**
//!    `a_truncated_or_malformed_archive_changes_nothing`.
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use noise_relay::{
    health::{
        self, Deployment,
        restore::{self, Action, Options},
    },
    identity, product, transport,
};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Fixtures: real states and hand-made archives
// ---------------------------------------------------------------------------

/// Tag `dir`'s SQLite store with `label` (inside the real `server_profile`
/// table, keeping only allowlisted files in the state directory).
fn set_marker(dir: &Path, label: &str) {
    let db = product::open_store(dir, false).unwrap();
    db.execute(
        "INSERT INTO server_profile(id, name) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name",
        [label],
    )
    .unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
}

/// A complete, claimed Noise state in `dir`, tagged with `label`.
fn make_state(dir: &Path, label: &str) {
    identity::initialize(dir).unwrap();
    product::open_store(dir, true).unwrap().execute(
        "INSERT INTO members(id, display_name, rank, joined_at) VALUES (1, 'Owner', 'owner', 100)",
        [],
    ).unwrap();
    set_marker(dir, label);
}

fn marker(dir: &Path) -> Option<String> {
    if !dir.join("noise.sqlite3").is_file() {
        return None;
    }
    // A running host writes the database while it is copied below (the main
    // file, the WAL and the shm are copied one after the other, so the copy
    // can be torn): a read that fails is retried before it counts as "no marker".
    for _ in 0..40 {
        if let Some(name) = read_marker_copy(dir) {
            return Some(name);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

fn read_marker_copy(dir: &Path) -> Option<String> {
    // Copy to a scratch tempdir so reading a WAL-mode database never creates
    // `-shm` / `-wal` sidecar files inside `dir` and works on `\\?\` paths.
    let tmp = TempDir::new().ok()?;
    for name in ["noise.sqlite3", "noise.sqlite3-wal", "noise.sqlite3-shm", "noise.sqlite3-journal"] {
        let src = dir.join(name);
        if src.is_file() {
            let dst = tmp.path().join(name);
            fs::copy(&src, &dst).ok()?;
            if let Ok(mut perms) = fs::metadata(&dst).map(|m| m.permissions())
                && perms.readonly()
            {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&dst, perms);
            }
        }
    }
    let db = rusqlite::Connection::open_with_flags(
        tmp.path().join("noise.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    db.query_row("SELECT name FROM server_profile WHERE id = 1", [], |r| r.get(0))
        .ok()
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    health::hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref())
}

fn aside_name(stamp: &str, archive: &Path) -> String {
    let hash = sha256_file(archive);
    format!(".pre-restore-{stamp}-{}", &hash[..12])
}

enum Entry {
    Dir,
    File(Vec<u8>),
    Link(&'static str),
}

fn header(path: &str, kind: u8, size: u64, link: &str) -> [u8; 512] {
    let mut h = [0u8; 512];
    let n = path.len().min(100);
    h[..n].copy_from_slice(&path.as_bytes()[..n]);
    let octal = |h: &mut [u8; 512], at: usize, len: usize, value: u64| {
        let text = format!("{value:0width$o}\0", width = len - 1);
        h[at..at + len].copy_from_slice(text.as_bytes());
    };
    octal(&mut h, 100, 8, if kind == b'5' { 0o755 } else { 0o644 });
    octal(&mut h, 108, 8, 0);
    octal(&mut h, 116, 8, 0);
    octal(&mut h, 124, 12, size);
    octal(&mut h, 136, 12, 0);
    h[156] = kind;
    h[157..157 + link.len()].copy_from_slice(link.as_bytes());
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

/// One raw tar record (header + padded payload).
fn raw_record(path: &str, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&header(path, kind, payload.len() as u64, ""));
    out.extend_from_slice(payload);
    out.resize(out.len().div_ceil(512) * 512, 0);
    out
}

/// Format a single POSIX PAX record (`<len> <key>=<value>\n`).
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let body = format!(" {key}={value}\n");
    let mut len = body.len() + 1;
    loop {
        let s = format!("{len}{body}");
        if s.len() == len {
            return s.into_bytes();
        }
        len = s.len();
    }
}

/// The tar members of `entries`, without the end-of-archive blocks.
fn tar_members(entries: &[(String, Entry)]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (path, entry) in entries {
        if path.len() > 100 {
            let mut long = path.as_bytes().to_vec();
            long.push(0);
            tar.extend_from_slice(&raw_record("././@LongLink", b'L', &long));
        }
        match entry {
            Entry::Dir => tar.extend_from_slice(&header(path, b'5', 0, "")),
            Entry::Link(to) => tar.extend_from_slice(&header(path, b'2', 0, to)),
            Entry::File(data) => {
                tar.extend_from_slice(&header(path, b'0', data.len() as u64, ""));
                tar.extend_from_slice(data);
                tar.resize(tar.len().div_ceil(512) * 512, 0);
            }
        }
    }
    tar
}

fn gz(data: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(data).unwrap();
    gz.finish().unwrap()
}

/// A complete `tar.gz` of `entries`.
fn tar_gz(entries: &[(String, Entry)]) -> Vec<u8> {
    let mut tar = tar_members(entries);
    tar.extend_from_slice(&[0; 1024]);
    gz(&tar)
}

/// The entries of `dir` under `top/`, everything included (as a backup
/// without the page's excludes stores them).
fn entries_of(dir: &Path, top: &str) -> Vec<(String, Entry)> {
    let mut out = vec![(format!("{top}/"), Entry::Dir)];
    let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    names.sort_by_key(|e| e.file_name());
    for entry in names {
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => panic!("symlink_metadata({}): {e}", path.display()),
        };
        let name = format!("{top}/{}", entry.file_name().to_string_lossy());
        if meta.is_dir() {
            out.extend(entries_of(&path, &name));
        } else {
            match fs::read(&path) {
                Ok(bytes) => out.push((name, Entry::File(bytes))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => panic!("read({}): {e}", path.display()),
            }
        }
    }
    out
}

/// Every file under `dir` (relative path → bytes), folders as `None`.
fn tree(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(dir: &Path, at: &str, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let rel = format!("{at}{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                out.insert(rel.clone(), None);
                walk(&entry.path(), &format!("{rel}/"), out);
            } else {
                out.insert(rel, Some(fs::read(entry.path()).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, "", &mut out);
    out
}

/// Persistent state tree (excluding lock/restore/runtime entries).
fn state_tree(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    tree(dir)
        .into_iter()
        .filter(|(k, _)| {
            let first = k.split('/').next().unwrap_or("");
            !restore::reserved(first)
        })
        .collect()
}

/// The top-level entries of a state the restore moves (not its own).
fn live_names(state: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(state)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !restore::reserved(n))
        .collect();
    names.sort();
    names
}

/// One live state (tagged `live`), made once and copied: a fresh identity
/// and store per fixture would make the crash test slow.
fn template() -> PathBuf {
    static TEMPLATE: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    let tmp = TEMPLATE.get_or_init(|| {
        let tmp = TempDir::new().unwrap();
        make_state(&tmp.path().join("state"), "live");
        tmp
    });
    tmp.path().join("state")
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            fs::create_dir(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    /// The live state directory, `<root>/data/identity`.
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::named("identity")
    }

    fn named(name: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let state = root.join("data").join(name);
        fs::create_dir_all(&state).unwrap();
        copy_tree(&template(), &state);
        Self { _tmp: tmp, root, state }
    }

    /// A backup of a fresh state tagged `backup`, after `change` edits it.
    fn backup_with(&self, file: &str, change: impl FnOnce(&Path)) -> PathBuf {
        let src = self.root.join("src").join("identity");
        let _ = fs::remove_dir_all(&src);
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        make_state(&src, "backup");
        change(&src);
        self.write(file, tar_gz(&entries_of(&src, "identity")))
    }

    fn backup(&self) -> PathBuf {
        self.backup_with("backup.tgz", |_| {})
    }

    fn write(&self, name: &str, bytes: Vec<u8>) -> PathBuf {
        let path = self.root.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn run(&self, action: Action, stamp: &str) -> anyhow::Result<serde_json::Value> {
        restore::run(
            &self.state,
            &action,
            &Options { stamp: Some(stamp.into()), ..Default::default() },
        )
    }

    fn check(&self, archive: &Path) -> anyhow::Result<serde_json::Value> {
        restore::run(
            &self.state,
            &Action::Archive(archive.into()),
            &Options { check: true, ..Default::default() },
        )
    }

    /// What the restore keeps in the state directory: set-asides, work dir,
    /// applied marker, journal (not its lock files or runtime files).
    fn kept(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.state)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| {
                (n.starts_with(".pre-restore-") || n.starts_with(".restore-"))
                    && n != ".restore-lock"
            })
            .collect();
        names.sort();
        names
    }

    /// Set-aside directories only.
    fn set_asides(&self) -> Vec<String> {
        self.kept()
            .into_iter()
            .filter(|n| n.starts_with(".pre-restore-"))
            .collect()
    }

    /// The live state is the one the fixture started with, untouched.
    fn assert_untouched(&self) {
        assert_eq!(marker(&self.state).as_deref(), Some("live"));
        assert_eq!(
            self.kept(),
            Vec::<String>::new(),
            "no work dir, set-aside, applied marker or journal left behind"
        );
        assert!(
            fs::read_dir(self.state.parent().unwrap()).unwrap().count() == 1,
            "nothing next to the state"
        );
        restore::validate(&self.state).unwrap();
    }
}

const S1: &str = "20261206T100000Z";
const S2: &str = "20261206T110000Z";
const S3: &str = "20261206T120000Z";

fn refused(result: anyhow::Result<serde_json::Value>, needle: &str) {
    let error = format!("{:#}", result.expect_err("the restore must fail"));
    assert!(error.contains(needle), "{needle:?} not in: {error}");
    assert!(error.contains("Nothing was changed"), "{error}");
}

// ---------------------------------------------------------------------------
// noise-server restore
// ---------------------------------------------------------------------------

#[test]
fn unclaimed_archive_is_refused_before_any_swap_even_with_an_ownership_proof() {
    let f = Fixture::new();
    let before = state_tree(&f.state);
    for proof in [true, false] {
        let archive = f.backup_with("unclaimed.tgz", |dir| {
            let db = rusqlite::Connection::open(dir.join("noise.sqlite3")).unwrap();
            db.execute("DELETE FROM members", []).unwrap();
            if proof {
                fs::write(dir.join(".noise-unclaimed"), b"archived proof").unwrap();
            }
        });
        for result in [f.check(&archive), f.run(Action::Archive(archive), S1)] {
            let message = result.unwrap_err().to_string();
            assert!(message.contains("no members. Start with an empty folder instead."), "{message}");
            assert_eq!(message.lines().count(), 1);
            f.assert_untouched();
            assert_eq!(state_tree(&f.state), before);
        }
    }
    let archive = f.backup_with("claimed.tgz", |dir| {
        fs::write(dir.join(".noise-unclaimed"), b"stale proof").unwrap();
    });
    f.run(Action::Archive(archive), S1).unwrap();
    assert!(!f.state.join(".noise-unclaimed").exists());
}

#[test]
fn restore_replays_committed_wal_before_recording_the_swap() {
    // Capture a quiescent writer with a committed change only in the WAL.
    // The files in this archive match a host stopped before checkpointing.
    let f = Fixture::new();
    let source = f.root.join("stopped");
    make_state(&source, "before");
    let writer = rusqlite::Connection::open(source.join("noise.sqlite3")).unwrap();
    writer.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         UPDATE server_profile SET name='committed' WHERE id=1;",
    ).unwrap();
    assert!(source.join("noise.sqlite3-wal").metadata().unwrap().len() > 0);
    let archive = f.write("wal.tgz", tar_gz(&entries_of(&source, "identity")));
    drop(writer);

    f.check(&archive).unwrap();
    f.assert_untouched();
    let first = f.run(Action::Archive(archive.clone()), S1).unwrap();
    assert_eq!(first["changed"], true);
    assert_eq!(marker(&f.state).as_deref(), Some("committed"));
    assert_eq!(marker(Path::new(first["set_aside"].as_str().unwrap())).as_deref(), Some("live"));
    assert!(!f.state.join(".restore-journal").exists());
    let again = f.run(Action::Archive(archive), S2).unwrap();
    assert_eq!(again["already_applied"], true);
    assert_eq!(f.set_asides().len(), 1);
}

#[test]
fn restore_cannot_revive_a_revoked_phone_even_after_interruption() {
    for interrupted in [false, true] {
        let f = Fixture::new();
        let key = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &ring::rand::SystemRandom::new(),
        ).unwrap();
        fs::write(f.state.join("vapid.der"), key.as_ref()).unwrap();
        let open = || rusqlite::Connection::open(f.state.join("noise.sqlite3")).unwrap();
        open().execute_batch(
            "INSERT INTO sessions VALUES(zeroblob(32),1,0);
             INSERT INTO session_expiries VALUES(zeroblob(32),unixepoch()+3600);
             INSERT INTO push_subscriptions(token_hash,binding,endpoint,p256dh,auth,vapid)
             VALUES(zeroblob(32),'device','https://web.push.apple.com/Qtest',zeroblob(65),zeroblob(16),'key');"
        ).unwrap();
        let counts = |db: &rusqlite::Connection| db.query_row(
            "SELECT (SELECT count(*) FROM push_subscriptions), (SELECT count(*) FROM push_consents)",
            [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        ).unwrap();
        assert_eq!(counts(&open()), (1, 1));
        let archive = f.write("phone.tgz", tar_gz(&entries_of(&f.state, "identity")));
        open().execute_batch("PRAGMA foreign_keys=ON; DELETE FROM sessions").unwrap();
        assert_eq!(counts(&open()), (0, 0));
        if interrupted {
            let result = restore::run(&f.state, &Action::Archive(archive.clone()), &Options {
                stamp: Some(S1.into()), crash_at: Some(2), ..Default::default()
            });
            assert!(result.is_err() && f.state.join(product::RESTORE_JOURNAL).exists());
        }
        let applied = f.run(Action::Archive(archive.clone()), S1).unwrap();
        assert_eq!(applied["recovered"] == true, interrupted);
        assert_eq!(fs::read(f.state.join("vapid.der")).unwrap(), key.as_ref());
        assert!(open().query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE token_hash=zeroblob(32))", [], |r| r.get::<_, bool>(0)).unwrap());
        assert_eq!(counts(&open()), (0, 0));
        assert_eq!(f.run(Action::Archive(archive), S2).unwrap()["already_applied"], true);
        assert_eq!(counts(&product::open_store(&f.state, false).unwrap()), (0, 0));
    }
}

#[test]
fn a_good_backup_replaces_the_state_and_the_live_one_is_set_aside() {
    let f = Fixture::new();
    let archive = f.backup();
    let hash = sha256_file(&archive);
    // --check validates and changes nothing.
    let checked = f.check(&archive).unwrap();
    assert_eq!(checked["changed"], false);
    assert_eq!(checked["archive_sha256"], hash);
    f.assert_untouched();
    let before = tree(&f.state);
    restore::validate(&f.state).unwrap();
    assert_eq!(
        tree(&f.state),
        before,
        "preflight runs outside the state dir and never mutates it"
    );
    let live = state_tree(&f.state);

    let report = f.run(Action::Archive(archive.clone()), S1).unwrap();
    assert_eq!(report["changed"], true);
    assert_eq!(report["archive_sha256"], hash);
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));
    restore::validate(&f.state).unwrap();
    let expected_aside = aside_name(S1, &archive);
    let aside = f.state.join(&expected_aside);
    assert_eq!(PathBuf::from(report["set_aside"].as_str().unwrap()), aside);
    assert_eq!(
        state_tree(&aside),
        live,
        "the live state is kept byte for byte, not deleted"
    );
    assert_eq!(f.set_asides(), vec![expected_aside]);
    // `.restore-applied` records the archive SHA-256 and op_id.
    let applied: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(f.state.join(product::RESTORE_APPLIED)).unwrap()).unwrap();
    assert_eq!(applied["archive_sha256"], hash);
    assert_eq!(applied["op_id"], report["op_id"]);
    assert_eq!(applied["applied_at"], S1);
    assert!(!f.state.join(".restore-journal").exists());
    assert!(!f.state.join(".restore-work").exists());
    try_host(&f.state, Duration::from_secs(2)).expect("host ignores .restore-applied and starts cleanly");
}

#[test]
fn idempotent_retry_and_different_archive_restore() {
    // Sol's round-5 repro: stdout is lost and the operator retries the same
    // archive. The second run must be a no-op (exit 0, message naming applied
    // time), NOT create a second set-aside holding a copy of the backup.
    let f = Fixture::new();
    let archive_a = f.backup();
    let hash_a = sha256_file(&archive_a);
    let live = state_tree(&f.state);

    let first = f.run(Action::Archive(archive_a.clone()), S1).unwrap();
    assert_eq!(first["changed"], true);
    let aside_a = aside_name(S1, &archive_a);
    assert_eq!(f.set_asides(), vec![aside_a.clone()]);
    assert_eq!(state_tree(&f.state.join(&aside_a)), live);

    // Retry the exact same archive (e.g. lost stdout): no-op, exit 0, no second set-aside.
    let retry = f.run(Action::Archive(archive_a.clone()), S2).unwrap();
    assert_eq!(retry["changed"], false, "{retry}");
    assert_eq!(retry["already_applied"], true, "{retry}");
    assert_eq!(
        retry["message"],
        format!("this backup is already restored (applied {S1}); nothing was done")
    );
    assert_eq!(f.set_asides(), vec![aside_a.clone()], "no second set-aside created on retry");
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));
    assert_eq!(marker(&f.state.join(&aside_a)).as_deref(), Some("live"));
    assert!(!f.state.join(".restore-work").exists());

    // Also verify via the real `noise-server restore` CLI binary (exits 0 and prints the message).
    let out = noise_server(&["restore".as_ref(), f.state.as_os_str(), archive_a.as_os_str()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("this backup is already restored (applied {S1}); nothing was done")),
        "stdout: {stdout}"
    );
    assert_eq!(f.set_asides(), vec![aside_a.clone()]);
    restore::validate(&f.state).unwrap();
    try_host(&f.state, Duration::from_secs(2)).expect("host starts cleanly with .restore-applied");

    // Restoring a DIFFERENT archive sets aside normally under its own hash+time name.
    let archive_b = f.backup_with("backup-b.tgz", |d| set_marker(d, "backup-b"));
    let hash_b = sha256_file(&archive_b);
    assert_ne!(hash_a, hash_b);
    let second = f.run(Action::Archive(archive_b.clone()), S3).unwrap();
    assert_eq!(second["changed"], true, "{second}");
    assert_eq!(marker(&f.state).as_deref(), Some("backup-b"));
    let aside_b = aside_name(S3, &archive_b);
    let mut expected_asides = vec![aside_a.clone(), aside_b.clone()];
    expected_asides.sort();
    assert_eq!(f.set_asides(), expected_asides);
    assert_eq!(marker(&f.state.join(&aside_a)).as_deref(), Some("live"));
    assert_eq!(marker(&f.state.join(&aside_b)).as_deref(), Some("backup"));
    let applied: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(f.state.join(product::RESTORE_APPLIED)).unwrap()).unwrap();
    assert_eq!(applied["archive_sha256"], hash_b);
    restore::validate(&f.state).unwrap();
}

#[test]
fn swap_moves_all_non_allowlisted_live_entries_aside_and_host_starts() {
    // Sol's round-5 repro: an `admin.port/` DIRECTORY (plus other non-allowlisted
    // stray entries) in the live state must be moved aside by the swap so the
    // restored state holds only the archive's allowlisted content and the host
    // starts cleanly.
    let f = Fixture::new();
    let archive = f.backup();
    fs::create_dir(f.state.join("admin.port")).unwrap();
    fs::write(f.state.join("admin.port/stale"), b"bad").unwrap();
    fs::write(f.state.join("stray.txt"), b"leftover").unwrap();
    fs::create_dir(f.state.join("stray-dir")).unwrap();
    fs::write(f.state.join("stray-dir/file"), b"nested").unwrap();

    // Confirm `admin.port/` actually blocks host startup before restore.
    let pre_err = try_host(&f.state, Duration::from_secs(2))
        .expect_err("admin.port/ directory must block host startup before restore");
    assert!(!pre_err.is_empty());

    let report = f.run(Action::Archive(archive.clone()), S1).unwrap();
    assert_eq!(report["changed"], true);
    let aside = f.state.join(aside_name(S1, &archive));
    assert!(!f.state.join("admin.port").exists(), "admin.port/ must be moved out of live state");
    assert!(!f.state.join("stray.txt").exists(), "stray file must be moved out of live state");
    assert!(!f.state.join("stray-dir").exists(), "stray dir must be moved out of live state");
    assert!(aside.join("admin.port/stale").is_file(), "admin.port/ kept intact in set-aside");
    assert_eq!(fs::read(aside.join("stray.txt")).unwrap(), b"leftover");
    assert_eq!(fs::read(aside.join("stray-dir/file")).unwrap(), b"nested");
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));
    restore::validate(&f.state).unwrap();
    try_host(&f.state, Duration::from_secs(2))
        .expect("host must start cleanly after swap moves admin.port/ aside");
}

/// A database with the core tables but not the columns the host uses
/// (it passes `integrity_check`).
fn hollow_database(dir: &Path) {
    fs::remove_file(dir.join("noise.sqlite3")).unwrap();
    rusqlite::Connection::open(dir.join("noise.sqlite3"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE members(id INTEGER PRIMARY KEY); CREATE TABLE sessions(id INTEGER PRIMARY KEY);
             CREATE TABLE channels(id INTEGER PRIMARY KEY); CREATE TABLE invites(id INTEGER PRIMARY KEY);
             CREATE TABLE history_messages(id INTEGER PRIMARY KEY);",
        )
        .unwrap();
}

/// A real store whose `members` table lost its `rank` column (it passes
/// `integrity_check` and has every table name).
fn no_rank_column(dir: &Path) {
    let db = rusqlite::Connection::open(dir.join("noise.sqlite3")).unwrap();
    let deps: Vec<(String, String)> = db
        .prepare("SELECT type, name FROM sqlite_master WHERE type IN ('trigger', 'view')")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for (kind, name) in deps {
        db.execute(&format!("DROP {kind} IF EXISTS \"{name}\""), [])
            .unwrap();
    }
    db.execute_batch("DROP INDEX members_one_owner; ALTER TABLE members DROP COLUMN rank;")
        .unwrap();
    let check: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(check, "ok");
}

/// A real store missing a column the migrations never add back: the host
/// opens it, and its queries would fail on it later.
fn no_recovery_hash_column(dir: &Path) {
    let db = rusqlite::Connection::open(dir.join("noise.sqlite3")).unwrap();
    db.execute_batch("ALTER TABLE accounts DROP COLUMN recovery_hash;").unwrap();
}

#[test]
fn an_unusable_backup_changes_nothing() {
    let f = Fixture::new();
    let cases: Vec<(&str, PathBuf, &str)> = vec![
        ("empty identity", f.write("empty.tgz", tar_gz(&[("identity/".into(), Entry::Dir)])), "server identity"),
        ("no room key", f.backup_with("nokey.tgz", |d| fs::remove_file(d.join("client/room.key")).unwrap()), "room key"),
        ("1-byte room key", f.backup_with("shortkey.tgz", |d| fs::write(d.join("client/room.key"), [7]).unwrap()), "room key"),
        ("missing db", f.backup_with("nodb.tgz", |d| fs::remove_file(d.join("noise.sqlite3")).unwrap()), "database (noise.sqlite3) is missing"),
        ("corrupt db", f.backup_with("corrupt.tgz", |d| fs::write(d.join("noise.sqlite3"), vec![0x5a; 8192]).unwrap()), "database"),
        ("hollow db", f.backup_with("hollow.tgz", hollow_database), "database"),
        ("no rank column", f.backup_with("norank.tgz", no_rank_column), "no such column: rank"),
        ("no recovery_hash column", f.backup_with("nohash.tgz", no_recovery_hash_column), "no accounts.recovery_hash"),
        (
            "foreign db",
            f.backup_with("foreign.tgz", |d| {
                fs::remove_file(d.join("noise.sqlite3")).unwrap();
                rusqlite::Connection::open(d.join("noise.sqlite3")).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
            }),
            "no members table",
        ),
        (
            "wrong layout",
            {
                let src = f.root.join("other");
                make_state(&src, "backup");
                f.write("other.tgz", tar_gz(&entries_of(&src, "other")))
            },
            "wrong layout",
        ),
        (
            "link",
            f.write("link.tgz", tar_gz(&[("identity/".into(), Entry::Dir), ("identity/noise.sqlite3".into(), Entry::Link("/etc/passwd"))])),
            "link or special file",
        ),
        (
            "escape",
            f.write("escape.tgz", tar_gz(&[("identity/../../evil".into(), Entry::File(b"x".to_vec()))])),
            "unsafe path",
        ),
        ("absolute", f.write("abs.tgz", tar_gz(&[("/identity/x".into(), Entry::File(b"x".to_vec()))])), "unsafe path"),
        ("not gzip", f.write("plain.tgz", b"not an archive at all".to_vec()), "not a gzip tar archive"),
        ("missing file", f.root.join("nope.tgz"), "cannot open the backup"),
    ];
    for (what, archive, needle) in cases {
        eprintln!("case: {what}");
        refused(f.check(&archive), needle);
        refused(f.run(Action::Archive(archive), S1), needle);
        f.assert_untouched();
        assert!(!f.root.join("evil").exists() && !f.root.join("data/evil").exists(), "{what}");
    }
}

#[test]
fn allowlist_and_host_startup_paths() {
    let f = Fixture::new();

    // 1. A directory named `admin.port` (or any other runtime path the host
    //    writes at startup) at the archive root must be refused by both --check
    //    and restore.
    for runtime in product::RUNTIME_FILES {
        let bad = f.backup_with(&format!("dir-{runtime}.tgz"), |d| {
            fs::create_dir(d.join(runtime)).unwrap();
        });
        refused(f.check(&bad), "as a directory");
        refused(f.run(Action::Archive(bad), S1), "as a directory");
        f.assert_untouched();

        // A file nested inside a runtime directory is also refused.
        let nested = f.backup_with(&format!("nested-{runtime}.tgz"), |d| {
            fs::create_dir(d.join(runtime)).unwrap();
            fs::write(d.join(runtime).join("child"), b"x").unwrap();
        });
        refused(f.check(&nested), "as a directory");
        f.assert_untouched();
    }

    // 2. Unknown entries and wrong types (allowlist enforcement).
    let wrong_cases: Vec<(&str, PathBuf, &str)> = vec![
        (
            "unknown top-level file",
            f.backup_with("extra-file.tgz", |d| fs::write(d.join("unexpected.txt"), b"x").unwrap()),
            "unexpected entry",
        ),
        (
            "unknown top-level dir",
            f.backup_with("extra-dir.tgz", |d| fs::create_dir(d.join("extra")).unwrap()),
            "unexpected entry",
        ),
        (
            "unknown file in client/",
            f.backup_with("extra-client.tgz", |d| fs::write(d.join("client/extra.bin"), b"x").unwrap()),
            "unexpected entry",
        ),
        (
            "wrong type: noise.sqlite3 as dir",
            f.backup_with("db-dir.tgz", |d| {
                fs::remove_file(d.join("noise.sqlite3")).unwrap();
                fs::create_dir(d.join("noise.sqlite3")).unwrap();
            }),
            "expected a regular file",
        ),
        (
            "wrong type: private.der as dir",
            f.backup_with("key-dir.tgz", |d| {
                fs::remove_file(d.join("private.der")).unwrap();
                fs::create_dir(d.join("private.der")).unwrap();
            }),
            "expected a regular file",
        ),
        (
            "wrong type: client as file",
            f.backup_with("client-file.tgz", |d| {
                fs::remove_dir_all(d.join("client")).unwrap();
                fs::write(d.join("client"), b"nope").unwrap();
            }),
            "expected a directory",
        ),
    ];
    for (what, archive, needle) in wrong_cases {
        eprintln!("allowlist case: {what}");
        refused(f.check(&archive), needle);
        refused(f.run(Action::Archive(archive), S1), needle);
        f.assert_untouched();
    }

    // 3. Derive verification directly from a real host startup: launch a real
    //    background host (`host-start` + `host-stop`) so every startup path
    //    (`client/`, `private.der`, `noise.sqlite3*`, `host.lock`,
    //    `admin.port`, `launcher.lock`, `host.log`) is written by the real
    //    host, then verify every single entry is either allowlisted with the
    //    exact right type or in `RUNTIME_FILES` as a file (skipped), and that
    //    an archive of the whole post-startup dir restores and starts a host.
    let src_tmp = TempDir::new().unwrap();
    let src_state = src_tmp.path().join("identity");
    make_state(&src_state, "started-backup");
    let start_out = noise_server(&["host-start".as_ref(), src_state.as_os_str(), "127.0.0.1:0".as_ref()]);
    assert!(start_out.status.success(), "{}", String::from_utf8_lossy(&start_out.stderr));
    let stop_out = noise_server(&["host-stop".as_ref(), src_state.as_os_str()]);
    assert!(stop_out.status.success(), "{}", String::from_utf8_lossy(&stop_out.stderr));

    let mut saw_runtime = Vec::new();
    for entry in fs::read_dir(&src_state).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let meta = match fs::symlink_metadata(entry.path()) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => panic!("symlink_metadata({name}): {e}"),
        };
        if let Some(&(_, kind)) = product::STATE_ENTRIES.iter().find(|&&(n, _)| n == name) {
            match kind {
                product::StateEntryKind::File => assert!(meta.is_file(), "{name} should be a file"),
                product::StateEntryKind::Dir => {
                    assert!(meta.is_dir(), "{name} should be a dir");
                    if name == "client" {
                        for child in fs::read_dir(entry.path()).unwrap() {
                            let child = child.unwrap();
                            let cname = child.file_name().into_string().unwrap();
                            let cmeta = match fs::symlink_metadata(child.path()) {
                                Ok(meta) => meta,
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                                Err(e) => panic!("symlink_metadata(client/{cname}): {e}"),
                            };
                            let &(_, ckind) = product::CLIENT_ENTRIES
                                .iter()
                                .find(|&&(n, _)| n == cname)
                                .unwrap_or_else(|| panic!("host wrote unallowlisted client/{cname}"));
                            assert_eq!(ckind, product::StateEntryKind::File);
                            assert!(cmeta.is_file(), "client/{cname} should be a file");
                        }
                    }
                }
            }
        } else {
            assert!(
                product::RUNTIME_FILES.contains(&name.as_str()),
                "host wrote startup path {name} that is neither in STATE_ENTRIES nor RUNTIME_FILES"
            );
            assert!(meta.is_file(), "runtime startup path {name} must be a regular file");
            saw_runtime.push(name);
        }
    }
    for expected in ["host.lock", "admin.port", "launcher.lock", "host.log"] {
        assert!(saw_runtime.iter().any(|n| n == expected), "expected host startup to create {expected}, saw {saw_runtime:?}");
    }

    // Archiving that entire real post-startup state (including runtime regular
    // files) skips the runtime files and restores a runnable host state.
    let post_startup_archive = f.write("post-startup.tgz", tar_gz(&entries_of(&src_state, "identity")));
    let checked = f.check(&post_startup_archive).unwrap();
    assert_eq!(checked["skipped"].as_u64().unwrap(), saw_runtime.len() as u64, "{checked}");
    f.run(Action::Archive(post_startup_archive), S1).unwrap();
    assert_eq!(marker(&f.state).as_deref(), Some("started-backup"));
    try_host(&f.state, Duration::from_secs(2)).expect("host starts cleanly after restoring post-startup archive");
}

#[test]
fn a_truncated_or_malformed_archive_changes_nothing() {
    let f = Fixture::new();
    let good = fs::read(f.backup()).unwrap();
    for cut in [good.len() / 3, good.len() / 2, good.len() - 12] {
        let archive = f.write("cut.tgz", good[..cut].to_vec());
        refused(f.run(Action::Archive(archive), S1), "truncated");
        f.assert_untouched();
    }
    let src = f.root.join("src/identity");
    let members = tar_members(&entries_of(&src, "identity"));
    let with = |end: &[u8]| [members.as_slice(), end].concat();
    let mut garbage = vec![0u8; 1024];
    garbage.extend_from_slice(b"garbage after the end");
    garbage.resize(2048, 0);

    // Every extended-header type (GNU L/K, PAX x with path, PAX x with only
    // mtime, PAX g with only mtime) left dangling before the two end blocks
    // must be rejected.
    let dangling = |kind: u8, name: &str, payload: &[u8]| {
        let mut tar = members.clone();
        tar.extend_from_slice(&raw_record(name, kind, payload));
        tar.extend_from_slice(&[0; 1024]);
        tar
    };
    let pax_mtime = pax_record("mtime", "1700000000");
    let pax_path = pax_record("path", "identity/private.der");

    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("no end blocks", gz(&members), "truncated"),
        ("one end block", gz(&with(&[0; 512])), "second end-of-archive block is missing"),
        ("a second block that is not zero", gz(&with(&[[0u8; 512], [1u8; 512]].concat())), "data after its end-of-archive block"),
        ("garbage after the end", gz(&with(&garbage)), "data after its end-of-archive blocks"),
        ("partial trailing zero block", gz(&with(&[0; 1124])), "incomplete trailing block"),
        ("dangling GNU L", gz(&dangling(b'L', "././@LongLink", b"identity/private.der\0")), "dangling extended header"),
        ("dangling GNU K", gz(&dangling(b'K', "././@LongLink", b"target\0")), "dangling extended header"),
        ("dangling PAX x (path)", gz(&dangling(b'x', "PaxHeader/x", &pax_path)), "dangling extended header"),
        ("dangling PAX x (mtime only)", gz(&dangling(b'x', "PaxHeader/x", &pax_mtime)), "dangling extended header"),
        ("dangling PAX g (mtime only)", gz(&dangling(b'g', "pax_global_header", &pax_mtime)), "dangling extended header"),
        ("data after the gzip stream", [gz(&with(&[0; 1024])), b"junk".to_vec()].concat(), "data after its gzip stream"),
        ("a second gzip member", [gz(&with(&[0; 1024])), gz(&with(&[0; 1024]))].concat(), "data after its gzip stream"),
    ];
    for (what, bytes, needle) in cases {
        eprintln!("case: {what}");
        let archive = f.write("bad.tgz", bytes);
        refused(f.check(&archive), needle);
        refused(f.run(Action::Archive(archive), S1), needle);
        f.assert_untouched();
    }

    // Valid PAX x (mtime only) and PAX g followed by regular entries ARE accepted.
    let mut valid_pax = raw_record("pax_global_header", b'g', &pax_mtime);
    valid_pax.extend_from_slice(&raw_record("PaxHeader/identity", b'x', &pax_mtime));
    valid_pax.extend_from_slice(&members);
    valid_pax.extend_from_slice(&[0; 1024]);
    let pax_ok = f.write("pax-ok.tgz", gz(&valid_pax));
    f.check(&pax_ok).unwrap();

    // Zero padding after the two end blocks (tar pads to its record size)
    // is a complete archive.
    let padded = f.write("padded.tgz", gz(&with(&[0; 10240])));
    f.check(&padded).unwrap();
}

/// Start the host on `dir`: `Err` with the reason it refused, `Ok` once it
/// was up (it published `admin.port`, the last startup step) or still
/// starting when `for_` ran out. The host is then stopped through its shutdown
/// future and awaited, so `host.lock` and the database are released before the
/// caller goes on (an aborted `serve` left them to race the next restore).
fn try_host(dir: &Path, for_: Duration) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        // A previous host's port file would look like readiness; the real host
        // removes it too, once it holds the lock. A directory there stays: it
        // is what the host must refuse.
        if dir.join("admin.port").is_file() {
            let _ = fs::remove_file(dir.join("admin.port"));
        }
        let endpoint = transport::server("127.0.0.1:0".parse().unwrap(), identity::server_config(dir).map_err(|e| format!("{e:#}"))?)
            .map_err(|e| format!("{e:#}"))?;
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let serve = product::serve_until(endpoint.clone(), transport::NativeTransport::Udp, dir, None, async move {
            let _ = stopped.await;
            Ok(())
        });
        tokio::pin!(serve);
        let deadline = tokio::time::Instant::now() + for_;
        let mut tick = tokio::time::interval(Duration::from_millis(10));
        let outcome = loop {
            tokio::select! {
                result = &mut serve => {
                    endpoint.close(0u8.into(), b"test");
                    return Err(result.map_or_else(|e| format!("{e:#}"), |()| "stopped".into()));
                }
                _ = tick.tick() => {
                    let up = fs::read_to_string(dir.join("admin.port")).is_ok_and(|p| p.trim().parse::<u16>().is_ok());
                    if up || tokio::time::Instant::now() >= deadline {
                        break Ok(());
                    }
                }
            }
        };
        let _ = stop.send(());
        match tokio::time::timeout(Duration::from_secs(15), &mut serve).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("{e:#}")),
            Err(_) => return Err("the host did not stop within 15 s".into()),
        }
        endpoint.close(0u8.into(), b"test");
        outcome
    })
}

#[test]
fn the_lock_is_held_throughout() {
    let f = Fixture::new();
    let archive = f.backup();

    // A running host (its lock is held): refused, and --check still works.
    let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(f.state.join("host.lock")).unwrap();
    lock.lock().unwrap();
    refused(f.run(Action::Archive(archive.clone()), S1), "is running");
    f.check(&archive).unwrap();
    drop(lock);
    f.assert_untouched();

    // The host tries to start while the restore waits for its archive (a
    // slow disk, a pipe): it cannot, and the restore goes on.
    let seen = Arc::new(Mutex::new(None));
    let (dir, seen_in) = (f.state.clone(), seen.clone());
    let options = Options {
        stamp: Some(S1.into()),
        before_archive: Some(Arc::new(move || {
            *seen_in.lock().unwrap() = Some(try_host(&dir, Duration::from_secs(3)));
        })),
        ..Default::default()
    };
    restore::run(&f.state, &Action::Archive(archive.clone()), &options).unwrap();
    let seen = seen.lock().unwrap().clone().unwrap();
    assert!(seen.as_ref().is_err_and(|e| e.contains("another Noise host is using this state directory")), "{seen:?}");
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));

    // The lock cannot be opened: refused before anything changes (fails
    // closed). A folder in its place fails on every system; a read-only
    // file wherever that stops a write open (not for root).
    let f = Fixture::new();
    let lock_path = f.state.join("host.lock");
    let _ = fs::remove_file(&lock_path);
    fs::create_dir(&lock_path).unwrap();
    assert!(product::host_running(&f.state).is_err(), "host_running fails closed on unreadable lock");
    refused(f.run(Action::Archive(archive.clone()), S1), "to lock the state directory");
    assert_eq!(marker(&f.state).as_deref(), Some("live"));
    assert_eq!(f.kept(), Vec::<String>::new());
    fs::remove_dir(&lock_path).unwrap();
    fs::write(&lock_path, b"").unwrap();
    let mut perms = fs::metadata(&lock_path).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&lock_path, perms.clone()).unwrap();
    if fs::OpenOptions::new().write(true).open(&lock_path).is_err() {
        assert!(product::host_running(&f.state).is_err(), "host_running fails closed on read-only lock");
        refused(f.run(Action::Archive(archive.clone()), S1), "to lock the state directory");
        assert_eq!(marker(&f.state).as_deref(), Some("live"));
    } else {
        eprintln!("skipped the read-only lock case: this user can write a read-only file");
    }
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(&lock_path, perms).unwrap();

    // An interrupted restore: the host refuses to start until it is finished,
    // and the next restore run finishes the interrupted restore and stops
    // without starting a second restore.
    let crashed = restore::run(&f.state, &Action::Archive(archive.clone()), &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() });
    assert!(format!("{:#}", crashed.unwrap_err()).contains("as if by a crash"));
    let refused_start = try_host(&f.state, Duration::from_secs(3)).unwrap_err();
    assert!(refused_start.contains("was interrupted"), "{refused_start}");
    let report = f.run(Action::Archive(archive.clone()), S2).unwrap();
    assert_eq!(report["recovered"], true);
    let hash_prefix = &sha256_file(&archive)[..12];
    assert_eq!(
        report["message"],
        format!("finished the interrupted restore of backup.tgz ({hash_prefix}) (started {S1})")
    );
    let expected_aside = aside_name(S1, &archive);
    assert_eq!(f.set_asides(), vec![expected_aside.clone()]);
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));
    assert_eq!(marker(&f.state.join(&expected_aside)).as_deref(), Some("live"));
    try_host(&f.state, Duration::from_secs(2)).expect("the host starts on the restored state");
}

#[test]
fn retrying_an_interrupted_restore_finishes_it_and_stops() {
    let f = Fixture::new();
    let archive = f.backup();
    let crashed = restore::run(
        &f.state,
        &Action::Archive(archive.clone()),
        &Options { stamp: Some(S1.into()), crash_at: Some(1), ..Default::default() },
    );
    assert!(format!("{:#}", crashed.unwrap_err()).contains("as if by a crash"));
    assert!(f.state.join(".restore-journal").is_file());

    // First retry with the same archive finishes the pending restore and exits 0 (no duplicate set-aside).
    let retried = f.run(Action::Archive(archive.clone()), S2).unwrap();
    assert_eq!(retried["recovered"], true, "{retried}");
    let hash_prefix = &sha256_file(&archive)[..12];
    assert_eq!(
        retried["message"],
        format!("finished the interrupted restore of backup.tgz ({hash_prefix}) (started {S1})")
    );
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));
    let expected_aside = aside_name(S1, &archive);
    assert_eq!(f.set_asides(), vec![expected_aside.clone()], "no duplicate backup set-aside");
    assert_eq!(marker(&f.state.join(&expected_aside)).as_deref(), Some("live"));
    assert!(f.state.join(product::RESTORE_APPLIED).is_file());

    // A subsequent retry with the same archive is a no-op via `.restore-applied`.
    let again = f.run(Action::Archive(archive), S3).unwrap();
    assert_eq!(again["changed"], false);
    assert_eq!(again["already_applied"], true);
    assert_eq!(
        again["message"],
        format!("this backup is already restored (applied {S1}); nothing was done")
    );
    assert_eq!(f.set_asides(), vec![expected_aside]);
}

#[test]
fn concurrent_ops_cannot_race_a_running_check() {
    // While --check is active with its staging dir in `.restore-work/`,
    // concurrent `restore` and `--check` must fail with
    // "another restore command is running", and `--check` must succeed.
    let f = Fixture::new();
    let archive = f.backup();
    let dir = f.state.clone();
    let archive_for_thread = archive.clone();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_in = seen.clone();
    let options = Options {
        check: true,
        stamp: Some(S1.into()),
        before_archive: Some(Arc::new(move || {
            let work = dir.join(".restore-work");
            assert!(work.is_dir(), "staging dir created inside .restore-work");
            let d = dir.clone();
            let a = archive_for_thread.clone();
            let errs = std::thread::spawn(move || {
                let e1 = format!("{:#}", restore::run(&d, &Action::Archive(a.clone()), &Options::default()).unwrap_err());
                let e2 = format!("{:#}", restore::run(&d, &Action::Archive(a), &Options { check: true, ..Default::default() }).unwrap_err());
                vec![e1, e2]
            })
            .join()
            .unwrap();
            *seen_in.lock().unwrap() = errs;
        })),
        ..Default::default()
    };
    let checked = restore::run(&f.state, &Action::Archive(archive), &options).unwrap();
    assert_eq!(checked["changed"], false);
    let errs = seen.lock().unwrap();
    assert_eq!(errs.len(), 2);
    for e in errs.iter() {
        assert!(e.contains("another restore command is running"), "{e}");
    }
    f.assert_untouched();
}

#[test]
fn old_removed_kind_unknown_and_non_utf8_journals_give_actionable_errors() {
    let f = Fixture::new();
    let archive = f.backup();
    let journal_path = f.state.join(".restore-journal");

    // 1. Old journals of removed kind `undo` or `discard` fail closed with the
    //    generic unsupported-journal message naming the file and saying what to do.
    let removed_journals = [
        (
            "round-5 undo journal",
            r#"{"version":2,"op_id":"undo-20261206T110000Z","kind":"undo","started_at":"20261206T110000Z","phase":"out","set_aside":".pre-restore-20261206T110000Z","set_aside_kind":"restored-state-before-undo","source":".pre-restore-20261206T100000Z","outgoing":["client"],"incoming":["client"]}"#,
        ),
        (
            "old discard journal",
            r#"{"version":2,"op_id":"discard-1","kind":"discard","started_at":"20261206T110000Z","phase":"out"}"#,
        ),
    ];
    for (what, body) in removed_journals {
        fs::write(&journal_path, body).unwrap();
        let err = format!("{:#}", f.run(Action::Archive(archive.clone()), S1).unwrap_err());
        assert!(!err.contains('\n'), "{what} must be a single line: {err:?}");
        assert!(err.contains("unsupported or unrecognized restore journal"), "{what}: {err}");
        assert!(err.contains(".restore-journal"), "{what}: {err}");
        assert!(err.contains("move it aside") && err.contains("--check"), "{what}: {err}");
        assert!(err.contains("Nothing was changed"), "{what}: {err}");
        fs::remove_file(&journal_path).unwrap();
    }

    // 2. Non-UTF-8 journal file gives a clear one-line message naming the file
    //    and saying to move it aside and rerun --check (Sol's minor repro).
    fs::write(&journal_path, [0xffu8, 0xfe, 0x00, 0x80]).unwrap();
    let err = format!("{:#}", f.run(Action::Archive(archive.clone()), S1).unwrap_err());
    assert!(!err.contains('\n'), "non-UTF-8 error must be one line: {err:?}");
    assert!(err.contains(".restore-journal"), "must name the file: {err}");
    assert!(err.contains("not valid UTF-8"), "{err}");
    assert!(err.contains("move it aside") && err.contains("--check"), "{err}");
    assert!(err.contains("Nothing was changed"), "{err}");
    assert!(!err.contains("unreadable restore journal"), "{err}");
    fs::remove_file(&journal_path).unwrap();

    // 3. Unknown/older/corrupt JSON journals fail with clear recovery instructions.
    let bad_journals = [
        ("round-3 style", r#"{"phase":"out","live":"/data/identity","backup":"/data/identity.pre"}"#),
        ("round-4 missing version", r#"{"phase":"out","set_aside":".pre-restore-1","source":".restore-staging-1/identity","outgoing":[],"incoming":[]}"#),
        ("round-5 version 2 restore", r#"{"version":2,"op_id":"x","kind":"restore","started_at":"t","phase":"out","set_aside":".pre-restore-1","set_aside_kind":"live-before-restore","source":".restore-work/staging-1/identity","outgoing":[],"incoming":[]}"#),
        ("future version", r#"{"version":99,"op_id":"x","kind":"restore","started_at":"t","archive_sha256":"0000000000000000000000000000000000000000000000000000000000000000","phase":"out","set_aside":".pre-restore-1","source":".restore-work/staging-1/identity","outgoing":[],"incoming":[]}"#),
        ("corrupt json", "{not json"),
    ];
    for (what, body) in bad_journals {
        fs::write(&journal_path, body).unwrap();
        let err = format!("{:#}", f.run(Action::Archive(archive.clone()), S1).unwrap_err());
        assert!(!err.contains('\n'), "{what} must be one line: {err:?}");
        assert!(err.contains("unsupported or unrecognized restore journal"), "{what}: {err}");
        assert!(err.contains(".restore-journal"), "{what}: {err}");
        assert!(err.contains("move it aside") && err.contains("--check"), "{what}: {err}");
        fs::remove_file(&journal_path).unwrap();
    }
}

#[test]
fn host_startup_checks_pending_journal_before_reading_certificates() {
    // Stop a restore after `client/` has been moved aside into `.pre-restore-*`,
    // then run `noise-server host` and `host-start`. Both must print the
    // recovery command rather than failing with "reading trusted server certificate".
    let f = Fixture::new();
    let archive = f.backup();
    // Step 0: write journal; 1: create set_aside; 2: move `client` (first alphabetically in outgoing!).
    let crashed = restore::run(
        &f.state,
        &Action::Archive(archive),
        &Options { stamp: Some(S1.into()), crash_at: Some(3), ..Default::default() },
    );
    assert!(crashed.is_err());
    assert!(f.state.join(".restore-journal").is_file());
    assert!(!f.state.join("client").exists(), "client/ must already be moved aside");

    for sub in ["host", "host-start"] {
        let out = noise_server(&[sub.as_ref(), f.state.as_os_str(), "127.0.0.1:0".as_ref()]);
        assert!(!out.status.success(), "{sub} must refuse to start");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("was interrupted"), "{sub} stderr: {stderr}");
        assert!(stderr.contains("noise-server restore"), "{sub} stderr: {stderr}");
        assert!(!stderr.contains("--undo"), "{sub} must not mention removed --undo: {stderr}");
        assert!(
            !stderr.contains("reading trusted server certificate"),
            "{sub} hid recovery instructions behind cert error: {stderr}"
        );
    }
}

/// Run independent scenarios side by side (each one has its own state
/// directory and stub `docker`): a panic in any of them fails the test.
fn scenarios<T: Sync>(items: &[T], run: impl Fn(&T) + Sync) {
    std::thread::scope(|scope| {
        for item in items {
            scope.spawn(|| run(item));
        }
    });
}

/// Run `first` with a crash at every step, then its recovery with a crash at
/// every step, then the recovery to the end; `check` after each crash and
/// `done` at the end. Returns how many (first, second) crash pairs ran.
fn crash_twice(
    setup: impl Fn() -> Fixture + Sync,
    first: impl Fn(&Fixture, Option<usize>) -> anyhow::Result<serde_json::Value> + Sync,
    check: impl Fn(&Fixture) + Sync,
    done: impl Fn(&Fixture, bool) + Sync,
) -> usize {
    let crashed = |result: anyhow::Result<_>| match result {
        Ok(_) => false,
        Err(e) => {
            let e = format!("{e:#}");
            assert!(e.contains("as if by a crash"), "{e}");
            true
        }
    };
    // How many steps `first` has: the first `n` that does not crash.
    let mut steps = 0;
    for n in 0.. {
        let f = setup();
        if !crashed(first(&f, Some(n))) {
            assert!(n > 8, "a swap has more steps than {n}");
            done(&f, true);
            break;
        }
        steps = n + 1;
    }
    // Each crash point is independent (its own fixtures): run them side by side.
    let pairs = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for n in 0..steps {
            let (setup, first, check, done, crashed, pairs) = (&setup, &first, &check, &done, &crashed, &pairs);
            scope.spawn(move || {
                let f = setup();
                assert!(crashed(first(&f, Some(n))));
                check(&f);
                let journal = f.state.join(".restore-journal").exists();
                for m in 0.. {
                    let f = setup();
                    assert!(crashed(first(&f, Some(n))));
                    let second = restore::recover(&f.state, &Options { crash_at: Some(m), ..Default::default() });
                    if !crashed(second.map(|_| serde_json::Value::Null)) {
                        done(&f, journal);
                        break;
                    }
                    pairs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    check(&f);
                    restore::recover(&f.state, &Options::default()).unwrap();
                    done(&f, journal);
                }
            });
        }
    });
    pairs.into_inner()
}

#[test]
fn every_step_resumes_after_a_crash_also_during_its_recovery() {
    let template = Fixture::new();
    let archive = template.backup();
    let hash = sha256_file(&archive);
    let expected_aside = aside_name(S1, &archive);
    let restored_names = {
        let f = Fixture::new();
        restore::run(&f.state, &Action::Archive(archive.clone()), &Options { stamp: Some(S1.into()), ..Default::default() }).unwrap();
        live_names(&f.state)
    };
    let aside1 = |f: &Fixture| f.state.join(&expected_aside);
    let staged = |f: &Fixture| f.state.join(format!(".restore-work/staging-{S1}")).join("identity");

    // A restore: the live entries and the staged ones are each in exactly
    // one place after any crash; at the end the live state is in the
    // set-aside folder byte for byte and `.restore-applied` holds the archive hash.
    let originals = Mutex::new(BTreeMap::new());
    let pairs = crash_twice(
        || {
            let f = Fixture::new();
            // Every fixture is the same copy of the template: read it once.
            let mut originals = originals.lock().unwrap();
            if originals.is_empty() {
                *originals = state_tree(&f.state);
            }
            drop(originals);
            f
        },
        |f, at| restore::run(&f.state, &Action::Archive(archive.clone()), &Options { stamp: Some(S1.into()), crash_at: at, ..Default::default() }),
        |f| {
            // Every live file is still there, byte for byte: in the state
            // or in the set-aside folder.
            for (rel, bytes) in originals.lock().unwrap().iter().filter(|(_, b)| b.is_some()) {
                let found = [f.state.join(rel), aside1(f).join(rel)].iter().any(|p| fs::read(p).ok().as_ref() == bytes.as_ref());
                assert!(found, "{rel} is lost or changed");
            }
            // Every restored entry is staged or moved in.
            for name in &restored_names {
                assert!(staged(f).join(name).exists() || f.state.join(name).exists(), "{name} is lost");
            }
            assert!([staged(f), f.state.clone()].iter().any(|d| marker(d).as_deref() == Some("backup")), "the restored state is lost");
        },
        |f, swapped| {
            assert!(!f.state.join(".restore-journal").exists());
            if swapped {
                assert_eq!(marker(&f.state).as_deref(), Some("backup"));
                assert_eq!(live_names(&f.state), restored_names);
                assert_eq!(state_tree(&aside1(f)), *originals.lock().unwrap(), "the live state is set aside byte for byte");
                assert_eq!(f.set_asides(), vec![expected_aside.clone()]);
                let applied: serde_json::Value =
                    serde_json::from_str(&fs::read_to_string(f.state.join(product::RESTORE_APPLIED)).unwrap()).unwrap();
                assert_eq!(applied["archive_sha256"], hash);
                assert!(!f.state.join(".restore-work").exists());
                restore::validate(&f.state).unwrap();
            } else {
                // Stopped before its journal: nothing moved; the leftover
                // staging is inside `.restore-work`, and the next restore cleans it.
                assert_eq!(marker(&f.state).as_deref(), Some("live"));
                assert!(f.state.join(format!(".restore-work/staging-{S1}")).is_dir());
                assert!(!f.state.join(product::RESTORE_APPLIED).exists());
            }
        },
    );
    assert!(pairs > 50, "only {pairs} crash pairs");
}

#[test]
fn a_backup_made_after_a_restore_restores_and_skips_what_the_restore_keeps() {
    let f = Fixture::new();
    let archive = f.backup();
    f.run(Action::Archive(archive.clone()), S1).unwrap();
    let aside1 = aside_name(S1, &archive);
    set_marker(&f.state, "restored once");
    // A backup of everything in the state (as one made without the page's
    // excludes): host.lock, admin.port, `.restore-applied`, the set-aside folder,
    // `.restore-work`, and a journal a crash left.
    fs::write(f.state.join("admin.port"), b"12345").unwrap();
    fs::create_dir_all(f.state.join(".restore-work/staging-x/identity")).unwrap();
    let mut entries = entries_of(&f.state, "identity");
    entries.push(("identity/.restore-journal".into(), Entry::File(b"{}".to_vec())));
    fs::remove_dir_all(f.state.join(".restore-work/staging-x")).unwrap();
    let everything = f.write("everything.tgz", tar_gz(&entries));
    let checked = f.check(&everything).unwrap();
    assert!(checked["skipped"].as_u64().unwrap() >= 6, "{checked}");
    assert!(checked["message"].as_str().unwrap().contains("skipped"));

    let report = f.run(Action::Archive(everything.clone()), S2).unwrap();
    assert!(report["skipped"].as_u64().unwrap() >= 6);
    assert_eq!(marker(&f.state).as_deref(), Some("restored once"));
    let aside2 = aside_name(S2, &everything);
    let mut expected_asides = vec![aside1.clone(), aside2.clone()];
    expected_asides.sort();
    assert_eq!(f.set_asides(), expected_asides);
    assert_eq!(marker(&f.state.join(&aside1)).as_deref(), Some("live"), "the earlier set-aside is untouched");
    // The second set-aside received live entries (including admin.port and the
    // previous `.restore-applied`) but NO bookkeeping entries (host.lock,
    // .restore-lock, .restore-work, .restore-journal, or earlier .pre-restore-*).
    let aside2_path = f.state.join(&aside2);
    assert!(aside2_path.join("admin.port").is_file());
    assert!(aside2_path.join(product::RESTORE_APPLIED).is_file());
    assert!(fs::read_dir(&aside2_path).unwrap().all(|e| {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        !restore::bookkeeping(&name)
    }));
    restore::validate(&f.state).unwrap();
}

#[test]
fn the_command_line() {
    assert_eq!(
        restore::parse_args(&["b.tgz"]).unwrap(),
        restore::ParsedArgs {
            action: Action::Archive("b.tgz".into()),
            check: false,
            if_schema_newer_than: None,
        }
    );
    assert_eq!(
        restore::parse_args(&["b.tgz", "--check"]).unwrap(),
        restore::ParsedArgs {
            action: Action::Archive("b.tgz".into()),
            check: true,
            if_schema_newer_than: None,
        }
    );
    assert_eq!(
        restore::parse_args(&["b.tgz", "--if-schema-newer-than", "1"]).unwrap(),
        restore::ParsedArgs {
            action: Action::Archive("b.tgz".into()),
            check: false,
            if_schema_newer_than: Some(1),
        }
    );
    assert_eq!(
        restore::parse_args(&["--if-schema-newer-than=2", "b.tgz", "--check"]).unwrap(),
        restore::ParsedArgs {
            action: Action::Archive("b.tgz".into()),
            check: true,
            if_schema_newer_than: Some(2),
        }
    );
    // `--undo`, `--discard`, and malformed `--if-schema-newer-than` flags are refused.
    for bad in [
        &[][..],
        &["--undo"],
        &["--discard"],
        &["--discard", "--include-undo"],
        &["--include-undo"],
        &["--undo", "--check"],
        &["--discard", "--check"],
        &["a", "b"],
        &["--force"],
        &["b.tgz", "--if-schema-newer-than"],
        &["b.tgz", "--if-schema-newer-than", "-1"],
        &["b.tgz", "--if-schema-newer-than", "abc"],
        &["b.tgz", "--if-schema-newer-than", "1", "--if-schema-newer-than", "2"],
        &["b.tgz", "--check", "--check"],
    ] {
        assert!(restore::parse_args(bad).is_err(), "{bad:?}");
    }
    // The binary exits non-zero and says why.
    let f = Fixture::new();
    let out = Command::new(env!("CARGO_BIN_EXE_noise-server"))
        .arg("restore")
        .arg(&f.state)
        .arg(f.write("empty.tgz", tar_gz(&[("identity/".into(), Entry::Dir)])))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Nothing was changed"));
    f.assert_untouched();
}

// ---------------------------------------------------------------------------
// The rendered steps
// ---------------------------------------------------------------------------

const ODD_ENV: &str = "../my host's \"env\" $(x).env";
const ODD_STATE: &str = "/srv/noise data/it's `state`";

#[test]
fn every_interpolated_value_is_quoted_once() {
    assert_eq!(health::sh_quote("plain"), "'plain'");
    assert_eq!(health::sh_quote("it's"), r"'it'\''s'");
    assert_eq!(health::sh_quote("a b $(c) `d` \"e\""), "'a b $(c) `d` \"e\"'");

    let dep = health::parse_deployment(Some(&format!("compose:server:{ODD_ENV}")));
    assert_eq!(dep, Deployment::Compose { service: "server".into(), env_file: Some(ODD_ENV.into()) });
    let steps = health::render_steps(&dep, Some("ghcr.io/jmpijll/noise:1.4.4"), "1.4.4", Some("1.4.5"), Path::new(ODD_STATE));
    assert!(!steps.generic && !steps.template && !steps.state_placeholder);
    let env = health::sh_quote(ODD_ENV);
    let state = health::sh_quote(ODD_STATE);
    assert_eq!(steps.stop, format!("docker compose --env-file {env} stop 'server'"));
    let exclude = |entry: &str| format!("--exclude {}", health::sh_quote(&format!("it's `state`/{entry}")));
    assert_eq!(
        steps.backup,
        format!(
            "docker run --rm --volumes-from \"$(docker compose --env-file {env} ps -aq 'server')\" -v \"$PWD:/backup\" busybox tar czf '/backup/noise-data-1.4.4.tgz' -C '/srv/noise data' {} {} {} {} {} {} {} {} {} {} {}",
            exclude(".noise-new"),
            exclude(".noise-unclaimed"),
            exclude("host.lock"),
            exclude("admin.port"),
            exclude("launcher.lock"),
            exclude("host.log"),
            exclude(".pre-restore-*"),
            exclude(".restore-*"),
            exclude(".health-probe*"),
            exclude("client/.restore-write-probe-*"),
            health::sh_quote("it's `state`")
        )
    );
    assert_eq!(steps.recovery_steps.len(), 1);
    let recover = &steps.recovery_steps[0];
    assert_eq!(recover.id, "recover");
    let rollback = format!("NOISE_IMAGE=noise:rollback docker compose --env-file {env}");
    assert_eq!(
        recover.command,
        format!(
            "{rollback} run --rm --no-deps -v \"$PWD:/backup:ro\" 'server' restore {state} '/backup/noise-data-1.4.4.tgz' --check \\\n  \
             && docker compose --env-file {env} stop 'server' \\\n  \
             && {rollback} run --rm --no-deps -v \"$PWD:/backup:ro\" 'server' restore {state} '/backup/noise-data-1.4.4.tgz' \\\n  \
             && {rollback} up -d --wait --pull never --no-build 'server'"
        )
    );
    assert!(!steps.recovery.contains("--undo") && !steps.recovery.contains("--discard"));
    assert!(steps.recovery.contains("exits with status 3 without starting the server"));
    // The copied text runs only the recovery.
    for line in steps.recovery.lines() {
        assert!(line.starts_with('#') || recover.command.contains(line), "uncommented: {line}");
    }
    // A state path that is not a container path is a placeholder, never
    // a silent /data/identity.
    let native = health::render_steps(&dep, None, "1.4.4", None, Path::new("C:/Users/x/state"));
    assert!(native.state_placeholder && !native.recovery.contains("/data/identity'") && native.recovery.contains("<the state directory"));
    // Invalid deployments: control characters, an unsafe service name.
    for bad in ["compose:server:a\nb", "compose:a;b", "docker:x y", "kubernetes"] {
        assert_eq!(health::parse_deployment(Some(bad)), Deployment::Unknown { invalid: true }, "{bad}");
    }
}

#[test]
fn the_standalone_script_takes_its_values_as_arguments() {
    let steps = health::render_steps(
        &Deployment::Docker {
            container: Some("noise-dev".into()),
            volume: Some("noise-dev-state".into()),
        },
        None,
        "1.4.4",
        None,
        Path::new(ODD_STATE),
    );
    assert!(steps.template && !steps.generic);
    assert_eq!(steps.recovery_steps.len(), 2);
    assert_eq!(steps.recovery_steps[0].id, "script");
    assert_eq!(steps.recovery_steps[0].command, steps.recovery);
    assert!(steps.recovery.contains(&format!("state={}\n", health::sh_quote(ODD_STATE))));
    assert!(steps.recovery.contains("data_volume='noise-dev-state'\n"));
    assert!(!steps.recovery.contains("--volumes-from"), "standalone script must not depend on --volumes-from");
    assert!(steps.recovery.contains("docker container inspect"));
    assert!(steps.recovery.contains("docker run -d --name \"$container\" \"$@\" \"$image\""));
    assert!(steps.recovery.contains("exits with status 3 without starting the server"));
    assert!(steps.recovery.contains("exit 3"));
    assert!(!steps.recovery.contains("--undo") && !steps.recovery.contains("--discard"));
    assert!(!steps.recovery.contains("$run_options"), "no word-splitting");
    assert_eq!(steps.recovery_steps[1].id, "recover");
    assert_eq!(steps.recovery_steps[1].command, "sh noise-recover.sh 'noise-dev' <the docker run options it was started with>");
    assert_eq!(steps.stop, "docker stop 'noise-dev'");
    let generic = health::render_steps(&Deployment::Unknown { invalid: false }, None, "1.4.4", None, Path::new("/data/identity"));
    assert!(generic.generic && generic.recovery.contains("state='/data/identity'"));
    assert!(!generic.recovery.contains("--volumes-from"));
    assert_eq!(generic.stop, "docker stop <container>");
}

// ---------------------------------------------------------------------------
// The rendered steps, run by sh against a stub docker and a real host
// ---------------------------------------------------------------------------

const STUB: &str = r#"#!/bin/sh
log() { printf '%s\n' "$*" >> "$STUB_LOG"; }
here=$(pwd -W 2>/dev/null || pwd)
cstate_file="${STUB_CONTAINER_STATE:-$here/.stub-container-state}"
get_cstate() {
  if [ -f "$cstate_file" ]; then cat "$cstate_file"; else echo running; fi
}
set_cstate() { printf '%s\n' "$1" > "$cstate_file"; }
map() {
  case "$1" in
    /backup/*) printf '%s' "$here/${1#/backup/}" ;;
    "$STATE_IN") printf '%s' "$STATE_HOST" ;;
    *) printf '%s' "$1" ;;
  esac
}
host_stop() { "$NOISE_SERVER" host-stop "$STATE_HOST" >&2 || echo "host-stop: no host to stop" >&2; }
host_start() { "$NOISE_SERVER" host-start "$STATE_HOST" 127.0.0.1:0 >&2 || { log "host-start failed"; exit 5; }; }
run_restore() {
  while [ "$#" -gt 0 ] && [ "$1" != restore ]; do shift; done
  [ "$#" -gt 0 ] || { log "no restore"; exit 2; }
  n=$#
  for a; do set -- "$@" "$(map "$a")"; done
  shift "$n"
  flags=
  for a; do case "$a" in --*) flags="$flags $a" ;; esac; done
  log "restore$flags"
  "$NOISE_SERVER" "$@"
}
case "$1" in
  compose)
    shift
    if [ "$1" = --env-file ]; then log "env-file <$2>"; shift 2; fi
    sub=$1; shift
    case "$sub" in
      ps) echo noise-server-1 ;;
      stop) host_stop; log "stop $*" ;;
      up) host_start; log "up ${NOISE_IMAGE:-env} $*" ;;
      run)
        [ "${NOISE_IMAGE:-}" = noise:rollback ] || { log "run without the pinned image"; exit 3; }
        run_restore "$@" ;;
      *) log "unexpected compose $sub"; exit 2 ;;
    esac ;;
  container)
    shift
    case "$1" in
      inspect)
        st=$(get_cstate)
        case "$st" in
          running) echo true; exit 0 ;;
          stopped) echo false; exit 0 ;;
          missing) echo "Error response from daemon: No such container: $4" >&2; exit 1 ;;
          error:*) echo "${st#error:}" >&2; exit 1 ;;
          *) echo "unexpected state $st" >&2; exit 1 ;;
        esac ;;
      *) log "unexpected container $1"; exit 2 ;;
    esac ;;
  run)
    shift
    if [ "$1" = -d ]; then
      shift
      if [ "${STUB_FAIL_RUN:-0}" = 1 ]; then
        log "start-failed"
        echo "Error response from daemon: simulated docker run failure" >&2
        exit 125
      fi
      host_start
      set_cstate running
      for a; do log "start <$a>"; done
      exit 0
    fi
    for a; do
      if [ "$a" = --volumes-from ]; then
        log "unexpected --volumes-from"
        exit 2
      fi
    done
    if [ "${STUB_LOG_RESTORE_MOUNT:-0}" = 1 ]; then
      prev=
      for a; do
        if [ "$a" = restore ]; then break; fi
        if [ -n "$prev" ]; then
          log "restore-mount <$prev> <$a>"
          prev=
        else
          case "$a" in
            -v|--volume|--mount) prev=$a ;;
            -v=*|--volume=*|--mount=*) log "restore-mount <$a>" ;;
          esac
        fi
      done
    fi
    run_restore "$@" ;;
  stop)
    if [ "$(get_cstate)" = missing ]; then
      echo "Error response from daemon: No such container: $2" >&2
      exit 1
    fi
    host_stop
    set_cstate stopped
    log "stop $2" ;;
  rm)
    if [ "$(get_cstate)" = missing ]; then
      echo "Error response from daemon: No such container: $2" >&2
      exit 1
    fi
    set_cstate missing
    log "rm $2" ;;
  *) log "unexpected $*"; exit 2 ;;
esac
"#;

fn sh_available() -> bool {
    match Command::new("sh").args(["-c", "true"]).output() {
        Ok(out) if out.status.success() => true,
        _ if cfg!(unix) => panic!("the recovery test needs sh"),
        _ => {
            eprintln!(
                "skipped: no sh on PATH. The Linux `docker build --target test .` run covers the rendered recovery steps; run under Git Bash to run them here."
            );
            false
        }
    }
}

fn slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn noise_server(args: &[&std::ffi::OsStr]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_noise-server")).args(args).output().unwrap()
}

struct Shell {
    f: Fixture,
    work: PathBuf,
    state_in: String,
}

impl Drop for Shell {
    /// Never leave a background host behind.
    fn drop(&mut self) {
        noise_server(&["host-stop".as_ref(), self.f.state.as_os_str()]);
    }
}

impl Shell {
    /// A state named like the odd container path's last component, a stub
    /// docker, and the backup in a work folder whose name has a space.
    fn new() -> Self {
        Self::for_state(ODD_STATE)
    }

    /// A shell fixture matching an arbitrary container state path (such as
    /// `/data/identity` or [`ODD_STATE`]).
    fn for_state(state_in: &str) -> Self {
        let name = state_in.trim_end_matches('/').rsplit('/').next().unwrap();
        let f = Fixture::named(name);
        let work = f.root.join("work dir");
        fs::create_dir_all(work.join("bin")).unwrap();
        fs::write(work.join("bin/docker"), STUB).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(work.join("bin/docker"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { f, work, state_in: state_in.into() }
    }

    fn backup(&self, good: bool) {
        let name = self.f.state.file_name().unwrap().to_str().unwrap();
        let src = self.f.root.join("src").join(name);
        let _ = fs::remove_dir_all(&src);
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        make_state(&src, "backup");
        if !good {
            fs::remove_dir_all(src.join("client")).unwrap();
        }
        fs::write(self.work.join("noise-data-1.4.4.tgz"), tar_gz(&entries_of(&src, name))).unwrap();
    }

    /// Set the stubbed Docker container state (`running`, `stopped`, `missing`,
    /// or `error:<msg>`).
    fn set_container_state(&self, state: &str) {
        fs::write(self.work.join(".stub-container-state"), format!("{state}\n")).unwrap();
    }

    /// Run `script` with sh in the work folder; (success, log).
    fn sh(&self, script: &str, args: &[&str]) -> (bool, String) {
        let (code, log) = self.sh_code(script, args);
        (code == Some(0), log)
    }

    /// Run `script` with sh in the work folder; (exit_code, log).
    fn sh_code(&self, script: &str, args: &[&str]) -> (Option<i32>, String) {
        self.sh_with_env(script, args, &[])
    }

    /// Run `script` with sh in the work folder and extra env vars; (exit_code, log).
    fn sh_with_env(&self, script: &str, args: &[&str], extra_env: &[(&str, &str)]) -> (Option<i32>, String) {
        let (code, log, _stderr) = self.sh_full(script, args, extra_env);
        (code, log)
    }

    /// Run `script` with sh in the work folder and extra env vars; (exit_code, log, stderr).
    fn sh_full(&self, script: &str, args: &[&str], extra_env: &[(&str, &str)]) -> (Option<i32>, String, String) {
        fs::write(self.work.join("step.sh"), script).unwrap();
        let log = self.f.root.join("log");
        let _ = fs::remove_file(&log);
        let path = std::env::join_paths(
            std::iter::once(self.work.join("bin")).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut cmd = Command::new("sh");
        cmd.arg("step.sh")
            .args(args)
            .current_dir(&self.work)
            .env("PATH", path)
            .env("STUB_LOG", slash(&log))
            .env("STATE_IN", &self.state_in)
            .env("STATE_HOST", slash(&self.f.state))
            .env("NOISE_SERVER", slash(Path::new(env!("CARGO_BIN_EXE_noise-server"))));
        for &(k, v) in extra_env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let log = fs::read_to_string(log).unwrap_or_default();
        eprintln!("stdout: {}\nstderr: {stderr}\nlog:\n{log}", String::from_utf8_lossy(&out.stdout));
        (out.status.code(), log, stderr)
    }

    fn marker(&self) -> Option<String> {
        marker(&self.f.state)
    }

    fn running(&self) -> bool {
        product::host_running(&self.f.state).unwrap()
    }

    /// Start the real host in the background, as the deployment runs it.
    fn start_host(&self) {
        let out = noise_server(&["host-start".as_ref(), self.f.state.as_os_str(), "127.0.0.1:0".as_ref()]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(self.running());
    }
}

#[test]
fn the_compose_steps_run_in_sh_against_a_running_host() {
    if !sh_available() {
        return;
    }
    let dep = health::parse_deployment(Some(&format!("compose:server:{ODD_ENV}")));
    let steps = health::render_steps(&dep, Some("ghcr.io/jmpijll/noise:1.4.4"), "1.4.4", Some("1.4.5"), Path::new(ODD_STATE));
    let shell = Shell::new();
    let env_line = format!("env-file <{ODD_ENV}>");
    shell.start_host();

    // A bad backup: the check fails while the server runs; nothing stops.
    shell.backup(false);
    let (ok, log) = shell.sh(&steps.recovery, &[]);
    assert!(!ok);
    assert!(log.contains(&env_line), "the env file is one argument");
    assert!(log.contains("restore --check") && !log.contains("stop") && !log.contains("up "), "{log}");
    assert_eq!(shell.marker().as_deref(), Some("live"));
    assert!(shell.running());

    // A good one, the host running: check, stop, restore, start the pinned
    // image; the host runs on the restored state.
    shell.backup(true);
    let (ok, log) = shell.sh(&steps.recovery, &[]);
    assert!(ok, "{log}");
    let lines: Vec<&str> = log.lines().filter(|l| !l.starts_with("env-file")).collect();
    assert_eq!(lines, ["restore --check", "stop server", "restore", "up noise:rollback -d --wait --pull never --no-build server"]);
    assert_eq!(shell.marker().as_deref(), Some("backup"));
    assert!(shell.running(), "the host started on the restored state");
    let asides_after_first = shell.f.set_asides();
    assert_eq!(asides_after_first.len(), 1);
    assert_eq!(marker(&shell.f.state.join(&asides_after_first[0])).as_deref(), Some("live"));

    // Because the host started and wrote runtime files / touched the DB, the
    // live state no longer matches the restore manifest; rerunning Compose
    // recovery sets aside the post-start state and restores the backup cleanly.
    let (ok, log) = shell.sh(&steps.recovery, &[]);
    assert!(ok, "{log}");
    assert_eq!(shell.f.set_asides().len(), 2, "post-start rerun restores cleanly instead of falsely skipping");
    assert_eq!(shell.marker().as_deref(), Some("backup"));
    assert!(shell.running());

    // An old `undo` journal stops the Compose chain before `up` (never starts
    // the rollback image on top of an interrupted undo).
    fs::write(
        shell.f.state.join(".restore-journal"),
        r#"{"version":2,"op_id":"undo-1","kind":"undo","started_at":"20261206T110000Z","phase":"out","set_aside":".pre-restore-20261206T110000Z","set_aside_kind":"restored-state-before-undo","source":".pre-restore-20261206T100000Z","outgoing":["client"],"incoming":["client"]}"#,
    )
    .unwrap();
    let (ok, log) = shell.sh(&steps.recovery, &[]);
    assert!(!ok, "Compose chain must fail on old undo journal: {log}");
    assert!(!log.contains("up "), "Compose chain must never start rollback image on old undo journal: {log}");
    fs::remove_file(shell.f.state.join(".restore-journal")).unwrap();
}

#[test]
fn the_compose_steps_finish_an_interrupted_swap() {
    if !sh_available() {
        return;
    }
    let dep = health::parse_deployment(Some(&format!("compose:server:{ODD_ENV}")));
    let steps = health::render_steps(&dep, Some("ghcr.io/jmpijll/noise:1.4.4"), "1.4.4", Some("1.4.5"), Path::new(ODD_STATE));
    let shell = Shell::new();
    shell.backup(true);
    let archive = shell.work.join("noise-data-1.4.4.tgz");
    let expected_aside = aside_name("20200101T000000Z", &archive);
    // A restore stopped half way through its swap (the host was stopped).
    let crashed = restore::run(&shell.f.state, &Action::Archive(archive), &Options { stamp: Some("20200101T000000Z".into()), crash_at: Some(5), ..Default::default() });
    assert!(crashed.is_err());
    assert!(shell.f.state.join(".restore-journal").exists());
    // The host refuses to start on a half-swapped state.
    let out = noise_server(&["host-start".as_ref(), shell.f.state.as_os_str(), "127.0.0.1:0".as_ref()]);
    assert!(!out.status.success() && !shell.running());

    // The copied recovery runs as it is: the check passes with the journal
    // there, the restore finishes the interrupted swap and stops (exiting 0),
    // and `up` starts the host — with ONLY the original set-aside kept!
    let (ok, log) = shell.sh(&steps.recovery, &[]);
    assert!(ok, "{log}");
    assert_eq!(shell.marker().as_deref(), Some("backup"));
    assert!(shell.running());
    let asides = shell.f.set_asides();
    assert_eq!(asides, vec![expected_aside], "no duplicate second restore");
    assert_eq!(marker(&shell.f.state.join(&asides[0])).as_deref(), Some("live"), "the state before the interrupted restore");
}

#[test]
fn the_standalone_script_runs_in_sh_against_a_running_host() {
    if !sh_available() {
        return;
    }
    let steps = health::render_steps(
        &Deployment::Docker {
            container: Some("noise-dev".into()),
            volume: Some("noise-dev-state".into()),
        },
        None,
        "1.4.4",
        None,
        Path::new(ODD_STATE),
    );
    let shell = Shell::new();
    let options = [
        "-p",
        "47990:47990/udp",
        "-v",
        "noise-dev-state:/srv/noise data",
        "--env-file",
        "/srv/my host.env",
        "-e",
        "NOISE_WEB_ORIGINS=https://a b",
    ];
    let with = |first: &[&'static str]| first.iter().chain(options.iter()).copied().collect::<Vec<_>>();
    shell.start_host();

    // Too few arguments, or a bad backup: nothing stops.
    let (ok, log) = shell.sh(&steps.recovery, &["noise-dev"]);
    assert!(!ok && log.is_empty(), "{log}");
    shell.backup(false);
    let (ok, log) = shell.sh(&steps.recovery, &with(&["noise-dev"]));
    assert!(!ok && !log.contains("stop"), "{log}");
    assert_eq!(shell.marker().as_deref(), Some("live"));
    assert!(shell.running());

    shell.backup(true);
    let (ok, log) = shell.sh(&steps.recovery, &with(&["noise-dev"]));
    assert!(ok, "{log}");
    assert_eq!(shell.marker().as_deref(), Some("backup"));
    assert!(shell.running());
    let mut expected = vec!["restore --check".to_owned(), "stop noise-dev".into(), "restore".into(), "rm noise-dev".into()];
    expected.extend(["--name", "noise-dev"].iter().chain(options.iter()).chain(["noise:rollback"].iter()).map(|a| format!("start <{a}>")));
    assert_eq!(log.lines().collect::<Vec<_>>(), expected, "every option stays one argument");

    // After an interrupted swap, the standalone script still passes --check,
    // finishes the interrupted swap and starts cleanly.
    noise_server(&["host-stop".as_ref(), shell.f.state.as_os_str()]);
    fs::remove_file(shell.f.state.join(product::RESTORE_APPLIED)).unwrap();
    let archive = shell.work.join("noise-data-1.4.4.tgz");
    let crashed = restore::run(&shell.f.state, &Action::Archive(archive), &Options { stamp: Some("20200101T000000Z".into()), crash_at: Some(5), ..Default::default() });
    assert!(crashed.is_err());
    assert!(shell.f.state.join(".restore-journal").exists());
    let (ok, log) = shell.sh(&steps.recovery, &with(&["noise-dev"]));
    assert!(ok, "{log}");
    assert_eq!(shell.marker().as_deref(), Some("backup"));
    assert!(shell.running());
}

#[test]
fn a_backup_made_by_the_pages_tar_command_restores() {
    // The page's backup command runs busybox tar; GNU tar (the Linux test
    // image) and Git Bash's tar take the same options and write the same
    // layout. Use a >100-byte state folder name so tar emits PAX/GNU long-path
    // headers for real allowlisted entries, and run after a restore + host
    // startup so runtime and restore files are excluded cleanly.
    if !sh_available() {
        return;
    }
    let long_name = "a-state-folder-with-a-rather-long-name-to-need-more-than-one-hundred-bytes-in-the-archive-path";
    let f = Fixture::named(long_name);
    let src = f.root.join("src");
    fs::create_dir(&src).unwrap();
    make_state(&src.join(long_name), "backup");
    let first = f.write("first.tgz", tar_gz(&entries_of(&src.join(long_name), long_name)));
    // The source state gets a set-aside folder, `.restore-applied`, `host.lock`,
    // and `admin.port` as a live state after a restore has them.
    restore::run(&src.join(long_name), &Action::Archive(first.clone()), &Options { stamp: Some(S1.into()), ..Default::default() }).unwrap();
    set_marker(&src.join(long_name), "backup");
    fs::write(src.join(long_name).join("admin.port"), b"12345").unwrap();
    assert!(src.join(long_name).join(aside_name(S1, &first)).exists());
    assert!(src.join(long_name).join(product::RESTORE_APPLIED).exists());
    assert!(src.join(long_name).join("host.lock").exists());

    let steps = health::render_steps(
        &Deployment::Compose { service: "server".into(), env_file: None },
        None,
        "1.4.4",
        None,
        Path::new(&format!("/data/{long_name}")),
    );
    let tar = steps
        .backup
        .split_once("busybox ")
        .unwrap()
        .1
        .replace("'/backup/noise-data-1.4.4.tgz'", "backup.tgz")
        .replace("-C '/data'", "-C src");
    let out = Command::new("sh").args(["-c", &tar]).current_dir(&f.root).output().unwrap();
    if !out.status.success() {
        if cfg!(unix) {
            panic!("tar failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        eprintln!("skipped: no tar under sh");
        return;
    }
    let checked = f.check(&f.root.join("backup.tgz")).unwrap();
    assert_eq!(checked["skipped"], 0, "the excludes left out runtime and restore files: {checked}");
    f.run(Action::Archive(f.root.join("backup.tgz")), S2).unwrap();
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));
}

#[test]
fn broken_or_altered_live_state_is_not_skipped_by_applied_marker() {
    // Sol's round-6 finding 2: restoring A records a manifest of every
    // allowlisted live entry in `.restore-applied`. If the live state is later
    // damaged (e.g. `client/room.key` replaced with invalid text) or a
    // non-allowlisted entry appears (e.g. `admin.port/` directory), restoring
    // A again must NOT report "already restored"; it must set aside the broken
    // state, swap A in, and write a new marker.
    let f = Fixture::new();
    let archive_a = f.backup();
    let hash_a = sha256_file(&archive_a);

    let first = f.run(Action::Archive(archive_a.clone()), S1).unwrap();
    assert_eq!(first["changed"], true);
    let applied: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(f.state.join(product::RESTORE_APPLIED)).unwrap()).unwrap();
    assert_eq!(applied["version"], 3, "{applied}");
    assert_eq!(applied["archive_sha256"], hash_a);
    let manifest = applied["manifest"].as_array().expect("manifest array");
    assert!(
        manifest.iter().any(|e| e["path"] == "client/room.key"
            && e["kind"] == "file"
            && e["sha256"].is_string()
            && e["readonly"] == false),
        "manifest must record allowlisted files with sha256 and readonly flag: {manifest:?}"
    );

    // Unmodified live state: immediate retry is a no-op.
    let noop = f.run(Action::Archive(archive_a.clone()), S2).unwrap();
    assert_eq!(noop["changed"], false);
    assert_eq!(noop["already_applied"], true);
    assert_eq!(f.set_asides().len(), 1);

    // Repro 2a: replace live `client/room.key` with invalid text, then restore A again.
    fs::write(f.state.join("client/room.key"), b"not-a-valid-room-key").unwrap();
    let repaired = f.run(Action::Archive(archive_a.clone()), S2).unwrap();
    assert_eq!(repaired["changed"], true, "broken client/room.key must force a real restore: {repaired}");
    assert_ne!(repaired["already_applied"], true);
    assert_eq!(f.set_asides().len(), 2, "broken state moved aside into a new set-aside");
    let broken_aside = PathBuf::from(repaired["set_aside"].as_str().unwrap());
    assert_eq!(fs::read(broken_aside.join("client/room.key")).unwrap(), b"not-a-valid-room-key");
    restore::validate(&f.state).expect("repaired live state must pass validation");
    try_host(&f.state, Duration::from_secs(2)).expect("host starts cleanly after repairing client/room.key");

    // Repro 2b: restore A cleanly, then create `admin.port/` directory, then restore A again.
    let clean = f.run(Action::Archive(archive_a.clone()), "20261206T113000Z").unwrap();
    assert_eq!(clean["changed"], true, "post-host state differed from manifest, now freshly restored");
    let count_before_admin_dir = f.set_asides().len();
    // Immediate retry before touching anything is a no-op again.
    let noop2 = f.run(Action::Archive(archive_a.clone()), "20261206T113100Z").unwrap();
    assert_eq!(noop2["changed"], false);
    assert_eq!(noop2["already_applied"], true);
    assert_eq!(f.set_asides().len(), count_before_admin_dir);

    fs::create_dir(f.state.join("admin.port")).unwrap();
    fs::write(f.state.join("admin.port/blocker"), b"bad").unwrap();
    let cleaned_admin = f.run(Action::Archive(archive_a.clone()), S3).unwrap();
    assert_eq!(cleaned_admin["changed"], true, "stray admin.port/ dir must force a real restore: {cleaned_admin}");
    assert_ne!(cleaned_admin["already_applied"], true);
    assert!(!f.state.join("admin.port").exists(), "admin.port/ moved out of live state");
    let admin_aside = PathBuf::from(cleaned_admin["set_aside"].as_str().unwrap());
    assert!(admin_aside.join("admin.port/blocker").is_file(), "admin.port/ preserved in set-aside");
    restore::validate(&f.state).unwrap();
    try_host(&f.state, Duration::from_secs(2)).expect("host starts cleanly after removing admin.port/");

    // Old v1 `.restore-applied` without manifest never causes a no-op.
    let _ = f.run(Action::Archive(archive_a.clone()), "20261206T123000Z").unwrap();
    fs::write(
        f.state.join(product::RESTORE_APPLIED),
        serde_json::json!({
            "version": 1,
            "archive_sha256": hash_a,
            "op_id": "restore-old",
            "applied_at": S1,
        })
        .to_string(),
    )
    .unwrap();
    let v1_reapplied = f.run(Action::Archive(archive_a), "20261206T123100Z").unwrap();
    assert_eq!(v1_reapplied["changed"], true, "legacy v1 marker without manifest must not no-op");
}

#[test]
fn pending_journal_for_different_archive_exits_3_and_stops_both_flows() {
    // Sol's round-6 finding 1: interrupt a restore of archive A, then run
    // recovery with a different valid archive B. `restore B` finishes A so the
    // state is consistent, exits with code 3 (`EXIT_PENDING_DIFFERENT_ARCHIVE`),
    // and says B was NOT applied. Both Compose and standalone flows stop on
    // nonzero so the server never starts on A when the operator asked for B.
    let f = Fixture::new();
    let archive_a = f.backup_with("backup-a.tgz", |d| set_marker(d, "archive-a"));
    let archive_b = f.backup_with("backup-b.tgz", |d| set_marker(d, "archive-b"));
    let hash_a = sha256_file(&archive_a);

    // Independent scenarios (own state directory and stub each): side by side.
    std::thread::scope(|scope| {
        scope.spawn(|| {
        // 1. Library API + CLI exit code 3 for a different archive.
        let crashed = restore::run(
            &f.state,
            &Action::Archive(archive_a.clone()),
            &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
        );
        assert!(crashed.is_err());
        assert!(f.state.join(".restore-journal").is_file());

        let err = f.run(Action::Archive(archive_b.clone()), S2).unwrap_err();
        assert_eq!(
            restore::exit_code(&err),
            Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE),
            "different archive must return exit code 3: {err:#}"
        );
        let msg = format!("{err:#}");
        assert!(msg.contains("finished the interrupted restore of"), "{msg}");
        assert!(msg.contains("backup-a.tgz") && msg.contains(&hash_a[..12]), "{msg}");
        assert!(msg.contains("was NOT applied"), "{msg}");
        assert!(msg.contains("Run the same command again to apply"), "{msg}");
        assert_eq!(marker(&f.state).as_deref(), Some("archive-a"));
        assert!(!f.state.join(".restore-journal").exists());

        // Running again applies B cleanly.
        let applied_b = f.run(Action::Archive(archive_b.clone()), S3).unwrap();
        assert_eq!(applied_b["changed"], true);
        assert_eq!(marker(&f.state).as_deref(), Some("archive-b"));

        // Real CLI binary exits with code 3 for a different archive and code 0 for the same archive.
        let f_cli = Fixture::new();
        let cli_a = f_cli.backup_with("cli-a.tgz", |d| set_marker(d, "cli-a"));
        let cli_b = f_cli.backup_with("cli-b.tgz", |d| set_marker(d, "cli-b"));
        assert!(
            restore::run(
                &f_cli.state,
                &Action::Archive(cli_a.clone()),
                &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
            )
            .is_err()
        );
        let out = noise_server(&["restore".as_ref(), f_cli.state.as_os_str(), cli_b.as_os_str()]);
        assert_eq!(out.status.code(), Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("finished the interrupted restore of cli-a.tgz"), "{stderr}");
        assert!(stderr.contains("was NOT applied"), "{stderr}");
        assert_eq!(marker(&f_cli.state).as_deref(), Some("cli-a"));

        // Same archive on interrupted journal exits 0 via CLI.
        let f_same = Fixture::new();
        let same_a = f_same.backup_with("same-a.tgz", |d| set_marker(d, "same-a"));
        assert!(
            restore::run(
                &f_same.state,
                &Action::Archive(same_a.clone()),
                &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
            )
            .is_err()
        );
        let out_same = noise_server(&["restore".as_ref(), f_same.state.as_os_str(), same_a.as_os_str()]);
        assert_eq!(out_same.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out_same.stderr));
        assert_eq!(marker(&f_same.state).as_deref(), Some("same-a"));

        });
        // 2 and 3 run the rendered steps in sh.
        if !sh_available() {
            return;
        }
        scope.spawn(|| {
        // 2. Generated Compose recovery flow: interrupt A, then run Compose flow for B.
        //    `restore B` exits 3 after finishing A; `up` MUST NOT run on A.
        let dep = health::parse_deployment(Some(&format!("compose:server:{ODD_ENV}")));
        let (compose_steps, _) = health::render_steps_for(
            &dep,
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            None,
            Path::new(ODD_STATE),
            2,
            Some(health::CheckpointMeta {
                version: "1.4.3",
                image_ref: Some("ghcr.io/jmpijll/noise:1.4.3"),
                schema_version: Some(1),
            }),
        );
        let shell = Shell::new();
        let src_a = shell.f.root.join("src-a").join("it's `state`");
        fs::create_dir_all(src_a.parent().unwrap()).unwrap();
        make_state(&src_a, "archive-a");
        let path_a = shell.work.join("noise-data-1.4.2.tgz");
        fs::write(&path_a, tar_gz(&entries_of(&src_a, "it's `state`"))).unwrap();
        let src_b = shell.f.root.join("src-b").join("it's `state`");
        fs::create_dir_all(src_b.parent().unwrap()).unwrap();
        make_state(&src_b, "archive-b");
        fs::write(shell.work.join("noise-data-1.4.3.tgz"), tar_gz(&entries_of(&src_b, "it's `state`"))).unwrap();

        assert!(
            restore::run(
                &shell.f.state,
                &Action::Archive(path_a),
                &Options { stamp: Some(S1.into()), crash_at: Some(3), ..Default::default() },
            )
            .is_err()
        );
        let (code, log) = shell.sh_code(&compose_steps.recovery, &[]);
        assert_eq!(code, Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE), "Compose must exit 3: {log}");
        assert!(!log.contains("up "), "Compose must NEVER start server on wrong archive A: {log}");
        assert!(!shell.running(), "host must stay stopped after exit 3");
        assert_eq!(shell.marker().as_deref(), Some("archive-a"), "A's interrupted restore finished cleanly");

        // Running the same Compose recovery a second time applies B and starts the host on B.
        let (code2, log2) = shell.sh_code(&compose_steps.recovery, &[]);
        assert_eq!(code2, Some(0), "second Compose run applies B: {log2}");
        assert!(log2.contains("up noise:rollback"), "{log2}");
        assert_eq!(shell.marker().as_deref(), Some("archive-b"));
        assert!(shell.running());
        });
        scope.spawn(|| {
        // 3. Generated Standalone Docker recovery script: interrupt A, then run script for B.
        //    Script exits 3 after finishing A; `docker rm` and `docker run -d` MUST NOT run.
        let (docker_steps, _) = health::render_steps_for(
            &Deployment::Docker {
                container: Some("noise-dev".into()),
                volume: Some("noise-dev-state".into()),
            },
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            None,
            Path::new(ODD_STATE),
            2,
            Some(health::CheckpointMeta {
                version: "1.4.3",
                image_ref: Some("ghcr.io/jmpijll/noise:1.4.3"),
                schema_version: Some(1),
            }),
        );
        let shell_d = Shell::new();
        let src_da = shell_d.f.root.join("src-a").join("it's `state`");
        fs::create_dir_all(src_da.parent().unwrap()).unwrap();
        make_state(&src_da, "archive-a");
        let path_da = shell_d.work.join("noise-data-1.4.2.tgz");
        fs::write(&path_da, tar_gz(&entries_of(&src_da, "it's `state`"))).unwrap();
        let src_db = shell_d.f.root.join("src-b").join("it's `state`");
        fs::create_dir_all(src_db.parent().unwrap()).unwrap();
        make_state(&src_db, "archive-b");
        fs::write(shell_d.work.join("noise-data-1.4.3.tgz"), tar_gz(&entries_of(&src_db, "it's `state`"))).unwrap();

        assert!(
            restore::run(
                &shell_d.f.state,
                &Action::Archive(path_da),
                &Options { stamp: Some(S1.into()), crash_at: Some(3), ..Default::default() },
            )
            .is_err()
        );
        let args = ["noise-dev", "-p", "47990:47990/udp"];
        let (code, log) = shell_d.sh_code(&docker_steps.recovery, &args);
        assert_eq!(code, Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE), "standalone script must exit 3: {log}");
        assert!(!log.contains("rm ") && !log.contains("start "), "standalone script must NEVER start server on A: {log}");
        assert!(!shell_d.running(), "host must stay stopped after exit 3");
        assert_eq!(shell_d.marker().as_deref(), Some("archive-a"));

        // Second run of standalone script applies B and starts the host on B.
        let (code2, log2) = shell_d.sh_code(&docker_steps.recovery, &args);
        assert_eq!(code2, Some(0), "second standalone run applies B: {log2}");
        assert!(log2.contains("start <noise:rollback>"), "{log2}");
        assert_eq!(shell_d.marker().as_deref(), Some("archive-b"));
        assert!(shell_d.running());
        });
    });
}

#[test]
fn restart_flow_rolls_back_without_restoring_data_in_compose_and_standalone() {
    // Sol's round-6 finding 5: when the data schema has not changed since the
    // checkpoint, both Compose and standalone recovery run the "Roll back"
    // flow (stop + start pinned image, no restore step, no backup required),
    // keeping live data intact.
    if !sh_available() {
        return;
    }
    let cp = health::CheckpointMeta {
        version: "1.4.3",
        image_ref: Some("ghcr.io/jmpijll/noise:1.4.3"),
        schema_version: Some(1),
    };

    // Compose restart flow: no backup file exists in `work`, live data is kept.
    let dep = health::parse_deployment(Some(&format!("compose:server:{ODD_ENV}")));
    let (compose_steps, compose_plan) = health::render_steps_for(
        &dep,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        None,
        Path::new(ODD_STATE),
        1,
        Some(cp.clone()),
    );
    assert_eq!(compose_plan.kind, health::RecoveryKind::Restart);
    assert!(!compose_steps.recovery.contains("restore '"));
    let shell_c = Shell::new();
    shell_c.start_host();
    let (ok, log) = shell_c.sh(&compose_steps.recovery, &[]);
    assert!(ok, "{log}");
    let lines: Vec<&str> = log.lines().filter(|l| !l.starts_with("env-file")).collect();
    assert_eq!(lines, ["stop server", "up noise:rollback -d --wait --pull never --no-build server"]);
    assert_eq!(shell_c.marker().as_deref(), Some("live"), "live data is kept untouched");
    assert!(shell_c.f.set_asides().is_empty(), "no restore or set-aside occurred");
    assert!(shell_c.running());

    // Standalone restart flow: no backup file exists in `work`, live data is kept.
    let (docker_steps, docker_plan) = health::render_steps_for(
        &Deployment::Docker {
            container: Some("noise-dev".into()),
            volume: Some("noise-dev-state".into()),
        },
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        None,
        Path::new(ODD_STATE),
        1,
        Some(cp),
    );
    assert_eq!(docker_plan.kind, health::RecoveryKind::Restart);
    assert!(!docker_steps.recovery.contains("restore \"/backup"));
    let shell_d = Shell::new();
    shell_d.start_host();
    let (ok, log) = shell_d.sh(
        &docker_steps.recovery,
        &["noise-dev", "-p", "47990:47990/udp", "-v", "noise-dev-state:/srv/noise data"],
    );
    assert!(ok, "{log}");
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "stop noise-dev",
            "rm noise-dev",
            "start <--name>",
            "start <noise-dev>",
            "start <-p>",
            "start <47990:47990/udp>",
            "start <-v>",
            "start <noise-dev-state:/srv/noise data>",
            "start <noise:rollback>",
        ]
    );
    assert_eq!(shell_d.marker().as_deref(), Some("live"), "live data is kept untouched");
    assert!(shell_d.f.set_asides().is_empty());
    assert!(shell_d.running());
}

fn set_schema_version(dir: &Path, version: u32, checkpoint_wal: bool) {
    let db = rusqlite::Connection::open(dir.join("noise.sqlite3")).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    db.pragma_update(None, "user_version", version).unwrap();
    if checkpoint_wal {
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
    }
}

#[test]
fn conditional_restore_by_schema_handles_same_newer_missing_db_and_exit_3() {
    // Round 8 finding 1: `noise-server restore <state> <archive> --if-schema-newer-than <M>`
    // handles all four cases cleanly.

    // 1. Same schema (live schema 1, M = 1): keeps live data, prints exact message,
    //    exits 0, leaves no set-aside, and host starts cleanly on live data.
    let f_same = Fixture::new();
    let archive_same = f_same.backup();
    let res = restore::run(
        &f_same.state,
        &Action::Archive(archive_same.clone()),
        &Options {
            stamp: Some(S1.into()),
            if_schema_newer_than: Some(product::DATA_SCHEMA_VERSION),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res["changed"], false, "{res}");
    assert_eq!(res["kept_data"], true, "{res}");
    assert_eq!(
        res["message"],
        format!(
            "data schema {} is not newer than {}; keeping your data",
            product::DATA_SCHEMA_VERSION,
            product::DATA_SCHEMA_VERSION
        )
    );
    assert_eq!(marker(&f_same.state).as_deref(), Some("live"));
    assert!(f_same.set_asides().is_empty());
    // Also verify via the real `noise-server` CLI binary, even when the backup file does not exist!
    let missing_archive = f_same.root.join("does-not-exist.tgz");
    let out = noise_server(&[
        "restore".as_ref(),
        f_same.state.as_os_str(),
        missing_archive.as_os_str(),
        "--if-schema-newer-than".as_ref(),
        product::DATA_SCHEMA_VERSION.to_string().as_ref(),
    ]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!(
            "data schema {} is not newer than {}; keeping your data",
            product::DATA_SCHEMA_VERSION,
            product::DATA_SCHEMA_VERSION
        )),
        "stdout: {stdout}"
    );
    assert_eq!(marker(&f_same.state).as_deref(), Some("live"));
    try_host(&f_same.state, Duration::from_secs(2)).expect("host starts cleanly on kept live data");

    // 2. Newer schema (live upgraded to schema 2, M = 1): restores the backup,
    //    sets live data aside, and host starts cleanly on the restored backup.
    let f_newer = Fixture::new();
    let archive_newer = f_newer.backup();
    set_schema_version(&f_newer.state, product::DATA_SCHEMA_VERSION + 1, true);
    let res = restore::run(
        &f_newer.state,
        &Action::Archive(archive_newer.clone()),
        &Options {
            stamp: Some(S1.into()),
            if_schema_newer_than: Some(product::DATA_SCHEMA_VERSION),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res["changed"], true, "{res}");
    assert_eq!(marker(&f_newer.state).as_deref(), Some("backup"));
    assert_eq!(f_newer.set_asides(), vec![aside_name(S1, &archive_newer)]);
    try_host(&f_newer.state, Duration::from_secs(2)).expect("host starts cleanly on restored backup");

    // 2b. Uncheckpointed WAL upgrade (main file still schema 1, WAL has schema 2):
    //     conditional restore replays WAL on a scratch copy, sees schema 2 > 1, and restores!
    let f_wal = Fixture::new();
    let archive_wal = f_wal.backup();
    {
        let db = rusqlite::Connection::open(f_wal.state.join("noise.sqlite3")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        // Disable auto-checkpoint so the schema bump lives only in `-wal`.
        db.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        db.pragma_update(None, "user_version", product::DATA_SCHEMA_VERSION + 1).unwrap();
        // Keep `-wal` on disk by opening a second read connection while dropping writer,
        // or copy `-wal` before close; simplest: use SQLITE_FCNTL or inspect before drop.
        // Actually, opening a second reader prevents close-time auto-checkpoint, then copying!
        let _reader = rusqlite::Connection::open(f_wal.state.join("noise.sqlite3")).unwrap();
        let wal_bytes = fs::read(f_wal.state.join("noise.sqlite3-wal")).unwrap();
        assert!(!wal_bytes.is_empty(), "WAL must contain the schema bump");
        let main_bytes = fs::read(f_wal.state.join("noise.sqlite3")).unwrap();
        drop(db);
        drop(_reader);
        // Put the uncheckpointed main + WAL back on disk as a crash would leave them.
        fs::write(f_wal.state.join("noise.sqlite3"), main_bytes).unwrap();
        fs::write(f_wal.state.join("noise.sqlite3-wal"), wal_bytes).unwrap();
    }
    let res_wal = restore::run(
        &f_wal.state,
        &Action::Archive(archive_wal),
        &Options {
            stamp: Some(S1.into()),
            if_schema_newer_than: Some(product::DATA_SCHEMA_VERSION),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res_wal["changed"], true, "uncheckpointed WAL schema 2 must trigger restore: {res_wal}");
    assert_eq!(marker(&f_wal.state).as_deref(), Some("backup"));

    // 3. No live database (`noise.sqlite3` missing): restores the backup and host starts.
    let f_missing = Fixture::new();
    let archive_missing = f_missing.backup();
    fs::remove_file(f_missing.state.join("noise.sqlite3")).unwrap();
    let res_missing = restore::run(
        &f_missing.state,
        &Action::Archive(archive_missing.clone()),
        &Options {
            stamp: Some(S1.into()),
            if_schema_newer_than: Some(product::DATA_SCHEMA_VERSION),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res_missing["changed"], true, "{res_missing}");
    assert_eq!(marker(&f_missing.state).as_deref(), Some("backup"));
    assert_eq!(f_missing.set_asides(), vec![aside_name(S1, &archive_missing)]);
    try_host(&f_missing.state, Duration::from_secs(2)).expect("host starts cleanly after restoring missing DB");

    // 4. Exit 3 rule still applies in conditional mode when a pending journal
    //    belongs to a DIFFERENT archive (even if live DB would have schema <= M).
    let f_exit3 = Fixture::new();
    let arch_a = f_exit3.backup_with("cond-a.tgz", |d| set_marker(d, "cond-a"));
    let arch_b = f_exit3.backup_with("cond-b.tgz", |d| set_marker(d, "cond-b"));
    assert!(
        restore::run(
            &f_exit3.state,
            &Action::Archive(arch_a),
            &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
        )
        .is_err()
    );
    assert!(f_exit3.state.join(".restore-journal").is_file());
    let out3 = noise_server(&[
        "restore".as_ref(),
        f_exit3.state.as_os_str(),
        arch_b.as_os_str(),
        "--if-schema-newer-than".as_ref(),
        product::DATA_SCHEMA_VERSION.to_string().as_ref(),
    ]);
    assert_eq!(
        out3.status.code(),
        Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE),
        "conditional mode must still exit 3 on pending different archive; stderr: {}",
        String::from_utf8_lossy(&out3.stderr)
    );
    assert_eq!(marker(&f_exit3.state).as_deref(), Some("cond-a"));
    assert!(!f_exit3.state.join(".restore-journal").exists());
}

#[test]
fn conditional_copy_recovery_scripts_run_in_sh_for_both_outcomes() {
    // Round 8 finding 1: the copied recovery steps (`recovery.copy_text`) saved
    // BEFORE an upgrade work unchanged for BOTH post-upgrade outcomes (same
    // schema -> keep data; migrated schema -> restore backup) and still obey
    // exit 3 on an interrupted restore of a different archive, in both Compose
    // and standalone Docker.
    if !sh_available() {
        return;
    }
    let cp = health::CheckpointMeta {
        version: "1.4.4",
        image_ref: Some("ghcr.io/jmpijll/noise:1.4.4"),
        schema_version: Some(product::DATA_SCHEMA_VERSION),
    };
    let dep = health::parse_deployment(Some(&format!("compose:server:{ODD_ENV}")));
    let (_, compose_plan) = health::render_steps_for(
        &dep,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        Some("1.4.5"),
        Path::new(ODD_STATE),
        product::DATA_SCHEMA_VERSION,
        Some(cp.clone()),
    );
    assert_eq!(compose_plan.kind, health::RecoveryKind::Restart);
    assert_eq!(compose_plan.copy_kind, health::CopyRecoveryKind::Conditional);
    assert!(compose_plan.copy_text.contains(&format!("--if-schema-newer-than {}", product::DATA_SCHEMA_VERSION)));

    // Standalone Docker — same copied `noise-recover.sh` covers both outcomes and exit 3.
    let (_, docker_plan) = health::render_steps_for(
        &Deployment::Docker {
            container: Some("noise-dev".into()),
            volume: Some("noise-dev-state".into()),
        },
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        Some("1.4.5"),
        Path::new(ODD_STATE),
        product::DATA_SCHEMA_VERSION,
        Some(cp),
    );
    assert_eq!(docker_plan.kind, health::RecoveryKind::Restart);
    assert_eq!(docker_plan.copy_kind, health::CopyRecoveryKind::Conditional);
    let args = ["noise-dev", "-p", "47990:47990/udp"];

    // Independent scenarios (own state directory and stub each): side by side.
    std::thread::scope(|scope| {
        scope.spawn(|| {
        // Compose — Outcome A (no migration: live schema stays 1): keeps live data and starts host.
        let shell_c1 = Shell::new();
        shell_c1.backup(true);
        shell_c1.start_host();
        let (ok, log) = shell_c1.sh(&compose_plan.copy_text, &[]);
        assert!(ok, "{log}");
        let lines: Vec<&str> = log.lines().filter(|l| !l.starts_with("env-file")).collect();
        assert_eq!(
            lines,
            [
                "stop server",
                "restore --if-schema-newer-than",
                "up noise:rollback -d --wait --pull never --no-build server",
            ]
        );
        assert_eq!(shell_c1.marker().as_deref(), Some("live"), "same-schema outcome must keep live data");
        assert!(shell_c1.f.set_asides().is_empty(), "same-schema outcome must not create a set-aside");
        assert!(shell_c1.running());
        });
        scope.spawn(|| {
        // Compose — Outcome B (migration: live DB upgraded to schema 2): restores backup and starts host.
        let shell_c2 = Shell::new();
        shell_c2.backup(true);
        set_schema_version(&shell_c2.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        shell_c2.start_host();
        let (ok, log) = shell_c2.sh(&compose_plan.copy_text, &[]);
        assert!(ok, "{log}");
        assert_eq!(shell_c2.marker().as_deref(), Some("backup"), "migrated-schema outcome must restore backup");
        assert_eq!(shell_c2.f.set_asides().len(), 1);
        assert_eq!(marker(&shell_c2.f.state.join(&shell_c2.f.set_asides()[0])).as_deref(), Some("live"));
        assert!(shell_c2.running());
        });
        scope.spawn(|| {
        // Compose — Pending journal for different archive: exits 3 and does NOT run `up`.
        let shell_c3 = Shell::new();
        shell_c3.backup(true);
        let other_src = shell_c3.f.root.join("other-src").join("it's `state`");
        fs::create_dir_all(other_src.parent().unwrap()).unwrap();
        make_state(&other_src, "other-archive");
        let other_tgz = shell_c3.work.join("other.tgz");
        fs::write(&other_tgz, tar_gz(&entries_of(&other_src, "it's `state`"))).unwrap();
        assert!(
            restore::run(
                &shell_c3.f.state,
                &Action::Archive(other_tgz),
                &Options { stamp: Some(S1.into()), crash_at: Some(3), ..Default::default() },
            )
            .is_err()
        );
        let (code, log) = shell_c3.sh_code(&compose_plan.copy_text, &[]);
        assert_eq!(code, Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE), "Compose conditional flow must exit 3: {log}");
        assert!(!log.contains("up "), "Compose conditional flow must not start server on exit 3: {log}");
        assert!(!shell_c3.running());
        });
        scope.spawn(|| {
        // Standalone — Outcome A (same schema 1): keeps live data and starts host.
        let shell_d1 = Shell::new();
        shell_d1.backup(true);
        shell_d1.start_host();
        let (ok, log) = shell_d1.sh(&docker_plan.copy_text, &args);
        assert!(ok, "{log}");
        assert_eq!(shell_d1.marker().as_deref(), Some("live"));
        assert!(shell_d1.f.set_asides().is_empty());
        assert!(shell_d1.running());
        });
        scope.spawn(|| {
        // Standalone — Outcome B (migrated schema 2): restores backup and starts host.
        let shell_d2 = Shell::new();
        shell_d2.backup(true);
        set_schema_version(&shell_d2.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        shell_d2.start_host();
        let (ok, log) = shell_d2.sh(&docker_plan.copy_text, &args);
        assert!(ok, "{log}");
        assert_eq!(shell_d2.marker().as_deref(), Some("backup"));
        assert_eq!(shell_d2.f.set_asides().len(), 1);
        assert!(shell_d2.running());
        });
        scope.spawn(|| {
        // Standalone — Pending journal for different archive: exits 3 and does NOT start host.
        let shell_d3 = Shell::new();
        shell_d3.backup(true);
        let other_src_d = shell_d3.f.root.join("other-src").join("it's `state`");
        fs::create_dir_all(other_src_d.parent().unwrap()).unwrap();
        make_state(&other_src_d, "other-archive");
        let other_tgz_d = shell_d3.work.join("other.tgz");
        fs::write(&other_tgz_d, tar_gz(&entries_of(&other_src_d, "it's `state`"))).unwrap();
        assert!(
            restore::run(
                &shell_d3.f.state,
                &Action::Archive(other_tgz_d),
                &Options { stamp: Some(S1.into()), crash_at: Some(3), ..Default::default() },
            )
            .is_err()
        );
        let (code, log) = shell_d3.sh_code(&docker_plan.copy_text, &args);
        assert_eq!(code, Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE), "standalone conditional flow must exit 3: {log}");
        assert!(!log.contains("rm ") && !log.contains("start "), "standalone conditional flow must not start server on exit 3: {log}");
        assert!(!shell_d3.running());
        });
    });
}

fn clear_readonly_recursive(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.is_dir() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
                }
                clear_readonly_recursive(&path);
            } else if meta.permissions().readonly() {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&path, perms);
            }
        }
    }
}

#[test]
fn readonly_live_database_is_repaired_instead_of_noop_and_unwritable_swap_fails() {
    // Round 8 finding 2 (Sol's exact repro): restore A, mark live `noise.sqlite3`
    // read-only, then restore A again. It MUST NOT report "already restored";
    // it must set aside the read-only state and swap in fresh writable files so
    // the next host start succeeds.
    let f = Fixture::new();
    let archive_a = f.backup();

    let first = f.run(Action::Archive(archive_a.clone()), S1).unwrap();
    assert_eq!(first["changed"], true);

    // Baseline: immediate retry on writable state is still a no-op (twice in a row).
    let noop1 = f.run(Action::Archive(archive_a.clone()), S2).unwrap();
    assert_eq!(noop1["changed"], false);
    assert_eq!(noop1["already_applied"], true);
    let noop2 = f.run(Action::Archive(archive_a.clone()), S3).unwrap();
    assert_eq!(noop2["changed"], false);
    assert_eq!(noop2["already_applied"], true);
    assert_eq!(f.set_asides().len(), 1);

    // Mark live `noise.sqlite3` read-only (Windows read-only attribute / Unix 0o444).
    let db_path = f.state.join("noise.sqlite3");
    let mut perms = fs::metadata(&db_path).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&db_path, perms).unwrap();
    assert!(fs::metadata(&db_path).unwrap().permissions().readonly());

    // Confirm the host cannot start on the read-only database before repair
    // (on systems where read-only blocks writing, i.e. Windows and non-root Unix).
    if fs::OpenOptions::new().write(true).open(&db_path).is_err() {
        let pre_err = try_host(&f.state, Duration::from_secs(2))
            .expect_err("host must fail on read-only noise.sqlite3");
        assert!(!pre_err.is_empty());
    }

    // Restoring A again must NOT no-op: it sets aside the read-only DB and swaps in a writable copy!
    let repaired = f.run(Action::Archive(archive_a.clone()), "20261206T130000Z").unwrap();
    assert_eq!(repaired["changed"], true, "read-only noise.sqlite3 must force a real restore: {repaired}");
    assert_ne!(repaired["already_applied"], true);
    assert_eq!(f.set_asides().len(), 2);
    assert!(
        !fs::metadata(&db_path).unwrap().permissions().readonly(),
        "repaired noise.sqlite3 must be writable"
    );
    try_host(&f.state, Duration::from_secs(2))
        .expect("host must start cleanly after restore repairs read-only noise.sqlite3");

    // Unix mode-bit equivalent: chmod 0o444 on noise.sqlite3 and 0o555 on client/.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Start from a freshly restored state so manifest matches.
        let clean = f.run(Action::Archive(archive_a.clone()), "20261206T131000Z").unwrap();
        assert_eq!(clean["changed"], true);
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o444)).unwrap();
        let rep_mode = f.run(Action::Archive(archive_a.clone()), "20261206T131100Z").unwrap();
        assert_eq!(rep_mode["changed"], true, "0o444 noise.sqlite3 must force restore: {rep_mode}");
        assert_eq!(fs::metadata(&db_path).unwrap().permissions().mode() & 0o200, 0o200);

        let client_dir = f.state.join("client");
        fs::set_permissions(&client_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let rep_dir = f.run(Action::Archive(archive_a.clone()), "20261206T131200Z").unwrap();
        assert_eq!(rep_dir["changed"], true, "0o555 client/ dir must force restore: {rep_dir}");
        assert_eq!(fs::metadata(&client_dir).unwrap().permissions().mode() & 0o200, 0o200);
    }

    // Even if a fresh swap cannot produce writable state, restore fails with a clear
    // nonzero error before startup and does NOT write `.restore-applied`.
    let f_fail = Fixture::new();
    let archive_fail = f_fail.backup();
    let db_fail = f_fail.state.join("noise.sqlite3");
    let db_for_hook = db_fail.clone();
    let err = restore::run(
        &f_fail.state,
        &Action::Archive(archive_fail),
        &Options {
            stamp: Some(S1.into()),
            before_writable_check: Some(Arc::new(move || {
                let mut p = fs::metadata(&db_for_hook).unwrap().permissions();
                p.set_readonly(true);
                fs::set_permissions(&db_for_hook, p).unwrap();
            })),
            ..Default::default()
        },
    )
    .expect_err("unwritable post-swap state must fail nonzero");
    let msg = format!("{err:#}");
    assert!(msg.contains("not writable") && msg.contains("read-only"), "{msg}");
    assert!(!f_fail.state.join(product::RESTORE_APPLIED).exists(), "must not write .restore-applied on failed writability check");

    // Clean up read-only attributes inside temp fixtures before TempDir drop on Windows.
    clear_readonly_recursive(&f.state);
    clear_readonly_recursive(&f_fail.state);
}

#[test]
fn exit_3_owed_archive_forces_apply_on_conditional_rerun_across_cli_compose_and_standalone() {
    // Round 9 blocker 1: interrupted restore of archive B (schema 1), then
    // run conditional recovery for archive A with `--if-schema-newer-than 1`.
    // First run finishes B, persists `.restore-owed` for A atomically with
    // journal completion, and exits 3. Rerun applies A unconditionally
    // (ignoring `--if-schema-newer-than 1`), clears `.restore-owed`, and starts
    // the host on A. A third archive C keeps normal conditional rules.
    let f = Fixture::new();
    let archive_a = f.backup_with("archive-a.tgz", |d| set_marker(d, "archive-a"));
    let archive_b = f.backup_with("archive-b.tgz", |d| set_marker(d, "archive-b"));
    let archive_c = f.backup_with("archive-c.tgz", |d| set_marker(d, "archive-c"));
    let hash_a = sha256_file(&archive_a);

    let cp = health::CheckpointMeta {
        version: "1.4.4",
        image_ref: Some("ghcr.io/jmpijll/noise:1.4.4"),
        schema_version: Some(product::DATA_SCHEMA_VERSION),
    };
    // Independent scenarios (own state directory and stub each): side by side.
    std::thread::scope(|scope| {
        scope.spawn(|| {
        // 1. CLI repro + third archive C keeps normal rules + owed record survives across processes.
        assert!(
            restore::run(
                &f.state,
                &Action::Archive(archive_b.clone()),
                &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
            )
            .is_err()
        );
        assert!(f.state.join(product::RESTORE_JOURNAL).is_file());

        let out1 = noise_server(&[
            "restore".as_ref(),
            f.state.as_os_str(),
            archive_a.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert_eq!(
            out1.status.code(),
            Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE),
            "first run must exit 3; stderr: {}",
            String::from_utf8_lossy(&out1.stderr)
        );
        assert_eq!(marker(&f.state).as_deref(), Some("archive-b"));
        assert!(!f.state.join(product::RESTORE_JOURNAL).exists());
        let owed_raw: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(f.state.join(product::RESTORE_OWED)).expect(".restore-owed must be persisted"),
        )
        .unwrap();
        assert_eq!(owed_raw["archive_sha256"], hash_a);

        // A third archive C keeps normal conditional rules (schema 1 <= 1 -> keeps B, exits 0, leaves A owed).
        let out_c = noise_server(&[
            "restore".as_ref(),
            f.state.as_os_str(),
            archive_c.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert!(out_c.status.success(), "stderr: {}", String::from_utf8_lossy(&out_c.stderr));
        assert!(
            String::from_utf8_lossy(&out_c.stdout).contains("keeping your data"),
            "third archive C must follow normal conditional rules: {}",
            String::from_utf8_lossy(&out_c.stdout)
        );
        assert_eq!(marker(&f.state).as_deref(), Some("archive-b"));
        assert!(f.state.join(product::RESTORE_OWED).is_file(), "A must remain owed after C kept data");

        // Rerun for A (new process -> survives crash between runs): applies A unconditionally and clears `.restore-owed`.
        let out2 = noise_server(&[
            "restore".as_ref(),
            f.state.as_os_str(),
            archive_a.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert!(out2.status.success(), "rerun for owed A must succeed; stderr: {}", String::from_utf8_lossy(&out2.stderr));
        assert_eq!(marker(&f.state).as_deref(), Some("archive-a"), "rerun must apply A, not keep B");
        assert!(!f.state.join(product::RESTORE_OWED).exists(), ".restore-owed must be cleared after A applies");
        try_host(&f.state, Duration::from_secs(2)).expect("host starts cleanly on A");
        });
        scope.spawn(|| {
        // 2. Crash atomicity: crashing at every step while finishing B's journal for A
        //    never drops `.restore-owed` once `.restore-journal` is gone.
        for crash_step in 0..8 {
            let f_crash = Fixture::new();
            let a = f_crash.backup_with("a.tgz", |d| set_marker(d, "a-target"));
            let b = f_crash.backup_with("b.tgz", |d| set_marker(d, "b-interrupted"));
            assert!(
                restore::run(
                    &f_crash.state,
                    &Action::Archive(b),
                    &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
                )
                .is_err()
            );
            let res = restore::run(
                &f_crash.state,
                &Action::Archive(a.clone()),
                &Options {
                    stamp: Some(S2.into()),
                    if_schema_newer_than: Some(product::DATA_SCHEMA_VERSION),
                    crash_at: Some(crash_step),
                    ..Default::default()
                },
            );
            let err = res.expect_err("must either crash or exit 3");
            if restore::exit_code(&err) != Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE) {
                // Crashed before journal completed: journal must STILL exist; next run finishes B and exits 3.
                assert!(
                    f_crash.state.join(product::RESTORE_JOURNAL).exists(),
                    "step {crash_step}: journal disappeared before exit 3"
                );
                let err2 = restore::run(
                    &f_crash.state,
                    &Action::Archive(a.clone()),
                    &Options {
                        stamp: Some(S2.into()),
                        if_schema_newer_than: Some(product::DATA_SCHEMA_VERSION),
                        ..Default::default()
                    },
                )
                .unwrap_err();
                assert_eq!(restore::exit_code(&err2), Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE));
            }
            assert!(!f_crash.state.join(product::RESTORE_JOURNAL).exists());
            assert!(f_crash.state.join(product::RESTORE_OWED).is_file(), "step {crash_step}: owed record must exist after exit 3");
            // Now the rerun applies A unconditionally.
            let applied = restore::run(
                &f_crash.state,
                &Action::Archive(a),
                &Options {
                    stamp: Some(S3.into()),
                    if_schema_newer_than: Some(product::DATA_SCHEMA_VERSION),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(applied["changed"], true, "step {crash_step}: {applied}");
            assert_eq!(marker(&f_crash.state).as_deref(), Some("a-target"));
            assert!(!f_crash.state.join(product::RESTORE_OWED).exists());
        }
        });
        scope.spawn(|| {
        // 3. Same-archive interrupted journal still exits 0 (even with `--if-schema-newer-than 1`).
        let f_same = Fixture::new();
        let same_a = f_same.backup_with("same-a.tgz", |d| set_marker(d, "same-a"));
        assert!(
            restore::run(
                &f_same.state,
                &Action::Archive(same_a.clone()),
                &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
            )
            .is_err()
        );
        let out_same = noise_server(&[
            "restore".as_ref(),
            f_same.state.as_os_str(),
            same_a.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert_eq!(out_same.status.code(), Some(0), "same-archive journal must exit 0: {}", String::from_utf8_lossy(&out_same.stderr));
        assert_eq!(marker(&f_same.state).as_deref(), Some("same-a"));
        assert!(!f_same.state.join(product::RESTORE_OWED).exists());

        });
        scope.spawn(|| {
        if !sh_available() {
            return;
        }
        // 4. Generated Compose conditional script (`copy_text`) with stubbed docker:
        //    interrupted B (schema 1) -> run 1 exits 3 without starting -> rerun applies A and starts host on A.
        let dep = health::parse_deployment(Some(&format!("compose:server:{ODD_ENV}")));
        let (_, compose_plan) = health::render_steps_for(
            &dep,
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            Some("1.4.5"),
            Path::new(ODD_STATE),
            product::DATA_SCHEMA_VERSION,
            Some(cp.clone()),
        );
        let shell_c = Shell::new();
        shell_c.backup(true); // noise-data-1.4.4.tgz = archive A (marker "backup")
        let src_b = shell_c.f.root.join("src-b").join("it's `state`");
        fs::create_dir_all(src_b.parent().unwrap()).unwrap();
        make_state(&src_b, "archive-b");
        let path_b = shell_c.work.join("other-b.tgz");
        fs::write(&path_b, tar_gz(&entries_of(&src_b, "it's `state`"))).unwrap();
        assert!(
            restore::run(
                &shell_c.f.state,
                &Action::Archive(path_b),
                &Options { stamp: Some(S1.into()), crash_at: Some(3), ..Default::default() },
            )
            .is_err()
        );
        let (code1, log1) = shell_c.sh_code(&compose_plan.copy_text, &[]);
        assert_eq!(code1, Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE), "Compose run 1 must exit 3: {log1}");
        assert!(!log1.contains("up "), "Compose run 1 must not start host: {log1}");
        assert!(!shell_c.running());
        assert_eq!(shell_c.marker().as_deref(), Some("archive-b"));

        let (code2, log2) = shell_c.sh_code(&compose_plan.copy_text, &[]);
        assert_eq!(code2, Some(0), "Compose rerun must succeed and apply A: {log2}");
        assert!(log2.contains("up noise:rollback"), "{log2}");
        assert_eq!(shell_c.marker().as_deref(), Some("backup"), "Compose rerun must apply A, not keep B");
        assert!(shell_c.running(), "host must start on A");
        });
        scope.spawn(|| {
        if !sh_available() {
            return;
        }
        // 5. Generated Standalone Docker conditional script (`copy_text`) with stubbed docker:
        //    interrupted B (schema 1) -> run 1 exits 3 without starting -> rerun applies A and starts host on A.
        let (_, docker_plan) = health::render_steps_for(
            &Deployment::Docker {
                container: Some("noise-dev".into()),
                volume: Some("noise-dev-state".into()),
            },
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            Some("1.4.5"),
            Path::new(ODD_STATE),
            product::DATA_SCHEMA_VERSION,
            Some(cp.clone()),
        );
        let shell_d = Shell::new();
        shell_d.backup(true);
        let src_db = shell_d.f.root.join("src-b").join("it's `state`");
        fs::create_dir_all(src_db.parent().unwrap()).unwrap();
        make_state(&src_db, "archive-b");
        let path_db = shell_d.work.join("other-b.tgz");
        fs::write(&path_db, tar_gz(&entries_of(&src_db, "it's `state`"))).unwrap();
        assert!(
            restore::run(
                &shell_d.f.state,
                &Action::Archive(path_db),
                &Options { stamp: Some(S1.into()), crash_at: Some(3), ..Default::default() },
            )
            .is_err()
        );
        let args = ["noise-dev", "-p", "47990:47990/udp", "-v", "noise-dev-state:/srv/noise data"];
        let (dcode1, dlog1) = shell_d.sh_code(&docker_plan.copy_text, &args);
        assert_eq!(dcode1, Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE), "Standalone run 1 must exit 3: {dlog1}");
        assert!(!dlog1.contains("rm ") && !dlog1.contains("start "), "{dlog1}");
        assert!(!shell_d.running());
        assert_eq!(shell_d.marker().as_deref(), Some("archive-b"));

        let (dcode2, dlog2) = shell_d.sh_code(&docker_plan.copy_text, &args);
        assert_eq!(dcode2, Some(0), "Standalone rerun must succeed and apply A: {dlog2}");
        assert!(dlog2.contains("start <noise:rollback>"), "{dlog2}");
        assert_eq!(shell_d.marker().as_deref(), Some("backup"), "Standalone rerun must apply A, not keep B");
        assert!(shell_d.running(), "host must start on A");
        });
    });
}

#[test]
fn standalone_recovery_converges_from_all_container_states_without_volumes_from() {
    // Round 9 blocker 2: standalone `noise-recover.sh` stops/removes the
    // container only when it exists, mounts the data volume by name (never
    // `--volumes-from`), fails on real Docker errors, and converges from all
    // intermediate states.
    if !sh_available() {
        return;
    }
    let cp = health::CheckpointMeta {
        version: "1.4.4",
        image_ref: Some("ghcr.io/jmpijll/noise:1.4.4"),
        schema_version: Some(product::DATA_SCHEMA_VERSION),
    };
    let dep = Deployment::Docker {
        container: Some("noise-dev".into()),
        volume: Some("noise-dev-state".into()),
    };
    let (restart_steps, cond_plan) = health::render_steps_for(
        &dep,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        Some("1.4.5"),
        Path::new(ODD_STATE),
        product::DATA_SCHEMA_VERSION,
        Some(cp.clone()),
    );
    let (restore_steps, _) = health::render_steps_for(
        &dep,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        Some("1.4.5"),
        Path::new(ODD_STATE),
        product::DATA_SCHEMA_VERSION + 1,
        Some(cp),
    );
    for (label, script) in [
        ("restart", &restart_steps.recovery),
        ("restore", &restore_steps.recovery),
        ("conditional", &cond_plan.copy_text),
    ] {
        assert!(!script.contains("--volumes-from"), "{label} script must never use --volumes-from:\n{script}");
        assert!(script.contains("data_volume='noise-dev-state'"), "{label} script must record volume name:\n{script}");
    }

    let args = ["noise-dev", "-p", "47990:47990/udp", "-v", "noise-dev-state:/srv/noise data"];

    // Independent scenarios (own state directory and stub each): side by side.
    std::thread::scope(|scope| {
        scope.spawn(|| {
        // State 1: container exists and is running (migrated schema 2 -> restores backup, stops, rms, starts).
        let s1 = Shell::new();
        s1.backup(true);
        set_schema_version(&s1.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s1.start_host();
        s1.set_container_state("running");
        let (ok, log) = s1.sh(&cond_plan.copy_text, &args);
        assert!(ok, "running state failed: {log}");
        assert!(log.contains("stop noise-dev") && log.contains("rm noise-dev") && log.contains("start <noise:rollback>"), "{log}");
        assert_eq!(s1.marker().as_deref(), Some("backup"));
        assert!(s1.running());
        });
        scope.spawn(|| {
        // State 2: container exists and is stopped (skips stop, restores, rms, starts).
        let s2 = Shell::new();
        s2.backup(true);
        set_schema_version(&s2.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s2.set_container_state("stopped");
        let (ok, log) = s2.sh(&cond_plan.copy_text, &args);
        assert!(ok, "stopped state failed: {log}");
        assert!(!log.contains("stop noise-dev"), "must not stop an already stopped container: {log}");
        assert!(log.contains("rm noise-dev") && log.contains("start <noise:rollback>"), "{log}");
        assert_eq!(s2.marker().as_deref(), Some("backup"));
        assert!(s2.running());
        });
        scope.spawn(|| {
        // State 3: container is missing (upgrade ran `docker rm` then `docker run` failed -> skips stop & rm, restores via volume name, starts).
        let s3 = Shell::new();
        s3.backup(true);
        set_schema_version(&s3.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s3.set_container_state("missing");
        let (ok, log) = s3.sh(&cond_plan.copy_text, &args);
        assert!(ok, "missing container state failed: {log}");
        assert!(!log.contains("stop ") && !log.contains("rm "), "must not stop or rm a missing container: {log}");
        assert!(log.contains("restore --if-schema-newer-than") && log.contains("start <noise:rollback>"), "{log}");
        assert_eq!(s3.marker().as_deref(), Some("backup"));
        assert!(s3.running());
        });
        scope.spawn(|| {
        // State 4: run failed after `docker rm` (simulated `docker run -d` failure), then rerun converges cleanly.
        let s4 = Shell::new();
        s4.backup(true);
        set_schema_version(&s4.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s4.start_host();
        s4.set_container_state("running");
        let (code_fail, log_fail) = s4.sh_with_env(&cond_plan.copy_text, &args, &[("STUB_FAIL_RUN", "1")]);
        assert_ne!(code_fail, Some(0), "simulated docker run failure must exit nonzero: {log_fail}");
        assert!(log_fail.contains("rm noise-dev") && log_fail.contains("start-failed"), "{log_fail}");
        assert!(!s4.running());
        assert_eq!(s4.marker().as_deref(), Some("backup"), "backup was restored before docker run failed");
        // Rerun after the failed `docker run`: container is now missing; must converge cleanly without second set-aside!
        let (code_ok, log_ok) = s4.sh_code(&cond_plan.copy_text, &args);
        assert_eq!(code_ok, Some(0), "rerun after failed docker run must converge: {log_ok}");
        assert!(!log_ok.contains("stop ") && !log_ok.contains("rm "), "{log_ok}");
        assert!(log_ok.contains("start <noise:rollback>"), "{log_ok}");
        assert_eq!(s4.f.set_asides().len(), 1, "rerun kept restored schema-1 data without a second set-aside");
        assert_eq!(s4.marker().as_deref(), Some("backup"));
        assert!(s4.running());

        // State 5: rerun after a success (container is now running on rollback -> stops, keeps data, rms, restarts cleanly).
        let (code_rerun, log_rerun) = s4.sh_code(&cond_plan.copy_text, &args);
        assert_eq!(code_rerun, Some(0), "rerun after success must converge: {log_rerun}");
        assert!(log_rerun.contains("stop noise-dev") && log_rerun.contains("rm noise-dev") && log_rerun.contains("start <noise:rollback>"), "{log_rerun}");
        assert_eq!(s4.f.set_asides().len(), 1, "rerun after success keeps data without extra set-aside");
        assert_eq!(s4.marker().as_deref(), Some("backup"));
        assert!(s4.running());
        });
        scope.spawn(|| {
        // Non-"no such container" Docker errors (e.g. daemon unreachable) must NOT be swallowed.
        let s_err = Shell::new();
        s_err.backup(true);
        s_err.set_container_state("error:Cannot connect to the Docker daemon");
        let (err_code, err_log) = s_err.sh_code(&cond_plan.copy_text, &args);
        assert_ne!(err_code, Some(0), "real docker inspect error must fail nonzero: {err_log}");
        assert!(!err_log.contains("start "), "{err_log}");
        });
        scope.spawn(|| {
        // Without a recorded volume (`volume: None`), script extracts `-v` or `--mount` from args and works with container missing.
        let (_, novol_plan) = health::render_steps_for(
            &Deployment::Docker {
                container: Some("noise-dev".into()),
                volume: None,
            },
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            Some("1.4.5"),
            Path::new(ODD_STATE),
            product::DATA_SCHEMA_VERSION,
            Some(health::CheckpointMeta {
                version: "1.4.4",
                image_ref: Some("ghcr.io/jmpijll/noise:1.4.4"),
                schema_version: Some(product::DATA_SCHEMA_VERSION),
            }),
        );
        let s_mount = Shell::new();
        s_mount.backup(true);
        set_schema_version(&s_mount.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s_mount.set_container_state("missing");
        let mount_args = [
            "noise-dev",
            "-p",
            "47990:47990/udp",
            "--mount",
            "source=noise-dev-state,target=/srv/noise data",
        ];
        let (ok, log) = s_mount.sh(&novol_plan.copy_text, &mount_args);
        assert!(ok, "--mount extraction with missing container failed: {log}");
        assert_eq!(s_mount.marker().as_deref(), Some("backup"));
        assert!(s_mount.running());
        });
    });
}

#[test]
fn standalone_recovery_accepts_direct_state_dir_and_parent_mounts() {
    // Round 10 blocker: standalone `noise-recover.sh` with `volume: None` must
    // accept `-v`/`--volume`/`--mount` (and `=` forms) targeting EITHER the
    // state directory's parent (`/data`) OR the state directory itself
    // (`/data/identity`, as used by the stock image), invoke `restore` with
    // that exact mount, apply the archive, and reach startup.
    if !sh_available() {
        return;
    }
    let cp = health::CheckpointMeta {
        version: "1.4.4",
        image_ref: Some("ghcr.io/jmpijll/noise:1.4.4"),
        schema_version: Some(product::DATA_SCHEMA_VERSION),
    };
    let novol = Deployment::Docker {
        container: Some("noise-dev".into()),
        volume: None,
    };
    let (restart_steps, cond_plan) = health::render_steps_for(
        &novol,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        Some("1.4.5"),
        Path::new("/data/identity"),
        product::DATA_SCHEMA_VERSION,
        Some(cp.clone()),
    );
    let (restore_steps, _) = health::render_steps_for(
        &novol,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        Some("1.4.5"),
        Path::new("/data/identity"),
        product::DATA_SCHEMA_VERSION + 1,
        Some(cp.clone()),
    );
    // Exercise direct state-dir mounts and parent mounts across -v, --volume, --mount, and `=` forms.
    let cases: &[(&str, &str, &str, &[&str], &str)] = &[
        (
            "conditional -v direct /data/identity (running)",
            &cond_plan.copy_text,
            "running",
            &["noise-dev", "-p", "47990:47990/udp", "-v", "noise:/data/identity"],
            "restore-mount <-v> <noise:/data/identity>",
        ),
        (
            "conditional --mount direct /data/identity (running)",
            &cond_plan.copy_text,
            "running",
            &["noise-dev", "-p", "47990:47990/udp", "--mount", "source=noise,target=/data/identity"],
            "restore-mount <--mount> <source=noise,target=/data/identity>",
        ),
        (
            "restore -v= direct /data/identity:rw (missing)",
            &restore_steps.recovery,
            "missing",
            &["noise-dev", "-v=noise:/data/identity:rw"],
            "restore-mount <-v> <noise:/data/identity:rw>",
        ),
        (
            "conditional --volume= direct /data/identity (missing)",
            &cond_plan.copy_text,
            "missing",
            &["noise-dev", "--volume=noise:/data/identity"],
            "restore-mount <-v> <noise:/data/identity>",
        ),
        (
            "conditional --mount= direct dst=/data/identity (running)",
            &cond_plan.copy_text,
            "running",
            &["noise-dev", "--mount=source=noise,dst=/data/identity"],
            "restore-mount <--mount> <source=noise,dst=/data/identity>",
        ),
        (
            "conditional --mount direct destination=/data/identity (missing)",
            &cond_plan.copy_text,
            "missing",
            &["noise-dev", "--mount", "type=volume,source=noise,destination=/data/identity"],
            "restore-mount <--mount> <type=volume,source=noise,destination=/data/identity>",
        ),
        (
            "conditional -v parent /data (running)",
            &cond_plan.copy_text,
            "running",
            &["noise-dev", "-p", "47990:47990/udp", "-v", "noise:/data"],
            "restore-mount <-v> <noise:/data>",
        ),
        (
            "conditional --mount parent /data (missing)",
            &cond_plan.copy_text,
            "missing",
            &["noise-dev", "--mount", "source=noise,target=/data"],
            "restore-mount <--mount> <source=noise,target=/data>",
        ),
    ];

    scenarios(cases, |&(label, script, cstate, args, expected_mount)| {
        let shell = Shell::for_state("/data/identity");
        shell.backup(true);
        set_schema_version(&shell.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        if cstate == "running" {
            shell.start_host();
        }
        shell.set_container_state(cstate);
        let (code, log, stderr) = shell.sh_full(script, args, &[("STUB_LOG_RESTORE_MOUNT", "1")]);
        assert_eq!(code, Some(0), "{label} failed (stderr={stderr}):\n{log}");
        assert!(
            log.contains(expected_mount),
            "{label}: restore was not invoked with expected mount `{expected_mount}`:\n{log}"
        );
        assert!(log.contains("start <noise:rollback>"), "{label}: startup not reached:\n{log}");
        assert_eq!(shell.marker().as_deref(), Some("backup"), "{label}: archive was not applied");
        assert!(shell.running(), "{label}: host did not start after restore");
    });

    for (label, script) in [
        ("restart", &restart_steps.recovery),
        ("restore", &restore_steps.recovery),
        ("conditional", &cond_plan.copy_text),
    ] {
        assert!(script.contains("data_mount='/data'\n"), "{label} missing data_mount:\n{script}");
        assert!(script.contains("state_mount='/data/identity'\n"), "{label} missing state_mount:\n{script}");
        assert!(
            script.contains("/data or /data/identity"),
            "{label} usage comment should mention both /data and /data/identity:\n{script}"
        );
    }

    // With a configured `data_volume`:
    // - an explicit direct state-dir mount keeps the user's own target;
    // - omitting any mount falls back to `data_volume:/data` (parent).
    let with_vol = Deployment::Docker {
        container: Some("noise-dev".into()),
        volume: Some("noise-fallback".into()),
    };
    let (_, vol_plan) = health::render_steps_for(
        &with_vol,
        Some("ghcr.io/jmpijll/noise:1.4.4"),
        "1.4.4",
        Some("1.4.5"),
        Path::new("/data/identity"),
        product::DATA_SCHEMA_VERSION,
        Some(cp.clone()),
    );
    // Independent scenarios, one state directory and stub each: side by side.
    std::thread::scope(|scope| {
        scope.spawn(|| {
        let s_override = Shell::for_state("/data/identity");
        s_override.backup(true);
        set_schema_version(&s_override.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s_override.set_container_state("missing");
        let (code, log, stderr) = s_override.sh_full(
            &vol_plan.copy_text,
            &["noise-dev", "-v", "noise:/data/identity"],
            &[("STUB_LOG_RESTORE_MOUNT", "1")],
        );
        assert_eq!(code, Some(0), "explicit direct mount with data_volume failed (stderr={stderr}):\n{log}");
        assert!(
            log.contains("restore-mount <-v> <noise:/data/identity>"),
            "explicit direct mount must keep user target rather than overriding to parent:\n{log}"
        );
        assert_eq!(s_override.marker().as_deref(), Some("backup"));
        assert!(s_override.running());
        });
        scope.spawn(|| {
        let s_fallback = Shell::for_state("/data/identity");
        s_fallback.backup(true);
        set_schema_version(&s_fallback.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s_fallback.set_container_state("missing");
        let (code, log, stderr) = s_fallback.sh_full(
            &vol_plan.copy_text,
            &["noise-dev", "-p", "47990:47990/udp"],
            &[("STUB_LOG_RESTORE_MOUNT", "1")],
        );
        assert_eq!(code, Some(0), "data_volume fallback failed (stderr={stderr}):\n{log}");
        assert!(
            log.contains("restore-mount <-v> <noise-fallback:/data>"),
            "data_volume fallback must mount at parent /data:\n{log}"
        );
        assert!(log.contains("start <noise-fallback:/data>"), "{log}");
        assert_eq!(s_fallback.marker().as_deref(), Some("backup"));
        assert!(s_fallback.running());
        });
        scope.spawn(|| {
        // Without `data_volume` and without a matching mount for `/data` or `/data/identity`,
        // the script fails before any Docker call and mentions both mount forms in stderr.
        let s_missing_mount = Shell::for_state("/data/identity");
        s_missing_mount.backup(true);
        let (code, log, stderr) = s_missing_mount.sh_full(
            &cond_plan.copy_text,
            &["noise-dev", "-p", "47990:47990/udp", "-v", "other:/data/other"],
            &[("STUB_LOG_RESTORE_MOUNT", "1")],
        );
        assert_ne!(code, Some(0), "unrelated mount must be rejected");
        assert!(log.is_empty(), "must fail before any Docker call:\n{log}");
        assert!(
            stderr.contains("/data") && stderr.contains("/data/identity"),
            "error text must mention both parent and state mounts: {stderr}"
        );
        });
        scope.spawn(|| {
        // Odd characters (spaces, single quote, backticks) in direct state-dir mount also work.
        let (_, odd_novol_plan) = health::render_steps_for(
            &novol,
            Some("ghcr.io/jmpijll/noise:1.4.4"),
            "1.4.4",
            Some("1.4.5"),
            Path::new(ODD_STATE),
            product::DATA_SCHEMA_VERSION,
            Some(cp),
        );
        let s_odd = Shell::new();
        s_odd.backup(true);
        set_schema_version(&s_odd.f.state, product::DATA_SCHEMA_VERSION + 1, true);
        s_odd.set_container_state("missing");
        let odd_spec = format!("noise:{ODD_STATE}");
        let (code, log, stderr) = s_odd.sh_full(
            &odd_novol_plan.copy_text,
            &["noise-dev", "-v", &odd_spec],
            &[("STUB_LOG_RESTORE_MOUNT", "1")],
        );
        assert_eq!(code, Some(0), "odd direct state mount failed (stderr={stderr}):\n{log}");
        assert!(log.contains(&format!("restore-mount <-v> <{odd_spec}>")), "{log}");
        assert!(log.contains("start <noise:rollback>"), "{log}");
        assert_eq!(s_odd.marker().as_deref(), Some("backup"));
        assert!(s_odd.running());
        });
    });
}


#[test]
fn stale_write_probe_cleaned_and_manifest_never_empty_or_partial() {
    // Round 9 blocker 3: resuming a phase-`in` restore after a crash left
    // `client/.restore-write-probe-interrupted` must delete the stale probe,
    // write a COMPLETE manifest (never empty), and a backup taken after it
    // passes `restore --check`. Host startup and backup writer also keep probe
    // files out of backups, and non-probe unexpected entries fail finalization
    // rather than writing an empty or partial manifest.
    let f = Fixture::new();
    let archive = f.backup();

    // Crash a restore after it enters phase `in` and finishes moving incoming entries.
    // Find the exact step where `.restore-journal` is in phase `in` and `client/` is live.
    let mut crash_step = None;
    for step in 1..20 {
        let probe_fix = Fixture::new();
        let probe_arch = probe_fix.backup();
        if restore::run(
            &probe_fix.state,
            &Action::Archive(probe_arch),
            &Options { stamp: Some(S1.into()), crash_at: Some(step), ..Default::default() },
        )
        .is_err()
            && let Ok(jtext) = fs::read_to_string(probe_fix.state.join(product::RESTORE_JOURNAL))
            && let Ok(jval) = serde_json::from_str::<serde_json::Value>(&jtext)
            && jval["phase"] == "in"
            && probe_fix.state.join("client/room.key").is_file()
            && probe_fix.state.join("noise.sqlite3").is_file()
        {
            crash_step = Some(step);
            break;
        }
    }
    let crash_step = crash_step.expect("must find a phase-in crash point after incoming files moved");

    assert!(
        restore::run(
            &f.state,
            &Action::Archive(archive.clone()),
            &Options { stamp: Some(S1.into()), crash_at: Some(crash_step), ..Default::default() },
        )
        .is_err()
    );
    assert!(f.state.join(product::RESTORE_JOURNAL).is_file());

    // Simulate a crash during `check_live_writable` leaving probe files in `client/` and root.
    let client_probe = f.state.join("client/.restore-write-probe-interrupted");
    let root_probe = f.state.join(".restore-write-probe-interrupted");
    fs::write(&client_probe, b"stale").unwrap();
    fs::write(&root_probe, b"stale").unwrap();

    // Resume the phase-`in` restore.
    let resumed = f.run(Action::Archive(archive), S2).unwrap();
    assert_eq!(resumed["recovered"], true, "{resumed}");
    assert!(!client_probe.exists(), "resumed restore must delete client/.restore-write-probe-*");
    assert!(!root_probe.exists(), "resumed restore must delete root .restore-write-probe-*");

    // `.restore-applied` must have a COMPLETE, non-empty manifest.
    let applied: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(f.state.join(product::RESTORE_APPLIED)).unwrap(),
    )
    .unwrap();
    let manifest = applied["manifest"].as_array().expect("manifest array");
    assert!(!manifest.is_empty(), "manifest must never be empty: {applied}");
    for required in ["client", "client/room.key", "client/server.der", "noise.sqlite3", "private.der"] {
        assert!(
            manifest.iter().any(|e| e["path"] == required),
            "manifest missing {required}: {manifest:?}"
        );
    }

    // A raw backup of the restored state passes `restore --check` with 0 unexpected entries.
    let next_backup = f.write("after-resume.tgz", tar_gz(&entries_of(&f.state, "identity")));
    let checked = f.check(&next_backup).unwrap();
    assert_eq!(checked["changed"], false, "{checked}");

    // Host startup also deletes stale probe files (both `.restore-write-probe-*` and `.health-probe*`).
    let host_client_probe = f.state.join("client/.restore-write-probe-startup");
    let host_root_probe = f.state.join(".health-probe-startup");
    fs::write(&host_client_probe, b"stale").unwrap();
    fs::write(&host_root_probe, b"stale").unwrap();
    try_host(&f.state, Duration::from_secs(2)).expect("host starts cleanly");
    assert!(!host_client_probe.exists(), "host startup must delete client/.restore-write-probe-*");
    assert!(!host_root_probe.exists(), "host startup must delete .health-probe*");

    // Non-probe unexpected entry present at finalization must FAIL rather than write an empty manifest.
    let f_bad = Fixture::new();
    let bad_arch = f_bad.backup();
    let rogue_path = f_bad.state.join("client/rogue.bin");
    let rogue_for_hook = rogue_path.clone();
    let err = restore::run(
        &f_bad.state,
        &Action::Archive(bad_arch),
        &Options {
            stamp: Some(S1.into()),
            before_writable_check: Some(Arc::new(move || {
                fs::write(&rogue_for_hook, b"unexpected").unwrap();
            })),
            ..Default::default()
        },
    )
    .expect_err("must refuse to finalize restore with unexpected entry rather than write empty manifest");
    assert!(format!("{err:#}").contains("manifest"), "{err:#}");
    assert!(
        !f_bad.state.join(product::RESTORE_APPLIED).exists(),
        "must not publish .restore-applied when manifest is incomplete"
    );

    // The page's backup tar command excludes stale probe files in `client/` and root even if present.
    if sh_available() {
        let tar_tmp = TempDir::new().unwrap();
        let src_parent = tar_tmp.path().join("src");
        let src_state = src_parent.join("identity");
        fs::create_dir(&src_parent).unwrap();
        make_state(&src_state, "backup");
        fs::write(src_state.join("client/.restore-write-probe-leftover"), b"x").unwrap();
        fs::write(src_state.join(".health-probe-leftover"), b"x").unwrap();
        let steps = health::render_steps(
            &Deployment::Compose { service: "server".into(), env_file: None },
            None,
            "1.4.4",
            None,
            Path::new("/data/identity"),
        );
        let tar_cmd = steps
            .backup
            .split_once("busybox ")
            .unwrap()
            .1
            .replace("'/backup/noise-data-1.4.4.tgz'", "backup.tgz")
            .replace("-C '/data'", "-C src");
        let out = Command::new("sh")
            .args(["-c", &tar_cmd])
            .current_dir(tar_tmp.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "tar failed: {}", String::from_utf8_lossy(&out.stderr));
        let checked_tar = f.check(&tar_tmp.path().join("backup.tgz")).unwrap();
        assert_eq!(checked_tar["skipped"], 0, "backup tar must exclude probe files: {checked_tar}");
    }
}

#[test]
fn conditional_restore_handles_windows_extended_length_unc_and_special_char_paths() {
    // Round 9 blocker 4: conditional restore must not build a broken `file:`
    // URI by hand — it must handle Windows `\\?\` extended-length paths, UNC
    // paths where accessible, and paths with spaces, `%`, `#` (and `?` on Unix).
    let special_dir_name = if cfg!(windows) {
        "dir with spaces %20 #hash"
    } else {
        "dir with spaces %20 #hash ?query"
    };
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join(special_dir_name);
    let state = base.join("identity");
    fs::create_dir_all(&base).unwrap();
    make_state(&state, "live");
    let src = tmp.path().join("src").join("identity");
    fs::create_dir_all(src.parent().unwrap()).unwrap();
    make_state(&src, "backup");
    let archive = tmp.path().join("backup.tgz");
    fs::write(&archive, tar_gz(&entries_of(&src, "identity"))).unwrap();

    let state_files = |dir: &Path| {
        tree(dir)
            .into_iter()
            .filter(|(k, _)| k != "host.lock" && k != ".restore-lock")
            .collect::<BTreeMap<_, _>>()
    };

    // 1. Special characters (spaces, `%`, `#`, and `?` on Unix): same-schema exits 0 and leaves live files byte-for-byte unchanged.
    let before = state_files(&state);
    let out = noise_server(&[
        "restore".as_ref(),
        state.as_os_str(),
        archive.as_os_str(),
        "--if-schema-newer-than".as_ref(),
        product::DATA_SCHEMA_VERSION.to_string().as_ref(),
    ]);
    assert!(
        out.status.success(),
        "special-char path failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("keeping your data"));
    assert_eq!(state_files(&state), before, "live files must stay byte-for-byte unchanged");

    // 2. Windows `\\?\` extended-length drive path (exact repro from Sol):
    //    `restore \\?\C:\...\identity <archive> --if-schema-newer-than 1` exits 0 on same-schema and restores on newer-schema.
    #[cfg(windows)]
    {
        let canonical = fs::canonicalize(&state).unwrap();
        assert!(
            canonical.to_string_lossy().starts_with(r"\\?\"),
            "canonicalize on Windows yields \\\\?\\ extended-length path: {}",
            canonical.display()
        );
        let before_ext = state_files(&state);
        let out_ext = noise_server(&[
            "restore".as_ref(),
            canonical.as_os_str(),
            archive.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert!(
            out_ext.status.success(),
            "extended-length path {} failed: stdout={} stderr={}",
            canonical.display(),
            String::from_utf8_lossy(&out_ext.stdout),
            String::from_utf8_lossy(&out_ext.stderr)
        );
        assert!(String::from_utf8_lossy(&out_ext.stdout).contains("keeping your data"));
        assert_eq!(state_files(&state), before_ext, "extended-length probe must leave live files byte-for-byte unchanged");

        // Also test a UNC path (`\\127.0.0.1\<drive>$\...`) when administrative shares are accessible.
        let canon_str = canonical.to_string_lossy();
        if let Some(drive_rest) = canon_str.strip_prefix(r"\\?\")
            && drive_rest.as_bytes().get(1) == Some(&b':')
        {
            let drive = &drive_rest[0..1];
            let tail = &drive_rest[2..];
            let unc = PathBuf::from(format!(r"\\127.0.0.1\{drive}${tail}"));
            if unc.is_dir() {
                let out_unc = noise_server(&[
                    "restore".as_ref(),
                    unc.as_os_str(),
                    archive.as_os_str(),
                    "--if-schema-newer-than".as_ref(),
                    product::DATA_SCHEMA_VERSION.to_string().as_ref(),
                ]);
                assert!(
                    out_unc.status.success(),
                    "UNC path {} failed: stdout={} stderr={}",
                    unc.display(),
                    String::from_utf8_lossy(&out_unc.stdout),
                    String::from_utf8_lossy(&out_unc.stderr)
                );
                assert!(String::from_utf8_lossy(&out_unc.stdout).contains("keeping your data"));
            }
        }

        // Newer schema via extended-length path restores cleanly and host starts.
        set_schema_version(&state, product::DATA_SCHEMA_VERSION + 1, true);
        let out_ext_restore = noise_server(&[
            "restore".as_ref(),
            canonical.as_os_str(),
            archive.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert!(
            out_ext_restore.status.success(),
            "extended-length restore failed: stderr={}",
            String::from_utf8_lossy(&out_ext_restore.stderr)
        );
        assert_eq!(marker(&state).as_deref(), Some("backup"));
        try_host(&state, Duration::from_secs(2)).expect("host starts cleanly after extended-length restore");
    }

    #[cfg(not(windows))]
    {
        set_schema_version(&state, product::DATA_SCHEMA_VERSION + 1, true);
        let out_restore = noise_server(&[
            "restore".as_ref(),
            state.as_os_str(),
            archive.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert!(out_restore.status.success(), "stderr={}", String::from_utf8_lossy(&out_restore.stderr));
        assert_eq!(marker(&state).as_deref(), Some("backup"));
        try_host(&state, Duration::from_secs(2)).expect("host starts cleanly");
    }
}

#[test]
fn conditional_restore_recovers_corrupt_live_database_and_fails_on_locked_db() {
    // Round 9 blocker 5: conditional mode treats an unreadable/corrupt live
    // database (invalid bytes, truncated header, zero-length file, or corrupt
    // SQLite header) as unusable, prints a clear notice, sets the corrupt
    // files aside, restores the backup, and lets the host start. A locked
    // database and archive I/O errors still fail cleanly.
    let cases: [(&str, Vec<u8>); 4] = [
        ("invalid bytes", b"this is definitely not a sqlite database at all!".to_vec()),
        ("truncated header", b"SQLite format 3\0short".to_vec()),
        ("zero-length file", Vec::new()),
        (
            "valid magic with corrupt header",
            {
                let mut buf = vec![0xFFu8; 4096];
                buf[..16].copy_from_slice(b"SQLite format 3\0");
                buf
            },
        ),
    ];

    scenarios(&cases, |(label, corrupt_bytes)| {
        let (label, corrupt_bytes) = (*label, corrupt_bytes);
        let f = Fixture::new();
        let archive = f.backup();
        fs::write(f.state.join("noise.sqlite3"), corrupt_bytes).unwrap();

        let out = noise_server(&[
            "restore".as_ref(),
            f.state.as_os_str(),
            archive.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert!(
            out.status.success(),
            "case {label} must restore instead of dead-ending; stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("could not read the data schema (") && stdout.contains("restoring the backup"),
            "case {label} must print clear notice: {stdout}"
        );
        assert_eq!(marker(&f.state).as_deref(), Some("backup"), "case {label}");
        let asides = f.set_asides();
        assert_eq!(asides.len(), 1, "case {label}: corrupt live files must be set aside");
        assert_eq!(
            fs::read(f.state.join(&asides[0]).join("noise.sqlite3")).unwrap(),
            *corrupt_bytes,
            "case {label}: set-aside preserves exact corrupt file"
        );
        try_host(&f.state, Duration::from_secs(2))
            .unwrap_or_else(|e| panic!("case {label}: host failed to start after restore: {e}"));
    });

    // WP14 item 5: an intact header over a malformed first page (byte 100,
    // the schema b-tree's page type, set to 0xff). `PRAGMA user_version`
    // reads the header alone and succeeded, so the schema guard kept the
    // corrupt database; the schema read now classifies it as unreadable.
    let f_page = Fixture::new();
    let archive = f_page.backup();
    for sidecar in ["noise.sqlite3-wal", "noise.sqlite3-shm"] {
        let _ = fs::remove_file(f_page.state.join(sidecar));
    }
    let mut page_one = fs::read(f_page.state.join("noise.sqlite3")).unwrap();
    assert_eq!(&page_one[..16], b"SQLite format 3\0");
    page_one[100] = 0xff;
    fs::write(f_page.state.join("noise.sqlite3"), &page_one).unwrap();
    let out = noise_server(&[
        "restore".as_ref(),
        f_page.state.as_os_str(),
        archive.as_os_str(),
        "--if-schema-newer-than".as_ref(),
        product::DATA_SCHEMA_VERSION.to_string().as_ref(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("could not read the data schema ("),
        "a malformed first page must restore, not keep: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(marker(&f_page.state).as_deref(), Some("backup"));
    assert_eq!(f_page.set_asides().len(), 1, "the corrupt database is set aside");
    try_host(&f_page.state, Duration::from_secs(2)).expect("host starts after the restore");

    // Archive I/O error (missing archive) while live DB is corrupt must still fail cleanly.
    let f_io = Fixture::new();
    fs::write(f_io.state.join("noise.sqlite3"), b"not a db").unwrap();
    let missing_arch = f_io.root.join("missing.tgz");
    let out_io = noise_server(&[
        "restore".as_ref(),
        f_io.state.as_os_str(),
        missing_arch.as_os_str(),
        "--if-schema-newer-than".as_ref(),
        product::DATA_SCHEMA_VERSION.to_string().as_ref(),
    ]);
    assert!(!out_io.status.success(), "missing archive must still fail nonzero");

    // Locked database (both WAL mode and rollback-journal mode) must FAIL cleanly, not restore!
    scenarios(&["WAL", "DELETE"], |&mode| {
        let f_lock = Fixture::new();
        let archive = f_lock.backup();
        let conn = rusqlite::Connection::open(f_lock.state.join("noise.sqlite3")).unwrap();
        let _: String = conn
            .query_row(&format!("PRAGMA journal_mode = {mode}"), [], |r| r.get(0))
            .unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        let out_lock = noise_server(&[
            "restore".as_ref(),
            f_lock.state.as_os_str(),
            archive.as_os_str(),
            "--if-schema-newer-than".as_ref(),
            product::DATA_SCHEMA_VERSION.to_string().as_ref(),
        ]);
        assert!(
            !out_lock.status.success(),
            "locked {mode} database must fail cleanly, not restore or keep; stdout={} stderr={}",
            String::from_utf8_lossy(&out_lock.stdout),
            String::from_utf8_lossy(&out_lock.stderr)
        );
        assert!(f_lock.set_asides().is_empty(), "locked {mode} database must not create a set-aside");
        drop(conn);
        assert_eq!(marker(&f_lock.state).as_deref(), Some("live"), "locked {mode} database must stay untouched");
    });
}

/// WP14 item 4: an archive an exit-3 recovery still owes, moved out of the
/// backup folder before the rerun. The conditional rerun used to exit 0 with
/// "keeping your data" (an unreadable archive was taken as not owed) while
/// the owed restore never happened; it now fails loudly, for `--check` too,
/// and changes nothing. With the backup back, the rerun applies it.
#[test]
fn a_moved_owed_archive_fails_loudly_instead_of_keeping_data() {
    let f = Fixture::new();
    let archive_a = f.backup_with("archive-a.tgz", |d| set_marker(d, "archive-a"));
    let archive_b = f.backup_with("archive-b.tgz", |d| set_marker(d, "archive-b"));
    let threshold = Some(product::DATA_SCHEMA_VERSION);
    assert!(
        restore::run(
            &f.state,
            &Action::Archive(archive_b),
            &Options { stamp: Some(S1.into()), crash_at: Some(2), ..Default::default() },
        )
        .is_err()
    );
    let owed = restore::run(
        &f.state,
        &Action::Archive(archive_a.clone()),
        &Options { stamp: Some(S2.into()), if_schema_newer_than: threshold, ..Default::default() },
    )
    .expect_err("finishing B for A exits 3");
    assert_eq!(restore::exit_code(&owed), Some(restore::EXIT_PENDING_DIFFERENT_ARCHIVE));
    assert_eq!(marker(&f.state).as_deref(), Some("archive-b"));
    assert!(f.state.join(product::RESTORE_OWED).is_file());

    let moved = f.root.join("elsewhere-a.tgz");
    fs::rename(&archive_a, &moved).unwrap();
    for check in [true, false] {
        let result = restore::run(
            &f.state,
            &Action::Archive(archive_a.clone()),
            &Options { check, stamp: Some(S3.into()), if_schema_newer_than: threshold, ..Default::default() },
        );
        let error = format!("{:#}", result.expect_err("an unreadable archive while one is owed must fail"));
        assert!(error.contains("still owes the restore of archive-a.tgz"), "check={check}: {error}");
        assert_eq!(marker(&f.state).as_deref(), Some("archive-b"), "check={check}: nothing changed");
        assert!(f.state.join(product::RESTORE_OWED).is_file(), "check={check}: A stays owed");
    }

    fs::rename(&moved, &archive_a).unwrap();
    restore::run(
        &f.state,
        &Action::Archive(archive_a),
        &Options { stamp: Some(S3.into()), if_schema_newer_than: threshold, ..Default::default() },
    )
    .expect("the owed archive applies once it is back");
    assert_eq!(marker(&f.state).as_deref(), Some("archive-a"));
    assert!(!f.state.join(product::RESTORE_OWED).exists());
}

#[test]
fn rc6_level_backup_restores_cleanly_and_v1_4_4_backup_is_refused() {
    let f = Fixture::new();

    // Build an rc.6-level backup: schema version 2 with legacy `channel_grants`
    // table still present (as rc.5/rc.6 stores have) plus real rows.
    let rc6_archive = f.backup_with("rc6-backup.tgz", |d| {
        let db = rusqlite::Connection::open(d.join("noise.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS channel_grants(
                 role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
                 channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                 PRIMARY KEY(role_id, channel_id)
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS channel_grants_channel ON channel_grants(channel_id);
             INSERT INTO channels(id, name, kind, private, position) VALUES (3, 'from-rc6', 'text', 0, 2);",
        )
        .unwrap();
        let _: (i64, i64, i64) = db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
    });

    // Build a v1.4.4-level backup (`user_version = 0`, core tables without rc.4/rc.5 schema).
    let v144_archive = f.backup_with("v144-backup.tgz", |d| {
        for name in ["noise.sqlite3", "noise.sqlite3-wal", "noise.sqlite3-shm", "noise.sqlite3-journal"] {
            let _ = fs::remove_file(d.join(name));
        }
        let db = rusqlite::Connection::open(d.join("noise.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE members(id INTEGER PRIMARY KEY, display_name TEXT NOT NULL, rank TEXT NOT NULL, joined_at INTEGER NOT NULL, removed_at INTEGER);
             CREATE TABLE sessions(token_hash BLOB PRIMARY KEY, member_id INTEGER NOT NULL, created_at INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE channels(id INTEGER PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, private INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE invites(id INTEGER PRIMARY KEY, token_hash BLOB NOT NULL UNIQUE, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL);
             CREATE TABLE history_messages(id INTEGER PRIMARY KEY AUTOINCREMENT, channel_id INTEGER NOT NULL, seq INTEGER NOT NULL, author_id INTEGER, client_message_id TEXT NOT NULL, payload_hash TEXT NOT NULL, body TEXT NOT NULL, body_bytes INTEGER NOT NULL, created_at_ms INTEGER NOT NULL);
             INSERT INTO members(id, display_name, rank, joined_at) VALUES (1, 'OldOwner', 'owner', 1);",
        )
        .unwrap();
        assert_eq!(product::schema_version(&db).unwrap(), 0);
    });

    // v1.4.4 backup is refused clearly by both `--check` and full `restore`, touching nothing.
    for check in [true, false] {
        let err = restore::run(
            &f.state,
            &Action::Archive(v144_archive.clone()),
            &Options { check, stamp: Some(S1.into()), ..Default::default() },
        )
        .expect_err("v1.4.4 backup must be refused");
        let msg = format!("{err:#}");
        assert!(msg.contains("schema version 0"), "check={check}: {msg}");
        assert!(msg.contains("Nothing was changed"), "check={check}: {msg}");
        assert_eq!(marker(&f.state).as_deref(), Some("live"));
    }

    // rc.6-level backup passes `--check` and restores cleanly, and the host starts on it.
    restore::run(
        &f.state,
        &Action::Archive(rc6_archive.clone()),
        &Options { check: true, stamp: Some(S1.into()), ..Default::default() },
    )
    .expect("rc.6-level backup passes --check");
    restore::run(
        &f.state,
        &Action::Archive(rc6_archive),
        &Options { stamp: Some(S2.into()), ..Default::default() },
    )
    .expect("rc.6-level backup restores cleanly");
    assert_eq!(marker(&f.state).as_deref(), Some("backup"));
    let db = product::open_store(&f.state, false).expect("restored rc.6-level store opens");
    let ch_name: String = db
        .query_row("SELECT name FROM channels WHERE id = 3", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ch_name, "from-rc6");
    drop(db);
    try_host(&f.state, Duration::from_secs(2)).expect("host starts cleanly on restored rc.6-level backup");
}
