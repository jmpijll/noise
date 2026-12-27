use super::*;

/// Separate saturation of the admission queue from a slow checked-out
/// connection. Per-host high water marks, never reset by dashboard reads.
#[derive(Default)]
pub(super) struct CheckoutStats {
    full: AtomicU64,
    expired: AtomicU64,
    max_wait_us: AtomicU64,
    max_work_us: AtomicU64,
}

impl CheckoutStats {
    pub(super) fn overflow(&self) {
        self.full.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn timeout(&self) -> anyhow::Error {
        self.expired.fetch_add(1, Ordering::Relaxed);
        anyhow!("server busy")
    }

    pub(super) fn acquired(&self, started: Instant) -> Instant {
        let now = Instant::now();
        self.max_wait_us.fetch_max(now.duration_since(started).as_micros() as u64, Ordering::Relaxed);
        now
    }

    pub(super) fn completed(&self, acquired: Instant) {
        self.max_work_us.fetch_max(acquired.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    pub(super) fn snapshot(&self) -> Value {
        json!({
            "queue_full": self.full.load(Ordering::Relaxed),
            "queue_timeouts": self.expired.load(Ordering::Relaxed),
            "peak_wait_us": self.max_wait_us.load(Ordering::Relaxed),
            "peak_work_us": self.max_work_us.load(Ordering::Relaxed),
        })
    }
}

/// How long a request's transaction waits for another writer before the
/// request is answered `server_busy`.
pub(super) const DB_BUSY_WAIT: Duration = Duration::from_secs(3);
/// Maximum interactive readers running or waiting for the WAL read pool.
/// Excess readers get `server_busy`; queued readers wait asynchronously
/// (holding no blocking thread or DB connection) up to `DB_BUSY_WAIT`.
pub(super) const READ_QUEUE_SLOTS: usize = 256;
/// Concurrent interactive WAL-read-only connections, sized from host CPU
/// parallelism and clamped to 8..=16.
pub fn read_db_slots() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() * 2).clamp(8, 16))
        .unwrap_or(8)
}
/// Maximum interactive writers running or waiting for the single in-process
/// SQLite writer slot (`writer_slot`, size 1). Excess writers immediately get
/// `server_busy` back-pressure; queued writers wait asynchronously (holding no
/// blocking thread or DB connection) up to `DB_BUSY_WAIT`. Sized to 64 so a
/// 50-client concurrent burst at normal load drains cleanly with zero
/// `server_busy` while overload still trips immediate back-pressure.
pub(super) const WRITE_QUEUE_SLOTS: usize = 64;
/// Grace period during shutdown for already-admitted requests to finish and
/// flush their replies before connections are closed with close code 5.
/// Matches the 2 s idle-wait cap so bounded shutdowns stay inside the 3 s
/// operator/test budget.
pub(super) const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// Upper bound on QUIC `wait_idle` after closing endpoints in Phase 3 of
/// shutdown, preventing a vanished peer with backed-off PTO from stalling exit.
pub(super) const SHUTDOWN_IDLE_WAIT: Duration = Duration::from_secs(2);
/// Bound on awaiting `tx.stopped()` while flushing a reply during shutdown.
pub(super) const SHUTDOWN_REPLY_FLUSH: Duration = Duration::from_millis(500);
/// The presence sweep waits much less: it runs again in a few seconds, and
/// must not hold the writer slot while members' writes queue.
pub(super) const SWEEP_BUSY_WAIT: Duration = Duration::from_millis(200);
/// After this many sweeps in a row found the host busy, the next one queues
/// for the writer slot and waits for the lock as long as a request does, so
/// lapsed leases are cleared under sustained load too. After every patient
/// attempt (whether it succeeds or times out), the counter resets to 0 so
/// patient mode runs at most once per `SWEEP_SKIPS + 1` ticks and cannot
/// starve interactive writers indefinitely.
pub(super) const SWEEP_SKIPS: u32 = 3;
/// After this many consecutive storage maintenance ticks found the writer busy,
/// the next tick queues patiently for the writer slot so WAL checkpoints and
/// retention sweeps are never starved indefinitely under sustained load.
pub(super) const MAINT_SKIPS: u32 = 2;
/// WAL size threshold (32 MiB) that triggers a non-blocking `PASSIVE`
/// checkpoint inline and wakes the maintenance task to run a short-bounded
/// `TRUNCATE` checkpoint so continuous readers cannot balloon the WAL.
pub(super) const WAL_CHECKPOINT_THRESHOLD_BYTES: u64 = 32 * 1024 * 1024;
/// Check WAL file size every N interactive write commits on the serialized writer.
pub(super) const WAL_CHECKPOINT_COMMIT_INTERVAL: u64 = 256;
/// Short busy deadline for background WAL `TRUNCATE` checkpoints signalled by
/// the writer so readers never stall interactive writers for ~3 s.
pub(super) const WAL_TRUNCATE_BUSY_WAIT: Duration = Duration::from_millis(150);
/// Typing indicator lifetime on the host (milliseconds), also advertised as
/// `ttl_ms` on `typing` events.
pub(super) const TYPING_TTL_MS: u64 = 5_000;
pub(super) const TYPING_TTL: Duration = Duration::from_millis(TYPING_TTL_MS);
/// SQLite `PRAGMA journal_size_limit` (64 MiB).
pub(super) const SQLITE_JOURNAL_SIZE_LIMIT: i64 = 64 * 1024 * 1024;
/// SQLite `PRAGMA cache_size` on the write connection (32 MiB, negative = KiB).
pub(super) const SQLITE_WRITE_CACHE_KIB: i64 = -32 * 1024;
/// SQLite `PRAGMA cache_size` on read-only connections (8 MiB, negative = KiB).
pub(super) const SQLITE_READ_CACHE_KIB: i64 = -8 * 1024;
/// Prepared statements each connection keeps (rusqlite's default is 16).
pub(super) const SQLITE_STATEMENT_CACHE: usize = 256;
/// SQLite `PRAGMA mmap_size` (256 MiB).
pub(super) const SQLITE_MMAP_SIZE: i64 = 256 * 1024 * 1024;

/// Startup SQLite busy timeout when `serve` opens the store and clears
/// ephemeral presence tables. Larger than `DB_BUSY_WAIT` so an immediate
/// restart after a straggling write closure exceeded Phase 3c's drain deadline
/// waits cleanly for that straggler's guaranteed rollback (rejected by the old
/// host's `CommitGate`) instead of failing startup with `SQLITE_BUSY`.
pub(super) const STARTUP_DB_BUSY_WAIT: Duration = Duration::from_secs(10);
/// Optional environment variable selecting SQLite's `PRAGMA synchronous` mode
/// for the WAL write connection (`normal` default, or `full` for per-commit
/// fsync durability across power loss / OS crashes).
pub const ENV_DB_SYNCHRONOUS: &str = "NOISE_DB_SYNCHRONOUS";

pub(super) fn parse_db_synchronous(value: Option<&str>) -> Result<&'static str> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok("NORMAL"),
        Some(v) if v.eq_ignore_ascii_case("normal") => Ok("NORMAL"),
        Some(v) if v.eq_ignore_ascii_case("full") => Ok("FULL"),
        Some(other) => anyhow::bail!(
            "{ENV_DB_SYNCHRONOUS} must be normal or full (got {other:?})"
        ),
    }
}

pub(super) fn db_synchronous_mode() -> Result<&'static str> {
    match std::env::var(ENV_DB_SYNCHRONOUS) {
        Ok(value) => parse_db_synchronous(Some(&value)),
        Err(std::env::VarError::NotPresent) => Ok("NORMAL"),
        Err(std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("{ENV_DB_SYNCHRONOUS} is not valid Unicode")
        }
    }
}

pub(super) fn database_with_mode(path: &Path, create: bool, sync_mode: &str, busy_wait: Duration) -> Result<Db> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Db::open_with_flags(path, flags)?;
    // rusqlite keeps 16 prepared statements by default; one send or
    // heartbeat alone prepares more than that (with the triggers compiled
    // into each), so a small cache evicts what the next request needs.
    db.set_prepared_statement_cache_capacity(SQLITE_STATEMENT_CACHE);
    db.busy_timeout(busy_wait)?;
    db.pragma_update(None, "foreign_keys", true)?;
    // WAL mode with `synchronous = NORMAL` is SQLite's documented WAL setting:
    // completely safe against database corruption and durable across process
    // crashes and clean shutdowns, while avoiding a per-commit `FlushFileBuffers`
    // fsync that stalls concurrent bursts behind the single serialized writer.
    // Operators who want power-loss / OS-crash durability for every committed
    // write can opt into `FULL` via `NOISE_DB_SYNCHRONOUS=full`.
    db.pragma_update(None, "synchronous", sync_mode)?;
    db.pragma_update(None, "journal_size_limit", SQLITE_JOURNAL_SIZE_LIMIT)?;
    db.pragma_update(None, "cache_size", SQLITE_WRITE_CACHE_KIB)?;
    db.pragma_update(None, "mmap_size", SQLITE_MMAP_SIZE)?;
    // Sorts and DISTINCT/UNION scratch tables (the access triggers' views)
    // stay in memory instead of temporary files.
    db.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(db)
}

pub(super) fn database(path: &Path, create: bool) -> Result<Db> {
    let sync_mode = db_synchronous_mode()?;
    database_with_mode(path, create, sync_mode, DB_BUSY_WAIT)
}

/// Opens a WAL-read-only SQLite connection for `read_connections` and
/// `event_connections`. Enforces read-only access at both the SQLite file-open
/// layer (`SQLITE_OPEN_READ_ONLY`) and the VDBE layer (`PRAGMA query_only = ON`)
/// so any accidental write routed onto a read pool fails loudly (`SQLITE_READONLY`).
pub(super) fn database_read_only(path: &Path) -> Result<Db> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Db::open_with_flags(path, flags)?;
    db.set_prepared_statement_cache_capacity(SQLITE_STATEMENT_CACHE);
    db.busy_timeout(DB_BUSY_WAIT)?;
    db.pragma_update(None, "query_only", true)?;
    db.pragma_update(None, "cache_size", SQLITE_READ_CACHE_KIB)?;
    db.pragma_update(None, "mmap_size", SQLITE_MMAP_SIZE)?;
    db.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(db)
}

pub(super) fn open_store_db_with_busy(path: &Path, create: bool, busy_wait: Duration) -> Result<Db> {
    let sync_mode = db_synchronous_mode()?;
    let db = database_with_mode(path, create, sync_mode, busy_wait)?;
    if create {
        db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    } else {
        require_core_tables(&db)?;
    }
    db.pragma_update(None, "journal_mode", "WAL")?;
    migrate(&db)?;
    Ok(db)
}

pub(super) fn open_store_with_busy(directory: &Path, create: bool, busy_wait: Duration) -> Result<Db> {
    // Keep calibration room credentials outside the product authorization path.
    crate::identity::server_config(directory)?;
    let path = directory.join("noise.sqlite3");
    // An embedded initializer may already have populated part of the schema.
    // Without fresh setup permission an existing store must pass the same
    // core-table checks as any other open, even when creation was requested.
    let marker = directory.join(crate::identity::NEW_STORE);
    let new = create && (marker.try_exists()? || !path.try_exists()?);
    if new {
        super::setup::verify_marker(directory, crate::identity::NEW_STORE)?;
    }
    let db = open_store_db_with_busy(&path, new, busy_wait)?;
    if new {
        // Embedded callers that explicitly create their own store own the
        // bootstrap flow. Never leave permission to recreate a missing DB.
        std::fs::remove_file(marker)?;
    }
    Ok(db)
}

pub fn open_store(directory: &Path, create: bool) -> Result<Db> {
    open_store_with_busy(directory, create, DB_BUSY_WAIT)
}

/// Current data schema version (migration level) of the host store.
/// Bump this whenever a release migrates the store in a way an older server
/// cannot read, so post-upgrade recovery requires restoring the pre-upgrade
/// backup instead of only restarting the previous image.
pub const DATA_SCHEMA_VERSION: u32 = 2;

/// Read the store's recorded data schema version (`PRAGMA user_version`).
pub fn schema_version(db: &Db) -> Result<u32> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    Ok(u32::try_from(version.max(0)).unwrap_or(u32::MAX))
}

pub(super) const ACCESS_HOLD_SQL: &str = include_str!("access_hold.sql");
pub(super) const READ_STATE_SQL: &str = include_str!("read_state.sql");
pub(super) const UPLOAD_ACCESS_SQL: &str = include_str!("upload_access.sql");
pub(super) const ACCESS_RECONCILE_SQL: &str = include_str!("access_reconcile.sql");
/// Prefix of the `schema_migrations` row that records which access views and
/// triggers are installed: `<prefix>:<source digest>:<installed digest>`.
pub(super) const ACCESS_TRIGGERS_TAG: &str = "rc5_access_triggers_v3";

/// The access views and triggers of any version, by name.
pub(super) const ACCESS_OBJECT_NAMES: &str = "type IN ('view', 'trigger')
    AND (name LIKE 'inaccessible\\_%' ESCAPE '\\'
         OR name LIKE 'drop\\_read\\_state\\_%' ESCAPE '\\'
         OR name LIKE 'release\\_uploads\\_%' ESCAPE '\\'
         OR name LIKE 'defer\\_access\\_%' ESCAPE '\\'
         OR name IN ('access_override_targets', 'access_override_scope'))";

pub(super) fn short_digest(context: ring::digest::Context) -> String {
    crate::hex_lower(&context.finish().as_ref()[..16])
}

/// Digest of this version's access SQL (computed once per process).
pub(super) fn access_source_digest() -> &'static str {
    static DIGEST: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let mut context = ring::digest::Context::new(&ring::digest::SHA256);
        for sql in [ACCESS_HOLD_SQL, READ_STATE_SQL, UPLOAD_ACCESS_SQL, ACCESS_RECONCILE_SQL] {
            context.update(&(sql.len() as u64).to_le_bytes());
            context.update(sql.as_bytes());
        }
        short_digest(context)
    });
    &DIGEST
}

/// Digest of the access views and triggers the store holds, as SQLite
/// stores their definitions: any object added, dropped or altered (by an
/// earlier or later host, or by hand) changes it.
pub(super) fn access_installed_digest(db: &Db) -> Result<String> {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut stmt = db.prepare(&format!(
        "SELECT type, name, sql FROM sqlite_master WHERE {ACCESS_OBJECT_NAMES} ORDER BY type, name"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        for i in 0..3 {
            let text: Option<String> = row.get(i)?;
            let text = text.unwrap_or_default();
            context.update(&(text.len() as u64).to_le_bytes());
            context.update(text.as_bytes());
        }
    }
    Ok(short_digest(context))
}

pub(super) fn access_marker(db: &Db) -> Result<String> {
    Ok(format!(
        "{ACCESS_TRIGGERS_TAG}:{}:{}",
        access_source_digest(),
        access_installed_digest(db)?
    ))
}

/// Whether the access views and triggers are exactly this version's as it
/// installed them (the marker row matches both this version's SQL and what
/// the store holds now), and no command's hold was left behind.
pub(super) fn access_triggers_current(db: &Db) -> Result<bool> {
    let tables: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master
         WHERE type = 'table' AND name IN ('access_hold', 'access_pending')",
        [],
        |r| r.get(0),
    )?;
    if tables != 2 {
        return Ok(false);
    }
    let left_behind: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM access_hold) OR EXISTS(SELECT 1 FROM access_pending)",
        [],
        |r| r.get(0),
    )?;
    if left_behind {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name = ?1)",
        [access_marker(db)?],
        |r| r.get(0),
    )?)
}

/// (Re)creates the access views and triggers and reconciles the rows earlier
/// hosts left, in one transaction. Runs on the first start of this version
/// (and after another host changed them); later starts skip it.
pub(super) fn install_access_triggers(db: &Db) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    // Drop whatever access triggers and views another version left, so none
    // of theirs keeps firing beside these.
    let stale: Vec<(String, String)> = tx
        .prepare(&format!(
            "SELECT type, name FROM sqlite_master WHERE {ACCESS_OBJECT_NAMES} ORDER BY type = 'view'"
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (kind, name) in stale {
        let kind = if kind == "view" { "VIEW" } else { "TRIGGER" };
        tx.execute_batch(&format!("DROP {kind} IF EXISTS \"{}\";", name.replace('"', "\"\"")))?;
    }
    tx.execute_batch(ACCESS_HOLD_SQL)?;
    tx.execute_batch(READ_STATE_SQL)?;
    tx.execute_batch(UPLOAD_ACCESS_SQL)?;
    tx.execute_batch(ACCESS_RECONCILE_SQL)?;
    tx.execute(
        "DELETE FROM schema_migrations WHERE name LIKE 'rc5\\_access\\_triggers\\_%' ESCAPE '\\'",
        [],
    )?;
    tx.execute(
        "INSERT INTO schema_migrations(name) VALUES (?1)",
        [access_marker(&tx)?],
    )?;
    tx.commit()?;
    Ok(())
}

/// Create or bring up to date every table the host uses.
pub(super) fn migrate(db: &Db) -> Result<()> {
    accounts::schema(db)?;
    history::schema(db)?;
    crate::health::schema(db)?;
    voice_preview::schema(db)?;
    crate::cross_dm::schema(db)?;
    push::schema(db)?;
    if !access_triggers_current(db)? {
        install_access_triggers(db)?;
    }
    if schema_version(db)? < DATA_SCHEMA_VERSION {
        db.pragma_update(None, "user_version", DATA_SCHEMA_VERSION)?;
    }
    Ok(())
}

/// The store database as the host opens it at start: verified, with the
/// presence of the previous run cleared.
pub(super) fn host_store_db_with_busy(path: &Path, busy_wait: Duration) -> Result<Db> {
    let sync_mode = db_synchronous_mode()?;
    let db = database_with_mode(path, false, sync_mode, busy_wait)
        .context("opening Noise store; run bootstrap once before hosting")?;
    require_core_tables(&db)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    migrate(&db)?;
    db.execute("DELETE FROM workspace_presence", [])?;
    db.execute("DELETE FROM active_member_clients", [])?;
    Ok(db)
}

pub(super) fn host_store_db(path: &Path) -> Result<Db> {
    host_store_db_with_busy(path, DB_BUSY_WAIT)
}

/// The store as the host opens it at start: identity loaded, database
/// migrated, presence of the previous run cleared.
pub(super) fn host_store_with_busy(directory: &Path, busy_wait: Duration) -> Result<Db> {
    crate::identity::server_config(directory)
        .context("opening Noise store; run bootstrap once before hosting")?;
    host_store_db_with_busy(&directory.join("noise.sqlite3"), busy_wait)
}

/// Tables every Noise state database has had since its first release.
pub(super) const CORE_TABLES: [&str; 5] = [
    "members",
    "sessions",
    "channels",
    "invites",
    "history_messages",
];

// Check before any migrations. A damaged or unrelated SQLite file must
// never acquire an empty members table and reopen ownership.
fn require_core_tables(db: &Db) -> Result<()> {
    for table in CORE_TABLES {
        let found: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table],
                |r| r.get(0),
            )
            .context("the database is corrupt")?;
        ensure!(
            found,
            "the database has no {table} table: not a Noise state database"
        );
    }
    Ok(())
}

#[test]
fn opening_a_foreign_or_partial_store_never_creates_members() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("noise.sqlite3");
    let db = Db::open(&path)?;
    db.execute("CREATE TABLE unrelated (id INTEGER)", [])?;
    drop(db);
    assert!(host_store_db(&path).is_err());
    assert!(open_store_db_with_busy(&path, false, DB_BUSY_WAIT).is_err());
    let db = Db::open(&path)?;
    assert!(db.prepare("SELECT id FROM unrelated").is_ok());
    assert!(db.prepare("SELECT 1 FROM members").is_err());
    Ok(())
}

/// Entry type in a Noise host state directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateEntryKind {
    File,
    Dir,
}

/// Top-level persistent entries that make up a Noise host state directory.
/// Derived directly from what the host (`identity`, `product`) reads and writes.
pub const STATE_ENTRIES: &[(&str, StateEntryKind)] = &[
    ("client", StateEntryKind::Dir),
    ("private.der", StateEntryKind::File),
    ("vapid.der", StateEntryKind::File),
    ("noise.sqlite3", StateEntryKind::File),
    ("noise.sqlite3-wal", StateEntryKind::File),
    ("noise.sqlite3-shm", StateEntryKind::File),
    ("noise.sqlite3-journal", StateEntryKind::File),
];

/// Entries allowed inside `client/` of a host state directory.
pub const CLIENT_ENTRIES: &[(&str, StateEntryKind)] = &[
    ("server.der", StateEntryKind::File),
    ("room.key", StateEntryKind::File),
];

/// Top-level runtime files the host or its launcher creates in the state
/// directory (`serve_until`, `lifecycle`). They are never restored from a
/// backup: skipped when present as regular files in an archive, and refused
/// if present as a directory or anything else.
pub const RUNTIME_FILES: &[&str] = &[
    crate::identity::NEW_STORE,
    super::setup::UNCLAIMED,
    "host.lock",
    "admin.port",
    "launcher.lock",
    "host.log",
];

/// Marker file written in the state directory after a successful restore so
/// retrying the same backup archive is a no-op.
pub const RESTORE_APPLIED: &str = ".restore-applied";

/// Durable record written atomically with a pending journal's completion when
/// the finished journal belonged to a different archive than requested (exit 3),
/// so the next run for the requested archive restores unconditionally even when
/// `--if-schema-newer-than` is passed.
pub const RESTORE_OWED: &str = ".restore-owed";

/// Reserved prefixes for temporary writability probe files created inside
/// `<state-dir>` or `<state-dir>/client/`.
pub const WRITE_PROBE_PREFIX: &str = ".restore-write-probe-";
pub const HEALTH_PROBE_PREFIX: &str = ".health-probe";

/// Whether `name` is a reserved writability-probe filename.
pub fn is_probe_file(name: &str) -> bool {
    name.starts_with(WRITE_PROBE_PREFIX) || name.starts_with(HEALTH_PROBE_PREFIX)
}

/// Delete any stale regular probe files matching [`is_probe_file`] in
/// `directory` and `directory/client/`. Tolerates `NotFound` races; never
/// follows symlinks or deletes directories.
pub fn clean_stale_probe_files(directory: &Path) -> Result<()> {
    fn clean_dir(dir: &Path) -> Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(anyhow::Error::new(e)
                    .context(format!("reading {} to clean stale probe files", dir.display())));
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(anyhow::Error::new(e)
                        .context(format!("reading {} to clean stale probe files", dir.display())));
                }
            };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_probe_file(&name) {
                continue;
            }
            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(anyhow::Error::new(e)
                        .context(format!("checking stale probe file {}", path.display())));
                }
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(anyhow::Error::new(e)
                        .context(format!("removing stale probe file {}", path.display())));
                }
            }
        }
        Ok(())
    }

    clean_dir(directory)?;
    let client = directory.join("client");
    match std::fs::symlink_metadata(&client) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => clean_dir(&client)?,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(anyhow::Error::new(e)
                .context(format!("checking {} to clean stale probe files", client.display())));
        }
    }
    Ok(())
}

/// Everything the host reads from a state directory before it binds a
/// socket, checked on `directory`: the identity, the operator key and the
/// store (opened and migrated as the host would, on a scratch copy inside
/// `scratch_root` so `directory` itself is never modified and no scratch
/// folder is ever created inside a live state or set-aside). The store must
/// already have the core Noise tables and, after migration, every table and
/// column a new store has, since the host's queries use them. `restore` runs
/// this on a staged state, so a state it accepts is one the host starts on.
pub fn preflight(directory: &Path, scratch_root: &Path) -> Result<()> {
    let udp = crate::transport::NativeTransport::Udp;
    crate::identity::server_config_for(directory, udp)
        .context("the server identity (client/server.der, private.der) is missing or does not load")?;
    crate::identity::server_config(directory)
        .context("the server identity (client/server.der, private.der) is missing or does not load")?;
    crate::identity::fingerprint(&directory.join("client"))?;
    admin_key(directory).context("the server key (private.der) is missing")?;
    let db_path = directory.join("noise.sqlite3");
    ensure!(
        std::fs::symlink_metadata(&db_path).is_ok_and(|m| m.is_file()),
        "the database (noise.sqlite3) is missing"
    );
    // Run the real open, WAL recovery, migration and presence cleanup on a
    // scratch copy inside `scratch_root` (never inside `directory`), so a
    // killed preflight never leaves anything inside a state dir or set-aside.
    std::fs::create_dir_all(scratch_root)
        .with_context(|| format!("cannot create restore work folder {}", scratch_root.display()))?;
    let scratch = tempfile::Builder::new()
        .prefix("preflight-")
        .tempdir_in(scratch_root)
        .with_context(|| format!("cannot create a preflight scratch folder in {}", scratch_root.display()))?;
    for name in [
        "noise.sqlite3",
        "noise.sqlite3-wal",
        "noise.sqlite3-shm",
        "noise.sqlite3-journal",
    ] {
        let src = directory.join(name);
        if std::fs::symlink_metadata(&src).is_ok_and(|m| m.is_file()) {
            std::fs::copy(&src, scratch.path().join(name))
                .with_context(|| format!("copying {name} for preflight"))?;
        }
    }
    let copy = scratch.path().join("noise.sqlite3");
    // A database of another program would be migrated into an empty Noise
    // store: it must already have the core tables before migration.
    {
        let raw = database(&copy, false).context("the database does not open")?;
        require_core_tables(&raw)?;
        let version = schema_version(&raw).context("the database is corrupt")?;
        ensure!(
            version >= DATA_SCHEMA_VERSION,
            "the database has schema version {version}, which is older than this server's minimum supported schema version {DATA_SCHEMA_VERSION} (v1.x and pre-rc.4 stores and backups cannot be opened or restored by rc.7+; upgrade through rc.5/rc.6 or start a fresh store)"
        );
    }
    let db = host_store_db(&copy).context("the database does not open as the host opens it")?;
    let check: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .context("the database is corrupt")?;
    ensure!(
        check == "ok",
        "the database failed its integrity check ({check})"
    );
    let fresh = Db::open_in_memory()?;
    migrate(&fresh)?;
    let have = columns(&db)?;
    if let Some((table, column)) = columns(&fresh)?.into_iter().find(|c| !have.contains(c)) {
        anyhow::bail!(
            "the database has no {table}.{column}, which this server uses: not a supported Noise state database"
        );
    }
    drop(db);
    Ok(())
}

pub(super) fn columns(db: &Db) -> Result<std::collections::BTreeSet<(String, String)>> {
    let mut stmt = db.prepare(
        "SELECT m.name, c.name FROM sqlite_master m, pragma_table_info(m.name) c
         WHERE m.type IN ('table', 'view') AND substr(m.name, 1, 7) != 'sqlite_'",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The name of the journal an interrupted `restore` leaves in the state
/// directory (`health::restore`).
pub const RESTORE_JOURNAL: &str = ".restore-journal";

/// Refuse to start the host while an interrupted restore journal is present,
/// printing the exact recovery command before any state file (such as
/// `client/server.der`) is read.
pub fn check_no_pending_restore(directory: &Path) -> Result<()> {
    ensure!(
        !directory.join(RESTORE_JOURNAL).try_exists()?,
        "a restore of {} was interrupted: finish it before starting the host by running \
         `noise-server restore {} <backup.tgz>`; it will finish the interrupted restore first and stop",
        directory.display(),
        directory.display(),
    );
    Ok(())
}
