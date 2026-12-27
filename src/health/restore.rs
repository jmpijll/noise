//! `noise-server restore`: put a backup of the state directory back, safely.
//!
//! The owner health page's recovery steps run this through the server's own
//! image (which has no shell). Everything happens inside the state directory,
//! which itself never moves (it is often a volume or a bind mount):
//!
//! - **One mutating command (`restore <state-dir> <backup.tgz>`),** plus
//!   read-only `--check` and conditional `--if-schema-newer-than <M>`.
//! - **Conditional schema guard (`--if-schema-newer-than <M>`):** after
//!   acquiring locks and finishing any pending `.restore-journal` (preserving
//!   the exit-3 rule), reads the live `noise.sqlite3`'s `PRAGMA user_version`
//!   read-only (without mutating the live state directory and without building
//!   `file:` URIs by hand, so Windows extended-length `\\?\`, UNC, and
//!   special-character paths work). If a live database exists and its schema
//!   version `N <= M` (and the requested archive is not owed), prints
//!   `data schema <N> is not newer than <M>; keeping your data` and exits 0.
//!   If `N > M`, there is no live database, the live database is corrupt or
//!   unreadable (not a database, malformed, truncated header, or zero-length),
//!   or the archive is owed after a prior exit-3 recovery, performs the normal
//!   restore. Lock contention and I/O errors still fail cleanly.
//! - **One lock (`.restore-lock`)** covers every restore-tool operation,
//!   including `--check` (which does not need `host.lock`, so it still works
//!   while the host runs). A real restore also holds the host's exclusive lock
//!   (`host.lock`) for the entire run, failing closed on any lock error.
//! - **One work directory (`.restore-work/`)** inside the state directory
//!   (same filesystem) holds staging folders and preflight scratch copies.
//!   Preflight never creates scratch folders inside the live state dir.
//! - **One journal kind (`restore` in `.restore-journal`):** every live entry
//!   except the restore tool's own bookkeeping (`host.lock`, `.restore-lock`,
//!   `.restore-work`, `.restore-journal`, `.restore-owed`, `.pre-restore-*`)
//!   moves aside into `.pre-restore-<UTC>-<hash12>[-n]` (never deleted), and
//!   validated allowlisted incoming entries move in. Every step is an
//!   idempotent, non-overwriting rename.
//! - **Pending journal finishes first + owed archive (`.restore-owed`):** if
//!   `.restore-journal` exists, `restore` finishes that interrupted restore
//!   first. When the pending journal was for the SAME archive (matching
//!   SHA-256), finishing it is the requested operation so it exits 0. When it
//!   was for a DIFFERENT archive, it writes `.restore-owed` atomically before
//!   removing `.restore-journal` and exits with
//!   [`EXIT_PENDING_DIFFERENT_ARCHIVE`] (`3`) without starting a second
//!   restore, so recovery flows stop before starting the server on the wrong
//!   data. While `.restore-owed` records that requested archive, the next run
//!   for it restores unconditionally (ignoring `--if-schema-newer-than`), and
//!   a successful apply clears `.restore-owed`; runs for any third archive keep
//!   the normal rules.
//! - **Idempotent per archive with live manifest + writability verification
//!   (`.restore-applied`):** after a successful swap, stale probe-file cleanup,
//!   and live writability preflight, `.restore-applied` (v3) records the
//!   archive's SHA-256, op id, time, and a complete manifest of every
//!   allowlisted live path (path, type, size, SHA-256, read-only flag, and Unix
//!   mode bits); `restore` refuses to publish an empty or partial manifest.
//!   Retrying a restore with the same archive is a no-op (exits 0 without
//!   creating a second set-aside) ONLY when the archive hash matches, the live
//!   allowlisted content still matches that manifest, there is no
//!   non-allowlisted live entry, and the live writability preflight passes
//!   (directories accept temp-file create/delete, allowlisted files are not
//!   read-only, and `noise.sqlite3` opens read-write and runs
//!   `BEGIN IMMEDIATE; ROLLBACK;`). Otherwise the restore runs normally, and
//!   fails nonzero if even the fresh swap cannot produce writable state.
//! - **Allowlist:** only the host's known persistent entries (`STATE_ENTRIES`,
//!   `CLIENT_ENTRIES`) are accepted from an archive; runtime files
//!   (`RUNTIME_FILES`) are skipped only as regular files and refused as
//!   directories.
use std::{
    cell::Cell,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::product::{
    CLIENT_ENTRIES, RESTORE_APPLIED, RESTORE_JOURNAL, RESTORE_OWED, RUNTIME_FILES, STATE_ENTRIES,
    StateEntryKind, WRITE_PROBE_PREFIX, clean_stale_probe_files,
};

/// CLI exit code when `noise-server restore <state> <B>` finishes an
/// interrupted pending journal for a DIFFERENT archive `<A>` and therefore did
/// NOT apply `<B>`. Callers (including Compose and standalone recovery flows)
/// stop on this nonzero code so startup never runs on the wrong data.
pub const EXIT_PENDING_DIFFERENT_ARCHIVE: i32 = 3;

/// Error returned when a pending `.restore-journal` belonged to a different
/// archive than the one requested: the interrupted restore was finished so the
/// state directory is consistent, and the requested archive was NOT applied.
#[derive(Debug)]
pub struct PendingDifferentArchive {
    pub op_id: String,
    pub started_at: String,
    pub archive_name: Option<String>,
    pub archive_sha256: String,
    pub requested: PathBuf,
    pub set_aside: PathBuf,
    pub message: String,
}

impl std::fmt::Display for PendingDifferentArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PendingDifferentArchive {}

/// Return a dedicated CLI exit code when `err` carries one (such as
/// [`EXIT_PENDING_DIFFERENT_ARCHIVE`]).
pub fn exit_code(err: &anyhow::Error) -> Option<i32> {
    err.downcast_ref::<PendingDifferentArchive>()
        .map(|_| EXIT_PENDING_DIFFERENT_ARCHIVE)
}

/// What `restore` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Restore from a `tar.gz` backup.
    Archive(PathBuf),
}

#[derive(Clone, Default)]
pub struct Options {
    /// Check the backup (unpack and validate) and change nothing.
    pub check: bool,
    /// Restore only if the live database's `PRAGMA user_version` is strictly
    /// greater than this value (or if no live database exists).
    pub if_schema_newer_than: Option<u32>,
    /// The UTC stamp for new names; `None` uses the clock. For tests.
    pub stamp: Option<String>,
    /// Tests: stop as a crash would, before the n-th change (journal write,
    /// marker write, rename or removal) of the swap or its recovery.
    #[doc(hidden)]
    pub crash_at: Option<usize>,
    /// Tests: called with `.restore-lock` (and for `restore`, `host.lock`)
    /// held and the staging directory created, before the archive is opened.
    #[doc(hidden)]
    pub before_archive: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Tests: called after the swap moves incoming entries into the live state
    /// directory and before the post-swap writability preflight runs.
    #[doc(hidden)]
    pub before_writable_check: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Parsed arguments after `restore <state-dir>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedArgs {
    pub action: Action,
    pub check: bool,
    pub if_schema_newer_than: Option<u32>,
}

impl ParsedArgs {
    pub fn options(&self) -> Options {
        Options {
            check: self.check,
            if_schema_newer_than: self.if_schema_newer_than,
            ..Default::default()
        }
    }
}

const RESTORE_USAGE: &str =
    "usage: noise-server restore <state-dir> <backup.tgz> [--check] [--if-schema-newer-than <schema-version>]";

/// Parse the command line after `restore <state-dir>`.
pub fn parse_args(args: &[&str]) -> Result<ParsedArgs> {
    let mut check = false;
    let mut if_schema_newer_than: Option<u32> = None;
    let mut archive: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if arg == "--check" {
            ensure!(!check, "{RESTORE_USAGE}");
            check = true;
            i += 1;
        } else if arg == "--if-schema-newer-than" {
            ensure!(if_schema_newer_than.is_none(), "{RESTORE_USAGE}");
            let raw = args.get(i + 1).ok_or_else(|| anyhow!("{RESTORE_USAGE}"))?;
            let version: u32 = raw
                .parse()
                .map_err(|_| anyhow!("invalid schema version {raw:?}: expected a non-negative integer. {RESTORE_USAGE}"))?;
            if_schema_newer_than = Some(version);
            i += 2;
        } else if let Some(raw) = arg.strip_prefix("--if-schema-newer-than=") {
            ensure!(if_schema_newer_than.is_none(), "{RESTORE_USAGE}");
            let version: u32 = raw
                .parse()
                .map_err(|_| anyhow!("invalid schema version {raw:?}: expected a non-negative integer. {RESTORE_USAGE}"))?;
            if_schema_newer_than = Some(version);
            i += 1;
        } else if arg.starts_with("--") {
            bail!("{RESTORE_USAGE}");
        } else {
            ensure!(archive.is_none(), "{RESTORE_USAGE}");
            archive = Some(PathBuf::from(arg));
            i += 1;
        }
    }
    let archive = archive.ok_or_else(|| anyhow!("{RESTORE_USAGE}"))?;
    Ok(ParsedArgs {
        action: Action::Archive(archive),
        check,
        if_schema_newer_than,
    })
}

/// Run `action` on the state directory `state`. Returns a JSON report.
pub fn run(state: &Path, action: &Action, options: &Options) -> Result<Value> {
    let state = absolute(state)?;
    let stamp = options.stamp.clone().unwrap_or_else(utc_stamp);
    let Action::Archive(archive) = action;
    // One lock covers every restore-tool operation, including `--check`.
    let _restore_lock = acquire_restore_lock(&state)?;
    if options.check {
        if let Some(max_schema) = options.if_schema_newer_than
            && !present(&state.join(JOURNAL))?
            && !archive_is_owed(&state, archive)?
            && let LiveSchema::Version(live_schema) =
                read_live_schema_version(&state, &state.join(WORK_DIR))?
            && live_schema <= max_schema
        {
            let message = format!(
                "data schema {live_schema} is not newer than {max_schema}; keeping your data"
            );
            return Ok(json!({
                "checked": archive,
                "kept_data": true,
                "live_schema_version": live_schema,
                "threshold_schema_version": max_schema,
                "state": state,
                "changed": false,
                "message": message,
            }));
        }
        return check(&state, archive, &stamp, options);
    }
    let _host_lock = acquire_host_lock(&state)?;
    let steps = Steps(Cell::new(options.crash_at));
    if present(&state.join(JOURNAL))? {
        let requested_sha256 = sha256_file(archive).ok();
        let requested_name = sanitized_archive_name(archive);
        let pending_req = requested_sha256
            .as_deref()
            .map(|sha| (sha, requested_name.as_deref(), stamp.as_str()));
        let finished = finish(&state, &steps, options, pending_req)?
            .expect("pending journal checked while holding .restore-lock");
        let a_label = archive_label(finished.archive_name.as_deref(), &finished.archive_sha256);
        if requested_sha256.as_deref() == Some(finished.archive_sha256.as_str()) {
            let message = format!(
                "finished the interrupted restore of {a_label} (started {})",
                finished.started_at,
            );
            return Ok(json!({
                "recovered": true,
                "kind": "restore",
                "started_at": finished.started_at,
                "archive_name": finished.archive_name,
                "archive_sha256": finished.archive_sha256,
                "op_id": finished.op_id,
                "set_aside": finished.set_aside,
                "state": state,
                "changed": true,
                "message": message,
            }));
        }
        let b_label = archive.display();
        let message = format!(
            "finished the interrupted restore of {a_label}; {b_label} was NOT applied. Run the same command again to apply {b_label}."
        );
        return Err(anyhow::Error::new(PendingDifferentArchive {
            op_id: finished.op_id,
            started_at: finished.started_at,
            archive_name: finished.archive_name,
            archive_sha256: finished.archive_sha256,
            requested: archive.to_path_buf(),
            set_aside: finished.set_aside,
            message,
        }));
    }
    let mut unreadable_schema_reason: Option<String> = None;
    if let Some(max_schema) = options.if_schema_newer_than
        && !archive_is_owed(&state, archive)?
    {
        match read_live_schema_version(&state, &state.join(WORK_DIR))? {
            LiveSchema::Version(live_schema) if live_schema <= max_schema => {
                let message = format!(
                    "data schema {live_schema} is not newer than {max_schema}; keeping your data"
                );
                return Ok(json!({
                    "kept_data": true,
                    "live_schema_version": live_schema,
                    "threshold_schema_version": max_schema,
                    "state": state,
                    "changed": false,
                    "message": message,
                }));
            }
            LiveSchema::Version(_) | LiveSchema::Missing => {}
            LiveSchema::Unreadable(reason) => {
                unreadable_schema_reason = Some(reason);
            }
        }
    }
    let mut report = restore(&state, archive, &stamp, &steps, options)?;
    if let Some(reason) = unreadable_schema_reason {
        let notice = format!("could not read the data schema ({reason}); restoring the backup");
        let existing = report["message"].as_str().unwrap_or_default().to_owned();
        report["message"] = if existing.is_empty() {
            Value::String(notice)
        } else {
            Value::String(format!("{notice}\n{existing}"))
        };
        report["schema_unreadable_reason"] = Value::String(reason);
    }
    Ok(report)
}

/// Finish an interrupted restore, if there is one, holding the locks.
/// Returns where it set the replaced state aside. For tests.
pub fn recover(state: &Path, options: &Options) -> Result<Option<PathBuf>> {
    let state = absolute(state)?;
    let _restore_lock = acquire_restore_lock(&state)?;
    let _host_lock = acquire_host_lock(&state)?;
    Ok(finish(&state, &Steps(Cell::new(options.crash_at)), options, None)?.map(|f| f.set_aside))
}

fn absolute(state: &Path) -> Result<PathBuf> {
    let state = if state.is_absolute() {
        state.to_path_buf()
    } else {
        std::env::current_dir()?.join(state)
    };
    ensure!(state.is_dir(), "{} is not a state directory. Nothing was changed.", state.display());
    ensure!(state.file_name().is_some(), "{} is not a usable state directory. Nothing was changed.", state.display());
    Ok(state)
}

/// The name of the archive's top-level folder: the state directory's own.
fn top(state: &Path) -> Result<String> {
    state
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("{} is not a usable state directory name", state.display()))
}

/// Exclusive lock on `.restore-lock`, held by every restore-tool command
/// (including `--check`). Waits briefly on contention, then fails clearly.
fn acquire_restore_lock(state: &Path) -> Result<fs::File> {
    let path = state.join(RESTORE_LOCK);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open {} to lock the state directory. Nothing was changed", path.display()))?;
    let deadline = Instant::now() + RESTORE_LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(fs::TryLockError::WouldBlock) => {
                bail!("another restore command is running on {}. Nothing was changed.", state.display());
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(anyhow!(e).context(format!(
                    "cannot lock {}. Nothing was changed",
                    path.display()
                )));
            }
        }
    }
}

/// The host's exclusive lock on `state`, held by the caller until it returns.
fn acquire_host_lock(state: &Path) -> Result<fs::File> {
    let path = state.join(LOCK);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("cannot open {} to lock the state directory. Nothing was changed", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => {
            bail!("the Noise host is running on {}: stop it first. Nothing was changed.", state.display());
        }
        Err(fs::TryLockError::Error(e)) => Err(anyhow!(e).context(format!(
            "cannot lock {}. Nothing was changed",
            path.display()
        ))),
    }
}

fn check(state: &Path, archive: &Path, stamp: &str, options: &Options) -> Result<Value> {
    let work_dir = state.join(WORK_DIR);
    fs::create_dir_all(&work_dir)
        .with_context(|| format!("cannot create {}. Nothing was changed", work_dir.display()))?;
    let staging = new_dir(&work_dir, "staging-", stamp)?;
    if let Some(hook) = &options.before_archive {
        hook();
    }
    let result = stage(state, &work_dir, &staging, archive);
    // Clean up our staging dir (never named by a journal) and remove
    // `.restore-work` if empty so `--check` leaves an untouched state clean.
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir(&work_dir);
    let (skipped, archive_sha256) = result.map_err(|e| anyhow!("{e:#}. Nothing was changed."))?;
    Ok(json!({
        "checked": archive,
        "archive_sha256": archive_sha256,
        "state": state,
        "changed": false,
        "skipped": skipped,
        "message": format!("The backup is a valid Noise state{}. Nothing was changed.", skipped_note(skipped)),
    }))
}

/// Unpack `archive` into `staging` (hashing the archive in one streaming pass)
/// and validate it (allowlist + host preflight in `work_dir` + room key).
/// Returns `(skipped_entries, archive_sha256_hex)`.
fn stage(state: &Path, work_dir: &Path, staging: &Path, archive: &Path) -> Result<(usize, String)> {
    let top = top(state)?;
    let (skipped, archive_sha256) = unpack(archive, staging, &top)?;
    let source = staging.join(&top);
    validate_state(&source, work_dir, ValidateMode::Staged)
        .context("the backup is not a usable Noise state")?;
    // The first writable open can replay a committed WAL or roll back a hot
    // journal. SQLite then removes the consumed sidecars on close. Do that on
    // the validated staging copy, before journal.incoming fixes the list of
    // files required for a complete swap. The archive and live state stay
    // untouched, and --check exercises the same recovery as restore.
    if ["noise.sqlite3-wal", "noise.sqlite3-shm", "noise.sqlite3-journal"]
        .iter()
        .any(|name| source.join(name).exists())
    {
        check_live_writable(&source).context("recovering the staged backup database")?;
    }
    // Check the recovered staging copy before recording a swap. Open it
    // writable so SQLite can remove its own WAL sidecars on close. The
    // first-owner proof is a runtime file and never comes from the archive.
    let db = rusqlite::Connection::open_with_flags(
        sqlite_path(&source.join("noise.sqlite3"))?,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let claimed: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM members)", [], |r| r.get(0))?;
    ensure!(claimed, "This backup has no members. Start with an empty folder instead");
    Ok((skipped, archive_sha256))
}

/// The staging copy repeats the state folder's name below itself, which can
/// pass Windows' 260-character limit. SQLite, unlike `std::fs`, then needs the
/// verbatim (`\\?\`) form that canonicalizing gives.
fn sqlite_path(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).with_context(|| format!("cannot find {}", path.display()))
}

fn skipped_note(skipped: usize) -> String {
    if skipped == 0 {
        String::new()
    } else {
        format!(
            " (it skipped {skipped} archive entries the host or restore keeps for itself: runtime files and earlier set-aside or work data)"
        )
    }
}

/// Remove leftover staging, preflight or schema-probe folders from
/// `.restore-work/` before starting a fresh restore (caller holds
/// `.restore-lock`, `host.lock`, and verified there is no pending
/// `.restore-journal`).
fn clean_abandoned_work(work_dir: &Path) {
    let Ok(entries) = fs::read_dir(work_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with("staging-")
            || name.starts_with("preflight-")
            || name.starts_with("schema-probe-")
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LiveSchema {
    Version(u32),
    Missing,
    Unreadable(String),
}

fn is_sqlite_corrupt(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt,
                ..
            },
            _,
        )
    )
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _,
        )
    )
}

#[cfg(unix)]
fn check_sqlite_lock(path: &Path, start: u64, len: u64) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(anyhow!(e).context(format!("opening {} to check locks", path.display()))),
    };
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = libc::F_RDLCK as _;
    fl.l_whence = libc::SEEK_SET as _;
    fl.l_start = start as libc::off_t;
    fl.l_len = len as libc::off_t;
    // SAFETY: `fl` is a properly initialized `libc::flock` and `file` owns a valid fd.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut fl) };
    if rc == 0 && fl.l_type != libc::F_UNLCK as libc::c_short {
        bail!("database {} is locked by another process", path.display());
    }
    Ok(())
}

#[cfg(windows)]
fn check_sqlite_lock(path: &Path, start: u64, len: u64) -> Result<()> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut std::ffi::c_void,
    }

    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const ERROR_LOCK_VIOLATION: i32 = 33;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LockFileEx(
            file: *mut std::ffi::c_void,
            flags: u32,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
        fn UnlockFileEx(
            file: *mut std::ffi::c_void,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
    }

    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(anyhow!(e).context(format!("opening {} to check locks", path.display()))),
    };
    let mut ov = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: start as u32,
        offset_high: (start >> 32) as u32,
        event: std::ptr::null_mut(),
    };
    let len_low = len as u32;
    let len_high = (len >> 32) as u32;
    // Non-blocking shared lock: succeeds alongside readers, fails with
    // ERROR_LOCK_VIOLATION if another handle holds an exclusive lock.
    // SAFETY: `file` owns a valid Windows HANDLE and `ov` is initialized.
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_FAIL_IMMEDIATELY,
            0,
            len_low,
            len_high,
            &mut ov,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
            bail!("database {} is locked by another process", path.display());
        }
        return Err(anyhow!(err).context(format!("checking lock on {}", path.display())));
    }
    // SAFETY: Matching unlock for the shared lock acquired immediately above.
    unsafe {
        UnlockFileEx(file.as_raw_handle(), 0, len_low, len_high, &mut ov);
    }
    Ok(())
}

/// The database's `PRAGMA user_version`, once its schema is known to read.
/// `user_version` comes from the 100-byte header alone, so a file whose
/// header is intact but whose first page is not (its schema b-tree) would
/// pass; reading `sqlite_schema` parses that page, and a malformed one fails
/// as `DatabaseCorrupt` (classified [`LiveSchema::Unreadable`]).
fn readable_schema_version(db: &rusqlite::Connection) -> Result<u32> {
    let version = crate::product::schema_version(db)?;
    db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0))?;
    Ok(version)
}

/// Read the live database's `PRAGMA user_version` without modifying `state`
/// and without building a `file:` URI by hand (so Windows extended-length
/// `\\?\`, UNC, and special-character paths work).
///
/// - Returns [`LiveSchema::Missing`] when no live `noise.sqlite3` regular file exists.
/// - Returns [`LiveSchema::Unreadable`] when `noise.sqlite3` is empty, has a
///   truncated/non-SQLite header, or SQLite reports `NotADatabase` /
///   `DatabaseCorrupt` (so conditional mode restores the backup instead of
///   dead-ending on a corrupt database).
/// - Fails cleanly (`Err`) on lock contention or I/O errors.
fn read_live_schema_version(state: &Path, work_dir: &Path) -> Result<LiveSchema> {
    let db_path = state.join("noise.sqlite3");
    let meta = match fs::symlink_metadata(&db_path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LiveSchema::Missing),
        Err(e) => return Err(anyhow!(e).context(format!("checking {}", db_path.display()))),
    };
    if !meta.is_file() {
        return Ok(LiveSchema::Missing);
    }
    // Validate the 100-byte SQLite header before opening SQLite (SQLite treats
    // a 0-byte file as a valid empty database with user_version = 0, and
    // non-SQLite / truncated headers must be classified cleanly as unreadable).
    // Any I/O or OS sharing/lock error propagates as `Err`.
    let mut header = [0u8; 100];
    let mut read_len = 0usize;
    {
        let mut file = fs::File::open(&db_path)
            .with_context(|| format!("opening live database {} read-only", db_path.display()))?;
        while read_len < header.len() {
            let n = file
                .read(&mut header[read_len..])
                .with_context(|| format!("reading live database {}", db_path.display()))?;
            if n == 0 {
                break;
            }
            read_len += n;
        }
    }
    if read_len == 0 {
        return Ok(LiveSchema::Unreadable("database file is empty".into()));
    }
    if read_len < header.len() {
        return Ok(LiveSchema::Unreadable("truncated database header".into()));
    }
    if &header[..16] != b"SQLite format 3\0" {
        return Ok(LiveSchema::Unreadable("file is not a database".into()));
    }
    let is_wal_mode = header[18] == 2 || header[19] == 2;
    let has_sidecar = ["noise.sqlite3-wal", "noise.sqlite3-shm", "noise.sqlite3-journal"]
        .iter()
        .any(|name| fs::symlink_metadata(state.join(name)).is_ok_and(|m| m.is_file()));
    if !is_wal_mode && !has_sidecar {
        let db = match rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(db) => db,
            Err(e) if is_sqlite_corrupt(&e) => return Ok(LiveSchema::Unreadable(e.to_string())),
            Err(e) => {
                return Err(
                    anyhow!(e).context(format!("opening live database {} read-only", db_path.display()))
                );
            }
        };
        return match readable_schema_version(&db) {
            Ok(version) => Ok(LiveSchema::Version(version)),
            Err(e) => {
                if let Some(sql_err) = e.downcast_ref::<rusqlite::Error>()
                    && is_sqlite_corrupt(sql_err)
                {
                    return Ok(LiveSchema::Unreadable(sql_err.to_string()));
                }
                Err(e.context(format!("reading PRAGMA user_version from {}", db_path.display())))
            }
        };
    }
    // For WAL-mode databases or databases with sidecar files, check for active
    // SQLite exclusive locks without creating or modifying any file in `state`,
    // then replay/read on a scratch copy so live files stay byte-for-byte
    // unchanged and no `-shm` sidecar is ever created in `state`.
    check_sqlite_lock(&db_path, 0x4000_0000, 512)?;
    check_sqlite_lock(&state.join("noise.sqlite3-shm"), 120, 8)?;
    if fs::symlink_metadata(state.join("noise.sqlite3-journal"))
        .is_ok_and(|m| m.is_file() && m.len() > 0)
        && let Ok(db) = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        && let Err(e) = crate::product::schema_version(&db)
        && let Some(sql_err) = e.downcast_ref::<rusqlite::Error>()
        && is_sqlite_busy(sql_err)
    {
        return Err(e.context(format!("live database {} is locked", db_path.display())));
    }
    let (scratch, used_work_dir) = match fs::create_dir_all(work_dir)
        .and_then(|()| tempfile::Builder::new().prefix("schema-probe-").tempdir_in(work_dir))
    {
        Ok(dir) => (dir, true),
        Err(_) => (
            tempfile::Builder::new()
                .prefix("noise-schema-probe-")
                .tempdir()
                .context("cannot create schema-probe scratch folder")?,
            false,
        ),
    };
    for name in [
        "noise.sqlite3",
        "noise.sqlite3-wal",
        "noise.sqlite3-shm",
        "noise.sqlite3-journal",
    ] {
        let src = state.join(name);
        if fs::symlink_metadata(&src).is_ok_and(|m| m.is_file()) {
            let dst = scratch.path().join(name);
            fs::copy(&src, &dst)
                .with_context(|| format!("copying {name} to read data schema version"))?;
            if let Ok(mut perms) = fs::metadata(&dst).map(|m| m.permissions())
                && perms.readonly()
            {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&dst, perms);
            }
        }
    }
    let copy = scratch.path().join("noise.sqlite3");
    let db = match rusqlite::Connection::open_with_flags(
        &copy,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(db) => db,
        Err(e) if is_sqlite_corrupt(&e) => {
            drop(scratch);
            if used_work_dir {
                let _ = fs::remove_dir(work_dir);
            }
            return Ok(LiveSchema::Unreadable(e.to_string()));
        }
        Err(e) => {
            return Err(
                anyhow!(e).context(format!("opening scratch copy of {}", db_path.display()))
            );
        }
    };
    let result = match readable_schema_version(&db) {
        Ok(version) => Ok(LiveSchema::Version(version)),
        Err(e) => {
            if let Some(sql_err) = e.downcast_ref::<rusqlite::Error>()
                && is_sqlite_corrupt(sql_err)
            {
                Ok(LiveSchema::Unreadable(sql_err.to_string()))
            } else {
                Err(e.context(format!("reading PRAGMA user_version from {}", db_path.display())))
            }
        }
    };
    drop(db);
    drop(scratch);
    if used_work_dir {
        let _ = fs::remove_dir(work_dir);
    }
    result
}

/// Verify that the live state directories and every allowlisted file are
/// writable and that `noise.sqlite3` accepts a read-write `BEGIN IMMEDIATE;
/// ROLLBACK;` transaction.
fn check_live_writable(state: &Path) -> Result<()> {
    // Delete any stale probe files left by a prior crash before probing.
    clean_stale_probe_files(state)?;

    // 1. State root directory accepts a temp file create/delete.
    let probe = tempfile::Builder::new()
        .prefix(WRITE_PROBE_PREFIX)
        .tempfile_in(state)
        .with_context(|| format!("state directory {} is not writable", state.display()))?;
    drop(probe);

    // 2. `client/` directory exists, is writable, and accepts a temp file create/delete.
    let client = state.join("client");
    let client_meta = fs::symlink_metadata(&client)
        .with_context(|| format!("{} is missing", client.display()))?;
    ensure!(
        !client_meta.file_type().is_symlink() && client_meta.is_dir(),
        "{} is not a directory",
        client.display()
    );
    #[cfg(unix)]
    ensure!(
        !client_meta.permissions().readonly(),
        "{} is read-only",
        client.display()
    );
    let client_probe = tempfile::Builder::new()
        .prefix(WRITE_PROBE_PREFIX)
        .tempfile_in(&client)
        .with_context(|| format!("{} is not writable", client.display()))?;
    drop(client_probe);

    // 3. Every existing allowlisted file must not be marked read-only, and
    //    every SQLite file the host writes must open read-write.
    for (dir, entries, check_sqlite_open) in [
        (state, STATE_ENTRIES, true),
        (client.as_path(), CLIENT_ENTRIES, false),
    ] {
        for &(name, kind) in entries {
            if kind != StateEntryKind::File {
                continue;
            }
            let path = dir.join(name);
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(anyhow!(e).context(format!("checking {}", path.display()))),
            };
            ensure!(
                !meta.file_type().is_symlink() && meta.is_file(),
                "{} is not a regular file",
                path.display()
            );
            ensure!(
                !meta.permissions().readonly(),
                "{} is read-only",
                path.display()
            );
            if check_sqlite_open && name.starts_with("noise.sqlite3") {
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .with_context(|| format!("{} cannot be opened for writing", path.display()))?;
            }
        }
    }

    // 4. Open `noise.sqlite3` read-write and run `BEGIN IMMEDIATE; ROLLBACK;`.
    let db_path = state.join("noise.sqlite3");
    ensure!(
        fs::symlink_metadata(&db_path).is_ok_and(|m| m.is_file()),
        "the database ({}) is missing",
        db_path.display()
    );
    let db = rusqlite::Connection::open_with_flags(
        sqlite_path(&db_path)?,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("cannot open {} for writing", db_path.display()))?;
    db.busy_timeout(Duration::from_secs(3))?;
    db.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
        .with_context(|| format!("cannot begin a write transaction on {}", db_path.display()))?;
    drop(db);
    Ok(())
}

fn restore(state: &Path, archive: &Path, stamp: &str, steps: &Steps, options: &Options) -> Result<Value> {
    let work_dir = state.join(WORK_DIR);
    clean_abandoned_work(&work_dir);
    clean_stale_probe_files(state)?;
    fs::create_dir_all(&work_dir)
        .with_context(|| format!("cannot create {}. Nothing was changed", work_dir.display()))?;
    let staging = new_dir(&work_dir, "staging-", stamp)?;
    if let Some(hook) = &options.before_archive {
        hook();
    }
    let (skipped, archive_sha256) = match stage(state, &work_dir, &staging, archive) {
        Ok(res) => res,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            let _ = fs::remove_dir(&work_dir);
            bail!("{error:#}. Nothing was changed.");
        }
    };
    // Idempotent per archive: if the live state already has this exact archive
    // applied, every allowlisted path still matches the recorded manifest, no
    // non-allowlisted live entry exists, AND the live state passes the
    // writability preflight, do nothing and keep the set-aside. Otherwise apply
    // the archive normally so broken, altered, or read-only live state is
    // repaired.
    if let Some(applied) = read_applied(state)?
        && applied.archive_sha256 == archive_sha256
        && compute_manifest(state)?.as_deref() == Some(applied.manifest.as_slice())
        && check_live_writable(state).is_ok()
    {
        clear_owed_if_matches(state, &archive_sha256, None)?;
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_dir(&work_dir);
        let message = format!(
            "this backup is already restored (applied {}); nothing was done",
            applied.applied_at,
        );
        return Ok(json!({
            "restored": archive,
            "already_applied": true,
            "archive_sha256": archive_sha256,
            "op_id": applied.op_id,
            "applied_at": applied.applied_at,
            "state": state,
            "changed": false,
            "message": message,
        }));
    }
    let source = staging.join(top(state)?);
    let archive_name = sanitized_archive_name(archive);
    let finished = swap(state, &source, archive_name, &archive_sha256, stamp, steps, options)?;
    Ok(json!({
        "restored": archive,
        "archive_sha256": archive_sha256,
        "op_id": finished.op_id,
        "set_aside": finished.set_aside,
        "state": state,
        "changed": true,
        "skipped": skipped,
        "message": format!("Restored{}. The previous state is in {}.", skipped_note(skipped), finished.set_aside.display()),
    }))
}

// ---------------------------------------------------------------------------
// Validation & allowlist
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ValidateMode {
    Staged,
    Live,
}

/// Whether `dir` holds a state the host starts on: allowlist check,
/// [`crate::product::preflight`] (using an external scratch folder so `dir`
/// itself is never modified) and the room key.
pub fn validate(dir: &Path) -> Result<()> {
    let scratch_root = tempfile::tempdir().context("cannot create a scratch folder for validation")?;
    validate_state(dir, scratch_root.path(), ValidateMode::Live)
}

fn validate_state(dir: &Path, scratch_root: &Path, mode: ValidateMode) -> Result<()> {
    ensure!(dir.is_dir(), "no state directory");
    validate_allowlist(dir, mode)?;
    crate::product::preflight(dir, scratch_root)?;
    crate::identity::room_key(&dir.join("client"))
        .context("the room key (client/room.key) is missing or invalid")?;
    Ok(())
}

/// Check that every entry in `dir` (and `dir/client`) matches the host's
/// allowlist (`STATE_ENTRIES`, `CLIENT_ENTRIES`) with the exact expected type,
/// with no symlinks or unknown entries.
fn validate_allowlist(dir: &Path, mode: ValidateMode) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| anyhow!("unsupported file name {n:?}"))?;
        let meta = fs::symlink_metadata(entry.path())?;
        ensure!(
            !meta.file_type().is_symlink(),
            "unexpected symlink ({name}) in state directory"
        );
        let Some(&(_, expected)) = STATE_ENTRIES.iter().find(|&&(n, _)| n == name) else {
            // Live state validation may see runtime and restore-managed entries
            // (including `.restore-applied` and `.restore-owed`); staged
            // archives must contain only persistent state entries.
            if mode == ValidateMode::Live
                && (RUNTIME_FILES.contains(&name.as_str()) || restore_managed(&name))
            {
                if RUNTIME_FILES.contains(&name.as_str())
                    || name == APPLIED_FILE
                    || name == OWED_FILE
                {
                    ensure!(meta.is_file(), "runtime/restore path {name} must be a regular file, not a directory");
                }
                continue;
            }
            bail!("unexpected entry ({name}) in state directory");
        };
        match expected {
            StateEntryKind::File => ensure!(
                meta.is_file(),
                "{name} must be a regular file, not a directory"
            ),
            StateEntryKind::Dir => ensure!(
                meta.is_dir(),
                "{name} must be a directory, not a file"
            ),
        }
    }
    let client = dir.join("client");
    let client_meta = fs::symlink_metadata(&client)
        .context("the server identity directory (client/) is missing")?;
    ensure!(
        !client_meta.file_type().is_symlink() && client_meta.is_dir(),
        "client must be a directory"
    );
    for entry in fs::read_dir(&client)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| anyhow!("unsupported file name client/{n:?}"))?;
        let meta = fs::symlink_metadata(entry.path())?;
        ensure!(
            !meta.file_type().is_symlink(),
            "unexpected symlink (client/{name}) in state directory"
        );
        let Some(&(_, expected)) = CLIENT_ENTRIES.iter().find(|&&(n, _)| n == name) else {
            bail!("unexpected entry (client/{name}) in state directory");
        };
        match expected {
            StateEntryKind::File => ensure!(meta.is_file(), "client/{name} must be a regular file"),
            StateEntryKind::Dir => ensure!(meta.is_dir(), "client/{name} must be a directory"),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The archive
// ---------------------------------------------------------------------------

struct HashingReader<R> {
    inner: R,
    ctx: ring::digest::Context,
}

impl<R> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            ctx: ring::digest::Context::new(&ring::digest::SHA256),
        }
    }

    fn finish(self) -> ring::digest::Digest {
        self.ctx.finish()
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.ctx.update(&buf[..n]);
        }
        Ok(n)
    }
}

fn octal(field: &[u8]) -> Result<u64> {
    ensure!(field.first().is_none_or(|b| b & 0x80 == 0), "unsupported tar number");
    let text = std::str::from_utf8(field)
        .map_err(|_| anyhow!("unreadable tar header"))?
        .trim_matches(|c| c == '\0' || c == ' ');
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| anyhow!("unreadable tar header"))
}

fn text(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn read_bytes(reader: &mut impl Read, size: u64) -> Result<Vec<u8>> {
    ensure!(size <= 1 << 20, "oversized tar metadata");
    let mut data = vec![0; size as usize];
    reader.read_exact(&mut data).context("the archive is truncated")?;
    skip(reader, padding(size))?;
    Ok(data)
}

fn padding(size: u64) -> u64 {
    (512 - size % 512) % 512
}

fn skip(reader: &mut impl Read, n: u64) -> Result<()> {
    let copied = io::copy(&mut reader.take(n), &mut io::sink()).context("the archive is truncated")?;
    ensure!(copied == n, "the archive is truncated");
    Ok(())
}

/// Parse POSIX PAX extended header records (`<len> <key>=<value>\n`), returning
/// the `path` value if present and rejecting malformed records.
fn parse_pax_records(data: &[u8]) -> Result<Option<String>> {
    let mut pos = 0;
    let mut path = None;
    while pos < data.len() {
        let rest = &data[pos..];
        let sp = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or_else(|| anyhow!("the archive is corrupt (malformed PAX extended header)"))?;
        let len_str = std::str::from_utf8(&rest[..sp])
            .map_err(|_| anyhow!("the archive is corrupt (malformed PAX extended header)"))?;
        let len: usize = len_str
            .parse()
            .map_err(|_| anyhow!("the archive is corrupt (malformed PAX extended header)"))?;
        ensure!(
            len > sp + 1 && pos + len <= data.len() && rest[len - 1] == b'\n',
            "the archive is corrupt (malformed PAX extended header)"
        );
        let body = &rest[sp + 1..len - 1];
        let eq = body
            .iter()
            .position(|&b| b == b'=')
            .ok_or_else(|| anyhow!("the archive is corrupt (malformed PAX extended header)"))?;
        if &body[..eq] == b"path" {
            let value = std::str::from_utf8(&body[eq + 1..])
                .map_err(|_| anyhow!("the archive has an unreadable PAX path"))?;
            path = Some(value.to_owned());
        }
        pos += len;
    }
    Ok(path)
}

/// Outcome of classifying a tar member against the host state allowlist.
enum MemberTarget {
    /// Extract to this path inside `dest`.
    Extract(PathBuf),
    /// Skip this entry (restore-managed entry or regular runtime file).
    Skip,
}

/// Validate and classify an archive member against the host allowlist.
/// Refuses path escapes, unknown entries, wrong types, and runtime paths
/// stored as directories.
fn classify_member(dest: &Path, top: &str, raw: &str, is_dir: bool) -> Result<MemberTarget> {
    ensure!(!raw.contains('\\'), "the archive has an unsafe path ({raw})");
    let mut parts = Vec::new();
    for part in Path::new(raw).components() {
        match part {
            Component::Normal(p) => {
                let s = p
                    .to_str()
                    .ok_or_else(|| anyhow!("the archive has an unreadable path ({raw})"))?;
                parts.push(s.to_owned());
            }
            Component::CurDir => {}
            _ => bail!("the archive has an unsafe path ({raw})"),
        }
    }
    let Some(first) = parts.first() else {
        bail!("the archive has an unsafe path ({raw})");
    };
    ensure!(
        first == top,
        "the archive has the wrong layout: everything must be under {top}/, found {raw}"
    );
    let rel = &parts[1..];
    match rel {
        [] => {
            ensure!(is_dir, "the archive has the wrong layout: {top} must be a directory");
            Ok(MemberTarget::Extract(dest.join(top)))
        }
        [name, rest @ ..] => {
            if restore_managed(name) {
                return Ok(MemberTarget::Skip);
            }
            if RUNTIME_FILES.contains(&name.as_str()) {
                ensure!(
                    !is_dir && rest.is_empty(),
                    "the archive has runtime path {name} as a directory ({raw}), which would prevent the host from starting"
                );
                return Ok(MemberTarget::Skip);
            }
            let Some(&(_, top_kind)) = STATE_ENTRIES.iter().find(|&&(n, _)| n == name.as_str()) else {
                bail!("the archive has an unexpected entry ({raw}) that is not part of a Noise state directory");
            };
            if rest.is_empty() {
                match top_kind {
                    StateEntryKind::Dir => ensure!(
                        is_dir,
                        "the archive has {raw} as a file, expected a directory"
                    ),
                    StateEntryKind::File => ensure!(
                        !is_dir,
                        "the archive has {raw} as a directory, expected a regular file"
                    ),
                }
                Ok(MemberTarget::Extract(dest.join(top).join(name)))
            } else if name == "client" && rest.len() == 1 {
                let child = &rest[0];
                let Some(&(_, child_kind)) = CLIENT_ENTRIES.iter().find(|&&(n, _)| n == child.as_str()) else {
                    bail!("the archive has an unexpected entry ({raw}) that is not part of a Noise state directory");
                };
                match child_kind {
                    StateEntryKind::File => ensure!(
                        !is_dir,
                        "the archive has {raw} as a directory, expected a regular file"
                    ),
                    StateEntryKind::Dir => ensure!(
                        is_dir,
                        "the archive has {raw} as a file, expected a directory"
                    ),
                }
                Ok(MemberTarget::Extract(dest.join(top).join(name).join(child)))
            } else {
                bail!("the archive has an unexpected entry ({raw}) that is not part of a Noise state directory");
            }
        }
    }
}

fn zero(data: &[u8]) -> bool {
    data.iter().all(|&b| b == 0)
}

/// Unpack a `tar.gz` into `dest`, which must end up holding `dest/<top>`.
/// Enforces strict tar/gzip endings, rejects dangling extended headers
/// (`x`, `g`, `L`, `K`), checks every member against the allowlist, and
/// computes the SHA-256 of the archive in one streaming pass.
/// Returns `(skipped_members, sha256_hex)`.
pub fn unpack(archive: &Path, dest: &Path, top: &str) -> Result<(usize, String)> {
    let file = fs::File::open(archive)
        .with_context(|| format!("cannot open the backup {}", archive.display()))?;
    let mut gz = flate2::bufread::GzDecoder::new(BufReader::new(HashingReader::new(file)));
    let mut header = [0u8; 512];
    let mut long_name = None;
    let mut pax_path = None;
    let mut pending_extended: Option<u8> = None;
    let mut had_gnu_long_link = false;
    let mut found_top = false;
    let mut skipped = 0;
    let sha256;
    loop {
        gz.read_exact(&mut header)
            .context("the archive is truncated or not a gzip tar archive")?;
        if zero(&header) {
            ensure!(
                pending_extended.is_none() && long_name.is_none() && pax_path.is_none(),
                "the archive is truncated (dangling extended header)"
            );
            // The end: a second zero block, then nothing but zero padding
            // (whole 512-byte blocks), then the end of the gzip stream,
            // checksum included.
            gz.read_exact(&mut header)
                .context("the archive is truncated (its second end-of-archive block is missing)")?;
            ensure!(zero(&header), "the archive has data after its end-of-archive block");
            let mut rest = [0u8; 8192];
            let mut extra = 0usize;
            loop {
                let n = gz.read(&mut rest).context("the archive is truncated or corrupt")?;
                if n == 0 {
                    break;
                }
                ensure!(zero(&rest[..n]), "the archive has data after its end-of-archive blocks");
                extra += n;
            }
            ensure!(extra.is_multiple_of(512), "the archive is truncated (incomplete trailing block)");
            let mut reader = gz.into_inner();
            ensure!(reader.fill_buf()?.is_empty(), "the backup has data after its gzip stream");
            sha256 = crate::health::hex(reader.into_inner().finish().as_ref());
            break;
        }
        let stored = octal(&header[148..156])?;
        let sum: u64 = header
            .iter()
            .enumerate()
            .map(|(i, &b)| if (148..156).contains(&i) { u64::from(b' ') } else { u64::from(b) })
            .sum();
        ensure!(stored == sum, "the archive is corrupt (bad tar header)");
        let size = octal(&header[124..136])?;
        let kind = header[156];
        match kind {
            b'L' => {
                long_name = Some(text(&read_bytes(&mut gz, size)?));
                pending_extended = Some(b'L');
                continue;
            }
            b'K' => {
                let _ = read_bytes(&mut gz, size)?;
                had_gnu_long_link = true;
                pending_extended = Some(b'K');
                continue;
            }
            b'x' => {
                let data = read_bytes(&mut gz, size)?;
                if let Some(p) = parse_pax_records(&data)? {
                    pax_path = Some(p);
                }
                pending_extended = Some(b'x');
                continue;
            }
            b'g' => {
                let data = read_bytes(&mut gz, size)?;
                let _ = parse_pax_records(&data)?;
                pending_extended = Some(b'g');
                continue;
            }
            _ => {
                pending_extended = None;
            }
        }
        let name = pax_path.take().or(long_name.take()).unwrap_or_else(|| {
            let name = text(&header[0..100]);
            let prefix = if &header[257..262] == b"ustar" {
                text(&header[345..500])
            } else {
                String::new()
            };
            if prefix.is_empty() { name } else { format!("{prefix}/{name}") }
        });
        ensure!(
            matches!(kind, b'5' | b'0' | 0 | b'7'),
            "the archive holds a link or special file ({name}); a Noise backup holds only files and folders"
        );
        ensure!(
            !std::mem::take(&mut had_gnu_long_link),
            "the archive has an unexpected GNU long link header before {name}"
        );
        let is_dir = kind == b'5';
        let target = match classify_member(dest, top, &name, is_dir)? {
            MemberTarget::Skip => {
                skipped += 1;
                skip(&mut gz, size + padding(size))?;
                continue;
            }
            MemberTarget::Extract(path) => path,
        };
        found_top = true;
        if is_dir {
            ensure!(size == 0, "the archive is corrupt");
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .with_context(|| format!("the archive repeats {name}"))?;
        let copied = io::copy(&mut (&mut gz).take(size), &mut out).context("the archive is truncated")?;
        ensure!(copied == size, "the archive is truncated");
        out.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = octal(&header[100..108])? as u32 & 0o700;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode | 0o600))?;
        }
        skip(&mut gz, padding(size))?;
    }
    ensure!(found_top, "the archive is empty");
    ensure!(dest.join(top).is_dir(), "the archive has the wrong layout: no {top}/ folder");
    Ok((skipped, sha256))
}

// ---------------------------------------------------------------------------
// Names, work dir, applied marker, the swap and the journal
// ---------------------------------------------------------------------------

const LOCK: &str = "host.lock";
/// Held by every restore-tool operation (including `--check`).
const RESTORE_LOCK: &str = ".restore-lock";
const RESTORE_LOCK_WAIT: Duration = Duration::from_millis(250);
const WORK_DIR: &str = ".restore-work";
const SET_ASIDE: &str = ".pre-restore-";
const JOURNAL: &str = RESTORE_JOURNAL;
const JOURNAL_TMP: &str = ".restore-journal.tmp";
const APPLIED_FILE: &str = RESTORE_APPLIED;
const OWED_FILE: &str = RESTORE_OWED;
const OWED_TMP: &str = ".restore-owed.tmp";

const JOURNAL_VERSION: u32 = 3;
const APPLIED_VERSION: u32 = 3;
const OWED_VERSION: u32 = 1;

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("cannot open {} to hash it", path.display()))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(crate::health::hex(ctx.finish().as_ref()))
}

fn sanitized_archive_name(archive: &Path) -> Option<String> {
    let name = archive.file_name()?.to_str()?;
    (!name.is_empty() && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

fn archive_label(name: Option<&str>, sha256: &str) -> String {
    let short = &sha256[..12.min(sha256.len())];
    match name {
        Some(n) => format!("{n} ({short})"),
        None => short.to_owned(),
    }
}

fn restore_managed(name: &str) -> bool {
    name.starts_with(SET_ASIDE) || name.starts_with(".restore-")
}

/// Top-level entries that belong to the restore tool's own bookkeeping (or the
/// held host lock) and therefore stay in place during a swap. Everything else
/// in the live state directory moves aside into `.pre-restore-*`.
pub fn bookkeeping(name: &str) -> bool {
    name == LOCK
        || name == RESTORE_LOCK
        || name == WORK_DIR
        || name == JOURNAL
        || name == JOURNAL_TMP
        || name == OWED_FILE
        || name == OWED_TMP
        || name.starts_with(SET_ASIDE)
}

/// Top-level names in the state directory that the host or restore keeps for
/// itself (runtime files and restore-managed entries).
pub fn reserved(name: &str) -> bool {
    RUNTIME_FILES.contains(&name) || restore_managed(name)
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_single_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ManifestEntry {
    path: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    readonly: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
}

fn entry_mode(meta: &fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

#[derive(Serialize, Deserialize)]
struct AppliedRecord {
    version: u32,
    archive_sha256: String,
    op_id: String,
    applied_at: String,
    manifest: Vec<ManifestEntry>,
}

fn valid_manifest_entry(entry: &ManifestEntry) -> bool {
    if entry.path.is_empty() || entry.path.chars().any(char::is_control) {
        return false;
    }
    if entry.readonly {
        return false;
    }
    #[cfg(unix)]
    if entry.mode.is_none() {
        return false;
    }
    match entry.kind.as_str() {
        "dir" => entry.size.is_none() && entry.sha256.is_none(),
        "file" => entry.size.is_some() && entry.sha256.as_deref().is_some_and(is_sha256_hex),
        _ => false,
    }
}

/// Hash every allowlisted live entry in `state` (sorted by path), along with
/// its read-only flag and (on Unix) permission mode bits. Returns `Ok(None)`
/// if ANY non-allowlisted live entry, symlink, or wrong entry type is present
/// outside restore's own bookkeeping (and `.restore-applied` as a regular
/// file). Because a Noise state directory is small, hashing it is cheap and
/// guarantees the idempotent no-op never masks broken or read-only live state.
fn compute_manifest(state: &Path) -> Result<Option<Vec<ManifestEntry>>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(state)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            return Ok(None);
        };
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            return Ok(None);
        }
        if name == APPLIED_FILE || name == OWED_FILE {
            if !meta.is_file() {
                return Ok(None);
            }
            continue;
        }
        if bookkeeping(&name) {
            continue;
        }
        let Some(&(_, expected)) = STATE_ENTRIES.iter().find(|&&(n, _)| n == name) else {
            return Ok(None);
        };
        match expected {
            StateEntryKind::File => {
                if !meta.is_file() {
                    return Ok(None);
                }
                entries.push(ManifestEntry {
                    path: name,
                    kind: "file".into(),
                    size: Some(meta.len()),
                    sha256: Some(sha256_file(&entry.path())?),
                    readonly: meta.permissions().readonly(),
                    mode: entry_mode(&meta),
                });
            }
            StateEntryKind::Dir => {
                if !meta.is_dir() {
                    return Ok(None);
                }
                entries.push(ManifestEntry {
                    path: name.clone(),
                    kind: "dir".into(),
                    size: None,
                    sha256: None,
                    readonly: meta.permissions().readonly(),
                    mode: entry_mode(&meta),
                });
                if name == "client" {
                    for child in fs::read_dir(entry.path())? {
                        let child = child?;
                        let Ok(cname) = child.file_name().into_string() else {
                            return Ok(None);
                        };
                        let cmeta = fs::symlink_metadata(child.path())?;
                        if cmeta.file_type().is_symlink() {
                            return Ok(None);
                        }
                        let Some(&(_, ckind)) = CLIENT_ENTRIES.iter().find(|&&(n, _)| n == cname) else {
                            return Ok(None);
                        };
                        match ckind {
                            StateEntryKind::File => {
                                if !cmeta.is_file() {
                                    return Ok(None);
                                }
                                entries.push(ManifestEntry {
                                    path: format!("client/{cname}"),
                                    kind: "file".into(),
                                    size: Some(cmeta.len()),
                                    sha256: Some(sha256_file(&child.path())?),
                                    readonly: cmeta.permissions().readonly(),
                                    mode: entry_mode(&cmeta),
                                });
                            }
                            StateEntryKind::Dir => {
                                if !cmeta.is_dir() {
                                    return Ok(None);
                                }
                                entries.push(ManifestEntry {
                                    path: format!("client/{cname}"),
                                    kind: "dir".into(),
                                    size: None,
                                    sha256: None,
                                    readonly: cmeta.permissions().readonly(),
                                    mode: entry_mode(&cmeta),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Some(entries))
}

fn read_optional_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow!(e).context(format!("checking {}", path.display()))),
    };
    if !meta.is_file() {
        return Ok(None);
    }
    let Ok(bytes) = fs::read(path) else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(None);
    };
    Ok(serde_json::from_str::<T>(text).ok())
}

/// Read `<state>/.restore-applied` if it is a valid regular file; returns `None`
/// if absent or not a valid applied record (e.g., if a stray directory or
/// corrupt file sits at that path, so the swap moves it aside cleanly).
fn read_applied(state: &Path) -> Result<Option<AppliedRecord>> {
    let Some(record) = read_optional_json::<AppliedRecord>(&state.join(APPLIED_FILE))? else {
        return Ok(None);
    };
    if record.version == APPLIED_VERSION
        && is_sha256_hex(&record.archive_sha256)
        && !record.op_id.is_empty()
        && !record.applied_at.is_empty()
        && !record.applied_at.chars().any(char::is_control)
        && !record.manifest.is_empty()
        && record.manifest.iter().all(valid_manifest_entry)
    {
        Ok(Some(record))
    } else {
        Ok(None)
    }
}

fn is_complete_manifest(manifest: &[ManifestEntry], incoming: &[String]) -> bool {
    if manifest.is_empty() || !manifest.iter().all(valid_manifest_entry) {
        return false;
    }
    let has_incoming = incoming
        .iter()
        .all(|name| manifest.iter().any(|entry| entry.path == *name));
    let has_core = [
        "client",
        "client/server.der",
        "client/room.key",
        "private.der",
        "noise.sqlite3",
    ]
    .iter()
    .all(|req| manifest.iter().any(|entry| entry.path == *req));
    has_incoming && has_core
}

/// Durable record written atomically with a pending journal's completion when
/// a restore of archive B was finished while archive A was requested (exit 3).
/// While present, the next run for A ignores `--if-schema-newer-than` and
/// applies A unconditionally; applying A clears the record.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct OwedRecord {
    version: u32,
    archive_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_name: Option<String>,
    after_op_id: String,
    recorded_at: String,
}

fn read_owed(state: &Path) -> Result<Option<OwedRecord>> {
    let Some(record) = read_optional_json::<OwedRecord>(&state.join(OWED_FILE))? else {
        return Ok(None);
    };
    if record.version == OWED_VERSION
        && is_sha256_hex(&record.archive_sha256)
        && !record.after_op_id.is_empty()
        && !record.recorded_at.is_empty()
        && !record.recorded_at.chars().any(char::is_control)
        && record
            .archive_name
            .as_deref()
            .is_none_or(|n| !n.is_empty() && !n.chars().any(char::is_control))
    {
        Ok(Some(record))
    } else {
        Ok(None)
    }
}

/// Whether `archive` is the one an earlier exit-3 recovery still owes. While
/// an archive is owed, a requested archive that cannot be read fails loudly
/// (it may be the owed one, moved or unreadable): keeping the live data then
/// would report success while the owed restore never happens.
fn archive_is_owed(state: &Path, archive: &Path) -> Result<bool> {
    let Some(owed) = read_owed(state)? else {
        return Ok(false);
    };
    let sha = sha256_file(archive).map_err(|error| {
        let label = archive_label(owed.archive_name.as_deref(), &owed.archive_sha256);
        anyhow!(
            "cannot read {} ({error:#}); an interrupted recovery still owes the restore of {label}: put that backup back and run the same command again",
            archive.display()
        )
    })?;
    Ok(sha == owed.archive_sha256)
}

fn clear_owed_if_matches(state: &Path, archive_sha256: &str, steps: Option<&Steps>) -> Result<()> {
    if let Some(owed) = read_owed(state)?
        && owed.archive_sha256 == archive_sha256
    {
        if let Some(steps) = steps {
            steps.step()?;
        }
        let path = state.join(OWED_FILE);
        match fs::remove_file(&path) {
            Ok(()) => sync_dir(state),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow!(e).context(format!("removing {}", path.display()))),
        }
    }
    Ok(())
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T, steps: &Steps) -> Result<()> {
    steps.step()?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let mut file = fs::File::create(&tmp)?;
    file.write_all(serde_json::to_string(value)?.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        sync_dir(parent);
    }
    Ok(())
}

fn utc_stamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        now.month() as u8,
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

/// Whether `path` exists (without following symlinks). Fails closed on any
/// error other than `NotFound`.
fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow!(e).context(format!("checking {}", path.display()))),
    }
}

/// `<prefix><stamp>`, else `<prefix><stamp>-<n>`: the first name in
/// `parent` that does not exist yet.
fn free_name(parent: &Path, prefix: &str, stamp: &str) -> Result<String> {
    let mut name = format!("{prefix}{stamp}");
    let mut n = 1;
    while present(&parent.join(&name))? {
        name = format!("{prefix}{stamp}-{n}");
        n += 1;
    }
    Ok(name)
}

/// A new folder `<prefix><stamp>[-n]` in `parent`, created atomically.
fn new_dir(parent: &Path, prefix: &str, stamp: &str) -> Result<PathBuf> {
    loop {
        let path = parent.join(free_name(parent, prefix, stamp)?);
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(anyhow!(e).context(format!(
                    "cannot create {} in the state directory. Nothing was changed",
                    path.display()
                )));
            }
        }
    }
}

/// Stops as a crash would before the n-th change ([`Options::crash_at`]).
struct Steps(Cell<Option<usize>>);

impl Steps {
    fn step(&self) -> Result<()> {
        match self.0.get() {
            Some(0) => bail!("stopped as if by a crash (test)"),
            Some(n) => self.0.set(Some(n - 1)),
            None => {}
        }
        Ok(())
    }
}

struct Finished {
    op_id: String,
    started_at: String,
    archive_name: Option<String>,
    archive_sha256: String,
    set_aside: PathBuf,
}

/// What a swap moves. Paths are relative to the state directory, so a volume
/// mounted elsewhere next time still finishes.
#[derive(Serialize, Deserialize)]
struct Journal {
    version: u32,
    op_id: String,
    kind: String,
    started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_name: Option<String>,
    archive_sha256: String,
    /// `out`: live entries move into `set_aside`; `in`: `incoming` entries
    /// move from `source` into the state directory.
    phase: String,
    set_aside: String,
    source: String,
    outgoing: Vec<String>,
    incoming: Vec<String>,
}

fn unsupported_journal_error(path: &Path) -> anyhow::Error {
    anyhow!(
        "unsupported or unrecognized restore journal in {}: move it aside, inspect any .pre-restore-* / .restore-work folders, and rerun with --check before restoring. Nothing was changed.",
        path.display()
    )
}

fn non_utf8_journal_error(path: &Path) -> anyhow::Error {
    anyhow!(
        "restore journal {} is not valid UTF-8: move it aside, inspect any .pre-restore-* / .restore-work folders, and rerun with --check before restoring. Nothing was changed.",
        path.display()
    )
}

impl Journal {
    fn read(state: &Path) -> Result<Option<Self>> {
        let path = state.join(JOURNAL);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(anyhow!(e).context(format!(
                    "cannot read restore journal {}: move it aside and rerun with --check. Nothing was changed",
                    path.display()
                )));
            }
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| non_utf8_journal_error(&path))?;
        let journal: Self =
            serde_json::from_str(text).map_err(|_| unsupported_journal_error(&path))?;
        let incoming_ok =
            |n: &String| STATE_ENTRIES.iter().any(|&(allowed, _)| allowed == n.as_str());
        let outgoing_ok = |n: &String| is_single_name(n) && !bookkeeping(n);
        let source_ok = {
            let parts: Vec<_> = Path::new(&journal.source).components().collect();
            let names: Vec<_> = parts
                .iter()
                .filter_map(|c| match c {
                    Component::Normal(n) => n.to_str(),
                    _ => None,
                })
                .collect();
            names.len() == parts.len()
                && matches!(
                    names.as_slice(),
                    [work, staging, _] if *work == WORK_DIR && staging.starts_with("staging-")
                )
        };
        let valid = journal.version == JOURNAL_VERSION
            && journal.kind == "restore"
            && !journal.op_id.is_empty()
            && !journal.op_id.chars().any(char::is_control)
            && !journal.started_at.is_empty()
            && !journal.started_at.chars().any(char::is_control)
            && journal
                .archive_name
                .as_deref()
                .is_none_or(|n| !n.is_empty() && !n.chars().any(char::is_control))
            && is_sha256_hex(&journal.archive_sha256)
            && matches!(journal.phase.as_str(), "out" | "in")
            && journal.set_aside.starts_with(SET_ASIDE)
            && is_single_name(&journal.set_aside)
            && source_ok
            && journal.outgoing.iter().all(outgoing_ok)
            && journal.incoming.iter().all(incoming_ok);
        if !valid {
            return Err(unsupported_journal_error(&path));
        }
        Ok(Some(journal))
    }

    fn write(&self, state: &Path, steps: &Steps) -> Result<()> {
        write_json_atomic(&state.join(JOURNAL), self, steps)
    }
}

/// Allowlisted top-level state entry names currently present in `dir`, sorted.
fn state_entries_in(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|n| anyhow!("unsupported file name {n:?}"))?;
        if STATE_ENTRIES.iter().any(|&(allowed, _)| allowed == name.as_str()) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Every top-level entry in `state` except restore's own bookkeeping (and
/// `host.lock`), sorted. Moves all live entries — including non-allowlisted
/// files, stray directories (such as a mistaken `admin.port/`), and symlinks —
/// aside so the restored state holds only the archive's allowlisted content.
fn live_entries_for_swap(state: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(state)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|n| anyhow!("unsupported file name {n:?}"))?;
        if !bookkeeping(&name) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Put the contents of `source` (a validated state in `.restore-work/staging-*`)
/// in place of the live state, moving every non-bookkeeping live entry into
/// `.pre-restore-<stamp>-<hash12>[-n]`.
fn swap(
    state: &Path,
    source: &Path,
    archive_name: Option<String>,
    archive_sha256: &str,
    stamp: &str,
    steps: &Steps,
    options: &Options,
) -> Result<Finished> {
    let incoming = state_entries_in(source)?;
    let short_hash = &archive_sha256[..12];
    let set_aside = free_name(state, SET_ASIDE, &format!("{stamp}-{short_hash}"))?;
    let set_aside_suffix = set_aside.strip_prefix(SET_ASIDE).unwrap_or(stamp);
    let op_id = format!("restore-{set_aside_suffix}");
    let journal = Journal {
        version: JOURNAL_VERSION,
        op_id: op_id.clone(),
        kind: "restore".into(),
        started_at: stamp.to_owned(),
        archive_name: archive_name.clone(),
        archive_sha256: archive_sha256.to_owned(),
        phase: "out".into(),
        set_aside: set_aside.clone(),
        source: source
            .strip_prefix(state)
            .context("the restore source is outside the state directory")?
            .to_str()
            .context("unsupported file name")?
            .replace('\\', "/"),
        outgoing: live_entries_for_swap(state)?,
        incoming,
    };
    journal.write(state, steps)?;
    Ok(finish(state, steps, options, None)?.unwrap_or_else(|| Finished {
        op_id,
        started_at: stamp.to_owned(),
        archive_name,
        archive_sha256: archive_sha256.to_owned(),
        set_aside: state.join(&set_aside),
    }))
}

/// Rename `from` to `to`; never over an existing entry.
fn rename(from: &Path, to: &Path, steps: &Steps) -> Result<()> {
    ensure!(
        !present(to)?,
        "{} already exists; the restore stops rather than replace it. Run it again after moving it away",
        to.display()
    );
    steps.step()?;
    let mut result = fs::rename(from, to);
    // Windows refuses to move a file another process still has open: a
    // host that has just released its lock may take a moment to exit.
    let deadline = Instant::now() + Duration::from_secs(5);
    while cfg!(windows)
        && matches!(&result, Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
        result = fs::rename(from, to);
    }
    result.with_context(|| format!("moving {} to {}", from.display(), to.display()))
}

/// Remove `dir` if it exists; it must be empty.
fn remove_empty(dir: &Path, steps: &Steps) -> Result<()> {
    if !present(dir)? {
        return Ok(());
    }
    steps.step()?;
    fs::remove_dir(dir).with_context(|| format!("removing the emptied folder {}", dir.display()))
}

/// Finish the swap the journal describes, from wherever it stopped. Every
/// step is idempotent, including revoking restored push addresses. Cleans stale probe files,
/// verifies that the restored live state is writable and builds a complete
/// manifest before writing `.restore-applied`, updating `.restore-owed` when
/// finishing a different archive's journal, and removing `.restore-journal`.
/// Returns details of the finished swap, or `None` when there was no journal.
fn finish(
    state: &Path,
    steps: &Steps,
    options: &Options,
    pending_request: Option<(&str, Option<&str>, &str)>,
) -> Result<Option<Finished>> {
    let Some(mut journal) = Journal::read(state)? else {
        return Ok(None);
    };
    clean_stale_probe_files(state)?;
    let set_aside = state.join(&journal.set_aside);
    let source = state.join(&journal.source);
    let work_dir = state.join(WORK_DIR);
    if journal.phase == "out" {
        if !present(&set_aside)? {
            steps.step()?;
            fs::create_dir(&set_aside)?;
        }
        for name in &journal.outgoing {
            let from = state.join(name);
            if present(&from)? {
                rename(&from, &set_aside.join(name), steps)?;
            }
        }
        sync_dir(&set_aside);
        sync_dir(state);
        journal.phase = "in".into();
        journal.write(state, steps)?;
    }
    for name in &journal.incoming {
        let from = source.join(name);
        if present(&from)? {
            rename(&from, &state.join(name), steps)?;
        }
    }
    sync_dir(state);
    remove_empty(&source, steps)?;
    if let Some(staging) = source.parent().filter(|p| *p != state && *p != work_dir) {
        remove_empty(staging, steps)?;
    }
    clean_stale_probe_files(state)?;
    if let Some(hook) = &options.before_writable_check {
        hook();
    }
    check_live_writable(state).with_context(|| {
        format!(
            "the restored state in {} is not writable by the host",
            state.display()
        )
    })?;
    // Both an uninterrupted swap and journal recovery pass here with the
    // host locked. Neither an address nor consent may survive a restore.
    // Commit before hashing the live files or publishing the applied marker.
    {
        let mut db = rusqlite::Connection::open_with_flags(
            state.join("noise.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let tx = db.transaction()?;
        if tx.table_exists(None, "push_subscriptions")? {
            tx.execute("DELETE FROM push_subscriptions", [])?;
        }
        if tx.table_exists(None, "push_consents")? {
            tx.execute("DELETE FROM push_consents", [])?;
        }
        tx.commit()?;
    }
    let manifest = compute_manifest(state)?
        .filter(|m| is_complete_manifest(m, &journal.incoming))
        .ok_or_else(|| {
            anyhow!(
                "refusing to finalize restore in {}: live state manifest is incomplete or contains unexpected entries",
                state.display()
            )
        })?;
    write_json_atomic(
        &state.join(APPLIED_FILE),
        &AppliedRecord {
            version: APPLIED_VERSION,
            archive_sha256: journal.archive_sha256.clone(),
            op_id: journal.op_id.clone(),
            applied_at: journal.started_at.clone(),
            manifest,
        },
        steps,
    )?;
    if let Some((req_sha256, req_name, req_stamp)) = pending_request
        && req_sha256 != journal.archive_sha256
    {
        write_json_atomic(
            &state.join(OWED_FILE),
            &OwedRecord {
                version: OWED_VERSION,
                archive_sha256: req_sha256.to_owned(),
                archive_name: req_name.map(str::to_owned),
                after_op_id: journal.op_id.clone(),
                recorded_at: req_stamp.to_owned(),
            },
            steps,
        )?;
    } else {
        clear_owed_if_matches(state, &journal.archive_sha256, Some(steps))?;
    }
    steps.step()?;
    fs::remove_file(state.join(JOURNAL))?;
    sync_dir(state);
    let _ = fs::remove_dir(&work_dir);
    Ok(Some(Finished {
        op_id: journal.op_id,
        started_at: journal.started_at,
        archive_name: journal.archive_name,
        archive_sha256: journal.archive_sha256,
        set_aside,
    }))
}

fn sync_dir(_dir: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(_dir) {
        let _ = dir.sync_all();
    }
}
