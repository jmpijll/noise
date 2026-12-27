//! First start is the only implicit store creator. An identity by itself is
//! never proof of a new server. Publish keys and the database from staging
//! before giving out any invites. Remove permission before committing a claim.
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction};

use super::db;
use crate::identity::{self, NEW_STORE};

const WRITING: &str = ".noise-writing";
const INSTALLING: &str = ".noise-installing";
pub(super) const UNCLAIMED: &str = ".noise-unclaimed";
const STORE: &str = "noise.sqlite3";
const MISSING_STORE: &str = "The Noise database is missing. Restore the complete data folder from a backup, or use an empty folder to start a new server.";
const MISSING_PROOF: &str =
    "The unclaimed server record is missing or damaged, so restore the complete data folder.";
const LEGACY: &str = "This server has no setup record, so check the backup and run noise-server bootstrap on the complete unclaimed database.";

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(!meta.is_symlink(), "Unexpected link in Noise setup.");
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn only(dir: &Path, names: &[&str]) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        ensure!(
            !entry.file_type()?.is_symlink() && names.iter().any(|n| entry.file_name() == *n),
            "Unexpected files in the Noise data folder, so setup stopped."
        );
    }
    Ok(())
}

fn mkdir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(dir)?;
    Ok(())
}

// The first entry in an existing empty mount is a private staging directory.
// Only unpublished work inside it can be redone. No live key is ever removed.
fn finish_identity(dir: &Path) -> Result<()> {
    let writing = dir.join(WRITING);
    let installing = dir.join(INSTALLING);
    if exists(&writing)? {
        only(dir, &[WRITING, "host.lock"])?;
        only(&writing, &["client", "private.der", NEW_STORE])?;
        let client = writing.join("client");
        if exists(&client)? {
            only(&client, &["room.key", "server.der"])?;
            for entry in fs::read_dir(&client)? {
                fs::remove_file(entry?.path())?;
            }
            fs::remove_dir(&client)?;
        }
        for name in ["private.der", NEW_STORE] {
            let path = writing.join(name);
            if exists(&path)? {
                fs::remove_file(path)?;
            }
        }
        identity::write_identity(&writing)?;
        sync_dir(&writing)?;
        fs::rename(writing, &installing)?;
        sync_dir(dir)?;
    }
    if exists(&installing)? {
        only(
            dir,
            &[INSTALLING, "host.lock", "client", "private.der", NEW_STORE],
        )?;
        let entries = ["client", "private.der", NEW_STORE];
        only(&installing, &entries)?;
        // Check the whole interrupted install before moving any more files.
        // The client and the marker can be on opposite sides of a rename.
        for entry in entries {
            ensure!(
                exists(&installing.join(entry))? ^ exists(&dir.join(entry))?,
                "Incomplete Noise identity."
            );
        }
        let source = |entry: &str| {
            if installing.join(entry).exists() {
                installing.as_path()
            } else {
                dir
            }
        };
        let client = source("client");
        only(&client.join("client"), &["room.key", "server.der"])?;
        verify_stamp(client, &source(NEW_STORE).join(NEW_STORE))?;
        for entry in entries {
            let staged = installing.join(entry);
            if exists(&staged)? {
                fs::rename(staged, dir.join(entry))?;
                sync_dir(dir)?;
            }
        }
        fs::remove_dir(installing)?;
        sync_dir(dir)?;
    }
    Ok(())
}

pub(super) fn verify_marker(dir: &Path, name: &str) -> Result<[u8; 32]> {
    verify_stamp(dir, &dir.join(name))
}

fn verify_stamp(dir: &Path, path: &Path) -> Result<[u8; 32]> {
    ensure!(
        fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == 32),
        MISSING_PROOF
    );
    let stamp = identity::setup_stamp(dir)?;
    ensure!(fs::read(path)? == stamp, MISSING_PROOF);
    Ok(stamp)
}

fn record(db: &Connection, stamp: &[u8], automatic: bool) -> Result<()> {
    db.execute_batch("CREATE TABLE noise_setup (stamp BLOB NOT NULL, automatic INTEGER NOT NULL)")?;
    db.execute(
        "INSERT INTO noise_setup VALUES (?1, ?2)",
        (stamp, automatic),
    )?;
    Ok(())
}

fn managed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='noise_setup')",
        [],
        |r| r.get(0),
    )?)
}

fn automatic(db: &Connection, stamp: &[u8]) -> Result<bool> {
    let (saved, auto): (Vec<u8>, bool) = db
        .query_row("SELECT stamp, automatic FROM noise_setup", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .context(MISSING_PROOF)?;
    ensure!(stamp == saved, MISSING_PROOF);
    Ok(auto)
}

fn provision(dir: &Path) -> Result<()> {
    let stamp = verify_marker(dir, NEW_STORE)?;
    identity::server_config(dir)?;
    let store = dir.join(STORE);
    ensure!(!exists(&dir.join(UNCLAIMED))?, MISSING_PROOF);
    if !exists(&store)? {
        // Keep even an interrupted schema migration out of the live path.
        // Our guard and private staging name survive a power loss.
        let staging = dir.join(".noise-store");
        only(
            dir,
            &[
                "host.lock",
                "host.log",
                "client",
                "private.der",
                NEW_STORE,
                ".noise-store",
            ],
        )?;
        if exists(&staging)? {
            only(
                &staging,
                &[
                    STORE,
                    "noise.sqlite3-wal",
                    "noise.sqlite3-shm",
                    "noise.sqlite3-journal",
                ],
            )?;
            for entry in fs::read_dir(&staging)? {
                fs::remove_file(entry?.path())?;
            }
        } else {
            mkdir(&staging)?;
        }
        let staged = staging.join(STORE);
        let db = db::open_store_db_with_busy(&staged, true, db::DB_BUSY_WAIT)?;
        record(&db, &stamp, true)?;
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        db.close().map_err(|(_, e)| e)?;
        File::options().write(true).open(&staged)?.sync_all()?;
        ensure!(!exists(&store)?, MISSING_PROOF);
        fs::rename(staged, &store)?;
        sync_dir(dir)?;
    }
    let staging = dir.join(".noise-store");
    if exists(&staging)? {
        fs::remove_dir(staging)?;
    }
    let db = db::database_read_only(&store)?;
    ensure!(automatic(&db, &stamp)? && !has_members(&db)?, MISSING_PROOF);
    fs::rename(dir.join(NEW_STORE), dir.join(UNCLAIMED))?;
    sync_dir(dir)
}

fn has_members(db: &Connection) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM members)", [], |r| r.get(0))?)
}

/// Called by the host and the detached launcher, and by manual bootstrap
/// after it has verified an existing identity. Never repair a live store.
pub fn prepare(dir: &Path) -> Result<()> {
    db::check_no_pending_restore(dir)?;
    if !exists(dir)? {
        identity::initialize(dir)?;
    } else if fs::read_dir(dir)?.next().transpose()?.is_none() {
        mkdir(&dir.join(WRITING))?;
        sync_dir(dir)?;
    }
    if exists(&dir.join(WRITING))? {
        only(dir, &[WRITING, "host.lock"])?;
    }
    if exists(&dir.join(WRITING))?
        || exists(&dir.join(INSTALLING))?
        || exists(&dir.join(NEW_STORE))?
    {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("host.lock"))?;
        lock.try_lock()
            .context("Another host is preparing this server.")?;
        db::check_no_pending_restore(dir)?;
        finish_identity(dir)?;
        if exists(&dir.join(NEW_STORE))? {
            provision(dir)?;
        }
    }
    identity::room_key(&dir.join("client"))?;
    ensure!(
        fs::symlink_metadata(dir.join(STORE)).is_ok_and(|m| m.is_file() && m.len() > 0),
        MISSING_STORE
    );
    // Refuse a stale main database before migrations, including for a
    // native-only host. A live WAL is part of the read-only SQLite view.
    let existing = db::database_read_only(&dir.join(STORE))?;
    if managed(&existing)? && !has_members(&existing)? {
        automatic(&existing, &verify_marker(dir, UNCLAIMED)?)?;
    }
    Ok(())
}

/// Under the same immediate transaction as invite rotation. Only an
/// explicit bootstrap can opt an intact legacy database into manual setup.
pub(super) fn may_issue(dir: &Path, db: &Connection, manual: bool) -> Result<bool> {
    if !managed(db)? {
        ensure!(manual, LEGACY);
        let stamp = identity::setup_stamp(dir)?;
        if exists(&dir.join(UNCLAIMED))? {
            verify_marker(dir, UNCLAIMED)?;
        } else {
            identity::write_file(&dir.join(UNCLAIMED), &stamp)?;
            sync_dir(dir)?;
        }
        record(db, &stamp, false)?;
        return Ok(true);
    }
    let stamp = verify_marker(dir, UNCLAIMED)?;
    Ok(automatic(db, &stamp)? || manual)
}

pub fn manual_bootstrap(dir: &Path, db: &mut Connection) -> Result<serde_json::Value> {
    crate::accounts::bootstrap_if_empty(db, |tx| may_issue(dir, tx, true))?
        .ok_or_else(|| crate::accounts::Denied::Conflict("already_bootstrapped").into())
}

/// Retire the durable permission BEFORE the claim commits. Even if SQLite
/// rolls back or the latest WAL is lost, the old main file alone cannot
/// authorize another invite. A failed disk write must abort the join.
pub(crate) fn seal(tx: &Transaction<'_>) -> Result<()> {
    if !managed(tx)? {
        return Ok(()); // Legacy databases and in-memory account fixtures.
    }
    let dir = tx
        .path()
        .and_then(|path| Path::new(path).parent())
        .context(MISSING_PROOF)?;
    let stamp = verify_marker(dir, UNCLAIMED)?;
    automatic(tx, &stamp)?;
    let path = dir.join(UNCLAIMED);
    // Persist the invalidation itself even where directory fsync isn't available.
    File::options()
        .write(true)
        .truncate(true)
        .open(&path)?
        .sync_all()?;
    fs::remove_file(path)?;
    sync_dir(dir)
}
